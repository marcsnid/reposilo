//! HTMX web UI routes. All interactivity is server-rendered HTML fragments
//! swapped by the vendored htmx.min.js; no build pipeline, no node.

use std::collections::HashMap;
use std::sync::Arc;

use askama::Template;
use axum::body::Body;
use axum::extract::{Form, Path as AxPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;

use crate::server::AppState;

pub mod views;
use views::{
    build_detail_ctx, build_list_ctx, page_url, BlobCtx, BlobT, DetailT, FolderFormCtx, FolderFormT,
    FragmentT, IndexT, JobCtx, JobT, RepoCardT, RepoEditT, TagsCtx, TagsT,
};

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/", get(index_page))
        .route("/healthz", get(healthz))
        .route("/notifications", get(notifications_page))
        .route("/notifications/more", get(notifications_more))
        .route("/stats", get(stats_page))
        .route("/import", get(import_page))
        .route("/settings", get(settings_page).post(settings_save))
        .route("/settings/verify", post(settings_verify))
        .route("/settings/migrate", post(settings_migrate))
        .route("/settings/verify/{id}", get(settings_verify_status))
        .route("/import/scan", post(import_scan))
        .route("/import/suggest", get(import_suggest))
        .route("/import/llm", post(import_llm))
        .route("/import/commit", post(import_commit))
        .route("/repos/add", post(add_repo_form))
        .route("/repos/more", get(repos_more))
        .route("/repos/job-status/{id}", get(job_status))
        .route("/folders/new", get(folders_new))
        .route("/folders/close", get(folders_close))
        .route("/folders/edit", get(folders_edit_form))
        .route("/folders/create", post(folders_create))
        .route("/folders/update", post(folders_update))
        .route("/folders/options", get(folders_options))
        .route("/repos/move", post(repo_move))
        .route("/repos/bulk", post(bulk_action))
        .route("/repos/bulk/edit", get(bulk_edit_modal).post(bulk_edit_save))
        .route("/repos/bulk/tag", get(bulk_tag_modal))
        .route("/repos/bulk/move", get(bulk_move_modal))
        .route(
            "/repos/{*rest}",
            get(repo_page).post(repo_post),
        )
        .route("/repo-icon/{*rel}", get(repo_icon))
        .route("/assets/style.css", get(style_css))
        .route("/assets/htmx.min.js", get(htmx_js))
}

fn html(s: String) -> Response {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], Body::from(s)).into_response()
}

/// Build the out-of-bounds app refresh (swaps #app in the grid after a job
/// completes, so new repos/tags appear without a page reload). Rebuilds with
/// the filters of the page the request came from, so an action never resets
/// the view the user is looking at. Also refreshes the topbar folder datalist,
/// which lives outside #app and would otherwise keep the folder list it saw
/// when the page first loaded.
async fn oob_app_refresh(st: &Arc<AppState>, headers: &HeaderMap) -> String {
    let (tags, q, folder) = filters_from_request(headers);
    oob_app_refresh_with(st, &tags, &q, &folder).await
}

/// Low-level builder: rebuilds the #app fragment (plus the folder datalist)
/// with the given filters.
async fn oob_app_refresh_with(st: &Arc<AppState>, tags: &[String], q: &str, folder: &str) -> String {
    let ctx = views::build_list_ctx(st, tags, q, folder, 0).await;
    let inner = views::FragmentT { ctx }.render().unwrap_or_default();
    let options = folder_options_html(st).await;
    format!(
        r#"<div id="app" class="app" hx-swap-oob="outerHTML">{inner}</div><datalist id="add-folder-list" hx-swap-oob="innerHTML">{options}</datalist>"#
    )
}

/// The tag/query/folder filters from the page the request came from, read from
/// htmx's `HX-Current-URL` (falling back to `Referer`).
fn filters_from_request(headers: &HeaderMap) -> (Vec<String>, String, String) {
    let raw = headers
        .get("hx-current-url")
        .and_then(|v| v.to_str().ok())
        .or_else(|| headers.get(header::REFERER).and_then(|v| v.to_str().ok()))
        .unwrap_or("");
    let Ok(url) = reqwest::Url::parse(raw) else {
        return (Vec::new(), String::new(), String::new());
    };
    let mut tags = Vec::new();
    let mut q = String::new();
    let mut folder = String::new();
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "tags" => {
                tags = v
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            }
            "q" => q = v.into_owned(),
            "folder" => folder = v.into_owned(),
            _ => {}
        }
    }
    (tags, q, folder)
}

/// Out-of-band success toast: drop a status message into the fixed #toast
/// area while the main response swaps somewhere else.
fn oob_toast(msg: &str) -> String {
    format!(
        r#"<div id="toast" hx-swap-oob="innerHTML"><div class="job-status ok">{}</div></div>"#,
        html_escape(msg)
    )
}

/// Out-of-band close for a modal (e.g. after a successful form submit).
fn oob_close_modal(id: &str) -> String {
    format!(r#"<div id="{id}" hx-swap-oob="delete"></div>"#)
}

/// Keep only the first visible character of an icon so a pasted word cannot
/// break the sidebar layout. Emoji are grapheme clusters of several code
/// points, so variation selectors, ZWJ sequences, keycaps and skin-tone
/// modifiers that belong to the first character are kept with it.
fn icon_first_char(icon: &str) -> String {
    let mut chars = icon.chars();
    let Some(first) = chars.next() else { return String::new() };
    let mut out = String::new();
    out.push(first);
    let mut rest = chars.peekable();
    while let Some(&c) = rest.peek() {
        let joins = matches!(c, '\u{FE0E}' | '\u{FE0F}' | '\u{20E3}' | '\u{200D}')
            || ('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
            || matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F);
        if !joins {
            break;
        }
        out.push(rest.next().unwrap());
        if c == '\u{200D}' {
            if let Some(next) = rest.next() {
                out.push(next);
            }
        }
    }
    out
}

fn render<T: Template>(t: &T) -> Response {
    match t.render() {
        Ok(s) => html(s),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("template error: {e}"),
        )
            .into_response(),
    }
}

async fn style_css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        Body::from(include_str!("../assets/style.css")),
    )
        .into_response()
}

async fn htmx_js() -> Response {
    (
        [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
        Body::from(include_str!("../assets/htmx.min.js")),
    )
        .into_response()
}

/// GET /repo-icon/{rel}: serve a repo's stored owner avatar (if any).
async fn repo_icon(State(st): State<Arc<AppState>>, AxPath(rel): AxPath<String>) -> Response {
    let Some(repo) = st.find_repo(rel.trim_matches('/')).await else {
        return (StatusCode::NOT_FOUND, "no such repo").into_response();
    };
    match tokio::fs::read(repo.dir.join("icon")).await {
        Ok(bytes) if !bytes.is_empty() => (
            [
                (header::CONTENT_TYPE, sniff_image(&bytes)),
                (header::CACHE_CONTROL, "public, max-age=86400"),
            ],
            bytes,
        )
            .into_response(),
        _ => (StatusCode::NOT_FOUND, "no icon").into_response(),
    }
}

/// Best-effort image content type from magic bytes (avatars are stored raw).
fn sniff_image(b: &[u8]) -> &'static str {
    if b.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if b.starts_with(b"GIF8") {
        "image/gif"
    } else if b.len() > 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "application/octet-stream"
    }
}

/// GET /healthz: unauthenticated liveness probe for containers and monitoring.
async fn healthz() -> Response {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        Body::from("ok"),
    )
        .into_response()
}

fn csv_param(map: &HashMap<String, String>, key: &str) -> Vec<String> {
    map.get(key)
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// GET /: full page, or the #app fragment when htmx requests it (so the
/// same URL works for both navigation and fragment swaps, reload included).
async fn index_page(
    State(st): State<Arc<AppState>>,
    Query(map): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let tags = csv_param(&map, "tags");
    let q = map.get("q").cloned().unwrap_or_default();
    let folder = map.get("folder").cloned().unwrap_or_default();
    let ctx = build_list_ctx(&st, &tags, &q, &folder, 0).await;
    if headers.contains_key("hx-request") {
        render(&FragmentT { ctx })
    } else {
        render(&IndexT { ctx })
    }
}

/// GET /repos/more: one more page of repo cards for the grid's scroll sentinel.
/// Returns cards plus the next sentinel, so an outerHTML swap keeps the feed
/// going. Filters are carried in the URL so the feed never shifts mid-scroll.
async fn repos_more(
    State(st): State<Arc<AppState>>,
    Query(map): Query<HashMap<String, String>>,
) -> Response {
    let tags = csv_param(&map, "tags");
    let q = map.get("q").cloned().unwrap_or_default();
    let folder = map.get("folder").cloned().unwrap_or_default();
    let offset = map
        .get("offset")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let ctx = build_list_ctx(&st, &tags, &q, &folder, offset).await;
    render(&views::RepoMoreT { ctx })
}

/// POST /repos/add: form-encoded { url, tags?, notes? }. Kicks off the same
/// background job the API uses, then returns a self-polling status element.
async fn add_repo_form(
    State(st): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let url = form.get("url").map(|s| s.trim().to_string()).unwrap_or_default();
    if url.is_empty() {
        return html("<div class=\"job-status failed\">URL is required</div>".into());
    }
    let tags: Vec<String> = csv_param(&form, "tags");
    let notes = form.get("notes").map(|s| s.to_string()).filter(|s| !s.is_empty());
    let folder = form.get("folder").map(|s| s.to_string()).filter(|s| !s.trim().is_empty());
    // The form always submits `auto_update_present`; when it is absent the
    // caller is an older client/API and keeps the historical default (on).
    let auto_update = if form.contains_key("auto_update_present") {
        matches!(
            form.get("auto_update").map(String::as_str),
            Some("1" | "on" | "true")
        )
    } else {
        true
    };
    let id = crate::server::spawn_add_job(&st, &url, &tags, notes, folder, auto_update).await;
    let ctx = JobCtx {
        id,
        message: format!("Archiving {url}…"),
        done: false,
        failed: false,
        view_url: String::new(),
        oob_app: String::new(),
    };
    render(&JobT { ctx })
}

#[derive(Deserialize)]
struct JobIdPath {
    id: u64,
}

/// GET /repos/job-status/{id}: polling endpoint; when the job finishes it
/// out-of-bounds swaps the whole #app so the grid reflects the new state.
async fn job_status(
    State(st): State<Arc<AppState>>,
    AxPath(p): AxPath<JobIdPath>,
    headers: HeaderMap,
) -> Response {
    let Some(job) = st.job(p.id).await else {
        return html("<div class=\"job-status failed\">unknown job</div>".into());
    };
    let done = job.status != "running";
    let failed = job.status == "failed";
    // Preserve whatever filter the user is looking at when the grid refreshes,
    // so a completed add does not silently bounce them to the main list.
    let (tags, q, folder) = filters_from_request(&headers);

    // finished jobs with a recorded note (e.g. import summaries) use it as the message
    let note = if job.status != "running" { st.job_note(p.id).await } else { None };
    // for completed add jobs, find where it landed so we can link to it
    let mut view_url = String::new();
    let mut message = match (&job.kind[..], &job.status[..]) {
        ("add", "done") => "Archived!".to_string(),
        ("add", "failed") => format!("Failed: {}", job.error.clone().unwrap_or_default()),
        (_, "done") => "Refreshed".to_string(),
        (_, "failed") => format!("Failed: {}", job.error.clone().unwrap_or_default()),
        _ => "Working…".to_string(),
    };
    if let Some(n) = note {
        message = n;
    }
    if job.kind == "add" && done && !failed {
        if let Some(repo) = &job.repo {
            let index = st.index.read().await;
            if let Some(r) = index.repos.iter().find(|r| r.manifest.origin.as_deref() == Some(repo.as_str())) {
                view_url = format!("/repos/{}", r.rel);
                message = format!("Archived {}!", r.rel);
            }
        }
    }

    let mut oob_app = String::new();
    if done && !failed {
        oob_app = oob_app_refresh_with(&st, &tags, &q, &folder).await;
    }
    let ctx = JobCtx { id: p.id, message, done, failed, view_url, oob_app };
    render(&JobT { ctx })
}

/// GET /repos/{rel} (detail) or /repos/{rel}/blob/{commit}/{file} (viewer).
async fn repo_page(
    State(st): State<Arc<AppState>>,
    AxPath(rest): AxPath<String>,
) -> Response {
    if let Some((rel, blob)) = rest.split_once("/blob/") {
        return blob_page(&st, rel, blob).await;
    }
    if let Some(rel) = rest.strip_suffix("/delete") {
        return delete_confirm_ui(&st, rel).await;
    }
    if let Some(rel) = rest.strip_suffix("/edit") {
        return edit_repo_modal(&st, rel).await;
    }
    let repo = match st.find_repo(&rest).await {
        Some(r) => r,
        None => {
            return (
                StatusCode::NOT_FOUND,
                format!("<!DOCTYPE html><html><body style='font-family:sans-serif;padding:2rem'><h1>404</h1><p>No such repo: {rest}</p><p><a href='/'>← back</a></p></body></html>"),
            )
                .into_response()
        }
    };
    let ctx = build_detail_ctx(&st, &repo).await;
    render(&DetailT { ctx })
}

async fn blob_page(st: &Arc<AppState>, rel: &str, blob: &str) -> Response {
    // blob = "{snapshot}/{file}"; `snapshot` is the zip file name (new URLs)
    // or a 40-char commit sha (legacy URLs). `file` is root-level only.
    let Some((snapshot, file)) = blob.split_once('/') else {
        return (StatusCode::BAD_REQUEST, "bad blob url").into_response();
    };
    if file.contains('/') || file.contains("..") {
        return (StatusCode::BAD_REQUEST, "bad blob url").into_response();
    }
    let repo = match st.find_repo(rel).await {
        Some(r) => r,
        None => return (StatusCode::NOT_FOUND, "no such repo").into_response(),
    };
    let is_legacy_commit = snapshot.len() == 40 && snapshot.bytes().all(|b| b.is_ascii_hexdigit());
    // find the snapshot entry holding this zip (or this commit, for legacy URLs)
    let entry = repo
        .branch_snapshots
        .iter()
        .chain(repo.releases.iter())
        .find(|e| {
            if is_legacy_commit {
                e.sidecar.commit == snapshot
            } else {
                e.sidecar.zip.file == snapshot
            }
        });
    let Some(entry) = entry else {
        return (StatusCode::NOT_FOUND, "no such snapshot").into_response();
    };
    let zip_path = entry.dir.join(&entry.sidecar.zip.file);
    // locate the archive entry via the cached listing; only names present in
    // the listing are reachable (traversal guard), and both formats work
    let Some(idx) = st.archive_index(&zip_path).await else {
        return (StatusCode::NOT_FOUND, "no such snapshot").into_response();
    };
    let Some(archive_entry) = idx.find(file) else {
        return (StatusCode::NOT_FOUND, "no such file").into_response();
    };
    const MAX: usize = 512 * 1024;
    let bytes = match crate::files::read_archive(&zip_path, &archive_entry, MAX) {
        Some(b) => b,
        None => return (StatusCode::NOT_FOUND, "cannot read file").into_response(),
    };
    let truncated = bytes.len() >= MAX;

    let is_markdown = file.to_lowercase().ends_with(".md") || file.to_lowercase().ends_with(".markdown");
    let is_text = is_markdown || !bytes.iter().take(8192).any(|&b| b == 0);
    if !is_text {
        return (StatusCode::UNSUPPORTED_MEDIA_TYPE, "binary file").into_response();
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let content = if is_markdown {
        crate::files::markdown_to_html(&text)
    } else {
        // plain text: blob.html renders it through askama's auto-escaping
        text
    };
    let ctx = BlobCtx {
        rel: rel.to_string(),
        name: file.to_string(),
        commit: snapshot.to_string(),
        is_markdown,
        content,
        truncated,
        back_url: format!("/repos/{rel}"),
    };
    render(&BlobT { ctx })
}

#[derive(Deserialize, Default)]
struct TagEditForm {
    #[serde(default)] op: String,    // "add" | "remove"
    #[serde(default)] value: String, // tag to add/remove
}

/// POST /repos/{rel}/tags: add or remove a tag, returns the editor fragment.
async fn update_tags(
    st: &Arc<AppState>,
    rel: &str,
    form: TagEditForm,
) -> Response {
    let repo = match st.find_repo(rel).await {
        Some(r) => r,
        None => return (StatusCode::NOT_FOUND, "no such repo").into_response(),
    };
    // The manifest on disk is the source of truth; the form posts only the edit
    // to apply (no client-side tag list that could be stale).
    let manifest_path = repo.dir.join("repo.json");
    let mut manifest = match crate::types::read_json::<crate::types::RepoManifest>(&manifest_path) {
        Ok(m) => m,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}")).into_response(),
    };
    let mut tags = manifest.tags.clone();
    match form.op.as_str() {
        "add" => {
            let v = form.value.trim().to_string();
            if v.is_empty() {
                return (StatusCode::BAD_REQUEST, "empty tag").into_response();
            }
            if !tags.iter().any(|t| t.eq_ignore_ascii_case(&v)) {
                tags.push(v);
            }
        }
        "remove" => {
            let v = form.value.trim();
            tags.retain(|t| !t.eq_ignore_ascii_case(v));
        }
        "add_suggested" => {
            for t in &manifest.suggested_tags {
                if !tags.iter().any(|e| e.eq_ignore_ascii_case(t)) {
                    tags.push(t.clone());
                }
            }
        }
        _ => return (StatusCode::BAD_REQUEST, "bad op").into_response(),
    }
    tags.sort();
    tags.dedup();
    manifest.tags = tags.clone();
    if let Err(e) = crate::types::write_json(&manifest_path, &manifest) {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}")).into_response();
    }
    let _ = st.reindex().await;
    let suggested_tags: Vec<String> = manifest
        .suggested_tags
        .iter()
        .filter(|t| !tags.iter().any(|e| e.eq_ignore_ascii_case(t)))
        .cloned()
        .collect();
    let ctx = TagsCtx { rel: rel.to_string(), tags, suggested_tags };
    render(&TagsT { ctx })
}

/// POST /repos/{rel}/favorite: flip the favorite flag on the manifest and
/// return the fresh card, so htmx can swap `closest .card` in place. The
/// returned card's tag links keep the filters of the page the request came
/// from (hx-current-url / referer).
async fn toggle_favorite(
    st: &Arc<AppState>,
    rel: &str,
    form: HashMap<String, String>,
    headers: HeaderMap,
) -> Response {
    let Some(repo) = st.find_repo(rel).await else {
        return (StatusCode::NOT_FOUND, "no such repo").into_response();
    };
    // The manifest on disk is the source of truth (same as the tag editor).
    let manifest_path = repo.dir.join("repo.json");
    let mut manifest = match crate::types::read_json::<crate::types::RepoManifest>(&manifest_path) {
        Ok(m) => m,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}")).into_response(),
    };
    // The favorite control posts the target state explicitly; a missing field
    // means "mark as favorite" (the common click path carries the value).
    manifest.favorite = !form.get("on").is_some_and(|s| s == "0");
    if let Err(e) = crate::types::write_json(&manifest_path, &manifest) {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}")).into_response();
    }
    let _ = st.reindex().await;
    let (tags, q, folder) = filters_from_request(&headers);
    let Some(card) = views::card_for(st, rel, &tags, &q, &folder).await else {
        return (StatusCode::NOT_FOUND, "no such repo").into_response();
    };
    render(&RepoCardT { r: card })
}

/// POST /repos/{rel}/refresh: UI-triggered refresh with a polling element.
async fn refresh_ui(st: &Arc<AppState>, rel: &str) -> Response {
    if st.find_repo(rel).await.is_none() {
        return (StatusCode::NOT_FOUND, "no such repo").into_response();
    }
    if !st.try_lock_repo(rel).await {
        return html("<div class=\"job-status failed\">a job is already running for this repo</div>".into());
    }
    let id = crate::server::spawn_refresh_job(st.clone(), rel.to_string(), "manual-refresh", None).await;
    let ctx = JobCtx {
        id,
        message: format!("Refreshing {rel}…"),
        done: false,
        failed: false,
        view_url: String::new(),
        oob_app: String::new(),
    };
    render(&JobT { ctx })
}

async fn repo_post(
    State(st): State<Arc<AppState>>,
    AxPath(rest): AxPath<String>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    if let Some(rel) = rest.strip_suffix("/tags") {
        let edit = TagEditForm {
            op: form.get("op").cloned().unwrap_or_default(),
            value: form.get("value").cloned().unwrap_or_default(),
        };
        update_tags(&st, rel, edit).await
    } else if let Some(rel) = rest.strip_suffix("/favorite") {
        toggle_favorite(&st, rel, form, headers).await
    } else if let Some(rel) = rest.strip_suffix("/refresh") {
        refresh_ui(&st, rel).await
    } else if let Some(rel) = rest.strip_suffix("/origin") {
        let edit = OriginForm { value: form.get("value").cloned().unwrap_or_default() };
        assign_origin_ui(&st, rel, edit, headers).await
    } else if let Some(rel) = rest.strip_suffix("/metadata") {
        save_metadata_ui(&st, rel, form, false, headers).await
    } else if let Some(rel) = rest.strip_suffix("/edit") {
        save_metadata_ui(&st, rel, form, true, headers).await
    } else if let Some(rel) = rest.strip_suffix("/delete") {
        delete_repo_ui(&st, rel, form, headers).await
    } else {
        (StatusCode::NOT_FOUND, "unknown action").into_response()
    }
}

/// Parse an optional whole-number form field. Blank/missing means "leave
/// unchanged" (used by bulk edit); invalid text is an error.
fn optional_u32(
    form: &HashMap<String, String>,
    key: &str,
    label: &str,
) -> Result<Option<u32>, String> {
    match form.get(key).map(|s| s.trim()) {
        None | Some("") => Ok(None),
        Some(v) => v
            .parse::<u32>()
            .map(Some)
            .map_err(|_| format!("{label} must be a whole number")),
    }
}

/// Parse an optional retention count. `-1` means keep all; other negative
/// values are rejected so a typo cannot silently behave like "keep all".
fn optional_i64(
    form: &HashMap<String, String>,
    key: &str,
    label: &str,
) -> Result<Option<i64>, String> {
    match form.get(key).map(|s| s.trim()) {
        None | Some("") => Ok(None),
        Some(v) => match v.parse::<i64>() {
            Ok(n) if n >= -1 => Ok(Some(n)),
            _ => Err(format!("{label} must be -1 (keep all) or a non-negative count")),
        },
    }
}

/// Parse a comma-separated tag list, trimming and case-insensitively
/// deduplicating entries. Used by the single-repo edit dialog; the dedicated
/// tag editor remains the quick add/remove path.
fn parse_tags(raw: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for tag in raw.split(',') {
        let tag = tag.trim();
        if tag.is_empty() || tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
            continue;
        }
        tags.push(tag.to_string());
    }
    tags.sort();
    tags
}

/// Parse a comma-separated branch list, preserving order and deduplicating
/// exact names. The manifest helper always re-adds the default branch.
fn parse_branches(raw: &str) -> Vec<String> {
    let mut branches: Vec<String> = Vec::new();
    for branch in raw.split(',') {
        let branch = branch.trim();
        if branch.is_empty() || branch == "unknown" {
            continue;
        }
        if !branches.iter().any(|b| b == branch) {
            branches.push(branch.to_string());
        }
    }
    branches
}

/// POST /repos/{rel}/metadata or /repos/{rel}/edit (form): edit the whole
/// repo record. The edit modal uses `/edit` (and gets a page redirect); the
/// older `/metadata` endpoint keeps its fragment response for compatibility.
async fn save_metadata_ui(
    st: &Arc<AppState>,
    rel: &str,
    form: HashMap<String, String>,
    from_modal: bool,
    headers: HeaderMap,
) -> Response {
    let schedule_days = match optional_u32(&form, "schedule_days", "Update interval") {
        Ok(v) => v,
        Err(e) => return html(format!(r#"<div class="import-error">{e}</div>"#)),
    };
    let keep_branch = match optional_i64(&form, "keep_branch", "Branch snapshot retention") {
        Ok(v) => v,
        Err(e) => return html(format!(r#"<div class="import-error">{e}</div>"#)),
    };
    let keep_releases = match optional_i64(&form, "keep_releases", "Release retention") {
        Ok(v) => v,
        Err(e) => return html(format!(r#"<div class="import-error">{e}</div>"#)),
    };

    let Some(repo) = st.find_repo(rel).await else {
        return (StatusCode::NOT_FOUND, "no such repo").into_response();
    };
    if !st.try_lock_repo(rel).await {
        return html(r#"<div class="import-error">a job is running for this repo</div>"#.into());
    }

    let mut new_rel = repo.rel.clone();
    let mut origin_changed = false;

    // origin: assign (and maybe relocate) if provided and different
    let new_origin = form.get("origin").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if new_origin.as_deref() != repo.manifest.origin.as_deref() && new_origin.is_some() {
        origin_changed = true;
        match crate::server::assign_origin(st, &repo, new_origin.as_deref().unwrap_or_default()).await {
            Ok(nr) => new_rel = nr,
            Err(e) => {
                st.unlock_repo(rel).await;
                return html(format!(r#"<div class="import-error">{}</div>"#, e.1));
            }
        }
    }

    // folder move (applies after origin relocation, so both compose)
    let desired_folder = form
        .get("folder")
        .map(|s| s.trim().trim_matches('/').to_string())
        .unwrap_or_default();
    if let Some(moved) = st.find_repo(&new_rel).await {
        match crate::server::move_repo_to_folder(st, &moved, &desired_folder).await {
            Ok(nr) => new_rel = nr,
            Err(e) => {
                st.unlock_repo(rel).await;
                return html(format!(r#"<div class="import-error">{e}</div>"#));
            }
        }
    }

    // plain metadata fields
    let manifest_path = if new_rel != repo.rel {
        st.root().await.join(&new_rel).join("repo.json")
    } else {
        repo.dir.join("repo.json")
    };
    if let Ok(mut manifest) = crate::types::read_json::<crate::types::RepoManifest>(&manifest_path) {
        if let Some(name) = form.get("name").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            manifest.name = name;
        }
        if let Some(nickname) = form.get("display_name") {
            manifest.display_name = Some(nickname.trim().to_string()).filter(|s| !s.is_empty());
        }
        manifest.description = form.get("description").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        manifest.notes = form.get("notes").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if let Some(raw) = form.get("tags") {
            manifest.tags = parse_tags(raw);
        }
        if let Some(raw) = form.get("branches") {
            manifest.branches = parse_branches(raw);
        }
        if let Some(days) = schedule_days {
            manifest.schedule.interval_days = days;
        }
        if let Some(keep) = keep_branch {
            manifest.retention.keep_branch_snapshots = Some(keep);
        }
        if let Some(keep) = keep_releases {
            manifest.retention.keep_releases = Some(keep);
        }
        // color radio always submits (empty = no color, __keep = bulk leave alone);
        // a missing field leaves it alone
        if let Some(c) = form.get("color").map(|s| s.trim()).filter(|s| *s != "__keep") {
            manifest.color = Some(c.to_string()).filter(|s| !s.is_empty());
        }
        if let Err(e) = crate::types::write_json(&manifest_path, &manifest) {
            st.unlock_repo(rel).await;
            return html(format!(r#"<div class="import-error">cannot save manifest: {e:#}</div>"#));
        }
    }

    st.reindex().await.ok();
    st.unlock_repo(rel).await;

    // refresh the whole page content when the repo moved (URL changed)
    let moved = new_rel != repo.rel;
    let oob = oob_app_refresh(st, &headers).await;
    let msg = if origin_changed {
        format!(r#"&#10003; Metadata saved: origin set, repo is now <a href="/repos/{new_rel}">{new_rel}</a><br><span class="dim">Hit Force Refresh to clone it</span>"#)
    } else if moved {
        format!(r#"&#10003; Metadata saved: moved to <a href="/repos/{new_rel}">{new_rel}</a>"#)
    } else {
        "&#10003; Metadata saved".to_string()
    };
    let close = if from_modal {
        oob_close_modal("repo-edit-modal")
    } else {
        String::new()
    };
    let mut resp = html(format!(
        r#"<div class="job-status ok">{msg}</div>{oob}{close}"#
    ));
    if from_modal {
        if let Ok(location) = axum::http::HeaderValue::from_str(&format!("/repos/{new_rel}")) {
            resp.headers_mut().insert("HX-Redirect", location);
        }
    }
    resp
}

/// GET /repos/{rel}/edit: the shared edit dialog in single-repo mode.
async fn edit_repo_modal(st: &Arc<AppState>, rel: &str) -> Response {
    let Some(repo) = st.find_repo(rel).await else {
        return (StatusCode::NOT_FOUND, "no such repo").into_response();
    };
    let ctx = views::build_repo_edit_ctx(st, &repo).await;
    render(&RepoEditT { ctx })
}

/// POST /repos/{rel}/origin (form): assign an origin to a repo (promotes
/// _unknown/ entries to their owner-repo folder and self-heals on refresh).
#[derive(Deserialize, Default)]
struct OriginForm {
    #[serde(default)] value: String, // origin URL
}

async fn assign_origin_ui(st: &Arc<AppState>, rel: &str, form: OriginForm, headers: HeaderMap) -> Response {
    let origin = form.value.trim().to_string();
    if origin.is_empty() {
        return html(r#"<div class="import-error">origin URL is required</div>"#.into());
    }
    let Some(repo) = st.find_repo(rel).await else {
        return (StatusCode::NOT_FOUND, "no such repo").into_response();
    };
    if !st.try_lock_repo(rel).await {
        return html(r#"<div class="import-error">a job is running for this repo</div>"#.into());
    }
    let result = crate::server::assign_origin(st, &repo, &origin).await;
    st.unlock_repo(rel).await;
    match result {
        Ok(new_rel) => {
            let oob = oob_app_refresh(st, &headers).await;
            html(format!(
                r#"<div class="job-status ok">✓ Origin saved: repo is now <a href="/repos/{new_rel}">{new_rel}</a><br><span class="dim">Hit ⟳ Force Refresh to clone it</span></div>{oob}"#
            ))
        }
        Err(e) => html(format!(r#"<div class="import-error">{}</div>"#, e.1)),
    }
}

/// GET /repos/{rel}/delete: a centered modal that forces the user to type
/// the repository name before the (red) delete button unlocks.
async fn delete_confirm_ui(st: &Arc<AppState>, rel: &str) -> Response {
    let Some(repo) = st.find_repo(rel).await else {
        return (StatusCode::NOT_FOUND, "no such repo").into_response();
    };
    let name = if repo.manifest.name.trim().is_empty() {
        repo.rel.clone()
    } else {
        repo.manifest.name.clone()
    };
    let rel_e = html_escape(&repo.rel);
    let name_e = html_escape(&name);
    html(format!(
        r##"<div class="modal-backdrop" id="delete-modal" onclick="if(event.target===this)this.remove()">
  <div class="modal" role="dialog" aria-modal="true" aria-labelledby="delete-title">
    <h2 id="delete-title">Delete repository</h2>
    <p>Are you sure you want to delete <b>{name_e}</b>?</p>
    <p class="danger-text" style="margin:0.2rem 0 0.7rem">This is irreversible.</p>
    <form hx-post="/repos/{rel_e}/delete" hx-target="#toast" hx-swap="innerHTML" data-confirm="{name_e}" hx-indicator="find .spinner"
          hx-on::after-request="if(event.detail.xhr.getResponseHeader('X-Delete-OK')) document.getElementById('delete-modal').remove()">
      <label class="dim" for="delete-confirm">Type <b>{name_e}</b> to confirm</label>
      <input type="text" id="delete-confirm" name="confirm" autocomplete="off" autofocus
             oninput="this.form.querySelector('button[type=submit]').disabled = this.value.trim() !== this.form.dataset.confirm">
      <label style="display:block;margin:0.5rem 0"><input type="checkbox" name="files" value="1"> Permanently delete the archive files</label>
      <div class="modal-actions">
        <button type="button" class="dim-btn" onclick="document.getElementById('delete-modal').remove()">Cancel</button>
        <button type="submit" class="refresh-btn danger" disabled><span class="spinner htmx-indicator"></span>Delete</button>
      </div>
    </form>
  </div>
</div>"##
    ))
}

/// POST /repos/{rel}/delete: unregister (and optionally remove files), then
/// send the browser back to the index. Requires the typed name to match.
async fn delete_repo_ui(st: &Arc<AppState>, rel: &str, form: HashMap<String, String>, headers: HeaderMap) -> Response {
    let Some(repo) = st.find_repo(rel).await else {
        return (StatusCode::NOT_FOUND, "no such repo").into_response();
    };
    let expected = if repo.manifest.name.trim().is_empty() {
        repo.rel.clone()
    } else {
        repo.manifest.name.clone()
    };
    let typed = form.get("confirm").map(|s| s.trim().to_string()).unwrap_or_default();
    if typed != expected.trim() {
        // 200 so the toast swaps in; no X-Delete-OK, so the modal stays open.
        return html(r#"<div class="job-status failed">Type the repository name exactly to confirm deletion.</div>"#.into());
    }
    let delete_files = form
        .get("files")
        .map(|v| v == "1" || v == "on" || v == "true")
        .unwrap_or(false);
    match crate::server::delete_repo(st, &repo, delete_files).await {
        Ok(()) => {
            let msg = if delete_files {
                "Deleted repository and its files"
            } else {
                "Removed repository from the index (files kept)"
            };
            let mut resp = html(format!(
                r#"<div class="job-status ok">{msg}</div>{}"#,
                oob_app_refresh(st, &headers).await
            ));
            resp.headers_mut()
                .insert("HX-Redirect", axum::http::HeaderValue::from_static("/"));
            resp.headers_mut()
                .insert("X-Delete-OK", axum::http::HeaderValue::from_static("1"));
            resp
        }
        Err(e) => html(format!(r#"<div class="import-error">{}</div>"#, e.1)),
    }
}

// page_url re-exported for template use? (templates reference prebuilt URLs)
#[allow(unused)]
fn _keep_page_url(tags: &[String], q: &str, folder: &str) -> String {
    page_url(tags, q, folder)
}
// ---------- folders (sidebar tree management) ----------

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// GET /folders/options: <option> list for the topbar's folder datalist
/// (the topbar has no template context, so it fetches its folder list itself).
async fn folders_options(State(st): State<Arc<AppState>>) -> Response {
    html(folder_options_html(&st).await)
}

/// The `<option>` markup for every folder path the index knows.
async fn folder_options_html(st: &Arc<AppState>) -> String {
    let paths = { let index = st.index.read().await; views::all_folder_paths(&index) };
    paths
        .iter()
        .map(|p| format!("<option value=\"{}\"></option>", html_escape(p)))
        .collect()
}

#[derive(Deserialize, Default)]
struct MoveForm {
    #[serde(default)] rel: String,
    #[serde(default)] folder: String,
}

/// POST /repos/move: drag-and-drop target. Moves a repo into a folder and
/// answers with an out-of-bounds #app refresh; errors land in #toast.
async fn repo_move(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<MoveForm>,
) -> Response {
    let err = |msg: String| html(format!(r#"<div class="import-error">{}</div>"#, html_escape(&msg)));
    let rel = form.rel.trim().trim_matches('/').to_string();
    let Some(repo) = st.find_repo(&rel).await else {
        return err(format!("no such repo: {rel}"));
    };
    if !st.try_lock_repo(&rel).await {
        return err(format!("a job is running for {rel}; try again when it finishes"));
    }
    let result = crate::server::move_repo_to_folder(&st, &repo, &form.folder).await;
    st.unlock_repo(&rel).await;
    match result {
        Ok(_) => {
            st.reindex().await.ok();
            html(format!("{}{}", oob_toast("Repository moved"), oob_app_refresh(&st, &headers).await))
        }
        Err(e) => err(e),
    }
}

// ---------- bulk operations ----------

#[derive(Deserialize, Default)]
struct BulkForm {
    #[serde(default)]
    action: String,
    /// JSON array of repo rel paths, built by the selection JS.
    #[serde(default)]
    repos: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    files: String,
}

fn bulk_toast(ok: bool, msg: &str) -> Response {
    let cls = if ok { "ok" } else { "failed" };
    html(format!(
        r#"<div class="job-status {cls}">{}</div>"#,
        html_escape(msg)
    ))
}

/// A success toast plus an out-of-bounds refresh of the grid (which also
/// resets the selection UI) and a close for the bulk modal, if one is open.
async fn bulk_done(st: &Arc<AppState>, msg: String, headers: &HeaderMap) -> Response {
    html(format!(
        r#"<div class="job-status ok">{}</div>{}{}"#,
        html_escape(&msg),
        oob_close_modal("bulk-modal"),
        oob_app_refresh(st, headers).await
    ))
}

fn skip_note(skipped: usize) -> String {
    if skipped == 0 {
        String::new()
    } else {
        format!(" ({skipped} skipped: missing or busy)")
    }
}

/// POST /repos/bulk: apply one action to the repositories selected in the UI.
async fn bulk_action(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<BulkForm>,
) -> Response {
    let rels: Vec<String> = serde_json::from_str::<Vec<String>>(&form.repos)
        .unwrap_or_default()
        .into_iter()
        .map(|r| r.trim().trim_matches('/').to_string())
        .filter(|r| !r.is_empty())
        .collect();
    if rels.is_empty() {
        return bulk_toast(false, "Select at least one repository");
    }
    match form.action.as_str() {
        "refresh" => bulk_refresh(&st, rels, &headers).await,
        "tag_add" => bulk_tag(&st, &rels, &form.tag, true, &headers).await,
        "tag_remove" => bulk_tag(&st, &rels, &form.tag, false, &headers).await,
        "move" => bulk_move(&st, &rels, &form.folder, &headers).await,
        "delete" => bulk_delete(&st, &rels, form.files == "1", &headers).await,
        _ => bulk_toast(false, "Unknown bulk action"),
    }
}

/// GET /repos/bulk/tag: a modal to add or remove one tag on the selection.
async fn bulk_tag_modal() -> Response {
    html(
        r##"<div class="modal-backdrop" id="bulk-modal" onclick="if(event.target===this)this.remove()">
  <div class="modal" role="dialog" aria-modal="true" aria-labelledby="bulk-tag-title">
    <h2 id="bulk-tag-title">Edit tags</h2>
    <p class="dim">Applied to the selected repositories.</p>
    <label for="bulk-tag-input">Tag</label>
    <input id="bulk-tag-input" type="text" autocomplete="off" placeholder="e.g. cli" autofocus>
    <div class="modal-actions">
      <button type="button" class="dim-btn" onclick="document.getElementById('bulk-modal').remove()">Cancel</button>
      <button type="button" class="dim-btn" hx-post="/repos/bulk" hx-target="#toast" hx-swap="innerHTML"
              hx-include="#bulk-tag-input"
              hx-vals='js:{action:"tag_remove", repos: JSON.stringify(selectedRepos())}'>Remove</button>
      <button type="button" class="refresh-btn" hx-post="/repos/bulk" hx-target="#toast" hx-swap="innerHTML"
              hx-include="#bulk-tag-input"
              hx-vals='js:{action:"tag_add", repos: JSON.stringify(selectedRepos())}'><span class="spinner htmx-indicator"></span>Add</button>
    </div>
  </div>
</div>"##
            .to_string(),
    )
}

/// GET /repos/bulk/move: a modal to move the selection into a folder.
async fn bulk_move_modal() -> Response {
    html(
        r##"<div class="modal-backdrop" id="bulk-modal" onclick="if(event.target===this)this.remove()">
  <div class="modal" role="dialog" aria-modal="true" aria-labelledby="bulk-move-title">
    <h2 id="bulk-move-title">Move to folder</h2>
    <p class="dim">Moves the selected repositories. Leave empty for the archive root.</p>
    <label for="bulk-move-folder">Folder</label>
    <input id="bulk-move-folder" type="text" list="bulk-move-list" autocomplete="off" placeholder="e.g. tools/rust" autofocus>
    <datalist id="bulk-move-list" hx-get="/folders/options" hx-trigger="load" hx-target="this" hx-swap="innerHTML"></datalist>
    <div class="modal-actions">
      <button type="button" class="dim-btn" onclick="document.getElementById('bulk-modal').remove()">Cancel</button>
      <button type="button" class="refresh-btn" hx-post="/repos/bulk" hx-target="#toast" hx-swap="innerHTML"
              hx-include="#bulk-move-folder"
              hx-vals='js:{action:"move", repos: JSON.stringify(selectedRepos())}'><span class="spinner htmx-indicator"></span>Move</button>
    </div>
  </div>
</div>"##
            .to_string(),
    )
}

/// GET /repos/bulk/edit: shared edit dialog for the current selection.
async fn bulk_edit_modal(State(st): State<Arc<AppState>>) -> Response {
    let ctx = views::build_bulk_edit_ctx(&st).await;
    render(&RepoEditT { ctx })
}

/// POST /repos/bulk/edit: apply shared scheduling, retention and color fields
/// to every selected repo. Blank fields leave that value unchanged.
async fn bulk_edit_save(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let rels: Vec<String> = serde_json::from_str::<Vec<String>>(
        form.get("repos").map(String::as_str).unwrap_or("[]"),
    )
    .unwrap_or_default()
    .into_iter()
    .map(|r| r.trim().trim_matches('/').to_string())
    .filter(|r| !r.is_empty())
    .collect();
    if rels.is_empty() {
        return bulk_toast(false, "Select at least one repository");
    }

    let schedule_days = match optional_u32(&form, "schedule_days", "Update interval") {
        Ok(v) => v,
        Err(e) => return bulk_toast(false, &e),
    };
    let keep_branch = match optional_i64(&form, "keep_branch", "Branch snapshot retention") {
        Ok(v) => v,
        Err(e) => return bulk_toast(false, &e),
    };
    let keep_releases = match optional_i64(&form, "keep_releases", "Release retention") {
        Ok(v) => v,
        Err(e) => return bulk_toast(false, &e),
    };
    let color = form
        .get("color")
        .map(|s| s.trim())
        .filter(|s| *s != "__keep")
        .map(str::to_string);

    if schedule_days.is_none()
        && keep_branch.is_none()
        && keep_releases.is_none()
        && color.is_none()
    {
        return bulk_toast(false, "Choose at least one field to change");
    }

    let mut changed = 0usize;
    let mut skipped = 0usize;
    for rel in &rels {
        let Some(repo) = st.find_repo(rel).await else {
            skipped += 1;
            continue;
        };
        if !st.try_lock_repo(rel).await {
            skipped += 1;
            continue;
        }
        let path = repo.dir.join("repo.json");
        let result = match crate::types::read_json::<crate::types::RepoManifest>(&path) {
            Ok(mut manifest) => {
                let before = serde_json::to_string(&manifest).unwrap_or_default();
                if let Some(days) = schedule_days {
                    manifest.schedule.interval_days = days;
                }
                if let Some(keep) = keep_branch {
                    manifest.retention.keep_branch_snapshots = Some(keep);
                }
                if let Some(keep) = keep_releases {
                    manifest.retention.keep_releases = Some(keep);
                }
                if let Some(c) = &color {
                    manifest.color = Some(c.clone()).filter(|s| !s.is_empty());
                }
                let after = serde_json::to_string(&manifest).unwrap_or_default();
                if before == after {
                    Ok(false)
                } else {
                    crate::types::write_json(&path, &manifest).map(|_| true).map_err(|_| ())
                }
            }
            Err(_) => Err(()),
        };
        st.unlock_repo(rel).await;
        match result {
            Ok(true) => changed += 1,
            Ok(false) => {}
            Err(()) => skipped += 1,
        }
    }
    st.reindex().await.ok();
    tracing::info!(changed, skipped, "bulk edit applied");
    edit_done(
        &st,
        format!("Updated {changed} repositories{}", skip_note(skipped)),
        &headers,
    )
    .await
}

/// Success toast + close the shared edit modal + refresh the grid.
async fn edit_done(st: &Arc<AppState>, msg: String, headers: &HeaderMap) -> Response {
    html(format!(
        r#"<div class="job-status ok">{}</div>{}{}"#,
        html_escape(&msg),
        oob_close_modal("repo-edit-modal"),
        oob_app_refresh(st, headers).await
    ))
}

/// Queue a refresh for each selected repo. A coordinator task takes permits
/// from the shared semaphore, so a bulk refresh honours `max_concurrent`
/// instead of starting every clone at once.
async fn bulk_refresh(st: &Arc<AppState>, rels: Vec<String>, headers: &HeaderMap) -> Response {
    let total = rels.len();
    let st2 = st.clone();
    tokio::spawn(async move {
        for rel in rels {
            if !st2.try_lock_repo(&rel).await {
                continue;
            }
            let permit = st2.refresh_sem.clone().acquire_owned().await.ok();
            crate::server::spawn_refresh_job(st2.clone(), rel, "manual-refresh", permit).await;
        }
    });
    tracing::info!(count = total, "bulk refresh queued");
    bulk_done(st, format!("Refresh queued for {total} repositories"), headers).await
}

/// Add or remove one tag in a repo manifest. `Ok(true)` when the file changed.
async fn edit_tags(st: &Arc<AppState>, rel: &str, tag: &str, add: bool) -> Result<bool, ()> {
    let Some(repo) = st.find_repo(rel).await else {
        return Err(());
    };
    let path = repo.dir.join("repo.json");
    let Ok(mut manifest) = crate::types::read_json::<crate::types::RepoManifest>(&path) else {
        return Err(());
    };
    let before = manifest.tags.clone();
    if add {
        if !manifest.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
            manifest.tags.push(tag.to_string());
        }
    } else {
        manifest.tags.retain(|t| !t.eq_ignore_ascii_case(tag));
    }
    manifest.tags.sort();
    manifest.tags.dedup();
    if manifest.tags == before {
        return Ok(false);
    }
    crate::types::write_json(&path, &manifest).map_err(|_| ())?;
    Ok(true)
}

async fn bulk_tag(st: &Arc<AppState>, rels: &[String], tag: &str, add: bool, headers: &HeaderMap) -> Response {
    let tag = tag.trim();
    if tag.is_empty() {
        return bulk_toast(false, "Enter a tag first");
    }
    let mut changed = 0usize;
    let mut skipped = 0usize;
    for rel in rels {
        if !st.try_lock_repo(rel).await {
            skipped += 1;
            continue;
        }
        let result = edit_tags(st, rel, tag, add).await;
        st.unlock_repo(rel).await;
        match result {
            Ok(true) => changed += 1,
            Ok(false) => {}
            Err(()) => skipped += 1,
        }
    }
    st.reindex().await.ok();
    let verb = if add { "added to" } else { "removed from" };
    tracing::info!(tag, add, changed, skipped, "bulk tag applied");
    bulk_done(st, format!("Tag '{tag}' {verb} {changed} repositories{}", skip_note(skipped)), headers).await
}

async fn bulk_move(st: &Arc<AppState>, rels: &[String], folder: &str, headers: &HeaderMap) -> Response {
    let folder = folder.trim().trim_matches('/').to_string();
    let mut moved = 0usize;
    let mut skipped = 0usize;
    for rel in rels {
        let Some(repo) = st.find_repo(rel).await else {
            skipped += 1;
            continue;
        };
        if !st.try_lock_repo(rel).await {
            skipped += 1;
            continue;
        }
        let result = crate::server::move_repo_to_folder(st, &repo, &folder).await;
        st.unlock_repo(rel).await;
        match result {
            Ok(_) => moved += 1,
            Err(_) => skipped += 1,
        }
    }
    st.reindex().await.ok();
    let dest = if folder.is_empty() { "the root".to_string() } else { format!("/{folder}") };
    tracing::info!(folder = %folder, moved, skipped, "bulk move done");
    bulk_done(st, format!("Moved {moved} repositories to {dest}{}", skip_note(skipped)), headers).await
}

async fn bulk_delete(st: &Arc<AppState>, rels: &[String], delete_files: bool, headers: &HeaderMap) -> Response {
    let mut deleted = 0usize;
    let mut skipped = 0usize;
    for rel in rels {
        let Some(repo) = st.find_repo(rel).await else {
            skipped += 1;
            continue;
        };
        if !st.try_lock_repo(rel).await {
            skipped += 1;
            continue;
        }
        // Remove the files here and reindex once for the whole batch, instead
        // of rebuilding the index for every repo.
        let result = crate::server::unregister_repo(&repo, delete_files).await;
        st.unlock_repo(rel).await;
        match result {
            Ok(()) => deleted += 1,
            Err(_) => skipped += 1,
        }
    }
    st.reindex().await.ok();
    let kept = if delete_files { "with their files" } else { "(files kept)" };
    tracing::info!(deleted, skipped, delete_files, "bulk delete done");
    bulk_done(st, format!("Removed {deleted} repositories {kept}{}", skip_note(skipped)), headers).await
}

/// GET /folders/new: the create form (parent dropdown from the index).
/// `?parent=…` preselects the folder that is currently open in the sidebar.
async fn folders_new(
    State(st): State<Arc<AppState>>,
    Query(map): Query<HashMap<String, String>>,
) -> Response {
    let requested = map.get("parent").cloned().unwrap_or_default();
    let ctx = {
        let index = st.index.read().await;
        let requested = requested.trim().trim_matches('/').to_string();
        let parent = if !requested.is_empty() && views::valid_folder_path(&requested, &index) {
            requested
        } else {
            String::new()
        };
        let parents = views::all_folder_paths(&index)
            .into_iter()
            .map(|path| views::FolderParentOption { selected: path == parent, path })
            .collect();
        FolderFormCtx {
            mode: "new".into(),
            rel: String::new(),
            update_url: "/folders/create".into(),
            name: String::new(),
            parent,
            parents,
            icon: String::new(),
            count: 0,
        }
    };
    render(&FolderFormT { ctx })
}

/// GET /folders/close: empty response; the cancel button clears the slot.
async fn folders_close() -> Response {
    html(String::new())
}

/// GET /folders/edit?rel=…: the edit form for an existing folder.
async fn folders_edit_form(
    State(st): State<Arc<AppState>>,
    Query(map): Query<HashMap<String, String>>,
) -> Response {
    let rel = map.get("rel").cloned().unwrap_or_default();
    let ctx = {
        let index = st.index.read().await;
        let is_known = views::valid_folder_path(&rel, &index);
        let icon = index
            .folders
            .iter()
            .find(|f| f.rel == rel)
            .and_then(|f| f.manifest.icon.clone())
            .unwrap_or_default();
        let count = index
            .repos
            .iter()
            .filter(|r| r.rel.starts_with(&format!("{rel}/")))
            .count();
        (is_known, icon, count)
    };
    if !ctx.0 {
        return html("<div class=\"import-error\">no such folder</div>".into());
    }
    let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
    render(&FolderFormT {
        ctx: FolderFormCtx {
            mode: "edit".into(),
            rel: rel.clone(),
            update_url: "/folders/update".into(),
            name,
            parent: String::new(),
            parents: Vec::new(),
            icon: ctx.1,
            count: ctx.2,
        },
    })
}

#[derive(Deserialize, Default)]
struct FolderCreateForm {
    #[serde(default)] parent: String,
    #[serde(default)] name: String,
    #[serde(default)] icon: String,
}

/// POST /folders/create: mkdir + folder.json, then refresh the sidebar via OOB.
async fn folders_create(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<FolderCreateForm>,
) -> Response {
    let err = |msg: String| html(format!(r#"<div class="import-error">{msg}</div>"#));
    let name = form.name.trim().to_string();
    let parent = form.parent.trim().trim_matches('/').to_string();
    if !crate::server::valid_folder_name(&name) {
        return err("invalid folder name (no slashes, not hidden, not _unknown)".into());
    }
    if !parent.is_empty() {
        let ok = { let index = st.index.read().await; views::valid_folder_path(&parent, &index) };
        if !ok {
            return err(format!("unknown parent folder: {parent}"));
        }
    }
    let rel = if parent.is_empty() { name.clone() } else { format!("{parent}/{name}") };
    let root = st.root().await;
    let dir = root.join(&rel);
    // Adopt a directory that already exists without a manifest (an empty folder
    // left behind by a move, for example) instead of refusing to create it.
    if dir.join("folder.json").exists() {
        return err(format!("{rel} already exists"));
    }
    if dir.join("repo.json").exists() {
        return err(format!("{rel} is a repository, not a folder"));
    }
    if let Err(e) = tokio::fs::create_dir_all(&dir).await {
        return err(format!("cannot create folder: {e}"));
    }
    // A parent that existed only implicitly becomes explicit along with it.
    if !parent.is_empty() {
        if let Err(e) = crate::archiver::ensure_folder_manifests(&root, &parent) {
            return err(format!("cannot create folder: {e:#}"));
        }
    }
    let icon = icon_first_char(form.icon.trim());
    let manifest = crate::types::FolderManifest { icon: Some(icon).filter(|s| !s.is_empty()) };
    if let Err(e) = crate::types::write_json(&dir.join("folder.json"), &manifest) {
        return err(format!("cannot write folder.json: {e}"));
    }
    st.reindex().await.ok();
    html(format!(
        "{}{}{}",
        oob_close_modal("folder-modal"),
        oob_toast("Folder created"),
        oob_app_refresh(&st, &headers).await
    ))
}

#[derive(Deserialize, Default)]
struct FolderUpdateForm {
    #[serde(default)] rel: String,
    #[serde(default)] op: String,
    #[serde(default)] name: String,
    #[serde(default)] icon: String,
}

/// POST /folders/update: rename, set icon, or delete (only when empty).
async fn folders_update(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<FolderUpdateForm>,
) -> Response {
    let err = |msg: String| html(format!(r#"<div class="import-error">{msg}</div>"#));
    let rel = form.rel.trim().trim_matches('/').to_string();
    let root = st.root().await;
    let dir = root.join(&rel);

    let (is_known, count) = {
        let index = st.index.read().await;
        let known = views::valid_folder_path(&rel, &index);
        let count = index.repos.iter().filter(|r| r.rel.starts_with(&format!("{rel}/"))).count();
        (known, count)
    };
    if !is_known {
        return err(format!("no such folder: {rel}"));
    }

    if form.op == "delete" {
        if count > 0 {
            return err(format!("folder holds {count} repos; move them out first"));
        }
        if let Err(e) = tokio::fs::remove_dir_all(&dir).await {
            return err(format!("cannot delete folder: {e}"));
        }
        st.reindex().await.ok();
        return html(format!(
            "{}{}{}",
            oob_close_modal("folder-modal"),
            oob_toast("Folder deleted"),
            oob_app_refresh(&st, &headers).await
        ));
    }

    // save: rename when the name changed
    let name = form.name.trim().to_string();
    if !crate::server::valid_folder_name(&name) {
        return err("invalid folder name (no slashes, not hidden, not _unknown)".into());
    }
    let parent = rel.rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default();
    let new_rel = if parent.is_empty() { name.clone() } else { format!("{parent}/{name}") };
    if new_rel != rel {
        let new_dir = root.join(&new_rel);
        if new_dir.exists() {
            return err(format!("{new_rel} already exists"));
        }
        if let Err(e) = tokio::fs::rename(&dir, &new_dir).await {
            return err(format!("cannot rename folder: {e}"));
        }
    }
    let dir = root.join(&new_rel);
    let icon = icon_first_char(form.icon.trim());
    let manifest = crate::types::FolderManifest { icon: Some(icon).filter(|s| !s.is_empty()) };
    if let Err(e) = crate::types::write_json(&dir.join("folder.json"), &manifest) {
        return err(format!("cannot write folder.json: {e}"));
    }
    st.reindex().await.ok();
    html(format!(
        "{}{}{}",
        oob_close_modal("folder-modal"),
        oob_toast("Folder saved"),
        oob_app_refresh(&st, &headers).await
    ))
}

// ---------- settings ----------

async fn settings_page(State(st): State<Arc<AppState>>) -> Response {
    let cfg = st.cfg().await;
    let outdated = st.outdated_count().await;
    render(&views::SettingsT { ctx: views::settings_ctx_from(&cfg, false, outdated) })
}

/// POST /settings/migrate: run on-disk schema migrations as a background job.
async fn settings_migrate(State(st): State<Arc<AppState>>) -> Response {
    let id = crate::server::spawn_migrate_job(&st).await;
    let ctx = views::JobCtx {
        id,
        message: "Migrating archive".to_string(),
        done: false,
        failed: false,
        view_url: String::new(),
        oob_app: String::new(),
    };
    render(&views::JobT { ctx })
}

/// GET /stats: totals + a 7-day chart + recent days, no collector required.
async fn stats_page(State(st): State<Arc<AppState>>) -> Response {
    let (m, t) = st.stats_snapshot().await;
    let cfg = st.cfg().await;
    render(&views::StatsT { ctx: views::stats_ctx_from(&m, &t, &cfg) })
}

/// POST /settings/verify: kick off a full archive verify as a background job.
async fn settings_verify(State(st): State<Arc<AppState>>) -> Response {
    let id = crate::server::spawn_verify_job(&st).await;
    render(&views::VerifyT { ctx: views::verify_ctx_running(id) })
}

/// GET /settings/verify/{id}: polling fragment (progress, then the report).
async fn settings_verify_status(
    State(st): State<Arc<AppState>>,
    AxPath(id): AxPath<u64>,
) -> Response {
    render(&views::VerifyT { ctx: views::verify_ctx_from(&st, id).await })
}

#[derive(Default)]
struct SettingsForm(HashMap<String, String>);

fn num<T: std::str::FromStr>(f: &SettingsForm, key: &str, default: T) -> T {
    f.0.get(key).and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// POST /settings: update the live config and persist it to the config file.
async fn settings_save(
    State(st): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let f = SettingsForm(form);
    let mut cfg = st.cfg().await;

    cfg.retention.keep_branch_snapshots = num(&f, "keep_branch", cfg.retention.keep_branch_snapshots);
    cfg.retention.keep_releases = num(&f, "keep_releases", cfg.retention.keep_releases);
    cfg.scheduler.enabled = f.0.get("sched_enabled").map(|v| v == "1").unwrap_or(false);
    cfg.scheduler.default_interval_days = num(&f, "interval_days", cfg.scheduler.default_interval_days).max(1);
    cfg.scheduler.poll_every_secs = num(&f, "poll_every", cfg.scheduler.poll_every_secs).max(60);
    cfg.scheduler.dead_after_days = num(&f, "dead_after", cfg.scheduler.dead_after_days);
    cfg.verify.enabled = f.0.get("verify_enabled").map(|v| v == "1").unwrap_or(false);
    cfg.verify.interval_days = num(&f, "verify_interval_days", cfg.verify.interval_days).max(1);
    cfg.llm.enabled = f.0.get("llm_enabled").map(|v| v == "1").unwrap_or(false);
    if let Some(url) = f.0.get("llm_url") {
        if !url.trim().is_empty() {
            cfg.llm.url = url.trim().to_string();
        }
    }
    cfg.llm.model = f.0.get("llm_model").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    cfg.llm.batch_size = num(&f, "llm_batch", cfg.llm.batch_size).max(1);
    cfg.llm.disable_thinking = f.0.get("disable_thinking").map(|v| v == "1").unwrap_or(false);
    cfg.otel.enabled = f.0.get("otel_enabled").map(|v| v == "1").unwrap_or(false);
    if let Some(ep) = f.0.get("otel_endpoint") {
        if !ep.trim().is_empty() {
            cfg.otel.endpoint = ep.trim().to_string();
        }
    }
    if let Some(sn) = f.0.get("otel_service") {
        if !sn.trim().is_empty() {
            cfg.otel.service_name = sn.trim().to_string();
        }
    }
    cfg.otel.interval_secs = num(&f, "otel_interval", cfg.otel.interval_secs).max(10);

    // release binaries: checkboxes for the common platforms + a free-text field.
    // Canonicalize so "win64" is stored as "windows-x64" and duplicates merge.
    let mut platforms: Vec<String> = Vec::new();
    if f.0.get("release_all").map(|v| v == "1").unwrap_or(false) {
        platforms.push("all".to_string());
    }
    for choice in crate::platform::CHOICES {
        if f.0.get(&format!("plat_{}", choice.slug)).map(|v| v == "1").unwrap_or(false) {
            platforms.push(choice.slug.to_string());
        }
    }
    if let Some(extra) = f.0.get("release_platforms_extra") {
        for token in extra.split([',', ' ', ';', '\n', '\t']).filter(|t| !t.trim().is_empty()) {
            if let Some(c) = crate::platform::canonical(token) {
                platforms.push(c);
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    platforms.retain(|p| seen.insert(p.clone()));
    cfg.releases.platforms = platforms;
    cfg.releases.max_asset_mb = num(&f, "release_max_asset_mb", cfg.releases.max_asset_mb);
    cfg.tags.take_suggested = f.0.get("take_suggested_tags").map(|v| v == "1").unwrap_or(false);
    cfg.tags.folders = f.0.get("tags_folders").map(|v| v == "1").unwrap_or(false);
    cfg.icons.enabled = Some(f.0.get("fetch_icons").map(|v| v == "1").unwrap_or(false));
    cfg.ui.color = f.0.get("color_mode").map(|v| v == "1").unwrap_or(false);
    cfg.notifications.webhook_url = f
        .0
        .get("webhook_url")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    cfg.notifications.keep_days = num(&f, "notif_keep_days", cfg.notifications.keep_days);
    cfg.scheduler.run_on_add = f.0.get("run_on_add").map(|v| v == "1").unwrap_or(false);
    cfg.scheduler.max_concurrent = num(&f, "max_concurrent", cfg.scheduler.max_concurrent).max(1);
    cfg.llm.max_tags = num(&f, "llm_max_tags", cfg.llm.max_tags).max(1);
    cfg.llm.request_timeout_secs = num(&f, "llm_timeout", cfg.llm.request_timeout_secs).max(1);
    cfg.otel.logs = f.0.get("otel_logs").map(|v| v == "1").unwrap_or(false);
    cfg.otel.metrics = f.0.get("otel_metrics").map(|v| v == "1").unwrap_or(false);
    cfg.otel.traces = f.0.get("otel_traces").map(|v| v == "1").unwrap_or(false);
    cfg.remote.enabled = f.0.get("remote_enabled").map(|v| v == "1").unwrap_or(false);
    cfg.remote.min_interval_ms = num(&f, "remote_min_interval", cfg.remote.min_interval_ms);
    cfg.remote.jitter_ms = num(&f, "remote_jitter", cfg.remote.jitter_ms);
    cfg.remote.respect_rate_limits = f.0.get("remote_respect").map(|v| v == "1").unwrap_or(false);
    cfg.remote.max_wait_secs = num(&f, "remote_max_wait", cfg.remote.max_wait_secs);
    cfg.remote.max_cooldown_secs = num(&f, "remote_max_cooldown", cfg.remote.max_cooldown_secs);
    cfg.cache.conditional = f.0.get("cache_conditional").map(|v| v == "1").unwrap_or(false);

    // apply live
    *st.cfg.write().await = cfg.clone();
    // persist (if we know where the config lives)
    match &st.config_path {
        Some(path) => {
            if let Err(e) = cfg.save(path) {
                return html(format!(r#"<div class="import-error">cannot save config: {e:#}</div>"#));
            }
            tracing::info!(config = %path.display(), "settings updated");
        }
        None => tracing::warn!("settings changed in memory only (config path unknown)"),
    }
    // Re-render just the form body (not the whole page) into #settings-area,
    // while an OOB toast confirms the save at the bottom of the viewport.
    let outdated = st.outdated_count().await;
    let form = views::SettingsFormT { ctx: views::settings_ctx_from(&cfg, false, outdated) }
        .render()
        .unwrap_or_default();
    html(format!("{}{form}", oob_toast("Settings saved")))
}

// ---------- import ----------

async fn import_page() -> Response {
    render(&views::ImportT)
}

/// POST /import/scan (form: dir) → scan offline, store, return review form.
async fn import_scan(
    State(st): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let dir = form.get("dir").map(|s| s.trim().to_string()).unwrap_or_default();
    if dir.is_empty() {
        return html("<div class=\"import-error\">Directory path is required.</div>".into());
    }
    match crate::importer::scan_dir(std::path::Path::new(&dir)) {
        Ok(scan) => {
            let id = st.store_scan(scan.clone()).await;
            let ctx = views::build_import_ctx(&st, id, &scan).await;
            render(&views::ImportRowsT { ctx })
        }
        Err(e) => html(format!("<div class=\"import-error\">Scan failed: {e:#}</div>")),
    }
}

/// GitHub repository search → candidate origins (web search assist). Goes
/// through the shared governor and conditional cache like every other forge
/// call, so repeated searches revalidate instead of refetching.
async fn github_search(st: &Arc<AppState>, query: &str) -> anyhow::Result<Vec<views::CandView>> {
    let cfg = st.cfg().await;
    let url = format!(
        "https://api.github.com/search/repositories?q={}&per_page=5",
        views::urlencode(query)
    );
    let client = crate::ratelimit::api_client()
        .ok_or_else(|| anyhow::anyhow!("cannot build the HTTP client"))?;
    let body = crate::httpcache::conditional_get(&cfg, &st.governor, &st.http_cache, &url, || {
        let mut req = client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "reposilo-import");
        if let Some(tok) = cfg.github.resolved_token() {
            req = req.bearer_auth(tok);
        }
        req
    })
    .await
    .ok_or_else(|| anyhow::anyhow!("GitHub API request failed (rate limit? add [github] token in config)"))?
    .body;
    let body: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let items = body["items"].as_array().cloned().unwrap_or_default();
    Ok(items
        .into_iter()
        .map(|i| views::CandView {
            full_name: i["full_name"].as_str().unwrap_or_default().to_string(),
            url: i["clone_url"].as_str().unwrap_or_default().to_string(),
            description: i["description"].as_str().unwrap_or_default().to_string(),
            stars: i["stargazers_count"].as_u64().unwrap_or(0),
        })
        .collect())
}

#[derive(Deserialize)]
struct ImportSuggestQuery {
    scan: u64,
    i: usize,
    #[serde(default)] q: String,
}

/// GET /import/suggest?scan=&i=&q= → candidate list for one row.
async fn import_suggest(
    State(st): State<Arc<AppState>>,
    Query(q): Query<ImportSuggestQuery>,
) -> Response {
    let Some(scan) = st.scans.lock().await.get(&q.scan).cloned() else {
        return html("<div class=\"import-error\">Unknown scan (rescan the directory).</div>".into());
    };
    let Some(row) = scan.rows.get(q.i) else {
        return html("<div class=\"import-error\">Unknown row.</div>".into());
    };
    let query = if q.q.is_empty() {
        row.detected_name
            .clone()
            .unwrap_or_else(|| row.file_name.trim_end_matches(".zip").to_string())
    } else {
        q.q
    };
    let scan_id = q.scan;
    let i = q.i;
    match github_search(&st, &query).await {
        Ok(candidates) => render(&views::SuggestT {
            ctx: views::SuggestCtx {
                i,
                scan_id,
                query,
                candidates,
                llm_name: String::new(),
                llm_queries: Vec::new(),
                error: String::new(),
            },
        }),
        Err(e) => render(&views::SuggestT {
            ctx: views::SuggestCtx {
                i,
                scan_id,
                query,
                candidates: Vec::new(),
                llm_name: String::new(),
                llm_queries: Vec::new(),
                error: format!("{e:#}"),
            },
        }),
    }
}

#[derive(Deserialize, Default)]
struct ImportLlmForm {
    #[serde(default)] scan: String,
    #[serde(default)] i: String,
}

/// POST /import/llm (form: scan, i) → llama.cpp identifies the zip from its
/// fingerprints (README excerpt + file listing + detected name) and proposes
/// a name + GitHub search queries.
async fn import_llm(
    State(st): State<Arc<AppState>>,
    Form(form): Form<ImportLlmForm>,
) -> Response {
    if !st.cfg().await.llm.enabled {
        return html("<div class=\"import-error\">llama.cpp not enabled in config ([llm] enabled = true + url).</div>".into());
    }
    let (Ok(scan_id), Ok(i)) = (form.scan.parse::<u64>(), form.i.parse::<usize>()) else {
        return html("<div class=\"import-error\">Bad scan/row.</div>".into());
    };
    let Some(scan) = st.scans.lock().await.get(&scan_id).cloned() else {
        return html("<div class=\"import-error\">Unknown scan (rescan the directory).</div>".into());
    };
    let Some(row) = scan.rows.get(i) else {
        return html("<div class=\"import-error\">Unknown row.</div>".into());
    };

    let prompt = format!(
        "You are identifying a zipped git repository from a personal archive collection.\n\
         Facts:\n- zip file name: {}\n- detected name: {}\n- top-level files: {}\n- README excerpt:\n{}\n\n\
         Respond ONLY with a JSON object of the form \
         {{\"name\":\"<best guess of the project name>\",\"queries\":[\"<github search query to find this repo>\",\"<second query>\"]}}.",
        row.file_name,
        row.detected_name.clone().unwrap_or_default(),
        row.file_sample.join(", "),
        row.readme_excerpt.chars().take(600).collect::<String>()
    );
    let tagger = crate::llm::LlmTagger::new(&st.cfg().await.llm);
    match tagger.chat(&prompt).await {
        Ok(content) => {
            let ident = crate::llm::parse_llm_identify(&content);
            let llm_name = ident.name.clone().unwrap_or_default();
            let llm_queries: Vec<views::QueryLink> = ident
                .queries
                .iter()
                .map(|q| views::QueryLink {
                    q: q.clone(),
                    url: format!("/import/suggest?scan={scan_id}&i={i}&q={}", views::urlencode(q)),
                })
                .collect();
            render(&views::SuggestT {
                ctx: views::SuggestCtx {
                    i,
                    scan_id,
                    query: llm_name.clone(),
                    candidates: Vec::new(),
                    llm_name,
                    llm_queries,
                    error: String::new(),
                },
            })
        }
        Err(e) => render(&views::SuggestT {
            ctx: views::SuggestCtx {
                i,
                scan_id,
                query: String::new(),
                candidates: Vec::new(),
                llm_name: String::new(),
                llm_queries: Vec::new(),
                error: format!("llama.cpp failed: {e:#}"),
            },
        }),
    }
}



/// POST /import/commit (rows via include_i / origin_i / tags_i / unknown_i) →
/// background job that moves/copies zips and writes manifests + sidecars.
async fn import_commit(
    State(st): State<Arc<AppState>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Ok(scan_id) = form.get("scan").cloned().unwrap_or_default().parse::<u64>() else {
        return html("<div class=\"import-error\">Bad scan id.</div>".into());
    };
    let keep_original = form.get("keep").map(|v| v == "1").unwrap_or(false);
    let Some(scan) = st.scans.lock().await.get(&scan_id).cloned() else {
        return html("<div class=\"import-error\">Unknown scan (rescan the directory).</div>".into());
    };

    // collect user decisions from indexed form fields
    let mut rows: Vec<crate::importer::ImportRow> = Vec::new();
    for i in 0..scan.rows.len() {
        if form.get(&format!("include_{i}")).map(|v| v == "1").unwrap_or(false) {
            rows.push(crate::importer::ImportRow {
                i,
                origin: form
                    .get(&format!("origin_{i}"))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
                unknown: form.get(&format!("unknown_{i}")).map(|v| v == "1").unwrap_or(false),
                tags: form
                    .get(&format!("tags_{i}"))
                    .map(|s| {
                        s.split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
            });
        }
    }
    if rows.is_empty() {
        return html("<div class=\"import-error\">No rows selected.</div>".into());
    }

    let id = st.create_job("import", None).await;
    let st2 = st.clone();
    let cfg = st.cfg().await;
    tokio::spawn(async move {
        let mut outcomes: Vec<crate::importer::ImportOutcome> = Vec::new();
        for row in rows {
            let Some(scan_row) = scan.rows.get(row.i) else { continue };
            outcomes
                .push(crate::importer::import_one(&cfg, scan_row, row.origin.as_deref(), &row.tags, row.unknown, keep_original).await);
        }
        let imported = outcomes.iter().filter(|o| o.action == "imported").count();
        let parked = outcomes.iter().filter(|o| o.action == "unknown-parked").count();
        let failed = outcomes.iter().filter(|o| o.action == "failed").count();
        let note = format!("Imported {imported}, parked {parked} unknown, {failed} failed");
        let summary = if failed > 0 {
            let details: Vec<String> = outcomes
                .iter()
                .filter(|o| o.action == "failed")
                .map(|o| format!("{}: {}", o.file, o.detail))
                .collect();
            format!("{note}: {}", details.join("; "))
        } else {
            note.clone()
        };
        st2.set_job_note(id, summary).await;
        tracing::info!("{note}");
        let _ = st2.reindex().await;
        st2.finish_job(id, None).await;
    });

    let ctx = views::JobCtx {
        id,
        message: "Importing…".into(),
        done: false,
        failed: false,
        view_url: String::new(),
        oob_app: String::new(),
    };
    render(&views::JobT { ctx })
}

// ---------- notifications page (bell target) ----------


async fn notifications_page(
    State(st): State<Arc<AppState>>,
    Query(map): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    // Viewing the page reads everything: clear the bell for the current user
    // (or the server-wide marker when accounts are not configured).
    let user = crate::auth::current_user(&st, &headers);
    match &user {
        Some(u) => st.mark_notifications_seen_for(u).await,
        None => st.mark_notifications_seen().await,
    }
    let filter = views::normalize_notif_filter(map.get("kind").map(String::as_str).unwrap_or(""));
    let ctx = views::build_notifications_ctx(&st, 0, filter, map.get("week").map(String::as_str)).await;
    render(&views::NotificationsT { ctx })
}

/// GET /notifications/more: the next page of notifications for the list's
/// scroll sentinel. Read state is not touched here; viewing the first page
/// already cleared the bell.
async fn notifications_more(
    State(st): State<Arc<AppState>>,
    Query(map): Query<HashMap<String, String>>,
) -> Response {
    let offset = map
        .get("offset")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let filter = views::normalize_notif_filter(map.get("kind").map(String::as_str).unwrap_or(""));
    let ctx = views::build_notifications_ctx(&st, offset, filter, map.get("week").map(String::as_str)).await;
    render(&views::NotifRowsT { ctx })
}

#[cfg(test)]
mod tests {
    use super::{filters_from_request, icon_first_char, sniff_image};
    use axum::http::HeaderMap;

    #[test]
    fn filters_from_request_reads_the_current_url() {
        let mut h = HeaderMap::new();
        h.insert(
            "hx-current-url",
            "http://127.0.0.1:8765/?tags=cli,rust&q=search&folder=tools/rust"
                .parse()
                .unwrap(),
        );
        let (tags, q, folder) = filters_from_request(&h);
        assert_eq!(tags, vec!["cli", "rust"]);
        assert_eq!(q, "search");
        assert_eq!(folder, "tools/rust");

        // no header, and a URL with no filters, both yield an empty filter set
        let (tags, q, folder) = filters_from_request(&HeaderMap::new());
        assert!(tags.is_empty() && q.is_empty() && folder.is_empty());
    }

    #[test]
    fn sniffs_common_image_types() {
        assert_eq!(sniff_image(b"\x89PNG\r\n\x1a\n"), "image/png");
        assert_eq!(sniff_image(b"\xFF\xD8\xFF\xE0"), "image/jpeg");
        assert_eq!(sniff_image(b"GIF89a"), "image/gif");
        assert_eq!(sniff_image(b"RIFF\x00\x00\x00\x00WEBPVP8 "), "image/webp");
        assert_eq!(sniff_image(b"not an image"), "application/octet-stream");
    }

    #[test]
    fn icon_keeps_only_the_first_character() {
        assert_eq!(icon_first_char(""), "");
        assert_eq!(icon_first_char("a"), "a");
        assert_eq!(icon_first_char("hello"), "h");
        assert_eq!(icon_first_char("🎮"), "🎮");
        // variation selector stays with its base
        assert_eq!(icon_first_char("🕹️"), "🕹️");
        // ZWJ sequence is preserved as one visible character
        assert_eq!(icon_first_char("👨‍👩‍👧‍👦"), "👨‍👩‍👧‍👦");
        // leading whitespace is dropped by the caller's trim; here it is kept
        assert_eq!(icon_first_char("1abc"), "1");
    }
}
