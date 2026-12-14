//! Agents page through the Multica API with the account's key.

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
use wiremock::matchers::{body_partial_json, header as hdr, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;

const ISSUER: &str = "https://id.example/oauth2/openid/fleet";

fn cookie_cfg() -> CookieConfig {
    CookieConfig {
        key: session::key_from_bytes(&[6; 64]).unwrap(),
        secure: true,
        ttl: Duration::from_secs(3600),
    }
}

fn app(kube: &str, multica: &str) -> axum::Router {
    let providers = format!(
        "providers: [{{id: kanidm, displayName: Kanidm, issuer: '{ISSUER}', clientID: c, clientSecretRef: {{name: s, key: k}}}}]"
    );
    router(Portal {
        config: api::Config::from_vars([("FLEET_MULTICA_SERVER_URL", multica)]).unwrap(),
        providers: providers::parse(&providers).unwrap(),
        cookie: cookie_cfg(),
        oidc: portal::oidc::Oidc::new("https://portal.test", Default::default()),
        kube: portal::test_kube_client(kube),
        http: reqwest::Client::new(),
        agent_key: b"k".to_vec(),
        agent_url_override: None,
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
    let mut web = common::machine("web", "Online", false, &[]);
    web["status"]["runtimes"] = json!([{"id": "rt-1", "workspaceId": "ws-1"}]);
    let k = common::kube_with(
        vec![common::account("alice-1", ISSUER, "sub-1", "u1")],
        vec![web],
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/namespaces/fleet-system/secrets/key-alice-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "v1", "kind": "Secret",
            "metadata": {"name": "key-alice-1", "namespace": "fleet-system"},
            "data": {"token": "bXVsX2tleV8x"} // mul_key_1
        })))
        .with_priority(1)
        .mount(&k)
        .await;
    k
}

async fn multica() -> MockServer {
    let m = MockServer::start().await;
    let auth = "Bearer mul_key_1";
    let rt = |id: &str, name: &str| json!({"id": id, "workspace_id": "ws-1", "name": name, "provider": "claude", "status": "online", "visibility": "private", "shared_with": []});
    Mock::given(method("GET"))
        .and(path("/api/workspaces"))
        .and(hdr("authorization", auth))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"id": "ws-1", "name": "Team", "slug": "team"}])),
        )
        .mount(&m)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/runtimes"))
        .and(hdr("x-workspace-id", "ws-1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([rt("rt-1", "web box"), rt("rt-9", "laptop")])),
        )
        .mount(&m)
        .await;
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": "ag-1", "workspace_id": "ws-1", "name": "Coder", "runtime_id": "rt-1", "model": "opus"},
            {"id": "ag-2", "workspace_id": "ws-1", "name": "Elsewhere", "runtime_id": "rt-9"}
        ])))
        .mount(&m).await;
    // model discovery goes through Multica: the daemon runs the CLI's own model list
    Mock::given(method("POST"))
        .and(path("/api/runtimes/rt-1/models"))
        .and(hdr("x-workspace-id", "ws-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "req-1", "runtime_id": "rt-1", "status": "completed", "supported": true,
            "models": [
                {"id": "claude-opus-5-5", "label": "Claude Opus 5.5", "default": true},
                {"id": "claude-sonnet-5-5", "label": "Claude Sonnet 5.5"}
            ]
        })))
        .mount(&m)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/agents/ag-1/env"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"custom_env": {"AGENT_ENV_PROFILE": "gitea", "X": "1"}})),
        )
        .mount(&m)
        .await;
    Mock::given(method("POST")).and(path("/api/agents"))
        .and(body_partial_json(json!({"name": "Rev", "runtime_id": "rt-1", "custom_env": {"AGENT_ENV_PROFILE": "gitea"}})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "ag-3", "workspace_id": "ws-1", "name": "Rev", "runtime_id": "rt-1"})))
        .mount(&m).await;
    Mock::given(method("PUT"))
        .and(path("/api/agents/ag-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"id": "ag-1", "workspace_id": "ws-1", "name": "Coder 2", "runtime_id": "rt-1"}),
        ))
        .mount(&m)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/agents/ag-1/env"))
        .and(body_partial_json(json!({"custom_env": {"X": "1"}})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"custom_env": {"X": "1"}})))
        .mount(&m)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/runtimes/rt-1"))
        .and(body_partial_json(
            json!({"visibility": "public", "shared_with": ["u-2", "u-3"]}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(rt("rt-1", "web box")))
        .mount(&m)
        .await;
    m
}

async fn call(app: axum::Router, req: Request<Body>) -> (StatusCode, Option<String>, String) {
    let r = app.oneshot(req).await.unwrap();
    let st = r.status();
    let loc = r
        .headers()
        .get(header::LOCATION)
        .map(|l| l.to_str().unwrap().to_string());
    let body = r.into_body().collect().await.unwrap().to_bytes();
    (st, loc, String::from_utf8_lossy(&body).into_owned())
}

fn post(uri: &str, s: &Session, form: &str) -> Request<Body> {
    Request::post(uri)
        .header(header::COOKIE, cookie(s))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("csrf={}&{form}", s.csrf)))
        .unwrap()
}

#[tokio::test]
async fn agents_on_own_machines() {
    let (k, m) = (kube().await, multica().await);
    let s = Session::new(
        "kanidm",
        "sub-1",
        "a@x",
        "Alice",
        false,
        Duration::from_secs(600),
    );
    let get = Request::get("/agents")
        .header(header::COOKIE, cookie(&s))
        .body(Body::empty())
        .unwrap();
    let (st, _, body) = call(app(&k.uri(), &m.uri()), get).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(
        body.contains("Coder") && body.contains("<span class=\"tag\">gitea</span>"),
        "{body}"
    );
    assert!(!body.contains("Elsewhere") && !body.contains("laptop"));
    assert!(body.contains(r#"action="/runtimes/rt-1/sharing""#));
    // the model picker lists what the CLI reported, not a hardcoded catalogue
    assert!(body.contains(r#"list="models-ag-ag-1""#), "{body}");
    assert!(
        body.contains(r#"<option value="claude-opus-5-5" label="Claude Opus 5.5 (default)">"#),
        "{body}"
    );
    assert!(
        body.contains(r#"<option value="claude-sonnet-5-5" label="Claude Sonnet 5.5">"#),
        "{body}"
    );
    assert!(body.contains("2 models offered by the CLI"), "{body}");
    assert!(body.contains(r#"list="models-new""#), "{body}");

    let (st, loc, _) = call(
        app(&k.uri(), &m.uri()),
        post(
            "/agents",
            &s,
            "ws=ws-1&name=Rev&runtime_id=rt-1&env_profile=gitea",
        ),
    )
    .await;
    assert_eq!(
        (st, loc.as_deref()),
        (StatusCode::SEE_OTHER, Some("/agents?ws=ws-1"))
    );
    // runtime of another daemon: refused before calling Multica
    let (_, loc, _) = call(
        app(&k.uri(), &m.uri()),
        post("/agents", &s, "ws=ws-1&name=X&runtime_id=rt-9"),
    )
    .await;
    assert!(loc.unwrap().contains("error="));
    // edit: profile removed → env without AGENT_ENV_PROFILE
    let (_, loc, _) = call(
        app(&k.uri(), &m.uri()),
        post(
            "/agents/ag-1",
            &s,
            "ws=ws-1&name=Coder+2&runtime_id=rt-1&model=opus&env_profile=",
        ),
    )
    .await;
    assert_eq!(loc.as_deref(), Some("/agents?ws=ws-1"));
    let (_, loc, _) = call(
        app(&k.uri(), &m.uri()),
        post("/agents/ag-2", &s, "ws=ws-1&name=Y&runtime_id=rt-1"),
    )
    .await;
    assert!(loc.unwrap().contains("error="));
    // sharing
    let (_, loc, _) = call(
        app(&k.uri(), &m.uri()),
        post(
            "/runtimes/rt-1/sharing",
            &s,
            "ws=ws-1&visibility=public&shared_with=u-3%2C+u-2",
        ),
    )
    .await;
    assert_eq!(loc.as_deref(), Some("/agents?ws=ws-1"));
    let (_, loc, _) = call(
        app(&k.uri(), &m.uri()),
        post("/runtimes/rt-9/sharing", &s, "ws=ws-1&visibility=public"),
    )
    .await;
    assert!(loc.unwrap().contains("error="));

    let sent: Vec<String> = m
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() != "GET")
        .map(|r| format!("{} {}", r.method, r.url.path()))
        .collect();
    assert_eq!(
        sent,
        [
            "POST /api/runtimes/rt-1/models",
            "POST /api/agents",
            "PUT /api/agents/ag-1",
            "PUT /api/agents/ag-1/env",
            "PATCH /api/runtimes/rt-1"
        ]
    );
}
