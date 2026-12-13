//! Machine profiles page: own profiles (in `fleet-<account>`) are editable within the user limits
//! (`api::profile::validate`), shared ones (in `fleet-system`, written by admins) are read-only.

use std::collections::BTreeMap;

use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use kube::api::{DeleteParams, ListParams, Patch, PatchParams};
use kube::{Api, ResourceExt};
use serde::Deserialize;

use api::{Account, Machine, MachineProfile, MachineProfileSpec, SYSTEM_NAMESPACE, SandboxMode};

use crate::account::MANAGER;
use crate::session::{Session, User};
use crate::{AppError, AppState, page};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/profiles", get(list))
        .route("/profiles/new", get(new_form).post(create))
        .route("/profiles/{name}/edit", get(edit_form).post(update))
        .route("/profiles/{name}/delete", post(delete))
}

pub struct ProfileRow {
    pub name: String,
    pub image: String,
    pub docker: bool,
    pub sandbox: String,
    pub env: Vec<String>,
}

pub fn row(p: &MachineProfile) -> ProfileRow {
    ProfileRow {
        name: p.name_any(),
        image: p.spec.image.clone(),
        docker: p.spec.docker.enabled,
        sandbox: p.spec.sandbox.as_env().into(),
        env: p.spec.env.keys().cloned().collect(),
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ProfileForm {
    pub csrf: String,
    #[serde(default)]
    pub name: String,
    pub image: String,
    #[serde(default)]
    pub docker: Option<String>,
    pub sandbox: String,
    #[serde(default)]
    pub env: String,
}

/// Builds the spec from the form; fields the form does not show are kept from `current`.
pub fn spec_from_form(
    f: &ProfileForm,
    current: Option<&MachineProfileSpec>,
    cfg: &api::Config,
) -> Result<MachineProfileSpec, String> {
    let mut spec = current.cloned().unwrap_or_default();
    spec.image = f.image.trim().to_string();
    spec.docker.enabled = f.docker.is_some();
    spec.sandbox = match f.sandbox.as_str() {
        "required" => SandboxMode::Required,
        "on" => SandboxMode::On,
        "off" => SandboxMode::Off,
        _ => return Err("Unknown sandbox mode.".into()),
    };
    spec.env = crate::secrets::parse_vars(&f.env, &BTreeMap::new(), true)?;
    api::profile::validate(&spec, false, cfg)?;
    Ok(spec)
}

async fn account(st: &AppState, user: &Session) -> Result<Result<Account, Response>, AppError> {
    Ok(st
        .0
        .account_of(user)
        .await?
        .ok_or_else(|| Redirect::to("/account").into_response()))
}

fn own_api(st: &AppState, a: &Account) -> Api<MachineProfile> {
    Api::namespaced(st.0.kube.clone(), &api::account_namespace(&a.name_any()))
}

async fn list_in(api: Api<MachineProfile>) -> Result<Vec<MachineProfile>, AppError> {
    let mut items = api
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items;
    items.sort_by_key(|p| p.name_any());
    Ok(items)
}

fn csrf_check(user: &Session, token: &str) -> Result<(), AppError> {
    if user.csrf_ok(token) {
        Ok(())
    } else {
        Err(AppError(StatusCode::FORBIDDEN, "invalid CSRF token".into()))
    }
}

#[derive(Template)]
#[template(path = "profiles.html")]
struct ListPage {
    csrf: Option<String>,
    user: Session,
    own: Vec<ProfileRow>,
    shared: Vec<ProfileRow>,
    error: Option<String>,
}

async fn list_view(
    st: &AppState,
    user: Session,
    a: &Account,
    error: Option<String>,
) -> Result<Response, AppError> {
    let own = list_in(own_api(st, a)).await?.iter().map(row).collect();
    let shared = list_in(Api::namespaced(st.0.kube.clone(), SYSTEM_NAMESPACE))
        .await?
        .iter()
        .map(row)
        .collect();
    let status = if error.is_some() {
        StatusCode::CONFLICT
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        page(ListPage {
            csrf: Some(user.csrf.clone()),
            user,
            own,
            shared,
            error,
        })?,
    )
        .into_response())
}

async fn list(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    list_view(&st, user, &a, None).await
}

#[derive(Template)]
#[template(path = "profile_form.html")]
struct FormPage {
    csrf: Option<String>,
    user: Session,
    form: ProfileForm,
    images: Vec<String>,
    editing: bool,
    error: Option<String>,
}

fn form_page(
    st: &AppState,
    user: Session,
    form: ProfileForm,
    editing: bool,
    error: Option<String>,
) -> Result<Response, AppError> {
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        page(FormPage {
            csrf: Some(user.csrf.clone()),
            user,
            form,
            images: st.0.config.machine_images.clone(),
            editing,
            error,
        })?,
    )
        .into_response())
}

async fn new_form(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    let form = ProfileForm {
        image: st.0.config.machine_image.clone(),
        sandbox: "required".into(),
        docker: Some("on".into()),
        ..Default::default()
    };
    form_page(&st, user, form, false, None)
}

async fn create(
    State(st): State<AppState>,
    User(user): User,
    Form(f): Form<ProfileForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let name = f.name.trim().to_string();
    let api = own_api(&st, &a);
    let exists = api.get_opt(&name).await.map_err(AppError::kube)?.is_some();
    let spec = if !crate::secrets::valid_name(&name) {
        Err("Name: lowercase letters, digits and -, at most 30.".to_string())
    } else if exists {
        Err(format!("A profile named {name} exists already."))
    } else {
        spec_from_form(&f, None, &st.0.config)
    };
    let spec = match spec {
        Ok(s) => s,
        Err(e) => return form_page(&st, user, f, false, Some(e)),
    };
    api.patch(
        &name,
        &PatchParams::apply(MANAGER).force(),
        &Patch::Apply(&MachineProfile::new(&name, spec)),
    )
    .await
    .map_err(AppError::kube)?;
    Ok(Redirect::to("/profiles").into_response())
}

async fn edit_form(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let p = own_api(&st, &a)
        .get_opt(&name)
        .await
        .map_err(AppError::kube)?
        .ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no such profile".into()))?;
    let form = ProfileForm {
        csrf: String::new(),
        name,
        image: p.spec.image.clone(),
        docker: p.spec.docker.enabled.then(|| "on".into()),
        sandbox: p.spec.sandbox.as_env().into(),
        env: p
            .spec
            .env
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\n"),
    };
    form_page(&st, user, form, true, None)
}

async fn update(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
    Form(mut f): Form<ProfileForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let api = own_api(&st, &a);
    let p = api
        .get_opt(&name)
        .await
        .map_err(AppError::kube)?
        .ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no such profile".into()))?;
    f.name = name.clone();
    let spec = match spec_from_form(&f, Some(&p.spec), &st.0.config) {
        Ok(s) => s,
        Err(e) => return form_page(&st, user, f, true, Some(e)),
    };
    api.patch(
        &name,
        &PatchParams::apply(MANAGER).force(),
        &Patch::Apply(&MachineProfile::new(&name, spec)),
    )
    .await
    .map_err(AppError::kube)?;
    Ok(Redirect::to("/profiles").into_response())
}

#[derive(Deserialize)]
struct CsrfOnly {
    csrf: String,
}

async fn delete(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
    Form(f): Form<CsrfOnly>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let ns = api::account_namespace(&a.name_any());
    let users: Vec<String> = Api::<Machine>::namespaced(st.0.kube.clone(), &ns)
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items
        .iter()
        .filter(|m| m.spec.profile == name)
        .map(|m| m.name_any())
        .collect();
    if !users.is_empty() {
        let e = format!("Profile {name} is used by: {}.", users.join(", "));
        return list_view(&st, user, &a, Some(e)).await;
    }
    match own_api(&st, &a)
        .delete(&name, &DeleteParams::default())
        .await
    {
        Ok(_) => {}
        Err(kube::Error::Api(e)) if e.code == 404 => {}
        Err(e) => return Err(AppError::kube(e)),
    }
    Ok(Redirect::to("/profiles").into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> api::Config {
        api::Config::from_vars([
            ("FLEET_MULTICA_SERVER_URL", "http://m"),
            ("FLEET_MACHINE_IMAGES", "img:1,img:2"),
        ])
        .unwrap()
    }

    fn form() -> ProfileForm {
        ProfileForm {
            csrf: "x".into(),
            name: "big".into(),
            image: "img:2".into(),
            docker: Some("on".into()),
            sandbox: "on".into(),
            env: "FOO=bar".into(),
        }
    }

    #[test]
    fn form_to_spec() {
        let s = spec_from_form(&form(), None, &cfg()).unwrap();
        assert_eq!(s.image, "img:2");
        assert!(s.docker.enabled);
        assert_eq!(s.sandbox, SandboxMode::On);
        assert_eq!(s.env["FOO"], "bar");
    }

    #[test]
    fn user_limits() {
        let c = cfg();
        let err = |f: ProfileForm| spec_from_form(&f, None, &c).unwrap_err();
        assert!(
            err(ProfileForm {
                image: "evil:latest".into(),
                ..form()
            })
            .contains("FLEET_MACHINE_IMAGES")
        );
        assert!(
            err(ProfileForm {
                sandbox: "x".into(),
                ..form()
            })
            .contains("sandbox")
        );
        assert!(
            err(ProfileForm {
                env: "MULTICA_TOKEN=x".into(),
                ..form()
            })
            .contains("machine itself")
        );
        // admin-only fields of the current object still block saving
        let cur = MachineProfileSpec {
            node_selector: [("gpu".to_string(), "yes".to_string())].into(),
            ..Default::default()
        };
        assert!(
            spec_from_form(&form(), Some(&cur), &c)
                .unwrap_err()
                .contains("admin-only")
        );
    }
}
