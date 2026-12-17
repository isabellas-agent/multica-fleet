//! Skills page (`/skills`): every user keeps skill sets (folders) of skills (markdown files) in a
//! local directory, `<FLEET_PORTAL_SKILLS_DIR>/<account>/<set>/<skill>.md` (a mounted volume).
//! The page has a tree of sets and skills next to the navigation and a split-pane markdown editor
//! (CodeMirror 6 source, rendered preview). Agents pick skill sets with checkboxes (agents map,
//! `skillsets`); the machine copies the picked sets into the CLI's skills directory per task.

use std::path::{Path as FsPath, PathBuf};

use askama::Template;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use kube::ResourceExt;
use serde::Deserialize;

use crate::session::{Session, User};
use crate::{AppError, AppState};

/// Largest skill file the editor saves.
pub const MAX_SKILL_BYTES: usize = 256 * 1024;
/// Limits per account, so a volume cannot be filled through the portal.
pub const MAX_SETS: usize = 100;
pub const MAX_SKILLS_PER_SET: usize = 200;
/// Largest multipart upload (a folder of skills) accepted at once.
pub const MAX_UPLOAD_BYTES: usize = 8 * 1024 * 1024;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/skills", get(page_handler))
        .route("/skills/sets", post(create_set))
        .route("/skills/sets/{set}/rename", post(rename_set))
        .route("/skills/sets/{set}/delete", post(delete_set))
        .route("/skills/sets/{set}/skills", post(create_skill))
        .route(
            "/skills/upload",
            post(upload_skills).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/skills/sets/{set}/download", get(download_set))
        .route(
            "/skills/sets/{set}/skills/{skill}",
            get(read_skill).put(write_skill),
        )
        .route(
            "/skills/sets/{set}/skills/{skill}/delete",
            post(delete_skill),
        )
}

// ------------------------------------------------------------------ store (pure file handling)

/// A set and its skills (names without `.md`), sorted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillSet {
    pub name: String,
    pub skills: Vec<String>,
}

/// Set and skill names: a letter or digit first, then letters, digits, `_`, `-`, `.`.
pub fn valid_name(n: &str) -> bool {
    let mut c = n.chars();
    n.len() <= 64
        && c.next().is_some_and(|f| f.is_ascii_alphanumeric())
        && c.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        && !n.contains("..")
        && !n.ends_with('.')
}

fn check(n: &str, what: &str) -> Result<(), String> {
    if valid_name(n) {
        Ok(())
    } else {
        Err(format!(
            "{what} names use letters, digits, `_`, `-` and `.` (at most 64 characters)."
        ))
    }
}

/// The skills of one account on disk.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// `root` is the skills directory; `account` the account's name (already a safe k8s name).
    pub fn new(root: &str, account: &str) -> Result<Store, String> {
        if !valid_name(account) {
            return Err("invalid account name".into());
        }
        Ok(Store {
            dir: FsPath::new(root).join(account),
        })
    }

    fn set_dir(&self, set: &str) -> Result<PathBuf, String> {
        check(set, "Skill set")?;
        Ok(self.dir.join(set))
    }

    fn skill_file(&self, set: &str, skill: &str) -> Result<PathBuf, String> {
        check(skill, "Skill")?;
        Ok(self.set_dir(set)?.join(format!("{skill}.md")))
    }

    pub fn list(&self) -> Vec<SkillSet> {
        let mut sets: Vec<SkillSet> = read_names(&self.dir, None)
            .into_iter()
            .filter(|n| valid_name(n) && self.dir.join(n).is_dir())
            .map(|name| SkillSet {
                skills: read_names(&self.dir.join(&name), Some("md")),
                name,
            })
            .collect();
        sets.sort_by(|a, b| a.name.cmp(&b.name));
        sets
    }

    pub fn create_set(&self, set: &str) -> Result<(), String> {
        let d = self.set_dir(set)?;
        if d.exists() {
            return Err(format!("The skill set {set} exists already."));
        }
        if self.list().len() >= MAX_SETS {
            return Err(format!("At most {MAX_SETS} skill sets."));
        }
        std::fs::create_dir_all(&d).map_err(io)
    }

    pub fn rename_set(&self, from: &str, to: &str) -> Result<(), String> {
        let (a, b) = (self.set_dir(from)?, self.set_dir(to)?);
        if !a.is_dir() {
            return Err("No such skill set.".into());
        }
        if b.exists() {
            return Err(format!("The skill set {to} exists already."));
        }
        std::fs::rename(a, b).map_err(io)
    }

    pub fn delete_set(&self, set: &str) -> Result<(), String> {
        std::fs::remove_dir_all(self.set_dir(set)?).map_err(io)
    }

    pub fn read(&self, set: &str, skill: &str) -> Result<String, String> {
        std::fs::read_to_string(self.skill_file(set, skill)?).map_err(io)
    }

    /// Creates or replaces a skill; the write is atomic.
    pub fn write(&self, set: &str, skill: &str, text: &str) -> Result<(), String> {
        if text.len() > MAX_SKILL_BYTES {
            return Err(format!(
                "A skill may be {} KiB at most.",
                MAX_SKILL_BYTES / 1024
            ));
        }
        let f = self.skill_file(set, skill)?;
        let d = self.set_dir(set)?;
        if !d.is_dir() {
            return Err("No such skill set.".into());
        }
        if !f.exists() && read_names(&d, Some("md")).len() >= MAX_SKILLS_PER_SET {
            return Err(format!("At most {MAX_SKILLS_PER_SET} skills per set."));
        }
        let tmp = d.join(format!(".{skill}.tmp"));
        std::fs::write(&tmp, text).map_err(io)?;
        std::fs::rename(&tmp, &f).map_err(io)
    }

    pub fn delete(&self, set: &str, skill: &str) -> Result<(), String> {
        std::fs::remove_file(self.skill_file(set, skill)?).map_err(io)
    }

    /// The set as a ZIP file (`<set>/<skill>.md`, stored uncompressed).
    pub fn zip(&self, set: &str) -> Result<Vec<u8>, String> {
        let d = self.set_dir(set)?;
        if !d.is_dir() {
            return Err("Not found.".into());
        }
        let mut entries = vec![];
        for skill in read_names(&d, Some("md")) {
            let data = std::fs::read(d.join(format!("{skill}.md"))).map_err(io)?;
            entries.push(ZipEntry {
                name: format!("{set}/{skill}.md"),
                data,
            });
        }
        zip_stored(&entries).map_err(|e| {
            tracing::error!(error = %e, "skills zip");
            "The skill set could not be packed.".into()
        })
    }
}

struct ZipEntry {
    name: String,
    data: Vec<u8>,
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Minimal ZIP writer with STORED (uncompressed) entries; enough for a handful of markdown files
/// and keeps the portal free of a compression dependency.
fn zip_stored(entries: &[ZipEntry]) -> Result<Vec<u8>, String> {
    const DOS_DATE: u16 = 0x0021; // 1980-01-01
    const FLAGS: u16 = 0x0800; // UTF-8 names
    let mut out = Vec::new();
    let mut central = Vec::new();
    for e in entries {
        let name = e.name.as_bytes();
        let size = u32::try_from(e.data.len()).map_err(|_| "entry too large")?;
        let name_len = u16::try_from(name.len()).map_err(|_| "name too long")?;
        let offset = u32::try_from(out.len()).map_err(|_| "archive too large")?;
        let crc = crc32(&e.data);
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&FLAGS.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // STORED
        out.extend_from_slice(&0u16.to_le_bytes()); // time
        out.extend_from_slice(&DOS_DATE.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra
        out.extend_from_slice(name);
        out.extend_from_slice(&e.data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&FLAGS.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // STORED
        central.extend_from_slice(&0u16.to_le_bytes()); // time
        central.extend_from_slice(&DOS_DATE.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        for _ in 0..4 {
            central.extend_from_slice(&0u16.to_le_bytes()); // extra, comment, disk, internal attrs
        }
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
    }
    let central_offset = u32::try_from(out.len()).map_err(|_| "archive too large")?;
    let central_size = u32::try_from(central.len()).map_err(|_| "archive too large")?;
    let count = u16::try_from(entries.len()).map_err(|_| "too many entries")?;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // central dir disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment
    Ok(out)
}

fn io(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        "Not found.".into()
    } else {
        tracing::error!(error = %e, "skills storage");
        "The skills storage is not available right now.".into()
    }
}

/// File or directory names in `dir`; with `ext` only `<name>.<ext>` files (name returned).
fn read_names(dir: &FsPath, ext: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().into_string().ok()?;
            match ext {
                Some(x) => {
                    let stem = n.strip_suffix(&format!(".{x}"))?;
                    (e.path().is_file() && valid_name(stem)).then(|| stem.to_string())
                }
                None => Some(n),
            }
        })
        .collect();
    out.sort();
    out
}

/// The skill sets an agent has picked, from the agents map entry.
pub fn picked_sets(
    stored: &std::collections::BTreeMap<String, serde_json::Value>,
    agent: &str,
) -> Vec<String> {
    stored
        .get(crate::secrets::AGENTS_ENTRY)
        .map(|m| &m[agent]["skillsets"])
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

// ------------------------------------------------------------------ pages and handlers

#[derive(Template)]
#[template(path = "skills.html")]
struct SkillsPage {
    csrf: Option<String>,
    user: Session,
    sets: Vec<SkillSet>,
    /// The set and skill open in the editor (empty: none).
    open_set: String,
    open_skill: String,
    error: Option<String>,
    notice: Option<String>,
}

#[derive(Deserialize)]
struct PageQuery {
    #[serde(default)]
    set: String,
    #[serde(default)]
    skill: String,
    error: Option<String>,
    notice: Option<String>,
}

async fn store_of(st: &AppState, user: &Session) -> Result<Result<Store, Response>, AppError> {
    let Some(a) = st.0.account_of(user).await? else {
        return Ok(Err(Redirect::to("/account").into_response()));
    };
    Store::new(&st.0.config.portal_skills_dir, &a.name_any())
        .map(Ok)
        .map_err(|e| AppError(StatusCode::INTERNAL_SERVER_ERROR, e))
}

fn csrf_check(user: &Session, token: &str) -> Result<(), AppError> {
    if user.csrf_ok(token) {
        Ok(())
    } else {
        Err(AppError(StatusCode::FORBIDDEN, "invalid CSRF token".into()))
    }
}

fn csrf_header(user: &Session, h: &HeaderMap) -> Result<(), AppError> {
    csrf_check(
        user,
        h.get("x-csrf-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default(),
    )
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn back(set: &str, skill: &str, error: Option<&str>) -> Response {
    let mut url = format!("/skills?set={}&skill={}", enc(set), enc(skill));
    if let Some(e) = error {
        url.push_str(&format!("&error={}", enc(e)));
    }
    Redirect::to(&url).into_response()
}

fn text_err(e: String) -> Response {
    let code = if e == "Not found." {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::BAD_REQUEST
    };
    (code, e).into_response()
}

async fn page_handler(
    State(st): State<AppState>,
    User(user): User,
    Query(q): Query<PageQuery>,
) -> Result<Response, AppError> {
    let store = match store_of(&st, &user).await? {
        Ok(s) => s,
        Err(r) => return Ok(r),
    };
    let body = SkillsPage {
        csrf: Some(user.csrf.clone()),
        user,
        sets: store.list(),
        open_set: q.set,
        open_skill: q.skill,
        error: q.error,
        notice: q.notice,
    }
    .render()?;
    // CodeMirror injects its own <style> elements: this page (only) allows inline styles.
    let mut r = axum::response::Html(body).into_response();
    r.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; \
             img-src 'self' data:; object-src 'none'; base-uri 'none'; form-action 'self'; \
             frame-ancestors 'none'",
        ),
    );
    Ok(r)
}

#[derive(Deserialize)]
struct NameForm {
    csrf: String,
    name: String,
}

#[derive(Deserialize)]
struct CsrfForm {
    csrf: String,
}

async fn create_set(
    State(st): State<AppState>,
    User(user): User,
    Form(f): Form<NameForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let store = match store_of(&st, &user).await? {
        Ok(s) => s,
        Err(r) => return Ok(r),
    };
    let name = f.name.trim();
    Ok(match store.create_set(name) {
        Ok(()) => back(name, "", None),
        Err(e) => back("", "", Some(&e)),
    })
}

async fn rename_set(
    State(st): State<AppState>,
    User(user): User,
    Path(set): Path<String>,
    Form(f): Form<NameForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let store = match store_of(&st, &user).await? {
        Ok(s) => s,
        Err(r) => return Ok(r),
    };
    let name = f.name.trim();
    Ok(match store.rename_set(&set, name) {
        Ok(()) => back(name, "", None),
        Err(e) => back(&set, "", Some(&e)),
    })
}

async fn delete_set(
    State(st): State<AppState>,
    User(user): User,
    Path(set): Path<String>,
    Form(f): Form<CsrfForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let store = match store_of(&st, &user).await? {
        Ok(s) => s,
        Err(r) => return Ok(r),
    };
    Ok(match store.delete_set(&set) {
        Ok(()) => back("", "", None),
        Err(e) => back(&set, "", Some(&e)),
    })
}

async fn create_skill(
    State(st): State<AppState>,
    User(user): User,
    Path(set): Path<String>,
    Form(f): Form<NameForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let store = match store_of(&st, &user).await? {
        Ok(s) => s,
        Err(r) => return Ok(r),
    };
    let name = f.name.trim().trim_end_matches(".md");
    if store.read(&set, name).is_ok() {
        return Ok(back(&set, name, None));
    }
    let template =
        format!("---\nname: {name}\ndescription: When to use this skill\n---\n\n# {name}\n\n");
    Ok(match store.write(&set, name, &template) {
        Ok(()) => back(&set, name, None),
        Err(e) => back(&set, "", Some(&e)),
    })
}

/// A skill name from an uploaded path: `foo.md` -> `foo`; a Claude-style `<dir>/SKILL.md` ->
/// `<dir>`. Otherwise fall back to the front matter `name:`.
fn uploaded_name(path: &str, text: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    let parts: Vec<&str> = path
        .split('/')
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let base = parts.last()?;
    let lower = base.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".markdown")
        .or_else(|| lower.strip_suffix(".md"))?;
    if stem == "skill" {
        if parts.len() >= 2 {
            let parent = parts[parts.len() - 2];
            if valid_name(parent) {
                return Some(parent.to_string());
            }
        }
    } else if valid_name(stem) {
        return Some(stem.to_string());
    }
    front_matter_name(text).filter(|n| valid_name(n))
}

fn front_matter_name(text: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        let line = line.trim();
        if line == "---" {
            break;
        }
        if let Some(rest) = line.strip_prefix("name:") {
            let v = rest.trim().trim_matches('"').trim_matches('\'');
            if valid_name(v) {
                return Some(v.to_string());
            }
        }
    }
    None
}

async fn upload_skills(
    State(st): State<AppState>,
    User(user): User,
    mut multipart: Multipart,
) -> Result<Response, AppError> {
    let store = match store_of(&st, &user).await? {
        Ok(s) => s,
        Err(r) => return Ok(r),
    };
    let mut csrf = String::new();
    let mut set = String::new();
    let mut files: Vec<(String, String)> = vec![];
    let mut error: Option<String> = None;
    let mut total = 0usize;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError(StatusCode::BAD_REQUEST, format!("Upload failed: {e}")))?
    {
        let field_name = field.name().unwrap_or_default().to_string();
        if field_name == "csrf" {
            csrf = field
                .text()
                .await
                .map_err(|e| AppError(StatusCode::BAD_REQUEST, format!("Upload failed: {e}")))?;
            continue;
        }
        if field_name == "set" {
            set = field
                .text()
                .await
                .map_err(|e| AppError(StatusCode::BAD_REQUEST, format!("Upload failed: {e}")))?;
            continue;
        }
        if field_name != "files" {
            continue;
        }
        let filename = field.file_name().unwrap_or_default().to_string();
        let data = field
            .bytes()
            .await
            .map_err(|e| AppError(StatusCode::BAD_REQUEST, format!("Upload failed: {e}")))?;
        total += data.len();
        if total > MAX_UPLOAD_BYTES {
            error = Some(format!(
                "The upload is larger than {} MiB.",
                MAX_UPLOAD_BYTES / (1024 * 1024)
            ));
            break;
        }
        if filename.is_empty() {
            continue;
        }
        let path = filename.replace('\\', "/");
        let lower = path.to_ascii_lowercase();
        let is_md = lower.ends_with(".md") || lower.ends_with(".markdown");
        if !is_md {
            // Folder uploads often contain images and other supporting files: skip those.
            if path.contains('/') {
                continue;
            }
            error = Some(format!(
                "{filename}: only markdown (.md) files can be uploaded as skills."
            ));
            continue;
        }
        if data.len() > MAX_SKILL_BYTES {
            error = Some(format!(
                "{filename}: a skill may be {} KiB at most.",
                MAX_SKILL_BYTES / 1024
            ));
            continue;
        }
        let Ok(text) = std::str::from_utf8(&data) else {
            error = Some(format!("{filename}: the skill must be UTF-8 text."));
            continue;
        };
        let Some(name) = uploaded_name(&filename, text) else {
            error = Some(format!(
                "{filename}: cannot use this as a skill name (letters, digits, `_`, `-`, `.`; at most 64 characters)."
            ));
            continue;
        };
        files.push((name, text.to_string()));
    }
    csrf_check(&user, &csrf)?;
    let set = set.trim();
    if error.is_none() {
        if files.is_empty() {
            error = Some("No markdown skill files found in the upload.".into());
        } else if store.list().iter().all(|s| s.name != set) {
            error = Some("No such skill set.".into());
        } else {
            let existing: std::collections::BTreeSet<String> = store
                .list()
                .into_iter()
                .find(|s| s.name == set)
                .map(|s| s.skills.into_iter().collect())
                .unwrap_or_default();
            let additions: std::collections::BTreeSet<&str> = files
                .iter()
                .map(|(n, _)| n.as_str())
                .filter(|n| !existing.contains(*n))
                .collect();
            if existing.len() + additions.len() > MAX_SKILLS_PER_SET {
                error = Some(format!("At most {MAX_SKILLS_PER_SET} skills per set."));
            }
        }
    }
    if let Some(e) = error {
        return Ok(back(set, "", Some(&e)));
    }
    let mut names = vec![];
    for (name, text) in &files {
        if let Err(e) = store.write(set, name, text) {
            return Ok(back(set, "", Some(&e)));
        }
        names.push(name.as_str());
    }
    let first = names.first().copied().unwrap_or_default();
    let notice = if names.len() == 1 {
        format!("Uploaded {}.", names[0])
    } else {
        format!("Uploaded {} skills.", names.len())
    };
    let url = format!(
        "/skills?set={}&skill={}&notice={}",
        enc(set),
        enc(first),
        enc(&notice)
    );
    Ok(Redirect::to(&url).into_response())
}

async fn delete_skill(
    State(st): State<AppState>,
    User(user): User,
    Path((set, skill)): Path<(String, String)>,
    Form(f): Form<CsrfForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let store = match store_of(&st, &user).await? {
        Ok(s) => s,
        Err(r) => return Ok(r),
    };
    Ok(match store.delete(&set, &skill) {
        Ok(()) => back(&set, "", None),
        Err(e) => back(&set, &skill, Some(&e)),
    })
}

async fn read_skill(
    State(st): State<AppState>,
    User(user): User,
    Path((set, skill)): Path<(String, String)>,
) -> Result<Response, AppError> {
    let store = match store_of(&st, &user).await? {
        Ok(s) => s,
        Err(r) => return Ok(r),
    };
    Ok(match store.read(&set, &skill) {
        Ok(t) => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], t).into_response(),
        Err(e) => text_err(e),
    })
}

async fn download_set(
    State(st): State<AppState>,
    User(user): User,
    Path(set): Path<String>,
) -> Result<Response, AppError> {
    let store = match store_of(&st, &user).await? {
        Ok(s) => s,
        Err(r) => return Ok(r),
    };
    match store.zip(&set) {
        Ok(bytes) => {
            let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{set}.zip\""))
                .map_err(|_| AppError(StatusCode::BAD_REQUEST, "invalid skill set name".into()))?;
            let mut r = bytes.into_response();
            r.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/zip"),
            );
            r.headers_mut()
                .insert(header::CONTENT_DISPOSITION, disposition);
            Ok(r)
        }
        Err(e) => Ok(text_err(e)),
    }
}

async fn write_skill(
    State(st): State<AppState>,
    User(user): User,
    Path((set, skill)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AppError> {
    csrf_header(&user, &headers)?;
    let store = match store_of(&st, &user).await? {
        Ok(s) => s,
        Err(r) => return Ok(r),
    };
    let Ok(text) = std::str::from_utf8(&body) else {
        return Ok(text_err("The skill must be UTF-8 text.".into()));
    };
    Ok(match store.write(&set, &skill, text) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => text_err(e),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let d = std::env::temp_dir().join(format!(
            "skills-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        Store::new(d.to_str().unwrap(), "alice").unwrap()
    }

    #[test]
    fn names_are_validated() {
        for ok in ["a", "devops", "x_1-2.v3"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in [
            "",
            ".hidden",
            "a/b",
            "..",
            "a..b",
            "-x",
            "a b",
            "a.",
            &"x".repeat(65),
        ] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        assert!(Store::new("/tmp", "../x").is_err());
    }

    #[test]
    fn sets_and_skills_round_trip() {
        let s = store();
        assert!(s.list().is_empty());
        s.create_set("devops").unwrap();
        assert!(s.create_set("devops").unwrap_err().contains("exists"));
        s.write("devops", "terraform", "# tf\n").unwrap();
        s.write("devops", "ansible", "# an\n").unwrap();
        assert_eq!(s.read("devops", "terraform").unwrap(), "# tf\n");
        assert_eq!(
            s.list(),
            [SkillSet {
                name: "devops".into(),
                skills: vec!["ansible".into(), "terraform".into()]
            }]
        );
        s.rename_set("devops", "ops").unwrap();
        assert_eq!(s.list()[0].name, "ops");
        s.delete("ops", "ansible").unwrap();
        assert_eq!(s.list()[0].skills, ["terraform"]);
        s.delete_set("ops").unwrap();
        assert!(s.list().is_empty());
    }

    #[test]
    fn refuses_traversal_missing_sets_and_large_files() {
        let s = store();
        s.create_set("a").unwrap();
        assert!(s.read("a", "../../etc/passwd").is_err());
        assert!(s.write("nope", "x", "").unwrap_err().contains("No such"));
        assert!(
            s.write("a", "big", &"x".repeat(MAX_SKILL_BYTES + 1))
                .is_err()
        );
        assert_eq!(s.read("a", "missing").unwrap_err(), "Not found.");
    }

    #[test]
    fn zip_contains_the_sets_markdown_files() {
        let s = store();
        s.create_set("devops").unwrap();
        s.write("devops", "terraform", "# tf\n").unwrap();
        s.write("devops", "ansible", "---\nname: ansible\n---\n")
            .unwrap();
        let z = s.zip("devops").unwrap();
        // local file header, central directory and end record
        assert_eq!(&z[0..4], b"PK\x03\x04");
        let names: Vec<&str> = ["devops/ansible.md", "devops/terraform.md"]
            .into_iter()
            .filter(|n| z.windows(n.len()).any(|w| w == n.as_bytes()))
            .collect();
        assert_eq!(names, ["devops/ansible.md", "devops/terraform.md"]);
        assert!(z.windows(4).any(|w| w == b"PK\x01\x02"));
        assert!(z.ends_with(&[0, 0]));
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert!(s.zip("missing").unwrap_err().contains("Not found"));
        assert!(s.zip("../x").is_err());
    }

    #[test]
    fn picked_sets_read_from_the_agents_map() {
        let mut m = std::collections::BTreeMap::new();
        m.insert(
            crate::secrets::AGENTS_ENTRY.to_string(),
            serde_json::json!({"ag1": {"skillsets": ["a", "b"]}}),
        );
        assert_eq!(picked_sets(&m, "ag1"), ["a", "b"]);
        assert!(picked_sets(&m, "other").is_empty());
    }

    #[test]
    fn uploads_take_names_from_paths_and_front_matter() {
        assert_eq!(
            uploaded_name("wasser.md", "---\nname: other\n---\n"),
            Some("wasser".into())
        );
        assert_eq!(
            uploaded_name("my-skill/SKILL.md", "---\nname: nope\n---\n"),
            Some("my-skill".into())
        );
        assert_eq!(
            uploaded_name("SKILL.md", "---\nname: from-matter\n---\n"),
            Some("from-matter".into())
        );
        assert_eq!(
            uploaded_name("folder/sub/thing.markdown", "x"),
            Some("thing".into())
        );
        assert_eq!(uploaded_name("bad name.md", "x"), None);
        assert_eq!(uploaded_name("notes.txt", "x"), None);
        assert_eq!(
            uploaded_name("SKILL.md", "---\nname: bad name\n---\n"),
            None
        );
    }
}
