//! Web UI tests: server-rendered pages, htmx fragment swapping, README
//! rendering, file browsing, tag editing, and the add-repo form flow.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;

use reposilo::config::Config;
use reposilo::server::{router, AppState};

use std::sync::Arc;

fn git_ok(args: &[&str], cwd: Option<&Path>) {
    let mut cmd = Command::new("git");
    cmd.args(args);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let out = cmd.output().expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

const ID: &[&str] = &["-c", "user.email=test@example.com", "-c", "user.name=Test"];

fn div_balance(html: &str) -> (usize, usize) {
    let opens = html.matches("<div").count();
    let closes = html.matches("</div>").count();
    (opens, closes)
}

// Regression: a stray </div> once closed #app early, so htmx fragment swaps
// appended a second sidebar/grid below the old one ("mirroring" bug).
#[test]
fn templates_render_balanced_divs() {
    for (name, tpl) in [
        ("index", include_str!("../templates/index.html")),
        ("app", include_str!("../templates/app.html")),
        ("repo_grid", include_str!("../templates/repo_grid.html")),
        ("repo_card", include_str!("../templates/repo_card.html")),
        ("fragment", include_str!("../templates/fragment.html")),
        ("detail", include_str!("../templates/repo_detail.html")),
        ("repo_edit", include_str!("../templates/repo_edit.html")),
        ("blob", include_str!("../templates/blob.html")),
        ("tags", include_str!("../templates/tags_edit.html")),
        ("folder_form", include_str!("../templates/folder_form.html")),
        ("job", include_str!("../templates/job_status.html")),
        ("verify", include_str!("../templates/verify_status.html")),
        ("settings", include_str!("../templates/settings.html")),
        ("settings_form", include_str!("../templates/settings_form.html")),
        ("notif_rows", include_str!("../templates/notif_rows.html")),
        ("notifications_list", include_str!("../templates/notifications_list.html")),
        ("stats", include_str!("../templates/stats.html")),
        ("base", include_str!("../templates/base.html")),
    ] {
        let (o, c) = div_balance(tpl);
        assert_eq!(
            o, c,
            "{name}.html has unbalanced divs ({} open vs {} close): a stray </div> breaks the #app swap target",
            o, c
        );
    }
}

fn make_remote(parent: &Path, name: &str) -> PathBuf {
    let remotes = parent.join("remotes");
    fs::create_dir_all(&remotes).unwrap();
    let remote = remotes.join(format!("{name}.git"));
    git_ok(&["init", "--bare", "-b", "master", remote.to_str().unwrap()], None);
    let work = parent.join(format!("work-{name}"));
    git_ok(&["init", "-b", "master", work.to_str().unwrap()], None);
    fs::write(work.join("README.md"), "# WebTest\n\nA fixture repo for the web UI tests.\n".as_bytes()).unwrap();
    fs::write(work.join("hello.txt"), "line one\nline two\n").unwrap();
    fs::create_dir(work.join("src")).unwrap();
    fs::write(work.join("src/main.rs"), "fn main() {}\n").unwrap();
    git_ok(&["add", "."], Some(&work));
    let mut args = ID.to_vec();
    args.extend(["commit", "-m", "init"]);
    git_ok(&args, Some(&work));
    git_ok(&["remote", "add", "origin", remote.to_str().unwrap()], Some(&work));
    git_ok(&["push", "origin", "master"], Some(&work));
    remote
}

fn file_url(p: &Path) -> String {
    format!("file://{}", p.display())
}

async fn spawn_server(cfg: Config) -> (String, Arc<AppState>) {
    let st = Arc::new(AppState::new(cfg, None).await.expect("state init"));
    let app = router(st.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), st)
}

async fn wait_jobs_done(base: &str) {
    let client = reqwest::Client::new();
    for _ in 0..100 {
        let jobs: serde_json::Value = client
            .get(format!("{base}/api/jobs"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let running = jobs["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|j| j["status"] == "running");
        if !running && !jobs["jobs"].as_array().unwrap().is_empty() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("jobs never finished");
}

fn test_cfg(root: &Path) -> Config {
    let mut cfg = Config::default();
    cfg.archive.root = root.to_string_lossy().into_owned();
    cfg
}

#[tokio::test]
async fn web_ui_full_flow() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let remote = make_remote(tmp.path(), "webproj");

    let (base, _st) = spawn_server(test_cfg(&tmp.path().join("archive"))).await;
    let client = reqwest::Client::new();

    // static assets
    let css = client.get(format!("{base}/assets/style.css")).send().await?;
    assert_eq!(css.status(), 200);
    let htmx = client.get(format!("{base}/assets/htmx.min.js")).send().await?;
    assert_eq!(htmx.status(), 200);

    // index page (empty state)
    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(page.contains("reposilo"));
    assert!(page.contains("No repositories match"));
    assert!(page.contains("Popular tags"));
    assert!(page.contains("data-theme")); // theme support present
    // the rendered page must have balanced divs and the layout INSIDE #app
    let (o, c) = div_balance(&page);
    assert_eq!(o, c, "rendered index page has unbalanced divs");
    let app_open = page.find("id=\"app\"").expect("#app in page");
    let layout = page.find("class=\"layout\"").expect("layout in page");
    assert!(layout > app_open, "layout must come after #app opens");

    // add repo via the HTML form (form-encoded, like htmx sends)
    let resp = client
        .post(format!("{base}/repos/add"))
        .form(&[("url", file_url(&remote).as_str()), ("tags", "webtest,fixture")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    let body = resp.text().await?;
    assert!(body.contains("Archiving"), "{body}");
    let job_id: u64 = body
        .split("/repos/job-status/")
        .nth(1)
        .and_then(|s| s.split(['"', '?', '<']).next())
        .and_then(|s| s.parse().ok())
        .expect("job id in response");

    wait_jobs_done(&base).await;

    // polling endpoint shows done + links to the repo
    let status = client
        .get(format!("{base}/repos/job-status/{job_id}"))
        .send()
        .await?
        .text()
        .await?;
    assert!(status.contains("Archived"), "{status}");
    assert!(status.contains("/repos/remotes-webproj"), "{status}");
    assert!(status.contains("hx-swap-oob=\"outerHTML\""), "{status}");

    // index now shows the card, with description auto-derived from README
    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(page.contains("webproj"));
    assert!(page.contains("A fixture repo for the web UI tests."), "description from README: {page}");
    assert!(page.contains("#webtest"));
    assert!(page.contains("lang-rust") && page.contains("Rust"), "language dot on card: {page}");

    // filter via sidebar tag (query param; fragment swap uses same URL)
    let page = client.get(format!("{base}/?tags=webtest,fixture")).send().await?.text().await?;
    assert!(page.contains("webproj"));
    let page = client.get(format!("{base}/?tags=nope")).send().await?.text().await?;
    assert!(page.contains("No repositories match"));

    // htmx fragment request (hx-request header) returns only the app fragment
    let frag = client
        .get(format!("{base}/?tags=webtest"))
        .header("hx-request", "true")
        .send()
        .await?
        .text()
        .await?;
    assert!(!frag.contains("<!DOCTYPE html>"), "fragment must not be a full page");
    assert!(frag.contains("webproj"));
    assert!(frag.contains("class=\"chips active-chips\""));

    // detail page: README rendered as HTML, file listing, tags editor
    let detail = client.get(format!("{base}/repos/remotes-webproj")).send().await?.text().await?;
    assert!(detail.contains("<h1>WebTest</h1>"), "readme markdown rendered");
    assert!(detail.contains("hello.txt"), "root file listed");
    assert!(detail.contains("tag-editor"), "tag editor present");
    assert!(detail.contains("keep newest 1 release"), "retention shown");
    assert!(detail.contains("id=\"snap-"), "snapshots should carry deep-link anchors: {detail}");

    // blob view: grab the zip-based URL straight from the detail page
    let detail = client
        .get(format!("{base}/repos/remotes-webproj"))
        .send()
        .await?
        .text()
        .await?;
    let blob_url = detail
        .split("href=\"")
        .find(|u| u.contains("/blob/") && u.contains("hello.txt"))
        .and_then(|u| u.split('"').next().map(str::to_string))
        .expect("blob link on detail page");
    // path traversal attempts are rejected (router normalizes `..` to a 404,
    // and even a direct hit only reaches central-directory entries)
    let evil = format!("{base}/repos/remotes-webproj/blob/../../repo.json/evil");
    let blob = client.get(evil).send().await?;
    assert!(blob.status() == 400 || blob.status() == 404, "traversal must be rejected");
    let evil2 = format!("{base}/repos/remotes-webproj/blob/no-such-zip.zip/../../repo.json");
    let blob = client.get(evil2).send().await?;
    assert!(blob.status() == 400 || blob.status() == 404, "traversal must be rejected");
    let blob = client
        .get(format!("{base}{blob_url}"))
        .send()
        .await?;
    assert_eq!(blob.status(), 200);
    let blob_text = blob.text().await?;
    assert!(blob_text.contains("line one"), "{blob_text}");
    assert!(blob_text.contains("<pre"), "text file shown as pre");

    // markdown blob renders (same snapshot, different file)
    let md_url = blob_url.replace("hello.txt", "README.md");
    let blob = client
        .get(format!("{base}{md_url}"))
        .send()
        .await?
        .text()
        .await?;
    assert!(blob.contains("<h1>WebTest</h1>"));

    // tag add via the form endpoint: the client posts only the edit;
    // the manifest on disk is the tag list of record.
    let resp = client
        .post(format!("{base}/repos/remotes-webproj/tags"))
        .form(&[("op", "add"), ("value", "added-tag")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    let body = resp.text().await?;
    assert!(body.contains("#added-tag"), "{body}");

    // regression: a second add must accumulate, not overwrite (the old form
    // carried a stale client-side tag list that clobbered the first add)
    let body = client
        .post(format!("{base}/repos/remotes-webproj/tags"))
        .form(&[("op", "add"), ("value", "another-tag")])
        .send()
        .await?
        .text()
        .await?;
    assert!(body.contains("#added-tag") && body.contains("#another-tag"), "{body}");

    // tag remove
    let body = client
        .post(format!("{base}/repos/remotes-webproj/tags"))
        .form(&[("op", "remove"), ("value", "added-tag")])
        .send()
        .await?
        .text()
        .await?;
    assert!(!body.contains("#added-tag"), "{body}");

    // and the manifest on disk reflects it (disk is the truth)
    let manifest: serde_json::Value = serde_json::from_str(&fs::read_to_string(
        tmp.path().join("archive/remotes-webproj/repo.json"),
    )?)?;
    let tags: Vec<&str> = manifest["tags"].as_array().unwrap().iter().map(|t| t.as_str().unwrap()).collect();
    assert_eq!(tags, ["another-tag", "fixture", "webtest"], "tags sorted, added-tag removed");

    Ok(())
}

/// The add form offers an Auto update checkbox (on by default); unchecking it
/// archives the repo immediately but disables all future automatic checks.
#[tokio::test]
async fn add_repo_can_start_archive_only() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let remote = make_remote(tmp.path(), "hoard");
    let (base, _st) = spawn_server(test_cfg(&tmp.path().join("archive"))).await;
    let client = reqwest::Client::new();

    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(page.contains("Auto update"), "add form should offer Auto update: {page}");
    assert!(
        page.contains("id=\"add-auto-update\"") && page.contains("value=\"1\" checked"),
        "Auto update should default to checked: {page}"
    );

    // Browser-style submit with the box unchecked: the presence marker is sent,
    // the value itself is not.
    client
        .post(format!("{base}/repos/add"))
        .form(&[
            ("url", file_url(&remote).as_str()),
            ("auto_update_present", "1"),
        ])
        .send()
        .await?;
    wait_jobs_done(&base).await;

    let manifest: serde_json::Value = serde_json::from_str(&fs::read_to_string(
        tmp.path().join("archive/remotes-hoard/repo.json"),
    )?)?;
    assert_eq!(manifest["schedule"]["interval_days"], 0);
    let detail = client
        .get(format!("{base}/repos/remotes-hoard"))
        .send()
        .await?
        .text()
        .await?;
    assert!(detail.contains("Never (manual refresh only)"), "{detail}");
    Ok(())
}

#[tokio::test]
async fn folder_management_flow() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let remote = make_remote(tmp.path(), "webproj");

    let (base, _st) = spawn_server(test_cfg(&tmp.path().join("archive"))).await;
    let client = reqwest::Client::new();

    // add a repo first
    client
        .post(format!("{base}/repos/add"))
        .form(&[("url", file_url(&remote).as_str()), ("tags", "webtest")])
        .send()
        .await?;
    wait_jobs_done(&base).await;

    // create a folder via the GUI endpoint
    let resp = client
        .post(format!("{base}/folders/create"))
        .form(&[("parent", ""), ("name", "games"), ("icon", "🎮")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    let created = resp.text().await?;
    assert!(
        created.contains("hx-swap-oob=\"delete\""),
        "a successful create must close the modal: {created}"
    );
    assert!(
        created.contains("id=\"add-folder-list\" hx-swap-oob=\"innerHTML\""),
        "the topbar folder datalist must refresh on create: {created}"
    );
    // folder.json on disk carries the icon
    let fm: serde_json::Value = serde_json::from_str(&fs::read_to_string(
        tmp.path().join("archive/games/folder.json"),
    )?)?;
    assert_eq!(fm["icon"], "🎮");
    // empty folder is visible in the sidebar with count 0 and its icon
    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(page.contains("games"), "{page}");
    assert!(page.contains("🎮"), "{page}");

    // the edit form must carry the folder path so save/rename works (regression:
    // the hidden `rel` field was missing, so updates failed with "no such folder")
    let form = client
        .get(format!("{base}/folders/edit?rel=games"))
        .send()
        .await?
        .text()
        .await?;
    assert!(form.contains(r#"name="rel" value="games""#), "edit form must resubmit rel: {form}");
    assert!(form.contains("modal-backdrop"), "folder edit should be a modal: {form}");
    assert!(form.contains("id=\"folder-modal\""), "{form}");
    assert!(form.contains("id=\"folder-form-error\""), "errors stay inside the modal: {form}");

    // a new folder defaults its parent to the folder currently open
    let new_form = client
        .get(format!("{base}/folders/new?parent=games"))
        .send()
        .await?
        .text()
        .await?;
    assert!(
        new_form.contains(r#"<option value="games" selected>"#),
        "the open folder should be preselected as parent: {new_form}"
    );

    // an icon longer than one character is trimmed to a single grapheme
    let resp = client
        .post(format!("{base}/folders/create"))
        .form(&[("parent", ""), ("name", "wordy"), ("icon", "hello")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    let wm: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(tmp.path().join("archive/wordy/folder.json"))?)?;
    assert_eq!(wm["icon"], "h");

    // nested folder: cli under games
    let resp = client
        .post(format!("{base}/folders/create"))
        .form(&[("parent", "games"), ("name", "cli"), ("icon", "")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    assert!(tmp.path().join("archive/games/cli/folder.json").exists());

    // a parent folder offers a collapse control and carries its path
    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(page.contains(r#"data-folder="games""#), "folder path attribute missing: {page}");
    assert!(page.contains("class=\"fcollapse\""), "parent folder needs a collapse control: {page}");
    assert!(
        page.contains(r#"onclick="toggleFolder(event)""#),
        "collapse control must call the toggle: {page}"
    );

    // move the repo into games/cli via the metadata form
    let resp = client
        .post(format!("{base}/repos/remotes-webproj/metadata"))
        .form(&[("folder", "games/cli"), ("name", "WebTest"), ("description", ""), ("notes", "")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    assert!(
        tmp.path().join("archive/games/cli/remotes-webproj/repo.json").exists(),
        "repo moved on disk"
    );
    // sidebar shows the nested folder with count 1
    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(page.contains("cli"), "{page}");

    // rename the inner folder
    let resp = client
        .post(format!("{base}/folders/update"))
        .form(&[("rel", "games/cli"), ("op", "save"), ("name", "build"), ("icon", "")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    assert!(tmp.path().join("archive/games/build/remotes-webproj/repo.json").exists());
    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(page.contains("build"), "{page}");

    // delete with a repo inside must fail
    let body = client
        .post(format!("{base}/folders/update"))
        .form(&[("rel", "games/build"), ("op", "delete"), ("name", "build"), ("icon", "")])
        .send()
        .await?
        .text()
        .await?;
    assert!(body.contains("move them out first"), "{body}");
    assert!(tmp.path().join("archive/games/build").exists());

    // move the repo back out, then delete succeeds
    client
        .post(format!("{base}/repos/games/build/remotes-webproj/metadata"))
        .form(&[("folder", ""), ("name", "WebTest"), ("description", ""), ("notes", "")])
        .send()
        .await?;
    assert!(tmp.path().join("archive/remotes-webproj/repo.json").exists());
    let resp = client
        .post(format!("{base}/folders/update"))
        .form(&[("rel", "games/build"), ("op", "delete"), ("name", "build"), ("icon", "")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    assert!(!tmp.path().join("archive/games/build").exists());

    // invalid names are rejected
    let body = client
        .post(format!("{base}/folders/create"))
        .form(&[("parent", ""), ("name", "a/b"), ("icon", "")])
        .send()
        .await?
        .text()
        .await?;
    assert!(body.contains("invalid folder name"), "{body}");

    Ok(())
}

#[tokio::test]
async fn drag_move_and_add_with_folder() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let remote = make_remote(tmp.path(), "webproj");

    let (base, _st) = spawn_server(test_cfg(&tmp.path().join("archive"))).await;
    let client = reqwest::Client::new();

    // add with a folder: the job places the repo under it when it finishes
    client
        .post(format!("{base}/repos/add"))
        .form(&[
            ("url", file_url(&remote).as_str()),
            ("tags", "webtest"),
            ("folder", "tools/cli"),
        ])
        .send()
        .await?;
    wait_jobs_done(&base).await;
    assert!(
        tmp.path().join("archive/tools/cli/remotes-webproj/repo.json").exists(),
        "add with folder places the repo there"
    );
    // the added folder chain is materialized, so it survives the repo leaving
    assert!(tmp.path().join("archive/tools/folder.json").exists());
    assert!(tmp.path().join("archive/tools/cli/folder.json").exists());

    // folder options endpoint lists the implicit folder chain
    let opts = client.get(format!("{base}/folders/options")).send().await?.text().await?;
    assert!(opts.contains("tools"), "{opts}");
    assert!(opts.contains("tools/cli"), "{opts}");

    // drag-and-drop move: tools/cli -> tools (one level up)
    let resp = client
        .post(format!("{base}/repos/move"))
        .form(&[("rel", "tools/cli/remotes-webproj"), ("folder", "tools")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    assert!(tmp.path().join("archive/tools/remotes-webproj/repo.json").exists());
    assert!(!tmp.path().join("archive/tools/cli/remotes-webproj").exists());

    // the move rewrote the sidecar repo field to the new scoped path
    let branch = tmp.path().join("archive/tools/remotes-webproj/branch/master");
    let sidecar = fs::read_dir(&branch)?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().and_then(|x| x.to_str()) == Some("json"))
        .expect("a branch sidecar");
    let sc: reposilo::types::SnapshotSidecar =
        reposilo::types::read_json(&sidecar)?;
    assert_eq!(sc.repo, "tools/remotes-webproj", "sidecar follows the move");

    // drop on "All repositories" (empty folder) moves back to the root
    let resp = client
        .post(format!("{base}/repos/move"))
        .form(&[("rel", "tools/remotes-webproj"), ("folder", "")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    assert!(tmp.path().join("archive/remotes-webproj/repo.json").exists());
    // the now-empty folders were made explicit, so they remain visible
    assert!(tmp.path().join("archive/tools/folder.json").exists());
    assert!(tmp.path().join("archive/tools/cli/folder.json").exists());

    // a folder path running through another repo is rejected
    let body = client
        .post(format!("{base}/repos/move"))
        .form(&[("rel", "remotes-webproj"), ("folder", "remotes-webproj/sub")])
        .send()
        .await?
        .text()
        .await?;
    assert!(body.contains("invalid folder path"), "{body}");

    Ok(())
}

/// Regression: an OOB #app refresh after a repo action must rebuild the grid
/// with the filters of the page the request came from (hx-current-url), not
/// drop back to the unfiltered list.
#[tokio::test]
async fn oob_app_refresh_after_move_keeps_active_filters() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    write_min_repo(&root, "webproj", "webproj");
    write_min_repo(&root, "other", "other");
    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    // tag webproj so the tags filter has something to match on
    let tags_body = client
        .post(format!("{base}/repos/webproj/tags"))
        .form(&[("op", "add"), ("value", "webtest")])
        .send()
        .await?
        .text()
        .await?;
    assert!(tags_body.contains("webtest"), "{tags_body}");

    // drag-and-drop move, as fired from a page filtered by #webtest + folder apps
    let body = client
        .post(format!("{base}/repos/move"))
        .header("hx-current-url", "http://localhost/?tags=webtest&folder=apps")
        .form(&[("rel", "webproj"), ("folder", "apps")])
        .send()
        .await?
        .text()
        .await?;
    assert!(body.contains("Repository moved"), "{body}");
    assert!(body.contains(r#"<div id="app""#), "{body}");

    // the active filter chips survive the refresh
    assert!(body.contains(r#"class="chip active""#), "active chip missing: {body}");
    assert!(body.contains("#webtest"), "tag chip missing: {body}");
    assert!(body.contains("📁 apps"), "folder chip missing: {body}");

    // the grid is filtered: only webproj (now inside apps/) is listed, not "other"
    assert!(body.contains(r#"data-rel="apps/webproj""#), "moved repo missing: {body}");
    assert!(!body.contains(r#"data-rel="other""#), "unfiltered repo leaked in: {body}");

    Ok(())
}

/// Repo deletion is a UI flow: a confirm step plus an explicit "also delete
/// files" check. Unchecked = unregister only (snapshots stay on disk).
#[tokio::test]
async fn repo_delete_ui_confirms_then_deletes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let remote = make_remote(tmp.path(), "delproj");
    let archive = tmp.path().join("archive");
    fs::create_dir_all(&archive)?;
    let (base, _st) = spawn_server(test_cfg(&archive)).await;
    let client = reqwest::Client::new();

    let _: serde_json::Value = client
        .post(format!("{base}/api/repos"))
        .json(&serde_json::json!({ "url": file_url(&remote) }))
        .send()
        .await?
        .json()
        .await?;
    wait_jobs_done(&base).await;

    // the detail page offers an Actions panel with delete + force refresh
    let detail = client
        .get(format!("{base}/repos/remotes-delproj"))
        .send()
        .await?
        .text()
        .await?;
    assert!(detail.contains("Actions"), "{detail}");
    assert!(detail.contains("Force Refresh"), "{detail}");
    assert!(detail.contains("/repos/remotes-delproj/delete"), "{detail}");

    // the confirm modal asks for the repo name and offers the extra file check
    let confirm = client
        .get(format!("{base}/repos/remotes-delproj/delete"))
        .send()
        .await?;
    assert_eq!(confirm.status(), 200);
    let body = confirm.text().await?;
    assert!(body.contains("modal-backdrop"), "{body}");
    assert!(body.contains("Are you sure you want to delete"), "{body}");
    assert!(body.contains("This is irreversible."), "{body}");
    assert!(body.contains("name=\"confirm\""), "{body}");
    assert!(body.contains("Permanently delete the archive files"), "{body}");
    assert!(body.contains("name=\"files\""), "{body}");

    // a wrong/missing typed name must be refused and must not touch the repo
    let bad = client
        .post(format!("{base}/repos/remotes-delproj/delete"))
        .form(&[("files", "0"), ("confirm", "not-the-name")])
        .send()
        .await?;
    assert_eq!(bad.status(), 200);
    assert!(bad.text().await?.contains("Type the repository name exactly"), "mismatch refused");
    assert!(archive.join("remotes-delproj").join("repo.json").exists(), "repo must survive a mismatch");

    // POST with the typed name, no file check => unregister only, files stay
    let del = client
        .post(format!("{base}/repos/remotes-delproj/delete"))
        .form(&[("files", "0"), ("confirm", "delproj")])
        .send()
        .await?;
    assert_eq!(del.status(), 200);
    let gone = client
        .get(format!("{base}/repos/remotes-delproj"))
        .send()
        .await?;
    assert_eq!(gone.status(), 404, "repo must leave the index");
    assert!(!archive.join("remotes-delproj").join("repo.json").exists());
    assert!(
        archive.join("remotes-delproj").join("branch").exists(),
        "files must be kept when the box is unchecked"
    );
    Ok(())
}

/// With the extra check ticked, the archive directory is removed entirely.
#[tokio::test]
async fn repo_delete_ui_with_files_removes_the_directory() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let remote = make_remote(tmp.path(), "purgeproj");
    let archive = tmp.path().join("archive");
    fs::create_dir_all(&archive)?;
    let (base, _st) = spawn_server(test_cfg(&archive)).await;
    let client = reqwest::Client::new();

    let _: serde_json::Value = client
        .post(format!("{base}/api/repos"))
        .json(&serde_json::json!({ "url": file_url(&remote) }))
        .send()
        .await?
        .json()
        .await?;
    wait_jobs_done(&base).await;
    assert!(archive.join("remotes-purgeproj").is_dir());

    let del = client
        .post(format!("{base}/repos/remotes-purgeproj/delete"))
        .form(&[("files", "1"), ("confirm", "purgeproj")])
        .send()
        .await?;
    assert_eq!(del.status(), 200);
    assert!(
        !archive.join("remotes-purgeproj").exists(),
        "checking the box must delete the archive files"
    );
    Ok(())
}

/// Untrusted file contents must never render as executable HTML in the blob
/// viewer (stored XSS from an archived repo).
#[tokio::test]
async fn blob_viewer_escapes_untrusted_html() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let remote = make_remote(tmp.path(), "xssproj");
    // push an untrusted HTML file so it lands in the snapshot
    let work = tmp.path().join("work-xssproj");
    fs::write(work.join("evil.html"), "<script>alert('xss')</script>\n")?;
    git_ok(&["add", "."], Some(&work));
    let mut args = ID.to_vec();
    args.extend(["commit", "-m", "add evil"]);
    git_ok(&args, Some(&work));
    git_ok(&["push", "origin", "master"], Some(&work));
    let (base, _st) = spawn_server(test_cfg(&tmp.path().join("archive"))).await;
    let client = reqwest::Client::new();

    let _: serde_json::Value = client
        .post(format!("{base}/api/repos"))
        .json(&serde_json::json!({ "url": file_url(&remote) }))
        .send()
        .await?
        .json()
        .await?;
    wait_jobs_done(&base).await;

    let detail: serde_json::Value = client
        .get(format!("{base}/api/repos/remotes-xssproj"))
        .send()
        .await?
        .json()
        .await?;
    let file = detail["branch_snapshots"][0]["file"].as_str().unwrap().to_string();

    let page = client
        .get(format!("{base}/repos/remotes-xssproj/blob/{file}/evil.html"))
        .send()
        .await?;
    assert_eq!(page.status(), 200);
    let html = page.text().await?;
    assert!(!html.contains("<script>alert"), "raw script survived: {html}");
    assert!(html.contains("alert("), "file text should still be shown: {html}");
    Ok(())
}

#[tokio::test]
async fn index_labels_radicle_repositories() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    let repo = root.join("owner-demo");
    fs::create_dir_all(&repo)?;
    fs::write(
        repo.join("repo.json"),
        r#"{"forge":"radicle","name":"demo","added":"2025-01-01T00:00:00Z","default_branch":"main"}"#,
    )?;

    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let html = reqwest::get(format!("{base}/")).await?.text().await?;
    assert!(html.contains("Radicle</span>"), "Radicle forge label missing: {html}");
    Ok(())
}

#[tokio::test]
async fn index_labels_tangled_and_forgejo_hosts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    let cases = [
        ("tangled-demo", "tangled", "https://tangled.org/alice/project.git", "Tangled"),
        ("codeberg-demo", "forgejo", "https://codeberg.org/alice/project.git", "Codeberg"),
        ("gitea-demo", "forgejo", "https://gitea.com/alice/project.git", "Gitea"),
        ("forgejo-demo", "forgejo", "https://git.example.com/alice/project.git", "Forgejo"),
        ("generic-demo", "generic", "https://example.com/alice/project.git", "remote"),
    ];
    for (rel, forge, origin, _) in cases.iter().copied() {
        let dir = root.join(rel);
        fs::create_dir_all(&dir)?;
        let manifest = serde_json::json!({
            "forge": forge,
            "origin": origin,
            "name": rel,
            "added": "2025-01-01T00:00:00Z",
            "default_branch": "main",
        });
        fs::write(dir.join("repo.json"), serde_json::to_vec(&manifest)?)?;
    }

    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let html = reqwest::get(format!("{base}/")).await?.text().await?;
    for (rel, _, _, label) in cases.iter().copied() {
        let marker = format!("data-rel=\"{rel}\"");
        let start = html.find(&marker).unwrap_or_else(|| panic!("card missing for {rel}"));
        let rest = &html[start..];
        let end = rest[marker.len()..]
            .find("data-rel=\"")
            .map(|offset| marker.len() + offset)
            .unwrap_or(rest.len());
        let card = &rest[..end];
        assert!(
            card.contains(&format!(">{label}</a>")),
            "wrong forge label for {rel}: {card}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn settings_platform_filters_roundtrip() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (base, st) = spawn_server(test_cfg(&tmp.path().join("archive"))).await;
    let client = reqwest::Client::new();

    let html = client.get(format!("{base}/settings")).send().await?.text().await?;
    assert!(html.contains("Release binaries"), "settings should have the panel");
    assert!(
        html.contains("name=\"plat_linux-x64\""),
        "settings should offer the linux-x64 checkbox"
    );

    // select via checkboxes plus free-text; "win64" must canonicalize
    let resp = client
        .post(format!("{base}/settings"))
        .form(&[
            ("plat_darwin-arm64", "1"),
            ("plat_linux-x64", "1"),
            ("release_platforms_extra", "win64, riscv64"),
        ])
        .send()
        .await?;
    assert!(resp.status().is_success());

    let platforms = st.cfg().await.releases.platforms.clone();
    assert_eq!(platforms, vec!["darwin-arm64", "linux-x64", "windows-x64", "riscv64"]);

    // and the page reflects the saved selection
    let html2 = client.get(format!("{base}/settings")).send().await?.text().await?;
    assert!(
        html2.contains("name=\"plat_darwin-arm64\" value=\"1\" checked"),
        "saved checkboxes should render checked: {html2}"
    );
    Ok(())
}

#[tokio::test]
async fn settings_verify_toggle_roundtrip() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (base, st) = spawn_server(test_cfg(&tmp.path().join("archive"))).await;
    let client = reqwest::Client::new();

    // Off by default.
    let html = client.get(format!("{base}/settings")).send().await?.text().await?;
    assert!(html.contains("Scheduled checks"), "settings should offer the toggle");
    assert!(
        !html.contains("name=\"verify_enabled\" value=\"1\" checked"),
        "scheduled checks must default to unchecked: {html}"
    );

    // Turn it on with an interval.
    let resp = client
        .post(format!("{base}/settings"))
        .form(&[("verify_enabled", "1"), ("verify_interval_days", "30")])
        .send()
        .await?;
    assert!(resp.status().is_success());
    let cfg = st.cfg().await;
    assert!(cfg.verify.enabled);
    assert_eq!(cfg.verify.interval_days, 30);

    // The page reflects the saved value.
    let html2 = client.get(format!("{base}/settings")).send().await?.text().await?;
    assert!(
        html2.contains("name=\"verify_enabled\" value=\"1\" checked"),
        "saved toggle should render checked: {html2}"
    );

    // Posting without the checkbox turns it back off.
    let resp = client
        .post(format!("{base}/settings"))
        .form(&[("verify_interval_days", "30")])
        .send()
        .await?;
    assert!(resp.status().is_success());
    assert!(!st.cfg().await.verify.enabled);
    Ok(())
}

/// The tags-as-folders and icon toggles round-trip through the settings form.
#[tokio::test]
async fn settings_tag_folders_and_icons_roundtrip() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (base, st) = spawn_server(test_cfg(&tmp.path().join("archive"))).await;
    let client = reqwest::Client::new();

    // both default on/off as documented
    let cfg = st.cfg().await;
    assert!(!cfg.tags.folders);
    assert!(cfg.fetch_icons());

    let resp = client
        .post(format!("{base}/settings"))
        .form(&[("tags_folders", "1")])
        .send()
        .await?;
    assert!(resp.status().is_success());
    let cfg = st.cfg().await;
    assert!(cfg.tags.folders, "tags_folders persisted");
    assert!(!cfg.fetch_icons(), "omitting fetch_icons turns icons off");
    assert_eq!(cfg.icons.enabled, Some(false), "icons key is written explicitly");

    let html = client.get(format!("{base}/settings")).send().await?.text().await?;
    assert!(html.contains("name=\"tags_folders\" value=\"1\" checked"), "{html}");
    assert!(!html.contains("name=\"fetch_icons\" value=\"1\" checked"), "{html}");
    Ok(())
}

/// Saving replaces only the form body, not a full HTML page nested in the form
/// (the old bug left a second `<html>`/topbar inside #settings-area).
#[tokio::test]
async fn settings_save_returns_a_form_fragment() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (base, _st) = spawn_server(test_cfg(&tmp.path().join("archive"))).await;
    let client = reqwest::Client::new();

    let body = client
        .post(format!("{base}/settings"))
        .form(&[("keep_branch", "2"), ("keep_releases", "3")])
        .send()
        .await?
        .text()
        .await?;
    assert!(body.contains("id=\"settings-area\""), "fragment must keep the swap target: {body}");
    assert!(body.contains("settings-actions"), "the save bar must come back with the fragment");
    assert!(!body.contains("<!DOCTYPE"), "no full document in the fragment: {body}");
    assert!(!body.contains("<html"), "no nested html element: {body}");
    assert!(!body.contains("class=\"topbar\""), "no nested topbar: {body}");
    Ok(())
}

/// A release sidecar that already records a downloaded asset must show up on
/// the repo page, in the API, and be downloadable straight from disk.
#[tokio::test]
async fn stored_release_assets_are_listed_and_downloadable() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    let repo = root.join("owner-demo");
    let rel = repo.join("releases").join("v1.0.0");
    fs::create_dir_all(rel.join("assets"))?;

    fs::write(
        repo.join("repo.json"),
        r#"{"forge":"github","name":"demo","added":"2025-01-01T00:00:00Z","default_branch":"main"}"#,
    )?;
    fs::write(
        rel.join("demo-v1.0.0.json"),
        r#"{
          "kind":"release","repo":"owner-demo","origin":"https://github.com/owner/demo",
          "ref":"v1.0.0","version":"1.0.0","commit":"0123456789abcdef0123456789abcdef01234567",
          "archived_at":"2025-01-02T00:00:00Z","archiver_version":"test","format":"zip",
          "assets":[{"name":"demo-linux-x64.tar.gz","platform":"linux-x64","url":"https://example/x","bytes":5,"sha256":"aa","downloaded_at":"2025-01-02T00:00:00Z"}],
          "zip":{"file":"demo-v1.0.0.zip","bytes":0,"sha256":"bb"}
        }"#,
    )?;
    fs::write(rel.join("assets").join("demo-linux-x64.tar.gz"), b"hello")?;

    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let page = client.get(format!("{base}/repos/owner-demo")).send().await?;
    assert_eq!(page.status(), 200);
    let html = page.text().await?;
    assert!(html.contains("demo-linux-x64.tar.gz"), "asset not listed: {html}");
    assert!(html.contains("Linux · x86_64"), "platform label missing: {html}");

    let detail: serde_json::Value = client
        .get(format!("{base}/api/repos/owner-demo"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(detail["releases"][0]["assets"][0]["platform"], "linux-x64");

    let asset = client
        .get(format!(
            "{base}/api/repos/owner-demo/asset/releases/v1.0.0/assets/demo-linux-x64.tar.gz"
        ))
        .send()
        .await?;
    assert_eq!(asset.status(), 200);
    assert_eq!(asset.bytes().await?.as_ref(), b"hello");

    // the asset route refuses files outside releases/<tag>/assets/
    let blocked = client
        .get(format!("{base}/api/repos/owner-demo/asset/repo.json"))
        .send()
        .await?;
    assert_eq!(blocked.status(), 404);
    Ok(())
}

/// A repo nested under a folder named `archive` (or `asset`) must still be
/// routable: the download handlers must not blindly split on the first marker.
#[tokio::test]
async fn repos_under_an_archive_folder_still_route() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    let repo = root.join("cat").join("archive").join("owner-demo");
    let rel = repo.join("releases").join("v1.0.0");
    fs::create_dir_all(rel.join("assets"))?;
    fs::write(
        repo.join("repo.json"),
        r#"{"forge":"github","name":"demo","added":"2025-01-01T00:00:00Z","default_branch":"main"}"#,
    )?;
    fs::write(
        rel.join("demo-v1.0.0.json"),
        r#"{"kind":"release","repo":"cat/archive/owner-demo","origin":"https://github.com/owner/demo","ref":"v1.0.0","version":"1.0.0","commit":"abc","archived_at":"2025-01-02T00:00:00Z","archiver_version":"test","format":"zip","zip":{"file":"demo-v1.0.0.zip","bytes":2,"sha256":"bb"}}"#,
    )?;
    fs::write(rel.join("demo-v1.0.0.zip"), b"PK")?;
    fs::write(rel.join("assets").join("demo-linux-x64.tar.gz"), b"hello")?;

    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();
    let repo_rel = "cat/archive/owner-demo";

    let detail = client
        .get(format!("{base}/api/repos/{repo_rel}"))
        .send()
        .await?;
    assert_eq!(detail.status(), 200, "detail route mis-split the repo path");

    let asset = client
        .get(format!(
            "{base}/api/repos/{repo_rel}/asset/releases/v1.0.0/assets/demo-linux-x64.tar.gz"
        ))
        .send()
        .await?;
    assert_eq!(asset.status(), 200);
    assert_eq!(asset.bytes().await?.as_ref(), b"hello");

    let archive = client
        .get(format!(
            "{base}/api/repos/{repo_rel}/archive/releases/v1.0.0/demo-v1.0.0.zip"
        ))
        .send()
        .await?;
    assert_eq!(archive.status(), 200);
    assert_eq!(archive.bytes().await?.as_ref(), b"PK");
    Ok(())
}

fn extract_verify_id(html: &str) -> u64 {
    let marker = "hx-get=\"/settings/verify/";
    let start = html.find(marker).expect("verify fragment carries a job id") + marker.len();
    let rest = &html[start..];
    let end = rest.find('"').expect("closing quote after job id");
    rest[..end].parse().expect("numeric job id")
}

async fn wait_verify_done(base: &str, id: u64) -> String {
    let client = reqwest::Client::new();
    for _ in 0..100 {
        let html = client
            .get(format!("{base}/settings/verify/{id}"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        if !html.contains("hx-trigger=\"every 1s\"") {
            return html;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("verify job {id} never finished");
}

/// The Settings button runs a full verify and reports the result.
#[tokio::test]
async fn settings_verify_button_reports_integrity() -> Result<()> {
    // sha256("hello")
    const HELLO_SHA: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    let repo = root.join("owner-demo");
    let rel = repo.join("releases").join("v1.0.0");
    fs::create_dir_all(&rel)?;
    fs::write(
        repo.join("repo.json"),
        r#"{"forge":"github","name":"demo","added":"2025-01-01T00:00:00Z","default_branch":"main"}"#,
    )?;
    fs::write(
        rel.join("demo-v1.0.0.json"),
        format!(
            r#"{{"kind":"release","repo":"owner-demo","origin":"https://github.com/owner/demo","ref":"v1.0.0","version":"1.0.0","commit":"abc","archived_at":"2025-01-02T00:00:00Z","archiver_version":"test","format":"zip","zip":{{"file":"demo-v1.0.0.zip","bytes":5,"sha256":"{HELLO_SHA}"}}}}"#
        ),
    )?;
    fs::write(rel.join("demo-v1.0.0.zip"), b"hello")?;

    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let settings = client.get(format!("{base}/settings")).send().await?.text().await?;
    assert!(settings.contains("Archive integrity"), "settings should offer verify");
    assert!(settings.contains("hx-post=\"/settings/verify\""));
    // verify progress is surfaced in the bottom toast
    assert!(settings.contains("hx-post=\"/settings/verify\" hx-target=\"#toast\""), "{settings}");

    // clean archive -> all good
    let first = client
        .post(format!("{base}/settings/verify"))
        .send()
        .await?
        .text()
        .await?;
    assert!(first.contains("spinner"), "running verify should show the spinner: {first}");
    assert!(
        first.contains("id=\"verify-area\" hx-swap-oob=\"innerHTML\""),
        "the report area must be updated out-of-band: {first}"
    );
    let report = wait_verify_done(&base, extract_verify_id(&first)).await;
    assert!(report.contains("Verified 1"), "expected a clean report: {report}");
    assert!(report.contains("No problems found"), "expected the clean note: {report}");
    assert!(!report.contains("badge danger"), "clean report should have no problem rows: {report}");

    // corrupt the zip -> the next verify flags it
    fs::write(rel.join("demo-v1.0.0.zip"), b"tampered!")?;
    let second = client
        .post(format!("{base}/settings/verify"))
        .send()
        .await?
        .text()
        .await?;
    let report = wait_verify_done(&base, extract_verify_id(&second)).await;
    assert!(report.contains("problem"), "expected problems: {report}");
    assert!(report.contains("sha256") || report.contains("size"), "expected a hash/size flag: {report}");
    Ok(())
}

/// "Add all suggested" must adopt every forge/LLM suggestion at once while
/// keeping the repo's own tags.
#[tokio::test]
async fn add_all_suggested_tags_merges_them() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    let repo = root.join("owner-demo");
    fs::create_dir_all(&repo)?;
    fs::write(
        repo.join("repo.json"),
        r#"{"forge":"github","name":"demo","added":"2025-01-01T00:00:00Z","default_branch":"main","tags":["manual"],"suggested_tags":["cli","rust","tooling"]}"#,
    )?;

    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    // before: the purple "Add all" pill leads the suggested row
    let before = client.get(format!("{base}/repos/owner-demo")).send().await?.text().await?;
    assert!(before.contains("suggested-all"), "expected an Add all pill: {before}");
    assert!(before.contains(">Add all</button>"), "{before}");

    let body = client
        .post(format!("{base}/repos/owner-demo/tags"))
        .form(&[("op", "add_suggested")])
        .send()
        .await?
        .text()
        .await?;
    assert!(body.contains("#cli"), "{body}");
    assert!(body.contains("#rust"), "{body}");
    assert!(body.contains("#tooling"), "{body}");
    assert!(!body.contains("suggested-all"), "suggestions should all be adopted: {body}");

    let m: serde_json::Value = serde_json::from_str(&fs::read_to_string(repo.join("repo.json"))?)?;
    let tags: Vec<String> =
        m["tags"].as_array().unwrap().iter().map(|t| t.as_str().unwrap().to_string()).collect();
    assert_eq!(tags, vec!["cli", "manual", "rust", "tooling"]);
    Ok(())
}

/// The gallery offers grid/list view toggles (rendered server-side; the
/// choice itself is client-side via localStorage).
#[tokio::test]
async fn index_offers_grid_and_list_view_toggles() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let archive = tmp.path().join("archive");
    fs::create_dir_all(&archive)?;
    let (base, _st) = spawn_server(test_cfg(&archive)).await;
    let client = reqwest::Client::new();

    let html = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(html.contains("class=\"view-toggle\""), "{html}");
    assert!(html.contains("data-view=\"grid\""), "{html}");
    assert!(html.contains("data-view=\"list\""), "{html}");
    assert!(html.contains("setView('list')"), "{html}");

    // the swapped fragment carries the toggles too
    let frag = client
        .get(format!("{base}/"))
        .header("HX-Request", "true")
        .send()
        .await?
        .text()
        .await?;
    assert!(frag.contains("class=\"view-toggle\""), "{frag}");
    Ok(())
}

/// The repo grid paginates: the first page stops at REPO_PAGE_SIZE and leaves a
/// scroll sentinel pointing at the next offset; /repos/more returns the rest and
/// drops the sentinel once the feed is exhausted. Active filters ride along.
#[tokio::test]
async fn repo_grid_paginates_with_infinite_scroll() -> Result<()> {
    let page_size = reposilo::web::views::REPO_PAGE_SIZE;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    for i in 0..(page_size + 5) {
        let dir = root.join(format!("owner-repo{i:03}"));
        fs::create_dir_all(&dir)?;
        let manifest = serde_json::json!({
            "forge": "generic",
            "name": format!("repo{i:03}"),
            "added": "2025-01-01T00:00:00Z",
            "default_branch": "main",
            "tags": ["bulk"],
        });
        fs::write(dir.join("repo.json"), serde_json::to_vec(&manifest)?)?;
    }
    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let first = client.get(format!("{base}/")).send().await?.text().await?;
    assert_eq!(first.matches("data-rel=\"").count(), page_size, "first page card count");
    assert!(first.contains("hx-trigger=\"revealed\""), "sentinel missing: {first}");
    assert!(
        first.contains(&format!("offset={page_size}")),
        "sentinel should point at the next offset"
    );

    let second = client
        .get(format!("{base}/repos/more?offset={page_size}"))
        .send()
        .await?
        .text()
        .await?;
    assert_eq!(second.matches("data-rel=\"").count(), 5, "second page card count");
    assert!(!second.contains("hx-trigger=\"revealed\""), "sentinel should be gone at the end");

    // active filters are carried into the sentinel so the feed stays consistent
    let filtered = client.get(format!("{base}/?tags=bulk")).send().await?.text().await?;
    assert!(
        filtered.contains("/repos/more?tags=bulk"),
        "filters lost in the sentinel url: {filtered}"
    );
    Ok(())
}

/// Gallery cards expose hover quick actions: force-refresh and open-origin.
#[tokio::test]
async fn gallery_card_has_quick_actions() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    let repo = root.join("owner-demo");
    fs::create_dir_all(&repo)?;
    fs::write(
        repo.join("repo.json"),
        r#"{"forge":"github","name":"demo","added":"2025-01-01T00:00:00Z","default_branch":"main","origin":"https://github.com/owner/demo.git"}"#,
    )?;

    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();
    let html = client.get(format!("{base}/")).send().await?.text().await?;

    assert!(html.contains("card-actions"), "card actions missing: {html}");
    assert!(
        html.contains("card-actions\" draggable=\"false\""),
        "action slot must not start a card drag: {html}"
    );
    assert!(html.contains(r#"hx-post="/repos/owner-demo/refresh""#), "{html}");
    assert!(html.contains(r#"href="https://github.com/owner/demo.git""#), "{html}");
    assert!(
        html.contains(r#"<p class="card-desc"></p>"#),
        "empty README description must still reserve its card slot: {html}"
    );

    // unidentified repos (no origin) only get the refresh action
    let mystery = root.join("_unknown/mystery");
    fs::create_dir_all(&mystery)?;
    fs::write(
        mystery.join("repo.json"),
        r#"{"forge":"generic","name":"mystery","added":"2025-01-01T00:00:00Z","default_branch":"main","unidentified":true}"#,
    )?;
    let (base2, _st2) = spawn_server(test_cfg(&root)).await;
    let page = reqwest::get(format!("{base2}/")).await?.text().await?;
    assert!(page.contains(r#"hx-post="/repos/_unknown/mystery/refresh""#), "{page}");
    assert_eq!(
        page.matches(r#"title="Open origin""#).count(),
        1,
        "only the repo with an origin gets the action: {page}"
    );
    Ok(())
}

/// POST /repos/{rel}/favorite flips the flag on the manifest on disk and
/// hands back the card markup, so the grid can swap it in place.
#[tokio::test]
async fn favorite_toggle_flips_the_flag_and_returns_the_card() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    write_min_repo(&root, "owner-demo", "demo");
    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    // mark favorite: the manifest on disk flips and the card comes back
    let resp = client
        .post(format!("{base}/repos/owner-demo/favorite"))
        .form(&[("on", "1")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    let body = resp.text().await?;
    assert!(body.contains(r#"data-rel="owner-demo""#), "card markup missing: {body}");
    let m: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("owner-demo/repo.json"))?)?;
    assert_eq!(m["favorite"], true);

    // unmark: "0" clears the flag; false is skipped on serialize
    let body = client
        .post(format!("{base}/repos/owner-demo/favorite"))
        .form(&[("on", "0")])
        .send()
        .await?
        .text()
        .await?;
    assert!(body.contains(r#"data-rel="owner-demo""#), "{body}");
    let m: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("owner-demo/repo.json"))?)?;
    assert_eq!(m.get("favorite"), None, "false favorite is omitted from the manifest");

    // an unknown repo is a plain 404
    let resp = client
        .post(format!("{base}/repos/no-such-repo/favorite"))
        .form(&[("on", "1")])
        .send()
        .await?;
    assert_eq!(resp.status(), 404);

    Ok(())
}

/// Favorited repos ride to the front of the grid, with the index's stable
/// order kept inside each group.
#[tokio::test]
async fn favorited_repos_sort_first_in_the_grid() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    write_min_repo(&root, "aaa-plain", "plain");
    write_min_repo(&root, "zzz-fav", "fav");
    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let pos = |html: &str, rel: &str| html.find(rel).expect("repo in grid");
    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(
        pos(&page, "aaa-plain") < pos(&page, "zzz-fav"),
        "plain index order before any favoriting"
    );

    client
        .post(format!("{base}/repos/zzz-fav/favorite"))
        .form(&[("on", "1")])
        .send()
        .await?;

    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(
        pos(&page, "zzz-fav") < pos(&page, "aaa-plain"),
        "the favorited repo must lead the grid"
    );
    Ok(())
}

/// User-chosen color labels round-trip through the manifest and render as a
/// colored dot badge on the card and detail header.
#[tokio::test]
async fn metadata_color_badge_roundtrips() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    let repo = root.join("owner-demo");
    fs::create_dir_all(&repo)?;
    fs::write(
        repo.join("repo.json"),
        r#"{"forge":"github","name":"demo","added":"2025-01-01T00:00:00Z","default_branch":"main"}"#,
    )?;

    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{base}/repos/owner-demo/metadata"))
        .form(&[("name", "demo"), ("description", ""), ("notes", ""), ("color", "blue")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);

    let m: serde_json::Value = serde_json::from_str(&fs::read_to_string(repo.join("repo.json"))?)?;
    assert_eq!(m["color"], "blue");

    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(page.contains("card tinted"), "card should be tinted: {page}");
    assert!(page.contains("--tint: #3992c4"), "card should carry the blue tint: {page}");
    let detail = client.get(format!("{base}/repos/owner-demo")).send().await?.text().await?;
    assert!(detail.contains("panel tinted"), "About panel should be tinted: {detail}");
    assert!(detail.contains("--tint: #3992c4"), "About panel should carry the blue tint: {detail}");
    assert!(
        detail.contains("/repos/owner-demo/edit"),
        "detail should offer the shared edit dialog: {detail}"
    );
    let edit = client.get(format!("{base}/repos/owner-demo/edit")).send().await?.text().await?;
    assert!(edit.contains("name=\"color\""), "edit dialog should offer color swatches: {edit}");

    // clearing the color removes the badge
    client
        .post(format!("{base}/repos/owner-demo/metadata"))
        .form(&[("name", "demo"), ("description", ""), ("notes", ""), ("color", "")])
        .send()
        .await?;
    let m2: serde_json::Value = serde_json::from_str(&fs::read_to_string(repo.join("repo.json"))?)?;
    assert!(m2["color"].is_null(), "empty color should clear the badge: {m2}");
    Ok(())
}

/// The single-repo edit dialog edits identity, schedule, retention and color,
/// including the archive-only "never update" value.
#[tokio::test]
async fn repo_edit_dialog_updates_the_whole_record() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    write_min_repo(&root, "owner-demo", "demo");
    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let modal = client
        .get(format!("{base}/repos/owner-demo/edit"))
        .send()
        .await?
        .text()
        .await?;
    assert!(modal.contains("id=\"repo-edit-modal\""), "edit modal missing: {modal}");
    assert!(modal.contains("name=\"schedule_days\""), "schedule field missing: {modal}");
    assert!(modal.contains("Days per remote check"), "schedule label should be explicit: {modal}");
    assert!(modal.contains("name=\"keep_branch\""), "snapshot retention missing: {modal}");
    assert!(modal.contains("name=\"keep_releases\""), "release retention missing: {modal}");
    assert!(modal.contains("name=\"display_name\""), "display name field missing: {modal}");
    assert!(!modal.contains("name=\"name\""), "edit dialog must not rename the real repo: {modal}");
    assert!(modal.contains("name=\"tags\""), "tags field missing: {modal}");
    assert!(modal.contains("name=\"branches\""), "branches field missing: {modal}");
    assert!(modal.contains("0 = never update automatically"), "never-update hint missing: {modal}");

    let resp = client
        .post(format!("{base}/repos/owner-demo/edit"))
        .form(&[
            ("display_name", "Demo Nickname"),
            ("tags", "cli, rust, cli"),
            ("branches", "main, develop, main"),
            ("description", "edited description"),
            ("notes", "edited notes"),
            ("origin", ""),
            ("folder", ""),
            ("schedule_days", "0"),
            ("keep_branch", "5"),
            ("keep_releases", "-1"),
            ("color", "purple"),
        ])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers().get("HX-Redirect").is_some(),
        "modal save should redirect to the refreshed detail page"
    );

    let m: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("owner-demo/repo.json"))?)?;
    assert_eq!(m["name"], "demo");
    assert_eq!(m["display_name"], "Demo Nickname");
    assert_eq!(m["tags"], serde_json::json!(["cli", "rust"]));
    assert_eq!(m["branches"], serde_json::json!(["main", "develop"]));
    assert_eq!(m["description"], "edited description");
    assert_eq!(m["notes"], "edited notes");
    assert_eq!(m["schedule"]["interval_days"], 0);
    assert_eq!(m["retention"]["keep_branch_snapshots"], 5);
    assert_eq!(m["retention"]["keep_releases"], -1);
    assert_eq!(m["color"], "purple");

    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(page.contains(">Demo Nickname<"), "card should use the display name: {page}");
    assert!(!page.contains("href=\"/repos/Demo Nickname\""), "display name must not change the link: {page}");

    let detail = client
        .get(format!("{base}/repos/owner-demo"))
        .send()
        .await?
        .text()
        .await?;
    assert!(detail.contains("Demo Nickname"), "detail should use the display name: {detail}");
    assert!(detail.contains("Never (manual refresh only)"), "{detail}");
    assert!(detail.contains("Keep newest 5 snapshot(s)"), "{detail}");
    assert!(detail.contains("keep all releases"), "{detail}");
    let edit_at = detail.find("/repos/owner-demo/edit").expect("edit action");
    let refresh_at = detail.find("/repos/owner-demo/refresh").expect("refresh action");
    let delete_at = detail.find("/repos/owner-demo/delete").expect("delete action");
    assert!(
        edit_at < refresh_at && refresh_at < delete_at,
        "Actions must be Edit, Force Refresh, Delete"
    );
    Ok(())
}

/// Bulk edit applies only shared fields and leaves per-repo identity alone.
#[tokio::test]
async fn bulk_edit_updates_schedule_retention_and_color() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    write_min_repo(&root, "owner-a", "a");
    write_min_repo(&root, "owner-b", "b");
    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let modal = client
        .get(format!("{base}/repos/bulk/edit"))
        .send()
        .await?
        .text()
        .await?;
    assert!(modal.contains("Edit selection"), "{modal}");
    assert!(modal.contains("Leave fields blank to keep current values."), "{modal}");
    assert!(modal.contains("Days per remote check"), "schedule label should be explicit: {modal}");
    assert!(modal.contains("placeholder=\"—\""), "blank fields need a clear placeholder: {modal}");
    assert!(!modal.contains("type=\"checkbox\""), "bulk edit should not use enable checkboxes: {modal}");
    assert!(modal.contains("name=\"color\""), "bulk color picker missing: {modal}");
    assert!(!modal.contains("name=\"origin\""), "bulk edit must not edit origin: {modal}");

    let rels = serde_json::json!(["owner-a", "owner-b"]).to_string();
    let resp = client
        .post(format!("{base}/repos/bulk/edit"))
        .form(&[
            ("repos", rels.as_str()),
            ("schedule_days", "0"),
            ("keep_branch", "2"),
            ("keep_releases", "-1"),
            ("color", "red"),
        ])
        .send()
        .await?;
    let body = resp.text().await?;
    assert!(body.contains("Updated 2 repositories"), "{body}");

    for rel in ["owner-a", "owner-b"] {
        let m: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join(rel).join("repo.json"))?)?;
        assert_eq!(m["name"], if rel == "owner-a" { "a" } else { "b" });
        assert_eq!(m["schedule"]["interval_days"], 0);
        assert_eq!(m["retention"]["keep_branch_snapshots"], 2);
        assert_eq!(m["retention"]["keep_releases"], -1);
        assert_eq!(m["color"], "red");
    }
    // "None" is an explicit no-tint choice, not just "clear the user color".
    let resp = client
        .post(format!("{base}/repos/bulk/edit"))
        .form(&[("repos", rels.as_str()), ("color", "none")])
        .send()
        .await?;
    let body = resp.text().await?;
    assert!(body.contains("Updated 2 repositories"), "{body}");
    for rel in ["owner-a", "owner-b"] {
        let m: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join(rel).join("repo.json"))?)?;
        assert_eq!(m["color"], "none");
        // Blank fields must not overwrite values set by the previous bulk edit.
        assert_eq!(m["schedule"]["interval_days"], 0);
        assert_eq!(m["retention"]["keep_branch_snapshots"], 2);
        assert_eq!(m["retention"]["keep_releases"], -1);
    }
    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(!page.contains("card tinted"), "None should remove card tints: {page}");

    // With every field left on "unchanged", the form is a no-op.
    let resp = client
        .post(format!("{base}/repos/bulk/edit"))
        .form(&[("repos", rels.as_str()), ("color", "__keep")])
        .send()
        .await?;
    assert!(resp.text().await?.contains("Choose at least one field to change"));
    Ok(())
}

/// A stored owner avatar is served from the archive and shown on the card and
/// detail header. Repos without one 404 and show no icon.
#[tokio::test]
async fn repo_icon_is_stored_and_served() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    let repo = root.join("owner-demo");
    let plain = root.join("owner-plain");
    let empty = root.join("owner-empty");
    fs::create_dir_all(&repo)?;
    fs::create_dir_all(&plain)?;
    fs::create_dir_all(&empty)?;
    fs::write(
        repo.join("repo.json"),
        r#"{"forge":"github","name":"demo","added":"2025-01-01T00:00:00Z","default_branch":"main"}"#,
    )?;
    fs::write(
        plain.join("repo.json"),
        r#"{"forge":"github","name":"plain","added":"2025-01-01T00:00:00Z","default_branch":"main"}"#,
    )?;
    fs::write(
        empty.join("repo.json"),
        r#"{"forge":"github","name":"empty","added":"2025-01-01T00:00:00Z","default_branch":"main"}"#,
    )?;
    let icon: &[u8] = b"\x89PNG\r\n\x1a\nfake-avatar-bytes";
    fs::write(repo.join("icon"), icon)?;
    // zero-byte marker = "checked, no avatar" -> not an icon
    fs::write(empty.join("icon"), b"")?;

    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let resp = client.get(format!("{base}/repo-icon/owner-demo")).send().await?;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers().get("content-type").unwrap().to_str().unwrap(), "image/png");
    assert_eq!(resp.bytes().await?.as_ref(), icon);

    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(page.contains(r#"src="/repo-icon/owner-demo""#), "card icon missing: {page}");
    assert!(!page.contains(r#"src="/repo-icon/owner-plain""#), "plain repo should have no icon: {page}");
    assert!(!page.contains(r#"src="/repo-icon/owner-empty""#), "zero-byte marker is not an icon: {page}");

    let detail = client.get(format!("{base}/repos/owner-demo")).send().await?.text().await?;
    assert!(detail.contains("repo-icon-lg"), "detail icon missing: {detail}");
    assert!(detail.contains(r#"src="/repo-icon/owner-demo""#), "{detail}");

    assert_eq!(
        client.get(format!("{base}/repo-icon/owner-plain")).send().await?.status(),
        404
    );
    // a zero-byte marker file must not be served either
    assert_eq!(
        client.get(format!("{base}/repo-icon/owner-empty")).send().await?.status(),
        404
    );
    Ok(())
}

fn write_min_repo(root: &Path, rel: &str, name: &str) {
    let dir = root.join(rel);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("repo.json"),
        format!(r#"{{"forge":"generic","name":"{name}","added":"2025-01-01T00:00:00Z","default_branch":"main"}}"#),
    )
    .unwrap();
}

fn read_tags(root: &Path, rel: &str) -> Vec<String> {
    let raw = fs::read_to_string(root.join(rel).join("repo.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    v["tags"]
        .as_array()
        .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Bulk tag, move and delete across several repos, plus the selection UI.
#[tokio::test]
async fn bulk_operations_tag_move_and_delete() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    write_min_repo(&root, "owner-a", "a");
    write_min_repo(&root, "owner-b", "b");
    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    // The grid renders the selection controls.
    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(page.contains("id=\"bulk-bar\""), "bulk bar missing: {page}");
    assert!(page.contains("class=\"bulk-check\""), "selection checkboxes missing");
    assert!(page.contains("hx-post=\"/repos/bulk\""), "bulk action buttons missing");

    let rels = serde_json::json!(["owner-a", "owner-b"]).to_string();

    // Add a tag to both.
    let resp = client
        .post(format!("{base}/repos/bulk"))
        .form(&[("action", "tag_add"), ("repos", rels.as_str()), ("tag", "bulk")])
        .send()
        .await?;
    assert!(resp.status().is_success());
    let body = resp.text().await?;
    assert!(body.contains("added to 2 repositories"), "{body}");
    assert_eq!(read_tags(&root, "owner-a"), vec!["bulk"]);
    assert_eq!(read_tags(&root, "owner-b"), vec!["bulk"]);

    // Remove it again.
    let resp = client
        .post(format!("{base}/repos/bulk"))
        .form(&[("action", "tag_remove"), ("repos", rels.as_str()), ("tag", "bulk")])
        .send()
        .await?;
    let body = resp.text().await?;
    assert!(body.contains("removed from 2 repositories"), "{body}");
    assert!(read_tags(&root, "owner-a").is_empty());

    // Move both into a folder.
    let resp = client
        .post(format!("{base}/repos/bulk"))
        .form(&[("action", "move"), ("repos", rels.as_str()), ("folder", "cat")])
        .send()
        .await?;
    let body = resp.text().await?;
    assert!(body.contains("Moved 2 repositories"), "{body}");
    assert!(root.join("cat/owner-a/repo.json").exists(), "owner-a not moved");
    assert!(root.join("cat/owner-b/repo.json").exists(), "owner-b not moved");

    // Delete one from the index but keep its files.
    let one = serde_json::json!(["cat/owner-a"]).to_string();
    let resp = client
        .post(format!("{base}/repos/bulk"))
        .form(&[("action", "delete"), ("repos", one.as_str())])
        .send()
        .await?;
    let body = resp.text().await?;
    assert!(body.contains("Removed 1 repositories"), "{body}");
    assert!(!root.join("cat/owner-a/repo.json").exists(), "manifest should be gone");
    assert!(root.join("cat/owner-a").exists(), "files should be kept by default");
    assert!(root.join("cat/owner-b/repo.json").exists(), "owner-b should be untouched");
    Ok(())
}

/// An empty selection and an unknown action are rejected without touching disk.
#[tokio::test]
async fn bulk_rejects_empty_selection_and_bad_action() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    write_min_repo(&root, "owner-a", "a");
    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{base}/repos/bulk"))
        .form(&[("action", "tag_add"), ("repos", "[]"), ("tag", "x")])
        .send()
        .await?;
    assert!(resp.text().await?.contains("Select at least one repository"));

    let resp = client
        .post(format!("{base}/repos/bulk"))
        .form(&[("action", "explode"), ("repos", "[\"owner-a\"]")])
        .send()
        .await?;
    assert!(resp.text().await?.contains("Unknown bulk action"));

    let resp = client
        .post(format!("{base}/repos/bulk"))
        .form(&[("action", "tag_add"), ("repos", "[\"owner-a\"]"), ("tag", "  ")])
        .send()
        .await?;
    assert!(resp.text().await?.contains("Enter a tag first"));
    Ok(())
}

fn write_repo_with_origin(root: &Path, rel: &str, name: &str, origin: &str) {
    let dir = root.join(rel);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("repo.json"),
        format!(
            r#"{{"forge":"generic","name":"{name}","added":"2025-01-01T00:00:00Z","default_branch":"master","origin":"{origin}"}}"#
        ),
    )
    .unwrap();
}

/// Bulk refresh must actually queue the jobs and archive each repo.
#[tokio::test]
async fn bulk_refresh_archives_every_selected_repo() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    let remote = make_remote(tmp.path(), "bulkproj");
    let origin = format!("file://{}", remote.display());
    write_repo_with_origin(&root, "owner-a", "a", &origin);
    write_repo_with_origin(&root, "owner-b", "b", &origin);
    // One permit for two repos exercises the shared refresh semaphore.
    let mut cfg = test_cfg(&root);
    cfg.scheduler.max_concurrent = 1;
    let (base, _st) = spawn_server(cfg).await;
    let client = reqwest::Client::new();

    let rels = serde_json::json!(["owner-a", "owner-b"]).to_string();
    let resp = client
        .post(format!("{base}/repos/bulk"))
        .form(&[("action", "refresh"), ("repos", rels.as_str())])
        .send()
        .await?;
    let body = resp.text().await?;
    assert!(body.contains("Refresh queued for 2 repositories"), "{body}");

    // Wait for the (real) clones to produce snapshots.
    for _ in 0..200 {
        if root.join("owner-a/branch/master").is_dir() && root.join("owner-b/branch/master").is_dir() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("bulk refresh did not archive both repos");
}

/// The bulk bar is buttons only; tag and move now live in modals.
#[tokio::test]
async fn bulk_modals_render() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    write_min_repo(&root, "owner-a", "a");
    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let tag = client.get(format!("{base}/repos/bulk/tag")).send().await?.text().await?;
    assert!(tag.contains("id=\"bulk-modal\""), "tag modal missing: {tag}");
    assert!(tag.contains("id=\"bulk-tag-input\""));
    assert!(tag.contains("tag_add") && tag.contains("tag_remove"));

    let mv = client.get(format!("{base}/repos/bulk/move")).send().await?.text().await?;
    assert!(mv.contains("id=\"bulk-modal\""), "move modal missing: {mv}");
    assert!(mv.contains("id=\"bulk-move-folder\""));
    assert!(mv.contains("action:\"move\""));

    let page = client.get(format!("{base}/")).send().await?.text().await?;
    assert!(!page.contains("id=\"bulk-tag\""), "bar should not carry an inline tag input");
    assert!(!page.contains("id=\"bulk-folder\""), "bar should not carry an inline folder input");
    assert!(page.contains("hx-get=\"/repos/bulk/tag\""), "Tag button missing");
    assert!(page.contains("hx-get=\"/repos/bulk/move\""), "Move button missing");
    Ok(())
}

/// Storage totals and rate-limit status must appear in /api/stats and on /stats.
#[tokio::test]
async fn stats_report_storage_and_rate_limits() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    write_min_repo(&root, "owner-demo", "demo");
    let branch = root.join("owner-demo/branch/main");
    fs::create_dir_all(&branch)?;
    fs::write(
        branch.join("demo-main@2025-01-01_abc.json"),
        r#"{"kind":"branch-snapshot","repo":"owner-demo","origin":"file:///r/demo","ref":"main","commit":"abc","archived_at":"2025-01-01T00:00:00Z","format":"zip","zip":{"file":"demo-main@2025-01-01_abc.zip","bytes":2048,"sha256":"a"}}"#,
    )?;

    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let stats: serde_json::Value =
        client.get(format!("{base}/api/stats")).send().await?.json().await?;
    assert_eq!(stats["totals"]["archive_bytes"], 2048, "{stats}");
    assert_eq!(stats["totals"]["snapshot_bytes"], 2048, "{stats}");
    assert_eq!(stats["totals"]["largest_repos"][0]["rel"], "owner-demo");
    assert!(stats["totals"]["rate_limited"].is_number(), "{stats}");
    assert!(stats["totals"]["requests_skipped"].is_number(), "{stats}");
    assert!(stats["totals"]["paused_hosts"].is_array(), "{stats}");

    let page = client.get(format!("{base}/stats")).send().await?.text().await?;
    assert!(page.contains("Storage"), "storage section missing");
    assert!(page.contains("Largest repositories"), "largest repos table missing");
    assert!(page.contains("Remote rate limits"), "rate-limit section missing");
    assert!(page.contains("No hosts are paused right now."));
    Ok(())
}

/// Viewing /notifications reads everything: the bell count drops to zero and
/// the marker survives a restart even when no user accounts are configured.
#[tokio::test]
async fn viewing_notifications_clears_the_bell_without_accounts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    fs::create_dir_all(&root)?;
    let (base, st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    st.push_notification(
        "new_release",
        "owner-demo",
        "new release 1.0.0".into(),
        None,
        Some("snap-demo-v1.0.0".to_string()),
    )
    .await;
    st.push_notification("new_snapshot", "owner-demo", "3 new commits".into(), None, None)
        .await;

    let bell = client.get(format!("{base}/api/bell")).send().await?.text().await?;
    assert_eq!(bell, "2", "two unread notifications before viewing");

    let page = client.get(format!("{base}/notifications")).send().await?.text().await?;
    assert!(page.contains("new release 1.0.0"), "notification body missing");
    assert!(page.contains("3 new commits"), "second notification missing");

    let bell = client.get(format!("{base}/api/bell")).send().await?.text().await?;
    assert!(bell.is_empty(), "bell must clear after viewing, got {bell:?}");

    // a new notification after viewing shows up again (state advanced, not reset)
    st.push_notification("remote_gone", "owner-demo", "remote gone".into(), None, None)
        .await;
    let bell = client.get(format!("{base}/api/bell")).send().await?.text().await?;
    assert_eq!(bell, "1");

    // the read marker is persisted: a fresh state over the same root stays clear
    let st2 = Arc::new(AppState::new(test_cfg(&root), None).await?);
    assert_eq!(st2.notification_count(None).await, 1, "only the post-read item is unread");
    Ok(())
}

/// The notification list paginates the same way as the repo grid.
#[tokio::test]
async fn notifications_paginate() -> Result<()> {
    let page = reposilo::web::views::NOTIF_PAGE_SIZE;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    fs::create_dir_all(&root)?;
    let (base, st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let seed = page + 7;
    for i in 0..seed {
        st.push_notification("new_snapshot", "owner-repo", format!("item {i}"), None, None)
            .await;
    }

    let first = client.get(format!("{base}/notifications")).send().await?.text().await?;
    assert_eq!(first.matches("class=\"panel notification").count(), page, "first page size");
    assert!(first.contains("hx-trigger=\"revealed\""), "sentinel missing: {first}");
    assert!(
        first.contains(&format!("offset={page}")),
        "sentinel should point at the next offset"
    );
    assert!(first.contains("week="), "sentinel should carry the week cutoff: {first}");

    let more = client
        .get(format!("{base}/notifications/more?offset={page}"))
        .send()
        .await?
        .text()
        .await?;
    assert_eq!(more.matches("class=\"panel notification").count(), 7, "second page size");
    assert!(!more.contains("hx-trigger=\"revealed\""), "sentinel should be gone at the end");
    Ok(())
}

/// Creating a folder over a directory that exists without a manifest (an empty
/// leftover from a move) adopts it instead of refusing with "already exists".
#[tokio::test]
async fn folder_create_adopts_an_existing_directory() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let archive = tmp.path().join("archive");
    fs::create_dir_all(archive.join("orphan").join("deep"))?;
    let (base, _st) = spawn_server(test_cfg(&archive)).await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{base}/folders/create"))
        .form(&[("parent", ""), ("name", "orphan"), ("icon", "")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    assert!(archive.join("orphan/folder.json").exists(), "existing dir adopted");

    let resp = client
        .post(format!("{base}/folders/create"))
        .form(&[("parent", "orphan"), ("name", "deep"), ("icon", "")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    assert!(archive.join("orphan/deep/folder.json").exists());

    // now that it has a manifest, a second create is refused
    let body = client
        .post(format!("{base}/folders/create"))
        .form(&[("parent", ""), ("name", "orphan"), ("icon", "")])
        .send()
        .await?
        .text()
        .await?;
    assert!(body.contains("already exists"), "{body}");
    Ok(())
}

/// `[tags] folders = true`: the folder a repo is placed in contributes its
/// path segments as tags.
#[tokio::test]
async fn folder_path_contributes_tags_when_enabled() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let remote = make_remote(tmp.path(), "tagdir");
    let mut cfg = test_cfg(&tmp.path().join("archive"));
    cfg.tags.folders = true;
    let (base, _st) = spawn_server(cfg).await;
    let client = reqwest::Client::new();

    client
        .post(format!("{base}/repos/add"))
        .form(&[
            ("url", file_url(&remote).as_str()),
            ("tags", "cool"),
            ("folder", "games/tools"),
        ])
        .send()
        .await?;
    wait_jobs_done(&base).await;

    let repo = tmp.path().join("archive/games/tools/remotes-tagdir");
    assert!(repo.join("repo.json").exists(), "repo is filed in the folder");
    let m: serde_json::Value = serde_json::from_str(&fs::read_to_string(repo.join("repo.json"))?)?;
    let tags: Vec<String> = m["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap().to_string())
        .collect();
    assert!(tags.contains(&"games".to_string()), "{tags:?}");
    assert!(tags.contains(&"tools".to_string()), "{tags:?}");
    assert!(tags.contains(&"cool".to_string()), "the manual tag is kept: {tags:?}");

    // moving to another folder swaps the location-derived tags
    let resp = client
        .post(format!("{base}/repos/games/tools/remotes-tagdir/metadata"))
        .form(&[("folder", "apps/tools"), ("name", "TagDir"), ("description", ""), ("notes", "")])
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    let repo = tmp.path().join("archive/apps/tools/remotes-tagdir");
    assert!(repo.join("repo.json").exists());
    let m: serde_json::Value = serde_json::from_str(&fs::read_to_string(repo.join("repo.json"))?)?;
    let tags: Vec<String> = m["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap().to_string())
        .collect();
    assert!(tags.contains(&"apps".to_string()), "{tags:?}");
    assert!(tags.contains(&"tools".to_string()), "{tags:?}");
    assert!(tags.contains(&"cool".to_string()), "{tags:?}");
    assert!(!tags.contains(&"games".to_string()), "old folder tag is dropped: {tags:?}");
    Ok(())
}

/// Dynamic fragments that fail should report the problem in place, not return a
/// 500 or leave a dead swap target. These paths never touch the network.
#[tokio::test]
async fn dynamic_fragments_report_errors_in_place() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    fs::create_dir_all(&root)?;
    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    // the folder form close is a no-op that clears the modal target
    let close = client.get(format!("{base}/folders/close")).send().await?;
    assert_eq!(close.status(), 200);
    assert!(close.text().await?.is_empty(), "close should return an empty fragment");

    // an unknown import scan is reported inline instead of erroring
    let suggest = client
        .get(format!("{base}/import/suggest?scan=999&i=0"))
        .send()
        .await?
        .text()
        .await?;
    assert!(suggest.contains("Unknown scan"), "expected inline scan error: {suggest}");

    // llama.cpp is off by default, so both LLM entry points say so clearly
    let llm = client
        .post(format!("{base}/import/llm"))
        .form(&[("scan", "1"), ("i", "0")])
        .send()
        .await?
        .text()
        .await?;
    assert!(llm.contains("not enabled"), "expected disabled note: {llm}");

    let autotag = client.post(format!("{base}/api/autotag")).send().await?;
    assert_eq!(autotag.status(), 400, "autotag should be rejected when LLM is off");
    Ok(())
}

/// With llama.cpp enabled but no untagged repos, autotag stops before any LLM
/// call and reports the cheap no-op.
#[tokio::test]
async fn autotag_is_a_noop_without_untagged_repos() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    fs::create_dir_all(&root)?;
    let mut cfg = test_cfg(&root);
    cfg.llm.enabled = true;
    let (base, _st) = spawn_server(cfg).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/api/autotag"))
        .send()
        .await?;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await?;
    assert_eq!(body["message"], "no untagged repos");
    Ok(())
}

/// Solid-color PNG used by the migration tests.
fn write_test_png(path: &Path, rgb: [u8; 3]) {
    let img = image::RgbaImage::from_pixel(16, 16, image::Rgba([rgb[0], rgb[1], rgb[2], 255]));
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap();
    fs::write(path, buf.into_inner()).unwrap();
}

/// The settings page reports the archive schema and migrates outdated manifests
/// on demand, backfilling the card color from a stored icon.
#[tokio::test]
async fn settings_migrate_backfills_card_colors() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    let repo = root.join("owner-demo");
    fs::create_dir_all(&repo)?;
    // a solid red icon plus a manifest written before the schema field existed
    write_test_png(&repo.join("icon"), [220, 40, 30]);
    fs::write(
        repo.join("repo.json"),
        r#"{"forge":"github","name":"demo","added":"2025-01-01T00:00:00Z","default_branch":"main"}"#,
    )?;
    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let page = client.get(format!("{base}/settings")).send().await?.text().await?;
    assert!(page.contains("Archive schema"), "schema section missing: {page}");
    assert!(page.contains("Repositories needing migration"), "{page}");

    let body = client
        .post(format!("{base}/settings/migrate"))
        .send()
        .await?
        .text()
        .await?;
    assert!(body.contains("/repos/job-status/"), "expected a job fragment: {body}");
    wait_jobs_done(&base).await;

    let m: serde_json::Value = serde_json::from_str(&fs::read_to_string(repo.join("repo.json"))?)?;
    assert_eq!(m["schema"], reposilo::migrations::SCHEMA_VERSION);
    assert!(
        m["auto_color"].as_str().is_some_and(|c| c.starts_with('#')),
        "expected a derived tint, got {}",
        m["auto_color"]
    );
    Ok(())
}

/// Deep links jump to the exact snapshot, and the kind tabs filter the feed.
#[tokio::test]
async fn notifications_deep_link_and_kind_tabs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    fs::create_dir_all(&root)?;
    let (base, st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    st.push_notification(
        "new_release",
        "owner-demo",
        "release one".into(),
        None,
        Some("snap-demo-v1.0.0".into()),
    )
    .await;
    st.push_notification(
        "new_snapshot",
        "owner-demo",
        "snap one".into(),
        None,
        Some("snap-demo-main-abc".into()),
    )
    .await;
    st.push_notification("remote_gone", "owner-demo", "gone".into(), None, None)
        .await;
    st.push_notification("corrupt", "", "bad zip".into(), None, None).await;

    let page = client.get(format!("{base}/notifications")).send().await?.text().await?;
    assert!(
        page.contains("href=\"/repos/owner-demo#snap-demo-v1.0.0\""),
        "release deep link missing: {page}"
    );
    assert!(
        page.contains("href=\"/repos/owner-demo#snap-demo-main-abc\""),
        "snapshot deep link missing: {page}"
    );
    assert!(page.contains("notif-tabs"), "tabs missing: {page}");
    assert!(page.contains("Releases <span class=\"count\" title=\"notifications in the past week\">1</span>"), "{page}");
    assert!(page.contains("Snapshots <span class=\"count\" title=\"notifications in the past week\">1</span>"), "{page}");
    assert!(page.contains("Errors <span class=\"count\" title=\"notifications in the past week\">2</span>"), "{page}");

    // the release tab hides everything else
    let rel = client
        .get(format!("{base}/notifications?kind=release"))
        .send()
        .await?
        .text()
        .await?;
    assert!(rel.contains("release one"), "{rel}");
    assert!(!rel.contains("snap one"), "snapshot leaked into the release tab: {rel}");
    assert!(!rel.contains("bad zip"), "corrupt leaked into the release tab: {rel}");

    // the scroll sentinel keeps the active filter
    let more = client
        .get(format!("{base}/notifications/more?kind=release&offset=0"))
        .send()
        .await?
        .text()
        .await?;
    assert!(more.contains("release one"), "{more}");
    assert!(!more.contains("snap one"), "{more}");
    Ok(())
}

/// The Favorites tab narrows the list to notifications whose repo is favorited
/// in the index, and the tab strip always offers it.
#[tokio::test]
async fn notifications_favorites_filter() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    fs::create_dir_all(&root)?;
    write_min_repo(&root, "owner-fav", "fav");
    write_min_repo(&root, "owner-plain", "plain");
    let (base, st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    st.push_notification("new_release", "owner-fav", "fav release".into(), None, None).await;
    st.push_notification("new_release", "owner-plain", "plain release".into(), None, None).await;
    st.push_notification("corrupt", "", "bad zip".into(), None, None).await;

    client
        .post(format!("{base}/repos/owner-fav/favorite"))
        .form(&[("on", "1")])
        .send()
        .await?;

    let page = client.get(format!("{base}/notifications")).send().await?.text().await?;
    assert!(
        page.contains("Favorites <span class=\"count\" title=\"notifications in the past week\">1</span>"),
        "{page}"
    );

    let fav = client
        .get(format!("{base}/notifications?kind=fav"))
        .send()
        .await?
        .text()
        .await?;
    assert!(fav.contains("fav release"), "{fav}");
    assert!(!fav.contains("plain release"), "non-favorited repo leaked: {fav}");
    assert!(!fav.contains("bad zip"), "repo-less notification leaked: {fav}");
    Ok(())
}

/// Tab badges count the past week, and the list draws a divider where the week
/// ends. The cutoff rides in the scroll URL so paging cannot move it.
#[tokio::test]
async fn notifications_week_counts_and_divider() -> Result<()> {
    use time::format_description::well_known::Rfc3339;
    use time::{Duration, OffsetDateTime};

    let now = OffsetDateTime::now_utc();
    let recent = (now - Duration::hours(1)).format(&Rfc3339).unwrap();
    // Older than a week but inside the 14 day retention window.
    let old = (now - Duration::days(10)).format(&Rfc3339).unwrap();

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    fs::create_dir_all(&root)?;
    let items = serde_json::json!([
        {"id": 4, "kind": "new_release", "repo": "r", "title": "recent release", "at": recent},
        {"id": 3, "kind": "new_snapshot", "repo": "r", "title": "recent snapshot", "at": recent},
        {"id": 2, "kind": "new_release", "repo": "r", "title": "old release", "at": old},
        {"id": 1, "kind": "corrupt", "repo": "", "title": "old corrupt", "at": old},
    ]);
    fs::write(
        root.join("notifications.json"),
        serde_json::to_vec(&serde_json::json!({"next_id": 5, "items": items}))?,
    )?;
    let (base, _st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    let page = client.get(format!("{base}/notifications")).send().await?.text().await?;
    let week = "title=\"notifications in the past week\"";
    assert!(page.contains(&format!("All <span class=\"count\" {week}>2</span>")), "{page}");
    assert!(page.contains(&format!("Releases <span class=\"count\" {week}>1</span>")), "{page}");
    assert!(page.contains(&format!("Snapshots <span class=\"count\" {week}>1</span>")), "{page}");
    assert!(page.contains(&format!("Errors <span class=\"count\" {week}>0</span>")), "{page}");

    let divider = page.find("Older than a week ago").expect("week divider missing");
    let recent_pos = page.find("recent snapshot").expect("recent row");
    let old_pos = page.find("old release").expect("old row");
    assert!(recent_pos < divider && divider < old_pos, "divider not between the week and older: {page}");
    Ok(())
}

/// Notifications are alerts, not a log: anything older than keep_days is dropped
/// on load and again on push. keep_days = 0 keeps everything.
#[tokio::test]
async fn notifications_prune_older_than_keep_days() -> Result<()> {
    use time::format_description::well_known::Rfc3339;
    use time::{Duration, OffsetDateTime};

    let now = OffsetDateTime::now_utc();
    let recent = (now - Duration::hours(1)).format(&Rfc3339).unwrap();
    let old = (now - Duration::days(30)).format(&Rfc3339).unwrap();

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    fs::create_dir_all(&root)?;
    let items = serde_json::json!([
        {"id": 2, "kind": "new_release", "repo": "r", "title": "keep-marker", "at": recent},
        {"id": 1, "kind": "new_release", "repo": "r", "title": "prune-marker", "at": old},
    ]);
    fs::write(
        root.join("notifications.json"),
        serde_json::to_vec(&serde_json::json!({"next_id": 3, "items": items}))?,
    )?;
    let (base, st) = spawn_server(test_cfg(&root)).await;
    let client = reqwest::Client::new();

    // pruned on load
    let page = client.get(format!("{base}/notifications")).send().await?.text().await?;
    assert!(page.contains("keep-marker"), "recent notification missing: {page}");
    assert!(!page.contains("prune-marker"), "stale notification should be pruned on load: {page}");

    // and again on push: an injected stale row is dropped by the next push
    st.notifications.lock().await.items.push(reposilo::server::Notification {
        id: 0,
        kind: "new_release".into(),
        repo: "r".into(),
        title: "inject-marker".into(),
        body: None,
        at: old.clone(),
        target: None,
    });
    st.push_notification("new_release", "r", "fresh".into(), None, None).await;
    assert!(
        st.notifications.lock().await.items.iter().all(|n| n.title != "inject-marker"),
        "push should prune stale rows"
    );

    // keep_days = 0 disables pruning
    let root2 = tmp.path().join("archive-keepall");
    fs::create_dir_all(&root2)?;
    fs::write(
        root2.join("notifications.json"),
        serde_json::to_vec(&serde_json::json!({"next_id": 2, "items": [
            {"id": 1, "kind": "new_release", "repo": "r", "title": "kept", "at": old},
        ]}))?,
    )?;
    let mut cfg = test_cfg(&root2);
    cfg.notifications.keep_days = 0;
    let (_base2, st2) = spawn_server(cfg).await;
    assert_eq!(
        st2.notifications.lock().await.items.len(),
        1,
        "keep_days = 0 should keep everything"
    );
    Ok(())
}

/// Color mode off drops the per-repo tint so every card uses the theme color.
#[tokio::test]
async fn color_mode_off_removes_card_tints() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("archive");
    let repo = root.join("owner-demo");
    fs::create_dir_all(&repo)?;
    fs::write(
        repo.join("repo.json"),
        r##"{"forge":"github","name":"demo","added":"2025-01-01T00:00:00Z","default_branch":"main","auto_color":"#cc3028"}"##,
    )?;
    let client = reqwest::Client::new();

    let (on_base, _st) = spawn_server(test_cfg(&root)).await;
    let on = client.get(format!("{on_base}/")).send().await?.text().await?;
    assert!(on.contains("--tint: #cc3028"), "color on should tint the card: {on}");

    let mut cfg = test_cfg(&root);
    cfg.ui.color = false;
    let (off_base, _st) = spawn_server(cfg).await;
    let off = client.get(format!("{off_base}/")).send().await?.text().await?;
    assert!(!off.contains("--tint:"), "color off should not emit a tint: {off}");
    assert!(!off.contains("card tinted"), "color off should not tint cards: {off}");

    let settings = client.get(format!("{off_base}/settings")).send().await?.text().await?;
    assert!(settings.contains("name=\"color_mode\""), "settings should expose color mode: {settings}");
    Ok(())
}
