use std::time::Duration;

use portal::session::{CookieConfig, key_from_bytes};
use portal::{Portal, providers, router};
use tracing::info;

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("portal: {msg}");
    std::process::exit(1);
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let config = api::Config::from_env().unwrap_or_else(|e| fail(e));
    let read = |var: &str, path: &Option<String>| -> Vec<u8> {
        let path = path
            .as_deref()
            .unwrap_or_else(|| fail(format!("{var} is required")));
        std::fs::read(path).unwrap_or_else(|e| fail(format!("{var}: {path}: {e}")))
    };
    let providers_yaml = read(
        "FLEET_PORTAL_OIDC_PROVIDERS_FILE",
        &config.portal_oidc_providers_file,
    );
    let providers =
        providers::parse(&String::from_utf8_lossy(&providers_yaml)).unwrap_or_else(|e| fail(e));
    let key = key_from_bytes(&read(
        "FLEET_PORTAL_SESSION_KEY_FILE",
        &config.portal_session_key_file,
    ))
    .unwrap_or_else(|e| fail(format!("FLEET_PORTAL_SESSION_KEY_FILE: {e}")));
    let url = config
        .portal_url
        .clone()
        .unwrap_or_else(|| fail("FLEET_PORTAL_URL is required"));
    let cookie = CookieConfig {
        key,
        secure: url.starts_with("https://"),
        ttl: config.portal_session_ttl,
    };
    let listen = config.portal_listen.clone();
    let app = router(Portal {
        config,
        providers,
        cookie,
    });

    let listener = tokio::net::TcpListener::bind(&listen)
        .await
        .unwrap_or_else(|e| fail(format!("listen {listen}: {e}")));
    info!(%listen, %url, "portal listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("SIGTERM handler");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            // let the Service drop the endpoint before closing
            tokio::time::sleep(Duration::from_secs(1)).await;
        })
        .await
        .unwrap_or_else(|e| fail(e));
}
