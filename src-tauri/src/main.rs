#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use flocksort::organizer;

use serde::Serialize;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

/// Stop flag of the running folder watch, if any.
#[derive(Default)]
struct Watching(std::sync::Mutex<Option<Arc<AtomicBool>>>);

#[derive(Serialize, Clone)]
struct AutoMoved {
    moved: usize,
    /// Old paths of the files that left, so the page can drop just those from its proposals.
    files: Vec<String>,
    errors: Vec<String>,
}

/// Start (or stop, with `on: false`) watching `root`: every 30 s, files that arrived since the
/// watch started, have settled, and match a saved rule are moved with a normal, undoable apply.
#[tauri::command]
fn watch(app: AppHandle, watching: State<Watching>, root: String, ignore: Vec<String>, on: bool) {
    let mut cur = watching.0.lock().unwrap();
    if let Some(stop) = cur.take() {
        stop.store(true, Relaxed);
    }
    if !on {
        return;
    }
    let stop = Arc::new(AtomicBool::new(false));
    *cur = Some(stop.clone());
    std::thread::spawn(move || {
        let root = PathBuf::from(root);
        let mut known = organizer::watch_snapshot(&root, &ignore);
        let never = AtomicBool::new(false);
        // ponytail: an auto-apply can race a manual apply/undo started at the same moment; both
        // only move files that still exist, and each keeps its own undo log.
        while !stop.load(Relaxed) {
            for _ in 0..30 {
                std::thread::sleep(Duration::from_secs(1));
                if stop.load(Relaxed) {
                    return;
                }
            }
            let moves = organizer::rule_moves(&root, &ignore, &mut known, organizer::WATCH_SETTLE);
            if !moves.is_empty() {
                let r = organizer::apply(&root, &moves, &[], &|_, _, _| {}, &never);
                let files = moves.into_iter().map(|m| m.src).filter(|s| !root.join(s).exists()).collect();
                let _ = app.emit("auto-moved", AutoMoved { moved: r.moved, files, errors: r.errors });
            }
        }
    });
}

/// Shared "stop" flag for the running scan/apply/undo; set by the `cancel` command.
#[derive(Default)]
struct Cancel(Arc<AtomicBool>);

#[derive(Serialize, Clone)]
struct ProgressEvent {
    stage: &'static str,
    done: usize,
    total: usize,
}

/// Run blocking filesystem work off the UI thread, emitting throttled `progress` events.
async fn blocking<T: Send + 'static>(
    app: AppHandle,
    f: impl FnOnce(organizer::Progress) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // Core reports every item; forward at most ~10/s, plus every stage change and completion.
        let last = Cell::new((Instant::now() - Duration::from_secs(1), ""));
        let progress = |stage: &'static str, done: usize, total: usize| {
            let (t, s) = last.get();
            if stage != s || done == total || t.elapsed() >= Duration::from_millis(100) {
                last.set((Instant::now(), stage));
                let _ = app.emit("progress", ProgressEvent { stage, done, total });
            }
        };
        f(&progress)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Reset the stop flag for a new job and hand the job its own handle.
fn start(cancel: &State<Cancel>) -> Arc<AtomicBool> {
    cancel.0.store(false, Relaxed);
    cancel.0.clone()
}

#[tauri::command]
async fn pick_folder(app: AppHandle) -> Option<String> {
    let path = app.dialog().file().blocking_pick_folder()?.into_path().ok()?;
    // Image previews: the webview may read files only inside folders the user picked.
    let _ = app.asset_protocol_scope().allow_directory(&path, true);
    Some(path.to_string_lossy().into_owned())
}

#[tauri::command]
async fn analyze(app: AppHandle, cancel: State<'_, Cancel>, root: String, mut opts: organizer::Opts) -> Result<Vec<organizer::Group>, String> {
    let stop = start(&cancel);
    opts.model_dir = model_dir(&app).ok();
    blocking(app, move |p| organizer::analyze(Path::new(&root), &opts, p, &stop)).await
}

#[tauri::command]
async fn apply(
    app: AppHandle,
    cancel: State<'_, Cancel>,
    root: String,
    moves: Vec<organizer::MoveReq>,
    trash: Vec<String>,
) -> Result<organizer::ApplyResult, String> {
    let stop = start(&cancel);
    blocking(app, move |p| Ok(organizer::apply(Path::new(&root), &moves, &trash, p, &stop))).await
}

/// Folder picker for a group's destination. Returns the path relative to `root`
/// (None if the dialog was closed); folders outside `root` are refused.
#[tauri::command]
async fn pick_target(app: AppHandle, root: String, current: String) -> Result<Option<String>, String> {
    let root = PathBuf::from(root);
    let start = root.join(&current);
    let start = if start.is_dir() { start } else { root.clone() };
    let Some(picked) = app.dialog().file().set_directory(start).blocking_pick_folder() else { return Ok(None) };
    let picked = picked.into_path().map_err(|e| e.to_string())?;
    let (root_c, picked_c) = (root.canonicalize().map_err(|e| e.to_string())?, picked.canonicalize().map_err(|e| e.to_string())?);
    let rel = picked_c
        .strip_prefix(&root_c)
        .map_err(|_| format!("Please choose a folder inside {}", root.display()))?;
    Ok(Some(rel.to_string_lossy().replace('\\', "/")))
}

#[tauri::command]
async fn undo_last(app: AppHandle, cancel: State<'_, Cancel>, root: String) -> Result<organizer::ApplyResult, String> {
    let stop = start(&cancel);
    blocking(app, move |p| {
        let root = Path::new(&root);
        let log = organizer::latest_undo_log(root).ok_or("Nothing to undo in this folder")?;
        organizer::undo(root, &log, p, &stop)
    })
    .await
}

/// Text preview for a document tile (read on demand, off the UI thread).
#[tauri::command]
async fn snippet(root: String, rel: String) -> Option<String> {
    tauri::async_runtime::spawn_blocking(move || organizer::snippet(Path::new(&root), &rel, 280)).await.ok().flatten()
}

/// Small preview image bytes: a PDF's first page (PNG, needs pdftoppm) or a photo's embedded
/// EXIF thumbnail (JPEG). Empty if there is none. `size`: PDF page's longest side, default 320.
#[tauri::command]
async fn thumb(root: String, rel: String, size: Option<u32>) -> tauri::ipc::Response {
    let img = tauri::async_runtime::spawn_blocking(move || {
        let root = Path::new(&root);
        if rel.to_lowercase().ends_with(".pdf") { organizer::pdf_thumbnail(root, &rel, size.unwrap_or(320).min(4000)) } else { organizer::exif_thumbnail(root, &rel) }
    })
    .await
    .ok()
    .flatten();
    tauri::ipc::Response::new(img.unwrap_or_default())
}

/// Which optional pieces are available: OCR, PDF page rendering, the meaning model.
#[tauri::command]
fn tools(app: AppHandle) -> serde_json::Value {
    // Downloaded meaning models: id -> folder.
    let base = model_dir(&app).ok();
    let models: serde_json::Map<String, serde_json::Value> = organizer::MODELS
        .iter()
        .filter_map(|m| base.as_ref().map(|b| organizer::model_path(b, m.id)).filter(|d| organizer::model_ready(d)).map(|d| (m.id.to_string(), d.to_string_lossy().into_owned().into())))
        .collect();
    serde_json::json!({ "ocr": organizer::ocr_langs(), "pdf": organizer::has_pdftoppm(), "models": models,
        "version": concat!(env!("CARGO_PKG_VERSION"), " (", env!("GIT_COMMIT"), ")") })
}

/// The embedding model lives in the app's data folder (shared with flocksort-cli).
fn model_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_data_dir().map(|d| d.join("model")).map_err(|e| e.to_string())
}

/// Download the meaning model once, only when the user clicks "Download model".
#[tauri::command]
async fn download_model(app: AppHandle, model: String) -> Result<String, String> {
    let spec = organizer::spec(&model);
    let dir = organizer::model_path(&model_dir(&app)?, spec.id);
    let shown = dir.to_string_lossy().into_owned();
    blocking(app, move |p| organizer::download_model(&dir, spec, p)).await?;
    Ok(shown)
}

#[tauri::command]
fn rules(root: String) -> Vec<organizer::Rule> {
    organizer::load_rules(Path::new(&root))
}

#[tauri::command]
fn set_rules(root: String, rules: Vec<organizer::Rule>) -> Result<(), String> {
    organizer::save_rules(Path::new(&root), &rules)
}

#[tauri::command]
fn cancel(cancel: State<Cancel>) {
    cancel.0.store(true, Relaxed);
}

/// Folders proposed as a whole (not opened), with file counts: the UI's "look inside" list.
#[tauri::command]
async fn folders(root: String, ignore: Vec<String>, open: Vec<String>) -> std::collections::BTreeMap<String, usize> {
    tauri::async_runtime::spawn_blocking(move || organizer::closed_folders(Path::new(&root), &ignore, &open)).await.unwrap_or_default()
}

#[tauri::command]
fn missing_dirs(root: String, dirs: Vec<String>) -> Vec<String> {
    organizer::missing_dirs(Path::new(&root), &dirs)
}

#[tauri::command]
fn can_undo(root: String) -> bool {
    organizer::latest_undo_log(Path::new(&root)).is_some()
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Cancel::default())
        .manage(Watching::default())
        .invoke_handler(tauri::generate_handler![pick_folder, pick_target, analyze, apply, undo_last, cancel, can_undo, missing_dirs, folders, snippet, thumb, tools, download_model, rules, set_rules, watch])
        .run(tauri::generate_context!())
        .expect("error while running Flocksort");
}
