//! multica-fleet portal: OIDC login, Multica key linking, machines UI (plan main.typ L475–535).
//! Server-rendered with askama + htmx; writes CRs and Secrets, never pods.

pub mod providers;
pub mod session;

use std::sync::Arc;

use askama::Template;
use axum::Router;
use axum::extract::{FromRef, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, middleware};
use axum_extra::extract::PrivateCookieJar;
use axum_extra::extract::cookie::Key;
use serde::Deserialize;

use crate::providers::Provider;
use crate::session::{CookieConfig, Session, User};

pub struct Portal {
    pub config: api::Config,
    pub providers: Vec<Provider>,
    pub cookie: CookieConfig,
}

#[derive(Clone)]
pub struct AppState(pub Arc<Portal>);

impl FromRef<AppState> for Key {
    fn from_ref(s: &AppState) -> Key {
        s.0.cookie.key.clone()
    }
}

impl FromRef<AppState> for CookieConfig {
    fn from_ref(s: &AppState) -> CookieConfig {
        s.0.cookie.clone()
    }
}

pub fn router(portal: Portal) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/", get(home))
        .route("/login", get(login))
        .route("/logout", post(logout))
        .route("/static/htmx.min.js", get(htmx))
        .route("/static/portal.css", get(css))
        .layer(middleware::map_response(security_headers))
        .with_state(AppState(Arc::new(portal)))
}

/// Errors shown to the user as a plain page; details go to the log.
pub struct AppError(StatusCode, String);

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

impl From<askama::Error> for AppError {
    fn from(e: askama::Error) -> Self {
        tracing::error!(error = %e, "template");
        AppError(StatusCode::INTERNAL_SERVER_ERROR, "template error".into())
    }
}

fn page(t: impl Template) -> Result<Html<String>, AppError> {
    Ok(Html(t.render()?))
}

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage<'a> {
    csrf: Option<String>,
    providers: &'a [Provider],
    error: Option<String>,
}

#[derive(Template)]
#[template(path = "home.html")]
struct HomePage {
    csrf: Option<String>,
    user: Session,
}

async fn home(User(user): User) -> Result<Html<String>, AppError> {
    page(HomePage {
        csrf: Some(user.csrf.clone()),
        user,
    })
}

async fn login(State(st): State<AppState>) -> Result<Html<String>, AppError> {
    page(LoginPage {
        csrf: None,
        providers: &st.0.providers,
        error: None,
    })
}

#[derive(Deserialize)]
struct CsrfForm {
    csrf: String,
}

async fn logout(
    State(st): State<AppState>,
    User(user): User,
    jar: PrivateCookieJar,
    Form(f): Form<CsrfForm>,
) -> Result<(PrivateCookieJar, Redirect), AppError> {
    if !user.csrf_ok(&f.csrf) {
        return Err(AppError(StatusCode::FORBIDDEN, "invalid CSRF token".into()));
    }
    Ok((session::clear(jar, &st.0.cookie), Redirect::to("/login")))
}

const HTMX: &[u8] = include_bytes!("../static/htmx.min.js");
const CSS: &[u8] = include_bytes!("../static/portal.css");

fn asset(body: &'static [u8], ty: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, ty),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        body,
    )
        .into_response()
}

async fn htmx() -> Response {
    asset(HTMX, "text/javascript")
}

async fn css() -> Response {
    asset(CSS, "text/css")
}

async fn security_headers(mut r: Response) -> Response {
    let h = r.headers_mut();
    for (k, v) in [
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; connect-src 'self'; img-src 'self' data:; object-src 'none'; \
             base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "same-origin"),
    ] {
        h.insert(k, HeaderValue::from_static(v));
    }
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    r
}
