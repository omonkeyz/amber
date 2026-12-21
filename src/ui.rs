//! Data for the app window: paged folder listings, one note, stats.
//! Everything here is sized for huge vaults: no call returns the whole vault.
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::config::Config;
use crate::query::R;

/// Characters of a note sent when it opens; the window streams in the rest with `note_slice`.
pub const MAX_NOTE_CHARS: usize = 256 * 1024;

fn e(x: rusqlite::Error) -> String {
    x.to_string()
}

/// One page of a folder's children: subfolders first, then notes, each sorted by name.
/// `total` lets the window size its scroll area without loading every row.
pub fn list_folder(con: &Connection, path: &str, offset: usize, limit: usize) -> R<Value> {
    let path = path.trim_matches('/');
    let n_folders: usize = con
        .query_row("SELECT COUNT(*) FROM folders WHERE parent = ?1 AND path != ''", params![path], |r| r.get::<_, i64>(0))
        .map_err(e)? as usize;
    let n_notes: usize = con
        .query_row("SELECT COUNT(*) FROM notes WHERE folder = ?1", params![path], |r| r.get::<_, i64>(0))
        .map_err(e)? as usize;
    let mut items: Vec<Value> = vec![];
    if offset < n_folders {
        let mut st = con
            .prepare_cached(
                "SELECT path, name, notes_total FROM folders WHERE parent = ?1 AND path != ''
                 ORDER BY name COLLATE NOCASE LIMIT ?2 OFFSET ?3",
            )
            .map_err(e)?;
        let rows = st
            .query_map(params![path, limit as i64, offset as i64], |r| {
                Ok(json!({"kind": "folder", "path": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?,
                          "notes": r.get::<_, i64>(2)?}))
            })
            .map_err(e)?;
        items.extend(rows.flatten());
    }
    if items.len() < limit {
        let note_off = offset.saturating_sub(n_folders);
        let mut st = con
            .prepare_cached("SELECT rel, title FROM notes WHERE folder = ?1 ORDER BY title COLLATE NOCASE, rel LIMIT ?2 OFFSET ?3")
            .map_err(e)?;
        let rows = st
            .query_map(params![path, (limit - items.len()) as i64, note_off as i64], |r| {
                Ok(json!({"kind": "note", "rel": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?}))
            })
            .map_err(e)?;
        items.extend(rows.flatten());
    }
    Ok(json!({"path": path, "total": n_folders + n_notes, "folders": n_folders, "notes": n_notes,
              "offset": offset, "items": items}))
}

/// A note for the reader: its first MAX_NOTE_CHARS characters (`truncated` says if there is more,
/// fetched with `note_slice`), plus tags, outline and size.
pub fn note(con: &Connection, cfg: &Config, rel: &str) -> R<Value> {
    let (id, title, tags, outline, size, mtime): (i64, String, String, String, i64, f64) = con
        .query_row(
            "SELECT id, title, tags, outline, size, mtime FROM notes WHERE rel = ?1",
            params![rel],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .map_err(|_| format!("no note at {rel}"))?;
    let (text, chars): (String, i64) = con
        .query_row("SELECT substr(text, 1, ?2), length(text) FROM texts WHERE id = ?1", params![id, MAX_NOTE_CHARS as i64], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(e)?;
    Ok(json!({"rel": rel, "path": cfg.vault_path(rel), "title": title, "text": text,
              "truncated": chars as usize > MAX_NOTE_CHARS, "chars": chars, "size": size, "mtime": mtime,
              "tags": serde_json::from_str::<Value>(&tags).unwrap_or(json!([])),
              "outline": serde_json::from_str::<Value>(&outline).unwrap_or(json!([]))}))
}

/// More of a long note: `len` characters starting at character `start` (0-based).
pub fn note_slice(con: &Connection, rel: &str, start: usize, len: usize) -> R<Value> {
    let text: String = con
        .query_row(
            "SELECT substr(t.text, ?2, ?3) FROM texts t JOIN notes n ON n.id = t.id WHERE n.rel = ?1",
            params![rel, start as i64 + 1, len as i64],
            |r| r.get(0),
        )
        .map_err(|_| format!("no note at {rel}"))?;
    Ok(json!({"text": text, "start": start}))
}

pub fn stats(con: &Connection, cfg: &Config) -> R<Value> {
    let notes: i64 = con.query_row("SELECT COUNT(*) FROM notes", [], |r| r.get(0)).map_err(e)?;
    let folders: i64 = con.query_row("SELECT COUNT(*) FROM folders", [], |r| r.get(0)).map_err(e)?;
    let indexed_at: f64 = con
        .query_row("SELECT v FROM meta WHERE k='indexed_at'", [], |r| r.get::<_, String>(0))
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    Ok(json!({"notes": notes, "folders": folders.saturating_sub(1), "indexed_at": indexed_at,
              "vault": cfg.vault.to_string_lossy(), "vault_online": cfg.vault.is_dir()}))
}

/// Where a note sits in the tree: for each folder from the root down, the row index of the
/// next step among that folder's children (same order as `list_folder`). Lets the window
/// expand the path and scroll straight to a note in a folder of any size.
pub fn locate(con: &Connection, rel: &str) -> R<Value> {
    let (folder, title): (String, String) = con
        .query_row("SELECT folder, title FROM notes WHERE rel = ?1", params![rel], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|_| format!("no note at {rel}"))?;
    let mut steps: Vec<Value> = vec![];
    let mut parent = String::new();
    if !folder.is_empty() {
        for part in folder.split('/') {
            let child = if parent.is_empty() { part.to_string() } else { format!("{parent}/{part}") };
            let idx: i64 = con
                .query_row(
                    "SELECT COUNT(*) FROM folders WHERE parent = ?1 AND path != '' AND name < ?2 COLLATE NOCASE",
                    params![parent, part],
                    |r| r.get(0),
                )
                .map_err(e)?;
            steps.push(json!({"folder": parent, "index": idx, "child": child}));
            parent = child;
        }
    }
    let n_folders: i64 = con
        .query_row("SELECT COUNT(*) FROM folders WHERE parent = ?1 AND path != ''", params![folder], |r| r.get(0))
        .map_err(e)?;
    let before: i64 = con
        .query_row(
            "SELECT COUNT(*) FROM notes WHERE folder = ?1 AND (title < ?2 COLLATE NOCASE OR (title = ?2 COLLATE NOCASE AND rel < ?3))",
            params![folder, title, rel],
            |r| r.get(0),
        )
        .map_err(e)?;
    steps.push(json!({"folder": folder, "index": n_folders + before, "rel": rel}));
    Ok(json!({"steps": steps}))
}
