//! Foreseerr's backend: the whole server in one process (see
//! `src/standalone/`), with the desktop and Jellyfin plugin runtimes in
//! `src/runtime/`.
#![recursion_limit = "256"]

pub mod ai;
pub mod anilist;
pub mod arr;
pub mod auth;
pub mod clock;
pub mod concurrency;
pub mod cpu;
pub mod csrf;
pub mod db;
pub mod dbmigrate;
pub mod dbtx;
pub mod discover;
pub mod dnscache;
pub mod dnsquery;
pub mod dnsresolve;
pub mod downloads;
pub mod email;
pub mod env;
pub mod episodeorder;
#[cfg(test)]
pub mod fakearr;
#[cfg(test)]
pub mod fakejellyfin;
pub mod github;
pub mod i18n;
pub mod imagecache;
pub mod isemail;
pub mod jellyfin;
pub mod jobs;
pub mod jsnum;
pub mod jsval;
pub mod library;
pub mod libraryimagecache;
pub mod librarymap;
pub mod libraryversions;
pub mod lifecycle;
pub mod logfile;
pub mod mapping;
pub mod mappingdatasets;
pub mod mappinglayer;
pub mod mappingpacks;
pub mod mdblist;
pub mod media;
pub mod mediaactions;
pub mod memcache;
pub mod mimetable;
pub mod naivetime;
pub mod notify;
pub mod openapi;
pub mod outbound;
pub mod pgorder;
pub mod plexwatchlist;
pub mod ratings;
pub mod requesttargets;
pub mod respond;
pub mod routes;
pub mod rowcache;
pub mod runtime;
pub mod searxng;
pub mod servarr;
pub mod serviceslot;
pub mod settings;
pub mod simkl;
pub mod simklapi;
pub mod skippedepisodes;
pub mod sonarrfiles;
pub mod sonarrmeta;
pub mod sonarrtracks;
pub mod sonarrv5;
pub mod standalone;
pub mod state;
pub mod sync;
pub mod tls;
pub mod tmdb;
pub mod trakt;
pub mod traktbridge;
pub mod traktitems;
pub mod tvdb;
pub mod typeorm;
pub mod user;
pub mod vault;
pub mod version;

use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

use crate::state::AppState;

/// The console, from `RUST_LOG`, and the log files the log viewer reads at
/// `LOG_LEVEL`, for this crate's events.
fn init_logging() {
    // The managed runtimes print winston's console lines (their launchers
    // read them); everything else keeps tracing's format.
    let winston = runtime::active();
    let console = (!winston).then(|| {
        tracing_subscriber::fmt::layer().with_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
    });
    let runtime_console = winston.then(|| {
        runtime::console::layer(runtime::desktop_runtime()).with_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                EnvFilter::new(format!(
                    "foreseerr={}",
                    logfile::level_from_env().as_str().to_lowercase()
                ))
            }),
        )
    });
    let config_dir =
        env::Env::from_env().map_or_else(|_| std::path::PathBuf::from("config"), |e| e.config_dir);
    let files = logfile::layer(logfile::directory(&config_dir))
        .with_filter(Targets::new().with_target("foreseerr", logfile::level_from_env()));
    tracing_subscriber::registry()
        .with(console)
        .with(runtime_console)
        .with(files)
        .init();
}

/// Reqwest's rustls-no-provider mode needs a process default before the
/// first client is built. Tests can reach this concurrently without main.
fn install_tls_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_some() {
        return;
    }
    #[expect(
        deprecated,
        reason = "keep the same ring provider as lettre and SQLx without adding AWS-LC to cross-builds"
    )]
    let provider = rustls::crypto::ring::default_provider();
    if provider.install_default().is_err() {
        tracing::debug!("a TLS crypto provider was already installed");
    }
}

fn main() -> ExitCode {
    init_logging();
    install_tls_provider();
    let started = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the runtime");
    let result = started.and_then(|rt| {
        rt.block_on(async {
            runtime::process::before_startup()?;
            // A desktop stop requested while starting ends the start too.
            tokio::select! {
                result = run() => result,
                code = runtime::control::exit_requested() => Ok(code),
            }
        })
    });
    match result {
        Ok(code) => ExitCode::from(code),
        Err(e) => ExitCode::from(runtime::process::failed(&e)),
    }
}

async fn run() -> Result<u8> {
    let boot = standalone::before_state().await?;
    let state = Arc::new(AppState::from_env().await?);
    routes::procstate::register(&state);
    runtime::desktop::attach(&state);
    standalone::after_state(&state, boot).await?;
    if let Err(err) = routes::arrsettings::finish_label_change(&state).await {
        tracing::error!("Pending playback choices will retry on the next edit: {err:#}");
    }
    jobs::scheduler::start_at_boot(&state);
    // Node's `ensureMappingLayer()` at startup, with the jobs. The desktop
    // runtime skips it with the other startup jobs.
    mappinglayer::register(&state);
    if !runtime::desktop_links_internal() {
        let mapping = Arc::clone(&state);
        tokio::spawn(async move {
            // Node starts it with the jobs: only once a user exists.
            let users = mapping
                .db
                .scalar(r#"SELECT CAST(COUNT(*) AS BIGINT) FROM "user""#, &[])
                .await;
            if !matches!(users, Ok(n) if n > 0) {
                return;
            }
            if let Err(e) = mappingdatasets::ensure_mapping_layer(mapping).await {
                tracing::error!(label = "Mapping", "Unable to load the mapping layer: {e:#}");
            }
        });
    }
    let listener = runtime::process::bind(&state).await?;
    let app = routes::router(Arc::clone(&state))?;
    runtime::process::serve(state, listener, app).await
}

#[cfg(test)]
mod tests {
    use rustls::crypto::CryptoProvider;
    use std::sync::Arc;

    #[test]
    fn tls_setup_keeps_the_installed_provider() -> anyhow::Result<()> {
        super::install_tls_provider();
        let first = CryptoProvider::get_default()
            .ok_or_else(|| anyhow::anyhow!("no TLS provider installed"))?;
        super::install_tls_provider();
        assert!(
            CryptoProvider::get_default().is_some_and(|current| Arc::ptr_eq(first, current)),
            "repeated setup must leave the process provider in place"
        );
        reqwest::Client::builder().build()?;
        Ok(())
    }
}
