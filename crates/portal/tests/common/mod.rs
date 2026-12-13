//! Shared helpers: a mock Kubernetes API (wiremock) for the portal's reads and writes.
#![allow(dead_code)]

use serde_json::{Value, json};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub const ACCOUNTS: &str = "/apis/fleet.niki-on-github.github.io/v1alpha1/accounts";

pub fn account(name: &str, issuer: &str, subject: &str, multica_user: &str) -> Value {
    json!({
        "apiVersion": "fleet.niki-on-github.github.io/v1alpha1",
        "kind": "Account",
        "metadata": {"name": name},
        "spec": {
            "owner": {"issuer": issuer, "subject": subject, "email": "alice@example.org"},
            "multica": {"userID": multica_user,
                        "keySecretRef": {"namespace": "fleet-system", "name": format!("key-{name}")}}
        }
    })
}

/// Mock API server answering `GET accounts` with `items` (label selectors are not evaluated) and
/// accepting server-side applies of Secrets and Accounts.
pub async fn kube(items: Vec<Value>) -> MockServer {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(ACCOUNTS))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "fleet.niki-on-github.github.io/v1alpha1",
            "kind": "AccountList", "metadata": {}, "items": items,
        })))
        .mount(&s)
        .await;
    Mock::given(method("PATCH"))
        .and(path_regex("^/api/v1/namespaces/fleet-system/secrets/[a-z0-9-]+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "apiVersion": "v1", "kind": "Secret", "metadata": {"name": "x", "namespace": "fleet-system"}
        })))
        .mount(&s)
        .await;
    Mock::given(method("PATCH"))
        .and(path_regex(format!("^{ACCOUNTS}/[a-z0-9-]+$")))
        .respond_with(ResponseTemplate::new(200).set_body_json(account("x", "i", "s", "u")))
        .mount(&s)
        .await;
    s
}

/// Bodies of the PATCH requests the portal sent, as (path, JSON).
pub async fn applied(s: &MockServer) -> Vec<(String, Value)> {
    s.received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.method.as_str() == "PATCH")
        .map(|r| {
            (
                r.url.path().to_string(),
                serde_json::from_slice(&r.body).unwrap(),
            )
        })
        .collect()
}
