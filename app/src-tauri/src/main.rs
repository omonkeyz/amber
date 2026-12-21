// Amber desktop window. Hide the console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use amber::config::Config;
use amber::{graph, index, query, scan, ui};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::DialogExt;

/// The window's read connection. Empty until the index is open; a background thread writes.
struct Db {
    cfg: Config,
    con: Mutex<Option<Connection>>,
    /// Graph view data, prepared in the background after each index change.
    graph: Mutex<Option<GraphData>>,
    /// What the indexer has done so far, for a window that starts listening after it happened.
    progress: Mutex<Progress>,
}

#[derive(Default)]
struct Progress {
    /// Result of the first check for changed notes.
    updated: Option<Value>,
    search_ready: bool,
    graph_ready: bool,
    error: Option<String>,
}

struct GraphData {
    max_nodes: usize,
    total_nodes: usize,
    bytes: Vec<u8>,
}

impl GraphData {
    fn build(con: &Connection, max_nodes: usize) -> Result<Self, String> {
        let g = graph::build(con, max_nodes)?;
        Ok(GraphData { max_nodes, total_nodes: g.total_nodes, bytes: g.to_bytes() })
    }
    /// Data that already holds every note answers any limit the vault fits in.
    fn answers(&self, max_nodes: usize) -> bool {
        self.max_nodes == max_nodes || self.total_nodes <= self.max_nodes.min(max_nodes)
    }
}

/// The graph view's default size; prepared ahead so opening the graph is instant.
const GRAPH_DEFAULT: usize = 20_000;

type Shared = Arc<Db>;

/// Run a query on a blocking worker thread, never on the window's thread.
async fn with_db<F>(state: tauri::State<'_, Shared>, f: F) -> Result<Value, String>
where
    F: FnOnce(&Connection, &Config) -> Result<Value, String> + Send + 'static,
{
    let db = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let guard = db.con.lock().map_err(|_| "database lock poisoned".to_string())?;
        let con = guard.as_ref().ok_or_else(|| "starting".to_string())?;
        let t0 = index::now();
        let mut v = f(con, &db.cfg)?;
        if let Value::Object(m) = &mut v {
            m.insert("_ms".into(), json!(((index::now() - t0) * 10000.0).round() / 10.0));
        }
        Ok(v)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Which vault is open; answered at once, before the index is.
#[tauri::command]
fn vault_info(state: tauri::State<'_, Shared>) -> Value {
    let c = &state.cfg;
    json!({"configured": c.configured(), "path": c.vault.to_string_lossy(), "name": c.name(), "read_only": amber::config::read_only()})
}

#[tauri::command]
fn index_progress(state: tauri::State<'_, Shared>) -> Value {
    let p = state.progress.lock().unwrap();
    json!({"updated": p.updated, "search_ready": p.search_ready, "graph_ready": p.graph_ready, "error": p.error})
}

/// Open a web or mail link from a note in the user's own browser. Nothing else is ever opened.
#[tauri::command]
fn open_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let low = url.to_ascii_lowercase();
    if !["http://", "https://", "mailto:"].iter().any(|s| low.starts_with(s)) {
        return Err("only web and mail links can be opened".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

/// Ask for a vault folder, then start again with it. False when the user cancels.
#[tauri::command]
async fn pick_vault(app: tauri::AppHandle) -> Result<bool, String> {
    let dialog = app.dialog().file().set_title("Choose the folder with your notes");
    let picked = tauri::async_runtime::spawn_blocking(move || dialog.blocking_pick_folder()).await.map_err(|e| e.to_string())?;
    let Some(folder) = picked else { return Ok(false) };
    amber::config::choose_vault(&folder.into_path().map_err(|e| e.to_string())?)?;
    app.restart()
}

#[tauri::command]
async fn stats(state: tauri::State<'_, Shared>) -> Result<Value, String> {
    with_db(state, ui::stats).await
}

#[tauri::command]
async fn list_folder(state: tauri::State<'_, Shared>, path: String, offset: usize, limit: usize) -> Result<Value, String> {
    with_db(state, move |c, _| ui::list_folder(c, &path, offset, limit.min(2000))).await
}

#[tauri::command]
async fn note(state: tauri::State<'_, Shared>, rel: String) -> Result<Value, String> {
    with_db(state, move |c, cfg| ui::note(c, cfg, &rel)).await
}

#[tauri::command]
async fn note_slice(state: tauri::State<'_, Shared>, rel: String, start: usize, len: usize) -> Result<Value, String> {
    with_db(state, move |c, _| ui::note_slice(c, &rel, start, len.min(4 << 20))).await
}

#[tauri::command]
async fn locate(state: tauri::State<'_, Shared>, rel: String) -> Result<Value, String> {
    with_db(state, move |c, _| ui::locate(c, &rel)).await
}

#[tauri::command]
async fn search(state: tauri::State<'_, Shared>, q: String, names: Option<bool>) -> Result<Value, String> {
    with_db(state, move |c, cfg| {
        let hits = query::search(c, cfg, &q, &[], 12)?;
        // The quick switcher shows names too; the sidebar search does not need them.
        let names = if names.unwrap_or(true) { query::find(c, cfg, &q, &[], 8)? } else { json!([]) };
        Ok(json!({"hits": hits, "names": names}))
    })
    .await
}

#[tauri::command]
async fn grep(state: tauri::State<'_, Shared>, pattern: String, case_sensitive: bool) -> Result<Value, String> {
    with_db(state, move |c, cfg| query::grep(c, cfg, &pattern, false, case_sensitive, &[], 200)).await
}

#[tauri::command]
async fn recent(state: tauri::State<'_, Shared>, days: f64) -> Result<Value, String> {
    with_db(state, move |c, _| Ok(json!({"items": query::recent(c, days, &[], 200)?}))).await
}

#[tauri::command]
async fn graph(state: tauri::State<'_, Shared>, max_nodes: usize) -> Result<tauri::ipc::Response, String> {
    let db = state.inner().clone();
    let max_nodes = max_nodes.max(100);
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(g) = db.graph.lock().unwrap().as_ref().filter(|g| g.answers(max_nodes)) {
            return Ok(tauri::ipc::Response::new(g.bytes.clone()));
        }
        let g = {
            let con = db.con.lock().map_err(|_| "database lock poisoned".to_string())?;
            GraphData::build(con.as_ref().ok_or_else(|| "starting".to_string())?, max_nodes)?
        };
        let bytes = g.bytes.clone();
        *db.graph.lock().unwrap() = Some(g);
        Ok(tauri::ipc::Response::new(bytes))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn backlinks(state: tauri::State<'_, Shared>, rel: String) -> Result<Value, String> {
    with_db(state, move |c, cfg| query::backlinks(c, cfg, &rel, 200)).await
}

#[tauri::command]
async fn resolve_link(state: tauri::State<'_, Shared>, target: String, from: String) -> Result<Value, String> {
    with_db(state, move |c, _| Ok(json!({"rel": query::resolve_link(c, &target, &from)?}))).await
}

/// Open the index, hand the window a read connection, then keep the index fresh in the background.
fn start_indexer(app: tauri::AppHandle, db: Shared) {
    std::thread::spawn(move || {
        let cfg = Config::load();
        if !cfg.configured() {
            return; // the window asks for a vault folder
        }
        let fail = |e: String| {
            db.progress.lock().unwrap().error = Some(e.clone());
            let _ = app.emit("index-error", e);
        };
        let mut writer = match index::open(&cfg) {
            Ok(c) => c,
            Err(e) => {
                fail(e.to_string());
                return;
            }
        };
        match index::open(&cfg) {
            Ok(reader) => *db.con.lock().unwrap() = Some(reader),
            Err(e) => {
                fail(e.to_string());
                return;
            }
        }
        let _ = app.emit("index-ready", ());
        // Keep the note text in memory (up to 256 MB of it) so exact-text search is a memory scan.
        let _ = scan::refresh_snapshot(&writer);
        loop {
            let _ = app.emit("index-busy", true);
            match index::update(&mut writer, &cfg) {
                Ok(s) => {
                    let changed = s.added + s.changed + s.removed > 0;
                    db.progress.lock().unwrap().updated.get_or_insert(json!(s));
                    let _ = app.emit("index-updated", json!(s));
                    let _ = scan::refresh_snapshot(&writer);
                    // Exact-text search index, built after the vault is already usable.
                    if s.grams_pending {
                        let _ = app.emit("index-busy", true);
                        if let Err(e) = index::build_grams(&writer) {
                            fail(e);
                        }
                    }
                    db.progress.lock().unwrap().search_ready = true;
                    let _ = app.emit("index-search-ready", ());
                    // Prepare the graph view's data so it opens without waiting.
                    if changed || db.graph.lock().unwrap().is_none() {
                        if let Ok(g) = GraphData::build(&writer, GRAPH_DEFAULT) {
                            *db.graph.lock().unwrap() = Some(g);
                            db.progress.lock().unwrap().graph_ready = true;
                            let _ = app.emit("graph-ready", ());
                        }
                    }
                }
                Err(e) => {
                    fail(e);
                }
            }
            let _ = app.emit("index-busy", false);
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    });
}

fn main() {
    let db: Shared = Arc::new(Db { cfg: Config::load(), con: Mutex::new(None), graph: Mutex::new(None), progress: Mutex::default() });
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(db.clone())
        .setup(move |app| {
            start_indexer(app.handle().clone(), db.clone());
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_title("Amber");
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![vault_info, index_progress, open_url, pick_vault, stats, list_folder, note, note_slice, locate, search, grep, recent, graph, backlinks, resolve_link])
        .run(tauri::generate_context!())
        .expect("error while running Amber");
}
