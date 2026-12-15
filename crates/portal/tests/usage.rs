//! Usage page: numbers come from the machine's `fleet-agent` (`GET /v1/usage`), which runs the
//! collectors ported from the multica-agent-runtime web UI.

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::IntoResponse;
use axum_extra::extract::PrivateCookieJar;
use http_body_util::BodyExt;
use portal::session::{self, CookieConfig, Session};
use portal::{Portal, providers, router};
use serde_json::json;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;

const ISSUER: &str = "https://id.example/oauth2/openid/fleet";

fn cookie_cfg() -> CookieConfig {
    CookieConfig {
        key: session::key_from_bytes(&[8; 64]).unwrap(),
        secure: true,
        ttl: Duration::from_secs(3600),
    }
}

fn app(kube: &str, agent: Option<&str>) -> axum::Router {
    let providers = format!(
        "providers: [{{id: kanidm, displayName: Kanidm, issuer: '{ISSUER}', clientID: c, clientSecretRef: {{name: s, key: k}}}}]"
    );
    router(Portal {
        config: api::Config::from_vars([("FLEET_MULTICA_SERVER_URL", "http://multica.test")])
            .unwrap(),
        providers: providers::parse(&providers).unwrap(),
        cookie: cookie_cfg(),
        oidc: portal::oidc::Oidc::new("https://portal.test", Default::default()),
        kube: portal::test_kube_client(kube),
        http: reqwest::Client::new(),
        agent_key: b"k".to_vec(),
        agent_url_override: agent.map(String::from),
        audit: portal::audit::Audit::new(None, Default::default()),
    })
}

fn cookie(s: &Session) -> String {
    let cfg = cookie_cfg();
    let r = (
        session::store(PrivateCookieJar::new(cfg.key.clone()), &cfg, s),
        (),
    )
        .into_response();
    r.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

async fn kube() -> MockServer {
    common::kube_with(
        vec![common::account("alice-1", ISSUER, "sub-1", "u1")],
        vec![
            common::machine("web", "Online", false, &[]),
            common::machine("paused-box", "Paused", true, &[]),
        ],
    )
    .await
}

fn payload() -> serde_json::Value {
    json!({
        "claude": {
            "login": {"logged_in": true, "method": "subscription login", "subscription": "max"},
            "sources": ["/home/agent/.claude"],
            "block": {"start": 1797256800.0, "end": 1797274800.0,
                      "input": 10, "output": 125, "cache_write": 100, "cache_read": 1000,
                      "messages": 2, "total": 1350, "sessions": 1},
            "windows": {
                "today": {"input": 10, "output": 125, "cache_write": 100, "cache_read": 1000,
                          "messages": 3, "total": 1350, "sessions": 1},
                "7d": {"input": 10, "output": 125, "cache_write": 100, "cache_read": 1000,
                       "messages": 3, "total": 1350, "sessions": 1},
                "30d": {"input": 10, "output": 125, "cache_write": 100, "cache_read": 1000,
                        "messages": 3, "total": 1350, "sessions": 1}
            },
            "daily": [{"day": 1797206400.0, "input": 10, "output": 125,
                       "cache_write": 100, "cache_read": 1000,
                       "messages": 3, "total": 1350, "sessions": 1}],
            "models_7d": [{"model": "claude-opus-5-5", "input": 10, "output": 125,
                           "cache_write": 100, "cache_read": 1000,
                           "messages": 3, "total": 1350, "sessions": 1}]
        },
        "claude_limits": [{
            "id": "abc", "sources": ["claude"], "subscription": "max",
            "checked_at": 1797268700.0, "stale": false,
            "windows": [
                {"id": "five_hour", "label": "5 hours", "percent": 42.5, "status": "ok",
                 "resets_at": 1797274800.0}
            ]
        }],
        "opencode_go": [{
            "id": "def", "sources": ["opencode"], "key_hint": "…abcd",
            "checked_at": 1797268600.0, "stale": false,
            "windows": [{"id": "rolling", "label": "5 hours", "percent": 10, "status": "ok"}]
        }]
    })
}

async fn get_page(app: axum::Router, uri: &str) -> (StatusCode, String) {
    let s = Session::new(
        "kanidm",
        "sub-1",
        "a@x",
        "Alice",
        false,
        Duration::from_secs(600),
    );
    let req = Request::get(uri)
        .header(header::COOKIE, cookie(&s))
        .body(Body::empty())
        .unwrap();
    let r = app.oneshot(req).await.unwrap();
    let st = r.status();
    let body = r.into_body().collect().await.unwrap().to_bytes();
    (st, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn usage_page_renders_machine_collectors() {
    let k = kube().await;
    let fleet = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/usage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(payload()))
        .mount(&fleet)
        .await;
    // the page renders at once and loads its content with a spinner
    let (st, body) = get_page(app(&k.uri(), Some(&fleet.uri())), "/usage").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains(r#"hx-get="/usage/data""#) && body.contains("spinner"));
    let (st, body) = get_page(app(&k.uri(), Some(&fleet.uri())), "/usage/data").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    // Claude Code section: login, plan limits, tiles, models, daily bars
    assert!(body.contains("Claude Code"), "{body}");
    assert!(
        body.contains("logged in · subscription login · max plan"),
        "{body}"
    );
    assert!(body.contains("5 hours") && body.contains("43%"), "{body}");
    assert!(body.contains("Current 5-hour block"), "{body}");
    assert!(body.contains("1.4k"), "{body}");
    assert!(body.contains("claude-opus-5-5 1.4k"), "{body}");
    assert!(
        body.contains("<progress class=\"meter\" value=\"1350\" max=\"1350\">"),
        "{body}"
    );
    // OpenCode Go section
    assert!(body.contains("OpenCode Go"), "{body}");
    assert!(body.contains("key …abcd"), "{body}");
    assert!(body.contains("10%"), "{body}");
    // the paused machine is listed without calling it
    assert!(body.contains("Machine is paused"), "{body}");
    // no inline styles (the CSP forbids them)
    assert!(!body.contains("style=\""), "{body}");
}

#[tokio::test]
async fn usage_page_survives_an_unreachable_machine() {
    let k = kube().await;
    let (st, body) = get_page(app(&k.uri(), Some("http://127.0.0.1:9")), "/usage/data").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("Machine not available."), "{body}");
    assert!(!body.contains("error sending request"), "{body}");
}
