//! Machines page: list, create, edit, actions, live stream.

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

mod common;

const ISSUER: &str = "https://id.example/oauth2/openid/fleet";

fn cookie_cfg() -> CookieConfig {
    CookieConfig {
        key: session::key_from_bytes(&[5; 64]).unwrap(),
        secure: true,
        ttl: Duration::from_secs(3600),
    }
}

fn app(kube: &str) -> axum::Router {
    app_a(kube, None)
}

fn app_a(kube: &str, agent: Option<String>) -> axum::Router {
    let providers = format!(
        "providers: [{{id: kanidm, displayName: Kanidm, issuer: '{ISSUER}', clientID: c, clientSecretRef: {{name: s, key: k}}}}]"
    );
    router(Portal {
        config: api::Config::from_vars([
            ("FLEET_MULTICA_SERVER_URL", "http://multica"),
            ("FLEET_DEFAULT_MAX_MACHINES_PER_USER", "2"),
        ])
        .unwrap(),
        providers: providers::parse(&providers).unwrap(),
        cookie: cookie_cfg(),
        oidc: portal::oidc::Oidc::new("https://portal.test", Default::default()),
        kube: portal::test_kube_client(kube),
        http: reqwest::Client::new(),
        agent_key: b"test-agent-key".to_vec(),
        agent_url_override: agent,
        audit: portal::audit::Audit::new(None, Default::default()),
    })
}

fn alice() -> Session {
    Session::new(
        "kanidm",
        "sub-1",
        "a@x",
        "Alice",
        false,
        Duration::from_secs(600),
    )
}

fn cookie(s: &Session) -> String {
    let cfg = cookie_cfg();
    let r = (
        session::store(PrivateCookieJar::new(cfg.key.clone()), &cfg, s),
        (),
    )
        .into_response();
    let set = r.headers()[header::SET_COOKIE].to_str().unwrap();
    set.split(';').next().unwrap().to_string()
}

async fn kube(machines: Vec<serde_json::Value>) -> wiremock::MockServer {
    common::kube_with(
        vec![common::account("alice-1", ISSUER, "sub-1", "u1")],
        machines,
    )
    .await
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

fn get(uri: &str, s: &Session) -> Request<Body> {
    Request::get(uri)
        .header(header::COOKIE, cookie(s))
        .body(Body::empty())
        .unwrap()
}

fn post(uri: &str, s: &Session, form: &str) -> Request<Body> {
    Request::post(uri)
        .header(header::COOKIE, cookie(s))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("csrf={}&{form}", s.csrf)))
        .unwrap()
}

const FORM: &str = "display_name=Web&profile=default&clis=claude%2C+codex&max_concurrent_tasks=2&cpu_limit=4&memory_limit=&data_size=200Gi&policy=whenIdle";

#[tokio::test]
async fn list_shows_rows_and_actions() {
    let k = kube(vec![
        common::machine("web", "Online", false, &[]),
        common::machine("gpu", "UpdatePending", true, &["image"]),
    ])
    .await;
    let s = alice();
    let (st, _, body) = call(app(&k.uri()), get("/", &s)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("web box") && body.contains("phase-Online"));
    assert!(body.contains(r#"action="/machines/gpu/resume""#));
    assert!(body.contains(r#"action="/machines/web/pause""#));
    assert!(body.contains(r#"action="/machines/gpu/apply-now""#));
    assert!(!body.contains(r#"action="/machines/web/apply-now""#));
    assert!(body.contains(r#"sse-connect="/machines/stream""#));
    // limit 2 reached
    assert!(body.contains("Limit of 2 machines reached"));

    let (st, _, rows) = call(app(&k.uri()), get("/machines/rows", &s)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(rows.trim_start().starts_with("<tr>"));
}

#[tokio::test]
async fn create_validates_and_applies() {
    let k = kube(vec![common::machine("web", "Online", false, &[])]).await;
    let s = alice();
    let (st, _, body) = call(app(&k.uri()), get("/machines/new", &s)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        body.contains(r#"<option value="default" selected>"#),
        "{body}"
    );

    let (st, _, body) = call(
        app(&k.uri()),
        post("/machines/new", &s, &format!("name=Bad_Name&{FORM}")),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("Name:"));
    let (st, _, body) = call(
        app(&k.uri()),
        post("/machines/new", &s, &format!("name=web&{FORM}")),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("exists already"));
    assert!(common::applied(&k).await.is_empty());

    let (st, loc, _) = call(
        app(&k.uri()),
        post("/machines/new", &s, &format!("name=dev&{FORM}")),
    )
    .await;
    assert_eq!((st, loc.as_deref()), (StatusCode::SEE_OTHER, Some("/")));
    let applied = common::applied(&k).await;
    let (p, m) = &applied[0];
    assert_eq!(
        p,
        &format!("PATCH {}/fleet-alice-1/machines/dev", common::NS_API)
    );
    assert_eq!(m["spec"]["clis"], json!(["claude", "codex"]));
    assert_eq!(m["spec"]["storage"], json!({"data": "200Gi"}));
    assert_eq!(m["spec"]["resources"], json!({"cpuLimit": "4"}));
    assert!(m["spec"].get("envFrom").is_none());

    // bad CSRF
    let req = Request::post("/machines/new")
        .header(header::COOKIE, cookie(&s))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("csrf=x&name=x2&{FORM}")))
        .unwrap();
    assert_eq!(call(app(&k.uri()), req).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn limit_blocks_create() {
    let k = kube(vec![
        common::machine("a", "Online", false, &[]),
        common::machine("b", "Online", false, &[]),
    ])
    .await;
    let s = alice();
    let (st, _, body) = call(
        app(&k.uri()),
        post("/machines/new", &s, &format!("name=c&{FORM}")),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("machine limit"));
}

#[tokio::test]
async fn edit_and_actions() {
    let k = kube(vec![common::machine(
        "web",
        "UpdatePending",
        true,
        &["image"],
    )])
    .await;
    let s = alice();
    let (st, _, body) = call(app(&k.uri()), get("/machines/web/edit", &s)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(body.contains(r#"value="web box""#));
    assert_eq!(
        call(app(&k.uri()), get("/machines/nope/edit", &s)).await.0,
        StatusCode::NOT_FOUND
    );

    call(app(&k.uri()), post("/machines/web/edit", &s, FORM)).await;
    call(app(&k.uri()), post("/machines/web/resume", &s, "")).await;
    call(app(&k.uri()), post("/machines/web/apply-now", &s, "")).await;
    let (st, _, body) = call(app(&k.uri()), get("/machines/web/delete", &s)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(body.contains("Volumes are kept"));
    call(app(&k.uri()), post("/machines/web/delete", &s, "")).await;

    let applied = common::applied(&k).await;
    let ops: Vec<_> = applied
        .iter()
        .map(|(p, _)| p.split(' ').next().unwrap())
        .collect();
    assert_eq!(ops, ["PATCH", "PATCH", "PATCH", "DELETE"]);
    // edit keeps paused from the current object
    assert_eq!(applied[0].1["spec"]["paused"], json!(true));
    assert_eq!(applied[1].1, json!({"spec": {"paused": false}}));
    assert_eq!(
        applied[2].1,
        json!({"metadata": {"annotations": {"fleet.niki-on-github.github.io/apply-now": "true"}}})
    );
}

#[tokio::test]
async fn stream_sends_rows() {
    let k = kube(vec![common::machine("web", "Starting", false, &[])]).await;
    let s = alice();
    let r = app(&k.uri())
        .oneshot(get("/machines/stream", &s))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()[header::CONTENT_TYPE], "text/event-stream");
    let mut body = r.into_body();
    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let text = String::from_utf8_lossy(frame.data_ref().unwrap()).into_owned();
    assert!(text.starts_with("event: machines\n"), "{text}");
    assert!(text.contains("phase-Starting"));
}

#[tokio::test]
async fn machine_page_and_upload_use_the_derived_token() {
    use wiremock::matchers::{body_string, header as hdr, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let k = kube(vec![common::machine("web", "Online", false, &[])]).await;
    let agent = MockServer::start().await;
    let token = api::agent_token(b"test-agent-key", "fleet-alice-1", "web");
    let auth = format!("Bearer {token}");
    Mock::given(method("GET"))
        .and(path("/v1/status"))
        .and(hdr("authorization", auth.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "daemon_reachable": true, "active_task_count": 3, "daemon": {"version": "0.15.0"}
        })))
        .mount(&agent)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/disk"))
        .and(hdr("authorization", auth.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"path": "/data", "size_bytes": 1073741824u64, "used_bytes": 268435456u64, "avail_bytes": 805306368u64}
        ])))
        .mount(&agent)
        .await;
    Mock::given(method("PUT"))
        .and(path("/v1/files"))
        .and(query_param("path", ".codex/auth.json"))
        .and(hdr("authorization", auth.as_str()))
        .and(body_string("{\"k\":1}"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&agent)
        .await;

    let s = alice();
    let a = || app_a(&k.uri(), Some(agent.uri()));
    let (st, _, body) = call(a(), get("/machines/web", &s)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("3 active task(s)"), "{body}");
    assert!(body.contains("0.15.0"));
    assert!(body.contains("256.0 MiB (25%)"));

    let boundary = "XyZ";
    let multipart = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"csrf\"\r\n\r\n{}\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\n.codex/auth.json\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"auth.json\"\r\n\
         Content-Type: application/json\r\n\r\n{{\"k\":1}}\r\n--{boundary}--\r\n",
        s.csrf
    );
    let req = Request::post("/machines/web/files")
        .header(header::COOKIE, cookie(&s))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(multipart))
        .unwrap();
    let (st, _, body) = call(a(), req).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("Saved ~/.codex/auth.json."), "{body}");

    // a paused machine is not asked
    let k2 = kube(vec![common::machine("web", "Paused", true, &[])]).await;
    let (_, _, body) = call(
        app_a(&k2.uri(), Some(agent.uri())),
        get("/machines/web", &s),
    )
    .await;
    assert!(body.contains("machine is not running"));
}

#[tokio::test]
async fn tokens_and_env_profiles() {
    let k = kube(vec![common::machine("web", "Online", false, &[])]).await;
    let s = alice();
    // the machine form offers the token set
    let (_, _, body) = call(app(&k.uri()), get("/machines/web/edit", &s)).await;
    assert!(body.contains(r#"name="token:github""#), "{body}");
    call(
        app(&k.uri()),
        post(
            "/machines/web/edit",
            &s,
            &format!("{FORM}&token%3Agithub=on"),
        ),
    )
    .await;

    let (st, _, body) = call(app(&k.uri()), get("/tokens", &s)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(body.contains("<code>github</code>") && body.contains("GH_TOKEN"));
    assert!(!body.contains("dA=="));
    let (st, _, body) = call(
        app(&k.uri()),
        post("/tokens", &s, "name=ai&vars=MULTICA_TOKEN%3Dx"),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("set by the machine itself"));
    let (st, loc, _) = call(
        app(&k.uri()),
        post("/tokens", &s, "name=ai&vars=OPENAI_API_KEY%3Dsk-1"),
    )
    .await;
    assert_eq!(
        (st, loc.as_deref()),
        (StatusCode::SEE_OTHER, Some("/tokens"))
    );
    call(app(&k.uri()), post("/tokens/github/delete", &s, "")).await;

    let (st, _, _) = call(app(&k.uri()), get("/env-profiles", &s)).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, body) = call(
        app(&k.uri()),
        post(
            "/env-profiles",
            &s,
            "name=gitea&description=G&vars=GITEA_HOST%3Dgit.example&mcp=%5B%5D",
        ),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("MCP servers"));
    let (st, _, _) = call(
        app(&k.uri()),
        post(
            "/env-profiles",
            &s,
            "name=gitea&description=G&vars=GITEA_HOST%3Dgit.example&mcp=",
        ),
    )
    .await;
    assert_eq!(st, StatusCode::SEE_OTHER);

    let applied = common::applied(&k).await;
    let find = |p: &str| {
        applied
            .iter()
            .find(|(path, _)| path.ends_with(p))
            .map(|(_, b)| b.clone())
    };
    let m = find("/machines/web").unwrap();
    assert_eq!(
        m["spec"]["envFrom"],
        json!([{"secretRef": {"name": "token-github"}}])
    );
    let tok = find("/secrets/tok-alice-1-ai").unwrap();
    assert_eq!(tok["data"]["OPENAI_API_KEY"], json!("c2stMQ=="));
    assert_eq!(
        tok["metadata"]["annotations"]["fleet.niki-on-github.github.io/copy-as"],
        json!("token-ai")
    );
    assert!(
        applied
            .iter()
            .any(|(p, _)| p == "DELETE /api/v1/namespaces/fleet-system/secrets/tok-alice-1-github")
    );
    let envp = find("/secrets/envp-alice-1").unwrap();
    let gitea: serde_json::Value = {
        use base64::Engine;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(envp["data"]["gitea.json"].as_str().unwrap())
            .unwrap();
        serde_json::from_slice(&raw).unwrap()
    };
    assert_eq!(gitea["vars"]["GITEA_HOST"], json!("git.example"));
    assert_eq!(
        envp["metadata"]["annotations"]["fleet.niki-on-github.github.io/copy-as"],
        json!("env-profiles")
    );
}

#[tokio::test]
async fn profiles_page() {
    let k = kube(vec![common::machine("web", "Online", false, &[])]).await;
    let s = alice();
    let (st, _, body) = call(app(&k.uri()), get("/profiles", &s)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        body.contains("<code>default</code>") && body.contains("<code>img:1</code>"),
        "{body}"
    );
    let (st, _, body) = call(
        app(&k.uri()),
        post(
            "/profiles/new",
            &s,
            "name=big&image=evil%3A1&sandbox=on&env=",
        ),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("FLEET_MACHINE_IMAGES"));
    let image = api::config::DEFAULT_MACHINE_IMAGE
        .replace(':', "%3A")
        .replace('/', "%2F");
    let (st, _, _) = call(
        app(&k.uri()),
        post(
            "/profiles/new",
            &s,
            &format!("name=big&image={image}&sandbox=off&env=FOO%3D1"),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    // "default" is used by machine web
    let (st, _, body) = call(app(&k.uri()), post("/profiles/default/delete", &s, "")).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(body.contains("used by: web"));
    let applied = common::applied(&k).await;
    let (p, b) = &applied[0];
    assert_eq!(
        p,
        &format!("PATCH {}/fleet-alice-1/machineprofiles/big", common::NS_API)
    );
    assert_eq!(b["spec"]["sandbox"], json!("off"));
    assert_eq!(b["spec"]["env"], json!({"FOO": "1"}));
    assert_eq!(applied.len(), 1);
}

#[tokio::test]
async fn admin_page() {
    let mut web = common::machine("web", "Online", false, &[]);
    web["metadata"]["namespace"] = json!("fleet-alice-1");
    let k = kube(vec![web]).await;
    let user = alice();
    assert_eq!(
        call(app(&k.uri()), get("/admin", &user)).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            app(&k.uri()),
            post("/admin/accounts/alice-1", &user, "max_machines=5&shell=on")
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let admin = Session::new(
        "kanidm",
        "sub-9",
        "root@x",
        "Root",
        true,
        Duration::from_secs(600),
    );
    let (st, _, body) = call(app(&k.uri()), get("/admin", &admin)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(
        body.contains("<code>alice-1</code>") && body.contains("web box"),
        "{body}"
    );
    assert!(body.contains(r#"action="/admin/machines/fleet-alice-1/web/pause""#));
    assert!(
        body.contains("<code>n1</code>") && body.contains("1.0 / 16.0"),
        "{body}"
    );
    assert!(body.contains(r#"href="/admin/profiles/default/edit""#));
    // shared profile still used by web
    assert_eq!(
        call(
            app(&k.uri()),
            post("/admin/profiles/default/delete", &admin, "")
        )
        .await
        .0,
        StatusCode::CONFLICT
    );

    let (st, _, _) = call(
        app(&k.uri()),
        post("/admin/accounts/alice-1", &admin, "max_machines=5&shell=on"),
    )
    .await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    let (st, _, _) = call(
        app(&k.uri()),
        post(
            "/admin/accounts/alice-1",
            &admin,
            "max_machines=lots&shell=on",
        ),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    call(
        app(&k.uri()),
        post("/admin/machines/fleet-alice-1/web/pause", &admin, ""),
    )
    .await;
    assert_eq!(
        call(
            app(&k.uri()),
            post("/admin/machines/kube-system/x/delete", &admin, "")
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let applied = common::applied(&k).await;
    assert_eq!(applied[0].0, format!("PATCH {}/alice-1", common::ACCOUNTS));
    assert_eq!(
        applied[0].1,
        json!({"spec": {"limits": {"maxMachines": 5}, "shell": {"enabled": true}}})
    );
    assert_eq!(applied[1].1, json!({"spec": {"paused": true}}));
    assert_eq!(applied.len(), 2);
}

#[tokio::test]
async fn claude_token_is_saved_and_attached() {
    let k = kube(vec![common::machine("web", "Paused", true, &[])]).await;
    let s = alice();
    // not a Claude token: nothing written
    let (st, _, body) = call(
        app(&k.uri()),
        post("/machines/web/claude-token", &s, "token=ghp_nope"),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("not a Claude token"), "{body}");
    assert!(common::applied(&k).await.is_empty());

    let (st, _, body) = call(
        app(&k.uri()),
        post(
            "/machines/web/claude-token",
            &s,
            "token=sk-ant-oat01-abcdef0123456789%0Aabc",
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("attached to this machine"), "{body}");
    let applied = common::applied(&k).await;
    assert!(
        applied[0].0.ends_with("/secrets/tok-alice-1-claude"),
        "{applied:?}"
    );
    assert_eq!(
        applied[0].1["data"]["CLAUDE_CODE_OAUTH_TOKEN"],
        json!(base64(b"sk-ant-oat01-abcdef0123456789abc"))
    );
    assert!(applied[1].0.ends_with("/machines/web"));
    assert_eq!(
        applied[1].1["spec"]["envFrom"],
        json!([{"secretRef": {"name": "token-claude"}}])
    );
}

fn base64(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(b)
}
