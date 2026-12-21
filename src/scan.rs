//! Reading note text on several threads. One SQLite connection reads on one thread at a time,
//! so a scan of many notes opens a few extra read-only connections and keeps them for next time.
use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use crate::config::is_read_only;
use crate::query::R;

/// Below this many notes, starting threads costs more than it saves.
const SERIAL: usize = 48;
/// Notes handed to a thread at a time: small, because note sizes vary a lot.
const STEP: usize = 16;

/// Where a batch starts, and the answer for each note in it.
type Batch = (usize, Vec<bool>);

/// Idle read connections: (index file, connection).
static POOL: Mutex<Vec<(String, Connection)>> = Mutex::new(Vec::new());

fn take(db: &str) -> R<Connection> {
    if let Ok(mut p) = POOL.lock() {
        if let Some(i) = p.iter().position(|(d, _)| d == db) {
            return Ok(p.swap_remove(i).1);
        }
    }
    let con = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(|e| e.to_string())?;
    con.busy_timeout(std::time::Duration::from_secs(10)).map_err(|e| e.to_string())?;
    con.execute_batch(crate::index::MMAP).map_err(|e| e.to_string())?;
    Ok(con)
}

fn give_back(db: &str, con: Connection) {
    if let Ok(mut p) = POOL.lock() {
        p.push((db.to_string(), con));
    }
}

/// Run `test` on the text of each note in `ids`; true where it said yes. Missing notes are false.
pub fn matching<F>(con: &Connection, ids: &[i64], test: F) -> R<Vec<bool>>
where
    F: Fn(&str) -> bool + Sync,
{
    let one = |con: &Connection, ids: &[i64], out: &mut Vec<bool>| -> R<()> {
        let mut st = con.prepare_cached("SELECT text FROM texts WHERE id=?1").map_err(|e| e.to_string())?;
        for id in ids {
            let mut rows = st.query([id]).map_err(|e| e.to_string())?;
            out.push(match rows.next().map_err(|e| e.to_string())? {
                Some(r) => r.get_ref(0).map_err(|e| e.to_string())?.as_str().map(&test).unwrap_or(false),
                None => false,
            });
        }
        Ok(())
    };
    let db = con.path().unwrap_or("").to_string();
    if ids.len() <= SERIAL || db.is_empty() {
        let mut out = Vec::with_capacity(ids.len());
        one(con, ids, &mut out)?;
        return Ok(out);
    }
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 12).min(ids.len() / STEP + 1);
    let next = AtomicUsize::new(0);
    let parts: Vec<R<Vec<Batch>>> = std::thread::scope(|s| {
        let work = || -> R<Vec<Batch>> {
            let con = take(&db)?;
            let mut done = vec![];
            loop {
                let from = next.fetch_add(STEP, Ordering::Relaxed);
                if from >= ids.len() {
                    break;
                }
                let mut out = Vec::with_capacity(STEP);
                one(&con, &ids[from..(from + STEP).min(ids.len())], &mut out)?;
                done.push((from, out));
            }
            give_back(&db, con);
            Ok(done)
        };
        let handles: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("a search thread failed".into()))).collect()
    });
    let mut all = vec![false; ids.len()];
    for part in parts {
        for (from, flags) in part? {
            all[from..from + flags.len()].copy_from_slice(&flags);
        }
    }
    Ok(all)
}

// ---------------------------------------------------------------- note text kept in memory

/// Vaults with more note text than this are searched through the trigram index instead.
const KEEP_MAX: i64 = 256 << 20;

/// Every note's text in memory, one copy per identical file, for the desktop window: an exact
/// text search is then a plain memory scan. Agents' short-lived processes do not build this.
pub struct Snapshot {
    db: String,
    version: String,
    /// (rel, index into `texts`), in the order results are listed.
    pub notes: Vec<(String, u32)>,
    pub texts: Vec<Arc<str>>,
    by_hash: HashMap<String, u32>,
}

static SNAPSHOT: RwLock<Option<Arc<Snapshot>>> = RwLock::new(None);

/// Changes whenever any note's text changes (see `index::update`).
fn text_version(con: &Connection) -> String {
    con.query_row("SELECT v FROM meta WHERE k='text_version'", [], |r| r.get(0)).unwrap_or_default()
}

/// The snapshot, but only if it matches the index right now.
pub fn snapshot(con: &Connection) -> Option<Arc<Snapshot>> {
    let s = SNAPSHOT.read().ok()?.clone()?;
    (Some(s.db.as_str()) == con.path() && s.version == text_version(con)).then_some(s)
}

/// Build or refresh the snapshot; text that did not change is reused, not read again.
pub fn refresh_snapshot(con: &Connection) -> R<()> {
    let e = |x: rusqlite::Error| x.to_string();
    let bytes: i64 = con
        .query_row("SELECT coalesce(sum(s), 0) FROM (SELECT max(size) s FROM notes GROUP BY hash)", [], |r| r.get(0))
        .map_err(e)?;
    if bytes > KEEP_MAX {
        *SNAPSHOT.write().map_err(|_| "snapshot lock")? = None;
        return Ok(());
    }
    let old = SNAPSHOT.read().ok().and_then(|s| s.clone());
    // One read transaction, so the version, the note list and the texts belong together.
    let tx = con.unchecked_transaction().map_err(e)?;
    let mut s = Snapshot { db: con.path().unwrap_or("").into(), version: text_version(con), notes: vec![], texts: vec![], by_hash: HashMap::new() };
    {
        let mut st = tx.prepare_cached("SELECT id, rel, hash FROM notes").map_err(e)?;
        let mut text = tx.prepare_cached("SELECT text FROM texts WHERE id=?1").map_err(e)?;
        let mut rows = st.query([]).map_err(e)?;
        while let Some(r) = rows.next().map_err(e)? {
            let (id, rel, hash): (i64, String, String) = (r.get(0).map_err(e)?, r.get(1).map_err(e)?, r.get(2).map_err(e)?);
            let i = match s.by_hash.get(&hash) {
                Some(&i) => i,
                None => {
                    let kept = old.as_ref().and_then(|o| o.by_hash.get(&hash).map(|&i| o.texts[i as usize].clone()));
                    let t: Arc<str> = match kept {
                        Some(t) => t,
                        None => text.query_row([id], |r| Ok(Arc::from(r.get_ref(0)?.as_str().unwrap_or("")))).map_err(e)?,
                    };
                    s.texts.push(t);
                    s.by_hash.insert(hash, s.texts.len() as u32 - 1);
                    s.texts.len() as u32 - 1
                }
            };
            s.notes.push((rel, i));
        }
    }
    tx.finish().map_err(e)?;
    s.notes.sort_by(|a, b| is_read_only(&a.0).cmp(&is_read_only(&b.0)).then_with(|| a.0.cmp(&b.0)));
    *SNAPSHOT.write().map_err(|_| "snapshot lock")? = Some(Arc::new(s));
    Ok(())
}
