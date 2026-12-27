//! The certificates an admin trusts besides the system's
//! (`NODE_EXTRA_CA_CERTS`), and the server certificates they cover.
//!
//! A homelab server often has a certificate made with plain `openssl req
//! -x509`: self-signed, marked as a CA and without a subjectAltName. The
//! usual verifier refuses it even when it is trusted, where Node accepted
//! it. [`Trusting`] accepts exactly such a certificate, byte for byte, for
//! its dates and its name; every other one goes through the usual verifier.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{verify_server_cert_signed_by_trust_anchor, verify_server_name};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, OtherError, RootCertStore,
    SignatureScheme,
};

/// The certificates of a PEM file.
#[derive(Debug, Clone)]
pub struct ExtraCa {
    /// The file as it is.
    pub pem: Vec<u8>,
    /// Its certificates; at least one.
    pub certificates: Vec<CertificateDer<'static>>,
}

impl ExtraCa {
    /// Read the PEM file `path`. As in Node, a file that can't be used is
    /// reported and the server goes on without it.
    #[must_use]
    pub fn load(path: &Path) -> Option<Self> {
        let loaded = std::fs::read(path)
            .context("reading it")
            .and_then(Self::from_pem);
        match loaded {
            Ok(extra) => Some(extra),
            Err(e) => {
                tracing::error!(
                    "Ignoring the extra CA certificates in {}: {e:#}",
                    path.display()
                );
                None
            }
        }
    }

    /// The certificates in `pem`.
    ///
    /// # Errors
    ///
    /// Fails when there is none or one can't be used.
    pub fn from_pem(pem: Vec<u8>) -> Result<Self> {
        let certificates = CertificateDer::pem_slice_iter(&pem)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| anyhow::anyhow!("parsing it: {e}"))?;
        anyhow::ensure!(!certificates.is_empty(), "it holds no PEM certificate");
        let mut roots = RootCertStore::empty();
        for certificate in &certificates {
            roots
                .add(certificate.clone())
                .context("a certificate that can't be used")?;
        }
        Ok(Self { pem, certificates })
    }
}

/// The process's TLS implementation.
///
/// # Errors
///
/// Fails when none can be installed.
pub fn provider() -> Result<Arc<CryptoProvider>> {
    crate::install_tls_provider();
    CryptoProvider::get_default()
        .cloned()
        .context("no TLS provider is installed")
}

/// The TLS settings of a client that trusts `extra` besides the system's
/// certificates.
///
/// # Errors
///
/// Fails when the verifier can't be built.
pub fn client_config(extra: &ExtraCa) -> Result<ClientConfig> {
    let provider = provider()?;
    let usual = rustls_platform_verifier::Verifier::new_with_extra_roots(
        extra.certificates.iter().cloned(),
        Arc::clone(&provider),
    )
    .context("building the certificate verifier")?;
    let mut config = trusting(&provider, extra, Arc::new(usual))?.with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// A client configuration with [`Trusting`] in front of `usual`.
pub(crate) fn trusting(
    provider: &Arc<CryptoProvider>,
    extra: &ExtraCa,
    usual: Arc<dyn ServerCertVerifier>,
) -> Result<rustls::ConfigBuilder<ClientConfig, rustls::client::WantsClientCert>> {
    Ok(ClientConfig::builder_with_provider(Arc::clone(provider))
        .with_safe_default_protocol_versions()
        .context("the TLS versions")?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Trusting {
            trusted: extra.certificates.clone(),
            provider: Arc::clone(provider),
            usual,
        })))
}

/// See the module's documentation.
#[derive(Debug)]
struct Trusting {
    trusted: Vec<CertificateDer<'static>>,
    provider: Arc<CryptoProvider>,
    usual: Arc<dyn ServerCertVerifier>,
}

impl ServerCertVerifier for Trusting {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if self.trusted.contains(end_entity)
            && fit(&self.provider, end_entity, server_name, now) != Fit::No
        {
            return Ok(ServerCertVerified::assertion());
        }
        self.usual
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.usual.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.usual.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.usual.supported_verify_schemes()
    }
}

/// How a trusted certificate suits a server that presents it itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    /// Another server's, not valid now, or not self-signed.
    No,
    /// The usual verifier accepts it too.
    Usual,
    /// Only [`Trusting`] accepts it.
    OnlyTrusting,
}

/// How the trusted `certificate` suits `server` now.
fn fit(
    provider: &CryptoProvider,
    certificate: &CertificateDer<'_>,
    server: &ServerName<'_>,
    now: UnixTime,
) -> Fit {
    let Ok(parsed) = ParsedCertificate::try_from(certificate) else {
        return Fit::No;
    };
    let mut roots = RootCertStore::empty();
    if roots.add(certificate.clone().into_owned()).is_err() {
        return Fit::No;
    }
    let chain = verify_server_cert_signed_by_trust_anchor(
        &parsed,
        &roots,
        &[],
        now,
        provider.signature_verification_algorithms.all,
    );
    // webpki reads the dates before it looks at the CA flag, so this
    // refusal means the dates are fine.
    let usual = match &chain {
        Ok(()) => true,
        Err(e) if is_ca_as_server(e) => false,
        Err(_) => return Fit::No,
    };
    match verify_server_name(&parsed, server) {
        Ok(()) if usual => Fit::Usual,
        Ok(()) => Fit::OnlyTrusting,
        // The common name counts only without a subjectAltName.
        Err(Error::InvalidCertificate(CertificateError::NotValidForNameContext {
            presented,
            ..
        })) if presented.is_empty() && common_name_matches(certificate, server) => {
            Fit::OnlyTrusting
        }
        Err(_) => Fit::No,
    }
}

/// webpki's refusal of a CA certificate as a server's own.
fn is_ca_as_server(error: &Error) -> bool {
    matches!(
        error,
        Error::InvalidCertificate(CertificateError::Other(OtherError(e)))
            if e.downcast_ref::<webpki::Error>() == Some(&webpki::Error::CaUsedAsEndEntity)
    )
}

/// Whether the subject's common name is `server`'s DNS name, `*` standing
/// for its first label. As in Node, an IP address needs a subjectAltName.
fn common_name_matches(certificate: &CertificateDer<'_>, server: &ServerName<'_>) -> bool {
    let ServerName::DnsName(host) = server else {
        return false;
    };
    let host = host.as_ref().trim_end_matches('.');
    common_name(certificate).is_some_and(|name| {
        name.strip_prefix("*.").map_or_else(
            || name.eq_ignore_ascii_case(host),
            |domain| {
                host.split_once('.')
                    .is_some_and(|(_, rest)| rest.eq_ignore_ascii_case(domain))
            },
        )
    })
}

/// The subject's last common name.
fn common_name(certificate: &CertificateDer<'_>) -> Option<String> {
    /// The object identifier 2.5.4.3 as DER.
    const COMMON_NAME: [u8; 5] = [0x06, 0x03, 0x55, 0x04, 0x03];
    let parsed = webpki::EndEntityCert::try_from(certificate).ok()?;
    let subject = parsed.subject();
    let at = subject
        .windows(COMMON_NAME.len())
        .rposition(|w| w == COMMON_NAME)?;
    // The string's type, its length (at most 64, so one byte) and text.
    let (_, value) = subject.get(at + COMMON_NAME.len()..)?.split_first()?;
    let (length, text) = value.split_first()?;
    String::from_utf8(text.get(..usize::from(*length))?.to_vec()).ok()
}

/// Self-signed certificates made for tests.
#[cfg(test)]
pub mod testcert {
    use anyhow::{anyhow, Result};
    use base64::prelude::*;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

    /// What a certificate says.
    #[derive(Debug, Clone, Copy)]
    pub struct Spec<'a> {
        /// The subject and issuer.
        pub common_name: &'a str,
        /// A DNS name in the subjectAltName.
        pub alt_name: Option<&'a str>,
        /// Marked as a CA.
        pub ca: bool,
        /// The two last digits of the year it ends in.
        pub until: &'a str,
    }

    /// What `openssl req -x509 -subj /CN=<name>` makes.
    #[must_use]
    pub const fn plain(common_name: &str) -> Spec<'_> {
        Spec {
            common_name,
            alt_name: None,
            ca: true,
            until: "49",
        }
    }

    /// A certificate with its key.
    #[derive(Debug)]
    pub struct Made {
        /// The certificate.
        pub certificate: CertificateDer<'static>,
        key: Vec<u8>,
    }

    impl Made {
        /// The certificate as a PEM file.
        #[must_use]
        pub fn pem(&self) -> Vec<u8> {
            format!(
                "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
                BASE64_STANDARD.encode(&self.certificate)
            )
            .into_bytes()
        }

        /// A TLS server with this certificate.
        ///
        /// # Errors
        ///
        /// Fails when the certificate can't be used.
        pub fn acceptor(&self) -> Result<tokio_rustls::TlsAcceptor> {
            let config = rustls::ServerConfig::builder_with_provider(super::provider()?)
                .with_safe_default_protocol_versions()?
                .with_no_client_auth()
                .with_single_cert(
                    vec![self.certificate.clone()],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone())),
                )?;
            Ok(std::sync::Arc::new(config).into())
        }
    }

    fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
        let content = parts.concat();
        let mut out = vec![tag];
        match u8::try_from(content.len()) {
            Ok(short) if short < 0x80 => out.push(short),
            Ok(medium) => out.extend([0x81, medium]),
            Err(_) => {
                out.push(0x82);
                out.extend(u16::try_from(content.len()).unwrap_or(0).to_be_bytes());
            }
        }
        out.extend(content);
        out
    }

    /// Make a certificate and its key.
    ///
    /// # Errors
    ///
    /// Fails when the key can't be made or used.
    pub fn make(spec: Spec<'_>) -> Result<Made> {
        let random = ring::rand::SystemRandom::new();
        let algorithm = &ECDSA_P256_SHA256_ASN1_SIGNING;
        let key = EcdsaKeyPair::generate_pkcs8(algorithm, &random)
            .map_err(|e| anyhow!("generating a key: {e}"))?;
        let pair = EcdsaKeyPair::from_pkcs8(algorithm, key.as_ref(), &random)
            .map_err(|e| anyhow!("reading the key: {e}"))?;
        // ecdsa-with-SHA256; ecPublicKey on prime256v1.
        let signed_with = der(
            0x30,
            &[&der(0x06, &[&[0x2A, 0x86, 0x48, 0xCE, 0x3D, 4, 3, 2]])],
        );
        let key_type = der(
            0x30,
            &[
                &der(0x06, &[&[0x2A, 0x86, 0x48, 0xCE, 0x3D, 2, 1]]),
                &der(0x06, &[&[0x2A, 0x86, 0x48, 0xCE, 0x3D, 3, 1, 7]]),
            ],
        );
        let name = der(
            0x30,
            &[&der(
                0x31,
                &[&der(
                    0x30,
                    &[
                        &der(0x06, &[&[0x55, 4, 3]]),
                        &der(0x0C, &[spec.common_name.as_bytes()]),
                    ],
                )],
            )],
        );
        let dates = der(
            0x30,
            &[
                &der(0x17, &[b"200101000000Z"]),
                &der(0x17, &[spec.until.as_bytes(), b"0101000000Z"]),
            ],
        );
        let mut extensions = Vec::new();
        if spec.ca {
            extensions.extend(der(
                0x30,
                &[
                    &der(0x06, &[&[0x55, 0x1D, 0x13]]),
                    &der(0x04, &[&der(0x30, &[&der(0x01, &[&[0xFF]])])]),
                ],
            ));
        }
        if let Some(alt_name) = spec.alt_name {
            extensions.extend(der(
                0x30,
                &[
                    &der(0x06, &[&[0x55, 0x1D, 0x11]]),
                    &der(0x04, &[&der(0x30, &[&der(0x82, &[alt_name.as_bytes()])])]),
                ],
            ));
        }
        let extensions = if extensions.is_empty() {
            Vec::new()
        } else {
            der(0xA3, &[&der(0x30, &[&extensions])])
        };
        let to_sign = der(
            0x30,
            &[
                &der(0xA0, &[&der(0x02, &[&[2]])]),
                &der(0x02, &[&[1]]),
                &signed_with,
                &name,
                &dates,
                &name,
                &der(
                    0x30,
                    &[&key_type, &der(0x03, &[&[0], pair.public_key().as_ref()])],
                ),
                &extensions,
            ],
        );
        let signature = pair
            .sign(&random, &to_sign)
            .map_err(|e| anyhow!("signing: {e}"))?;
        let certificate = der(
            0x30,
            &[
                &to_sign,
                &signed_with,
                &der(0x03, &[&[0], signature.as_ref()]),
            ],
        );
        Ok(Made {
            certificate: certificate.into(),
            key: key.as_ref().to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::testcert::{make, plain, Made, Spec};
    use super::*;

    /// Whether a client trusting `trusted` accepts `presented` from `host`.
    fn accepts(trusted: &Made, presented: &Made, host: &str) -> Result<bool> {
        let extra = ExtraCa::from_pem(trusted.pem())?;
        let provider = provider()?;
        let mut roots = RootCertStore::empty();
        for certificate in &extra.certificates {
            roots.add(certificate.clone())?;
        }
        let verifier = Trusting {
            trusted: extra.certificates,
            provider: Arc::clone(&provider),
            usual: rustls::client::WebPkiServerVerifier::builder_with_provider(
                Arc::new(roots),
                provider,
            )
            .build()?,
        };
        let host = ServerName::try_from(host.to_owned())?;
        Ok(verifier
            .verify_server_cert(&presented.certificate, &[], &host, &[], UnixTime::now())
            .is_ok())
    }

    #[test]
    fn a_trusted_self_signed_certificate_is_accepted_for_its_name() -> Result<()> {
        let own = make(plain("jellyfin.lan"))?;
        assert!(accepts(&own, &own, "jellyfin.lan")?, "by common name");
        assert!(accepts(&own, &own, "JELLYFIN.lan")?, "in any case");
        assert!(!accepts(&own, &own, "radarr.lan")?, "another host");
        assert!(!accepts(&own, &own, "192.0.2.1")?, "an address");
        let wildcard = make(plain("*.lan"))?;
        assert!(accepts(&wildcard, &wildcard, "radarr.lan")?, "wildcard");
        assert!(!accepts(&wildcard, &wildcard, "a.b.lan")?, "one label");
        assert!(!accepts(&wildcard, &wildcard, "lan")?, "not none");
        Ok(())
    }

    #[test]
    fn nothing_else_is_accepted() -> Result<()> {
        let own = make(plain("jellyfin.lan"))?;
        let impostor = make(plain("jellyfin.lan"))?;
        assert!(
            !accepts(&own, &impostor, "jellyfin.lan")?,
            "the same name with another key"
        );
        let expired = make(Spec {
            until: "21",
            ..plain("jellyfin.lan")
        })?;
        assert!(
            !accepts(&expired, &expired, "jellyfin.lan")?,
            "past its last day"
        );
        let renamed = make(Spec {
            alt_name: Some("radarr.lan"),
            ..plain("jellyfin.lan")
        })?;
        assert!(accepts(&renamed, &renamed, "radarr.lan")?, "by SAN");
        assert!(
            !accepts(&renamed, &renamed, "jellyfin.lan")?,
            "the common name doesn't count next to a SAN"
        );
        Ok(())
    }

    #[test]
    fn unusable_files_are_ignored() -> Result<()> {
        let missing = std::env::temp_dir().join(format!("no-such-ca-{}.pem", std::process::id()));
        assert!(ExtraCa::load(&missing).is_none(), "missing");
        assert!(ExtraCa::load(Path::new("")).is_none(), "empty path");
        assert!(ExtraCa::from_pem(b"nonsense".to_vec()).is_err(), "no PEM");
        let version = crate::version::AppVersion {
            version: String::from("0.0.0"),
            commit_tag: String::from("local"),
        };
        crate::install_tls_provider();
        crate::outbound::base(&version, Some(&missing))?.build()?;
        Ok(())
    }
}
