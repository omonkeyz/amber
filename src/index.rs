//! SQLite index of the vault mirror: notes, aliases, links, full text, raw text for grep.
use rayon::prelude::*;
use rusqlite::{params, Connection, TransactionBehavior};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::{Config, SYNC_EVERY_SECS};
use crate::parse::{decode, parse};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS notes (
    id INTEGER PRIMARY KEY,
    rel TEXT UNIQUE NOT NULL,      -- vault-relative path, forward slashes
    rel_lower TEXT NOT NULL,       -- lower case without .md (path-style links)
    stem_lower TEXT NOT NULL,      -- lower-case file name without .md ([[name]] links)
    folder TEXT NOT NULL,          -- parent folder ('' = vault root), for the file tree
    size INTEGER, mtime REAL, hash TEXT,
    title TEXT, tags TEXT, aliases TEXT, summary TEXT, outline TEXT
);
-- Covers the tree's sort order, so a page deep inside a huge folder is an index walk, not a sort.
CREATE INDEX IF NOT EXISTS notes_folder2 ON notes(folder, title COLLATE NOCASE, rel);
DROP INDEX IF EXISTS notes_folder;
-- One row per folder, rebuilt after each update, so the tree never scans all notes.
CREATE TABLE IF NOT EXISTS folders (
    path TEXT PRIMARY KEY, parent TEXT NOT NULL, name TEXT NOT NULL,
    notes_direct INTEGER NOT NULL, notes_total INTEGER NOT NULL, subfolders INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS folders_parent ON folders(parent, name COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS notes_stem ON notes(stem_lower);
CREATE INDEX IF NOT EXISTS notes_hash ON notes(hash);
CREATE INDEX IF NOT EXISTS notes_mtime ON notes(mtime);
CREATE TABLE IF NOT EXISTS texts (id INTEGER PRIMARY KEY, text TEXT);
CREATE TABLE IF NOT EXISTS aliases (note_id INTEGER, alias_lower TEXT);
CREATE INDEX IF NOT EXISTS aliases_a ON aliases(alias_lower);
CREATE INDEX IF NOT EXISTS aliases_n ON aliases(note_id);
CREATE TABLE IF NOT EXISTS tags (note_id INTEGER, tag_lower TEXT);
CREATE INDEX IF NOT EXISTS tags_t ON tags(tag_lower);
CREATE INDEX IF NOT EXISTS tags_n ON tags(note_id);
CREATE TABLE IF NOT EXISTS links (src_id INTEGER, target_lower TEXT, heading TEXT, line_no INTEGER, line_text TEXT);
CREATE INDEX IF NOT EXISTS links_t ON links(target_lower);
CREATE INDEX IF NOT EXISTS links_s ON links(src_id);
CREATE TABLE IF NOT EXISTS other_files (rel TEXT PRIMARY KEY, size INTEGER, mtime REAL);
CREATE VIRTUAL TABLE IF NOT EXISTS fts USING fts5(
    title, headings, tags, body, tokenize = 'porter unicode61 remove_diacritics 2'
);
-- Trigram index over the raw text (no copy of the text: it reads `texts`),
-- so exact-text grep only opens notes that contain the pattern's trigrams.
CREATE VIRTUAL TABLE IF NOT EXISTS grams USING fts5(
    text, tokenize = 'trigram', detail = 'none', content = 'texts', content_rowid = 'id'
);
-- Trigram index over note paths, so `find` by name never scans every path.
CREATE VIRTUAL TABLE IF NOT EXISTS paths USING fts5(
    rel_lower, tokenize = 'trigram', detail = 'none', content = 'notes', content_rowid = 'id'
);
CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT);
";

/// Shown by every tool until a vault is chosen.
pub const NO_VAULT: &str = "no vault chosen yet; run: amber vault <folder with your notes>";

/// Notes parsed and written per transaction during an update.
const BATCH: usize = 2000;

/// Text files that are not notes but that `find` should still list.
const OTHER_EXT: &[&str] = &["canvas", "txt", "base"];

/// Read the index straight from the file cache instead of copying pages (2 GB is SQLite's limit).
pub const MMAP: &str = "PRAGMA mmap_size=2147418112;";

pub fn open(cfg: &Config) -> rusqlite::Result<Connection> {
    if let Some(dir) = cfg.db.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let con = Connection::open(&cfg.db)?;
    con.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
    con.execute_batch(MMAP)?;
    // An index from an older Amber (no `folder` column) is rebuilt from scratch.
    let has_notes: bool = con
        .query_row("SELECT 1 FROM sqlite_master WHERE name='notes'", [], |_| Ok(true))
        .unwrap_or(false);
    let has_folder: bool = con
        .query_row("SELECT 1 FROM pragma_table_info('notes') WHERE name='folder'", [], |_| Ok(true))
        .unwrap_or(false);
    if has_notes && !has_folder {
        con.execute_batch(
            "DROP TABLE IF EXISTS notes; DROP TABLE IF EXISTS texts; DROP TABLE IF EXISTS aliases;
             DROP TABLE IF EXISTS tags; DROP TABLE IF EXISTS links; DROP TABLE IF EXISTS other_files;
             DROP TABLE IF EXISTS fts; DROP TABLE IF EXISTS grams; DROP TABLE IF EXISTS meta; VACUUM;",
        )?;
    }
    con.execute_batch(SCHEMA)?;
    con.busy_timeout(std::time::Duration::from_secs(10))?;
    // Databases made before the trigram index existed: fill it once.
    let built: bool = con
        .query_row("SELECT 1 FROM meta WHERE k='grams_built'", [], |_| Ok(true))
        .unwrap_or(false);
    if !built {
        // Older index without the exact-text index, or a new empty one: mark it to be built.
        con.execute_batch("INSERT OR REPLACE INTO meta VALUES ('grams_built', '0');")?;
    }
    let paths_built: bool = con
        .query_row("SELECT 1 FROM meta WHERE k='paths_built'", [], |_| Ok(true))
        .unwrap_or(false);
    if !paths_built {
        con.execute_batch("INSERT INTO paths(paths) VALUES('rebuild'); INSERT OR REPLACE INTO meta VALUES ('paths_built', '1');")?;
    }
    // Search ranks with these column weights (title, headings, tags, body) via ORDER BY rank,
    // which lets FTS5 skip sorting every match when only the top few are wanted.
    let rank_set: bool = con.query_row("SELECT 1 FROM meta WHERE k='rank_set'", [], |_| Ok(true)).unwrap_or(false);
    if !rank_set {
        con.execute_batch("INSERT INTO fts(fts, rank) VALUES('rank', 'bm25(10.0, 5.0, 3.0, 1.0)'); INSERT OR REPLACE INTO meta VALUES ('rank_set', '1');")?;
    }
    Ok(con)
}

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

struct FileInfo {
    path: PathBuf,
    size: i64,
    mtime: f64,
}

fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, FileInfo)>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            if !name.starts_with('.') {
                walk(&e.path(), root, out);
            }
        } else if ft.is_file() {
            let Ok(md) = e.metadata() else { continue };
            let mtime = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs_f64()).unwrap_or(0.0);
            let path = e.path();
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            out.push((rel, FileInfo { path, size: md.len() as i64, mtime }));
        }
    }
}

/// Walk the mirror: top-level folders in parallel.
fn walk_mirror(root: &Path) -> Vec<(String, FileInfo)> {
    let mut top_files = vec![];
    let mut dirs = vec![];
    if let Ok(rd) = fs::read_dir(root) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            match e.file_type() {
                Ok(ft) if ft.is_dir() && !name.starts_with('.') => dirs.push(e.path()),
                Ok(ft) if ft.is_file() => {
                    if let Ok(md) = e.metadata() {
                        let mtime = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs_f64()).unwrap_or(0.0);
                        top_files.push((name, FileInfo { path: e.path(), size: md.len() as i64, mtime }));
                    }
                }
                _ => {}
            }
        }
    }
    let mut all: Vec<(String, FileInfo)> = dirs
        .par_iter()
        .flat_map_iter(|d| {
            let mut v = vec![];
            walk(d, root, &mut v);
            v
        })
        .collect();
    all.extend(top_files);
    all
}

fn ext_of(rel: &str) -> String {
    rel.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
}

struct Parsed {
    rel: String,
    size: i64,
    mtime: f64,
    raw: String,
    note: crate::parse::Note,
    hash: String,
}

#[derive(Debug, Default, serde::Serialize)]
pub struct UpdateStats {
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    pub notes: usize,
    pub seconds: f64,
    /// The exact-text index still needs `build_grams` (it was skipped for a big change).
    pub grams_pending: bool,
}

/// More changed notes than this in one update: load them first, build the trigram index after.
const BULK: usize = 1000;

pub fn grams_ready(con: &Connection) -> bool {
    con.query_row("SELECT v FROM meta WHERE k='grams_built'", [], |r| r.get::<_, String>(0))
        .map(|v| v == "1")
        .unwrap_or(true)
}

/// Fill the exact-text (trigram) index from the stored note text, if it is pending.
pub fn build_grams(con: &Connection) -> Result<bool, String> {
    if grams_ready(con) {
        return Ok(false);
    }
    con.execute_batch(
        "PRAGMA synchronous=OFF; INSERT INTO grams(grams) VALUES('rebuild');
         INSERT OR REPLACE INTO meta VALUES ('grams_built', '1'); PRAGMA synchronous=NORMAL;
         PRAGMA wal_checkpoint(PASSIVE);",
    )
    .map_err(|e| e.to_string())?;
    Ok(true)
}

/// Mark that note text changed, so anything holding a copy of it knows to refresh.
fn touch_text(con: &Connection) -> Result<(), String> {
    let v = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0).to_string();
    con.execute("INSERT OR REPLACE INTO meta VALUES ('text_version', ?1)", [v]).map(|_| ()).map_err(|e| e.to_string())
}

/// Bring the index in line with the mirror. Only files whose size or mtime changed are re-read.
pub fn update(con: &mut Connection, cfg: &Config) -> Result<UpdateStats, String> {
    let t0 = now();
    if !cfg.mirror.is_dir() {
        return Err(if cfg.configured() {
            format!("the vault folder {} was not found", cfg.mirror.display())
        } else {
            NO_VAULT.to_string()
        });
    }
    let files = walk_mirror(&cfg.mirror);
    let mut known: HashMap<String, (i64, i64, f64)> = HashMap::new();
    {
        let mut st = con.prepare("SELECT id, rel, size, mtime FROM notes").map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(1)?, (r.get::<_, i64>(0)?, r.get::<_, i64>(2)?, r.get::<_, f64>(3)?))))
            .map_err(|e| e.to_string())?;
        for r in rows.flatten() {
            known.insert(r.0, r.1);
        }
    }
    let mut stats = UpdateStats::default();
    let mut seen_md: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut todo: Vec<(&String, &FileInfo, Option<i64>)> = vec![];
    let mut others: Vec<(&String, &FileInfo)> = vec![];
    for (rel, fi) in &files {
        let ext = ext_of(rel);
        if ext == "md" {
            seen_md.insert(rel.as_str());
            match known.get(rel) {
                Some((_, size, mtime)) if *size == fi.size && (mtime - fi.mtime).abs() < 1.0 => {}
                Some((id, _, _)) => todo.push((rel, fi, Some(*id))),
                None => todo.push((rel, fi, None)),
            }
        } else if OTHER_EXT.contains(&ext.as_str()) {
            others.push((rel, fi));
        }
    }
    // A big change (first open, or many files at once) skips the exact-text index while notes
    // load, so the vault is usable sooner; `build_grams` fills it afterwards in one pass.
    let mut grams = grams_ready(con);
    let removing = known.keys().filter(|r| !seen_md.contains(r.as_str())).count();
    if grams && todo.len() + removing > BULK {
        con.execute("INSERT OR REPLACE INTO meta VALUES ('grams_built', '0')", []).map_err(|e| e.to_string())?;
        con.execute("INSERT INTO grams(grams) VALUES('delete-all')", []).map_err(|e| e.to_string())?;
        grams = false;
    }
    con.execute_batch("PRAGMA synchronous=OFF; PRAGMA cache_size=-262144;").map_err(|e| e.to_string())?;
    // Removed notes first, then changed notes in batches: parse a batch in parallel, write it,
    // commit, and drop it, so a first build of a huge vault never holds every note in memory.
    let tx = con.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    for (rel, (id, _, _)) in &known {
        if !seen_md.contains(rel.as_str()) {
            delete(&tx, *id, rel, grams).map_err(|e| e.to_string())?;
            stats.removed += 1;
        }
    }
    if stats.removed > 0 {
        touch_text(&tx)?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    for batch in todo.chunks(BATCH) {
        let parsed: Vec<(Parsed, Option<i64>)> = batch
            .par_iter()
            .filter_map(|(rel, fi, old)| {
                let raw = decode(&fs::read(&fi.path).ok()?);
                let note = parse(rel, &raw);
                let hash = sha1_smol::Sha1::from(raw.as_bytes()).digest().to_string();
                Some((Parsed { rel: rel.to_string(), size: fi.size, mtime: fi.mtime, raw, note, hash }, *old))
            })
            .collect();
        let tx = con.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
        for (p, old) in &parsed {
            match old {
                Some(id) => {
                    delete(&tx, *id, &p.rel, grams).map_err(|e| e.to_string())?;
                    stats.changed += 1;
                }
                None => stats.added += 1,
            }
            // Another Amber (an agent's, or the window) may have added it since we looked.
            if let Ok(id) = tx.query_row("SELECT id FROM notes WHERE rel=?1", [&p.rel], |r| r.get(0)) {
                delete(&tx, id, &p.rel, grams).map_err(|e| e.to_string())?;
            }
            store(&tx, p, grams).map_err(|e| e.to_string())?;
        }
        touch_text(&tx)?;
        tx.commit().map_err(|e| e.to_string())?;
    }

    let tx = con.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    if stats.added + stats.changed + stats.removed > 0 || folders_empty(&tx) {
        rebuild_folders(&tx).map_err(|e| e.to_string())?;
    }
    tx.execute("DELETE FROM other_files", []).map_err(|e| e.to_string())?;
    {
        let mut ins = tx.prepare("INSERT OR REPLACE INTO other_files VALUES (?1,?2,?3)").map_err(|e| e.to_string())?;
        for (rel, fi) in &others {
            ins.execute(params![rel, fi.size, fi.mtime]).map_err(|e| e.to_string())?;
        }
    }
    tx.execute("INSERT OR REPLACE INTO meta VALUES ('indexed_at', ?1)", params![now().to_string()])
        .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    repair(con).map_err(|e| e.to_string())?;
    con.execute_batch("PRAGMA synchronous=NORMAL;").map_err(|e| e.to_string())?;
    stats.notes = seen_md.len();
    stats.grams_pending = !grams_ready(con);
    stats.seconds = ((now() - t0) * 1000.0).round() / 1000.0;
    Ok(stats)
}

fn folders_empty(con: &Connection) -> bool {
    con.query_row("SELECT NOT EXISTS (SELECT 1 FROM folders)", [], |r| r.get(0)).unwrap_or(true)
}

/// The name and exact-text indexes must hold exactly the notes there are. If they do not (an older
/// Amber changed the index, say), searches would miss notes or fail, so build them again.
fn repair(con: &Connection) -> rusqlite::Result<()> {
    let differs = |index: &str, table: &str| -> rusqlite::Result<bool> {
        con.query_row(
            &format!(
                "SELECT EXISTS(SELECT id FROM {index}_docsize EXCEPT SELECT id FROM {table})
                     OR EXISTS(SELECT id FROM {table} EXCEPT SELECT id FROM {index}_docsize)"
            ),
            [],
            |r| r.get(0),
        )
    };
    if differs("paths", "notes")? {
        con.execute_batch("INSERT INTO paths(paths) VALUES('rebuild');")?;
    }
    if grams_ready(con) && differs("grams", "texts")? {
        con.execute("INSERT OR REPLACE INTO meta VALUES ('grams_built', '0')", [])?; // build_grams follows
    }
    Ok(())
}

/// Recount every folder from the notes' paths: direct notes, all notes below, subfolders.
fn rebuild_folders(con: &Connection) -> rusqlite::Result<()> {
    struct F {
        direct: i64,
        total: i64,
        subs: std::collections::BTreeSet<String>,
    }
    let mut map: std::collections::BTreeMap<String, F> = std::collections::BTreeMap::new();
    let new = || F { direct: 0, total: 0, subs: Default::default() };
    map.insert(String::new(), new());
    let mut st = con.prepare("SELECT folder FROM notes")?;
    let rows = st.query_map([], |r| r.get::<_, String>(0))?;
    for folder in rows.flatten() {
        map.entry(folder.clone()).or_insert_with(new).direct += 1;
        // every ancestor, root included, gets +1 total and knows its child folder
        let mut path = folder.as_str();
        loop {
            map.entry(path.to_string()).or_insert_with(new).total += 1;
            if path.is_empty() {
                break;
            }
            let parent = path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
            map.entry(parent.to_string()).or_insert_with(new).subs.insert(path.to_string());
            path = parent;
        }
    }
    con.execute("DELETE FROM folders", [])?;
    let mut ins = con.prepare("INSERT INTO folders VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
    for (path, f) in &map {
        let parent = path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        let name = path.rsplit('/').next().unwrap_or("");
        ins.execute(params![path, parent, name, f.direct, f.total, f.subs.len() as i64])?;
    }
    Ok(())
}

fn delete(con: &Connection, id: i64, rel: &str, grams: bool) -> rusqlite::Result<()> {
    // Ids are reused, so make sure this one still belongs to the note we mean.
    if !con.prepare_cached("SELECT 1 FROM notes WHERE id=?1 AND rel=?2")?.exists(params![id, rel])? {
        return Ok(());
    }
    // The trigram index needs the old text to remove it, so this runs before `texts` is cleared.
    // While the trigram index is pending it holds nothing, and it is rebuilt from `texts` later.
    if grams {
        con.execute("INSERT INTO grams(grams, rowid, text) SELECT 'delete', id, text FROM texts WHERE id=?1", params![id])?;
    }
    con.execute("INSERT INTO paths(paths, rowid, rel_lower) SELECT 'delete', id, rel_lower FROM notes WHERE id=?1", params![id])?;
    for sql in [
        "DELETE FROM notes WHERE id=?1",
        "DELETE FROM texts WHERE id=?1",
        "DELETE FROM aliases WHERE note_id=?1",
        "DELETE FROM tags WHERE note_id=?1",
        "DELETE FROM links WHERE src_id=?1",
        "DELETE FROM fts WHERE rowid=?1",
    ] {
        con.execute(sql, params![id])?;
    }
    Ok(())
}

fn store(con: &Connection, p: &Parsed, grams: bool) -> rusqlite::Result<()> {
    let n = &p.note;
    let rel_noext = p.rel.strip_suffix(".md").unwrap_or(&p.rel);
    let outline: Vec<(usize, &str)> = n.sections.iter().filter(|s| s.level > 0).map(|s| (s.level, s.title.as_str())).collect();
    con.execute(
        "INSERT INTO notes(rel, rel_lower, stem_lower, size, mtime, hash, title, tags, aliases, summary, outline, folder)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            p.rel,
            rel_noext.to_lowercase(),
            n.title.to_lowercase(),
            p.size,
            p.mtime,
            p.hash,
            n.title,
            serde_json::to_string(&n.tags).unwrap(),
            serde_json::to_string(&n.aliases).unwrap(),
            n.summary,
            serde_json::to_string(&outline).unwrap(),
            p.rel.rsplit_once('/').map(|(f, _)| f).unwrap_or(""),
        ],
    )?;
    let id = con.last_insert_rowid();
    con.execute("INSERT INTO paths(rowid, rel_lower) VALUES (?1, ?2)", params![id, rel_noext.to_lowercase()])?;
    con.execute("INSERT INTO texts VALUES (?1, ?2)", params![id, p.raw])?;
    if grams {
        con.execute("INSERT INTO grams(rowid, text) VALUES (?1, ?2)", params![id, p.raw])?;
    }
    {
        let mut st = con.prepare_cached("INSERT INTO aliases VALUES (?1, ?2)")?;
        for a in &n.aliases {
            st.execute(params![id, a.to_lowercase()])?;
        }
    }
    {
        let mut st = con.prepare_cached("INSERT INTO tags VALUES (?1, ?2)")?;
        for t in &n.tags {
            st.execute(params![id, t.to_lowercase()])?;
        }
    }
    {
        let mut st = con.prepare_cached("INSERT INTO links VALUES (?1, ?2, ?3, ?4, ?5)")?;
        for l in &n.links {
            st.execute(params![id, l.target.to_lowercase(), l.heading, l.line as i64, l.text])?;
        }
    }
    let heads: Vec<&str> = outline.iter().map(|(_, t)| *t).collect();
    con.execute(
        "INSERT INTO fts(rowid, title, headings, tags, body) VALUES (?1,?2,?3,?4,?5)",
        params![id, format!("{} {}", n.title, n.aliases.join(" ")), heads.join(" "), n.tags.join(" "), n.body],
    )?;
    Ok(())
}

fn indexed_at(con: &Connection) -> f64 {
    con.query_row("SELECT v FROM meta WHERE k='indexed_at'", [], |r| r.get::<_, String>(0))
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0)
}

/// Update when the index is older than `max_age` seconds; nudge the mirror sync when it is stale.
pub fn ensure_fresh(con: &mut Connection, cfg: &Config, max_age: f64) -> Result<(), String> {
    nudge_mirror(cfg);
    if now() - indexed_at(con) > max_age {
        update(con, cfg)?;
    }
    build_grams(con)?;
    Ok(())
}

fn mirror_age(cfg: &Config) -> Option<f64> {
    let s = fs::read_to_string(&cfg.sync_state).ok()?;
    let v: serde_json::Value = serde_json::from_str(&s).ok()?;
    Some(now() - v.get("last_sync")?.as_f64()?)
}

/// Start the configured sync program in the background when the mirror is stale.
fn nudge_mirror(cfg: &Config) {
    let Some((program, args)) = cfg.sync_command.split_first() else { return };
    if mirror_age(cfg).map(|a| a < SYNC_EVERY_SECS).unwrap_or(false) {
        return;
    }
    let start = |flags: u32| {
        let mut c = std::process::Command::new(program);
        c.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut c, flags);
        #[cfg(not(windows))]
        let _ = flags;
        c.spawn().is_ok()
    };
    // Detached, in its own group, without a window; outside this program's job when allowed.
    const QUIET: u32 = 0x0000_0008 | 0x0000_0200 | 0x0800_0000;
    const BREAKAWAY: u32 = 0x0100_0000;
    if !start(QUIET | BREAKAWAY) {
        start(QUIET);
    }
}
