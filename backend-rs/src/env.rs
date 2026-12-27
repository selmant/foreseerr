//! Process configuration, read from the same environment variables the Node
//! server used, so existing container definitions keep working.

use std::path::PathBuf;

use anyhow::{Context, Result};

/// Everything read from the environment at startup.
#[derive(Debug, Clone)]
pub struct Env {
    /// The address or host name to listen on (`HOST`, default every
    /// interface).
    pub host: Option<String>,
    /// The port to listen on (`PORT`, default 5055).
    pub port: u16,
    /// The config directory holding settings.json and the `SQLite` DB.
    pub config_dir: PathBuf,
    /// Directory with package.json and committag.json.
    pub app_root: PathBuf,
    /// `FORESEERR_PLUGIN`: the Jellyfin plugin sidecar mode.
    pub plugin_mode: bool,
    /// `FORESEERR_RUNTIME=desktop`: the managed desktop runtime.
    pub desktop_runtime: bool,
    /// Extra CA certificates to trust for outgoing calls (PEM file).
    pub extra_ca_file: Option<PathBuf>,
}

impl Env {
    /// Read the environment.
    ///
    /// # Errors
    ///
    /// Fails when `PORT` isn't a port.
    pub fn from_env() -> Result<Self> {
        let runtime =
            crate::runtime::is_plugin_flag(std::env::var("FORESEERR_PLUGIN").ok().as_deref())
                || std::env::var("FORESEERR_RUNTIME").is_ok_and(|v| v == "desktop");
        let port = match std::env::var("PORT") {
            // The managed runtimes read `Number(PORT)` and bind loopback.
            p if runtime => crate::runtime::node_port(p.ok().as_deref())?,
            Ok(p) if !p.trim().is_empty() => p
                .trim()
                .parse::<u16>()
                .with_context(|| format!("PORT={p} is not a port"))?,
            Ok(_) | Err(_) => 5055,
        };
        let host = match std::env::var("HOST") {
            _ if runtime => Some(String::from("127.0.0.1")),
            Ok(h) if !h.trim().is_empty() => Some(h.trim().to_owned()),
            Ok(_) | Err(_) => None,
        };
        let app_root = std::env::var_os("FORESEERR_APP_ROOT").map_or_else(
            || std::env::current_dir().unwrap_or_default(),
            PathBuf::from,
        );
        let config_dir = std::env::var_os("CONFIG_DIRECTORY")
            .map_or_else(|| app_root.join("config"), PathBuf::from);
        let plugin_mode = std::env::var("FORESEERR_PLUGIN")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        Ok(Self {
            host,
            port,
            config_dir,
            app_root,
            plugin_mode,
            desktop_runtime: std::env::var("FORESEERR_RUNTIME").is_ok_and(|v| v == "desktop"),
            extra_ca_file: extra_ca_file(),
        })
    }
}

/// `SHADOW_CA_FILE` or `NODE_EXTRA_CA_CERTS`; an empty value is no file.
#[must_use]
pub fn extra_ca_file() -> Option<PathBuf> {
    ["SHADOW_CA_FILE", "NODE_EXTRA_CA_CERTS"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|path| !path.is_empty())
        .map(PathBuf::from)
}
