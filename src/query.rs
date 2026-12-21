//! The agent tools: search, find, grep, tags, read, outline, backlinks, links, recent.
use rayon::prelude::*;
use regex::RegexBuilder;
use rusqlite::{params, params_from_iter, Connection};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::config::{is_read_only, Config};
use crate::parse::{decode, parse, section_span};

/// BM25 weight per FTS column: title, headings, tags, body.
const RANK_WEIGHTS: [f64; 4] = [10.0, 5.0, 3.0, 1.0];

pub type R<T> = Result<T, String>;

fn e(x: rusqlite::Error) -> String {
    x.to_string()
}

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

fn folder_of(rel: &str) -> &str {
    rel.rsplit_once('/').map(|(f, _)| f).unwrap_or("")
}

fn in_folders(rel: &str, tops: &[String]) -> bool {
    tops.is_empty() || tops.iter().any(|t| rel.starts_with(&format!("{}/", t.trim_matches('/'))))
}

fn title_hits(ws: &[String], title: &str) -> usize {
    let toks = words(title);
    ws.iter()
        .filter(|w| toks.iter().any(|t| t.starts_with(w.as_str()) || (t.len() >= 4 && w.starts_with(t.as_str()))))
        .count()
}

/// Lower is better. BM25 alone buries long notes whose title is exactly the topic,
/// so notes whose title holds the search words get a bonus.
fn final_score(bm25: f64, hits: usize, n_words: usize) -> f64 {
    if n_words == 0 {
        return bm25;
    }
    bm25 - 4.0 * (hits as f64 / n_words as f64) * bm25.abs()
}

fn outline_sections(outline: &str) -> Vec<String> {
    let v: Vec<(usize, String)> = serde_json::from_str(outline).unwrap_or_default();
    v.into_iter().filter(|(l, _)| *l == 2).map(|(_, t)| t).take(12).collect()
}

// ---------------------------------------------------------------- search

pub fn search(con: &Connection, cfg: &Config, terms: &str, tops: &[String], limit: usize) -> R<Value> {
    let ws = words(terms);
    if ws.is_empty() {
        return Ok(json!([]));
    }
    let mut where_ = String::new();
    let mut extra: Vec<String> = vec![];
    if !tops.is_empty() {
        where_ = format!(" AND ({})", tops.iter().map(|_| "n.rel LIKE ?").collect::<Vec<_>>().join(" OR "));
        extra = tops.iter().map(|t| format!("{}/%", t.trim_matches('/'))).collect();
    }
    // `rank` is bm25 with RANK_WEIGHTS (set in index::open); ORDER BY rank LIMIT lets FTS5
    // keep only the best rows instead of sorting every match.
    let _ = RANK_WEIGHTS;
    let sql = format!(
        "SELECT n.id, n.rel, n.title, n.summary, n.outline, n.hash, f.rank AS s
         FROM (SELECT rowid, rank FROM fts WHERE fts MATCH ? ORDER BY rank LIMIT ?) f
         JOIN notes n ON n.id = f.rowid WHERE 1{} ORDER BY s",
        where_
    );
    struct Hit {
        rel: String,
        title: String,
        summary: String,
        sections: Vec<String>,
        also_at: Vec<String>,
        ids: HashSet<i64>,
    }
    let mut out: Vec<Hit> = vec![];
    let mut by_hash: HashMap<String, usize> = HashMap::new();
    for joiner in [" AND ", " OR "] {
        // Quote every word so FTS5 never sees operators such as -, :, (, AND, NOT.
        let q = ws.iter().map(|w| format!("\"{}\"", w)).collect::<Vec<_>>().join(joiner);
        let mut st = con.prepare_cached(&sql).map_err(e)?;
        // With a folder filter, take more rows from FTS5 since some get filtered out after.
        let take = if extra.is_empty() { (limit * 10).max(40) } else { (limit * 200).max(2000) };
        let mut args: Vec<Value> = vec![json!(q), json!(take)];
        args.extend(extra.iter().map(|x| json!(x)));
        let mut rows: Vec<(i64, String, String, String, String, String, f64)> = st
            .query_map(params_from_iter(args.iter().map(|v| match v {
                Value::String(s) => rusqlite::types::Value::Text(s.clone()),
                Value::Number(n) => rusqlite::types::Value::Integer(n.as_i64().unwrap_or(0)),
                _ => rusqlite::types::Value::Null,
            })), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))
            .map_err(e)?
            .flatten()
            .collect();
        rows.sort_by(|a, b| {
            final_score(a.6, title_hits(&ws, &a.2), ws.len())
                .partial_cmp(&final_score(b.6, title_hits(&ws, &b.2), ws.len()))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for (id, rel, title, summary, outline, hash, _) in rows {
            if out.iter().any(|h| h.ids.contains(&id)) {
                continue;
            }
            if let Some(&i) = by_hash.get(&hash) {
                // Same content elsewhere: keep the copy outside read-only folders as the main hit.
                let h = &mut out[i];
                if is_read_only(&h.rel) && !is_read_only(&rel) {
                    let old = std::mem::replace(&mut h.rel, rel);
                    h.also_at.push(old);
                } else {
                    h.also_at.push(rel);
                }
                h.ids.insert(id);
                continue;
            }
            by_hash.insert(hash, out.len());
            out.push(Hit { rel, title, summary, sections: outline_sections(&outline), also_at: vec![], ids: HashSet::from([id]) });
        }
        if out.len() >= limit {
            break;
        }
    }
    Ok(Value::Array(
        out.into_iter()
            .take(limit)
            .map(|h| {
                json!({"path": cfg.vault_path(&h.rel), "rel": h.rel, "title": h.title, "summary": h.summary,
                       "sections": h.sections, "also_at": h.also_at})
            })
            .collect(),
    ))
}

// ---------------------------------------------------------------- find (by name)

pub fn find(con: &Connection, cfg: &Config, query: &str, tops: &[String], limit: usize) -> R<Value> {
    let ws = words(query);
    if ws.is_empty() {
        return Ok(json!([]));
    }
    // Every word must appear in the path. Words of 3+ characters go through the path trigram
    // index; shorter words are checked by LIKE on the (already small) candidate set.
    let pats: Vec<String> = ws.iter().map(|w| format!("%{w}%")).collect();
    let long: Vec<usize> = (0..ws.len()).filter(|&i| ws[i].chars().count() >= 3).collect();
    let like_all = |col: &str| (1..=ws.len()).map(|i| format!("{col} LIKE ?{i}")).collect::<Vec<_>>().join(" AND ");
    let note_sql = if long.is_empty() {
        format!("SELECT rel, hash FROM notes WHERE {}", like_all("rel_lower"))
    } else {
        let tri = long.iter().map(|i| format!("paths.rel_lower LIKE ?{}", i + 1)).collect::<Vec<_>>().join(" AND ");
        format!("SELECT rel, hash FROM notes WHERE id IN (SELECT rowid FROM paths WHERE {tri}) AND {}", like_all("rel_lower"))
    };
    let mut cands: Vec<(String, String)> = vec![]; // (rel, hash or "")
    {
        let mut st = con.prepare_cached(&note_sql).map_err(e)?;
        cands.extend(st.query_map(params_from_iter(pats.iter()), |r| Ok((r.get(0)?, r.get(1)?))).map_err(e)?.collect::<Result<Vec<_>, _>>().map_err(e)?);
        let mut st = con.prepare_cached(&format!("SELECT rel FROM other_files WHERE {}", like_all("rel"))).map_err(e)?;
        cands.extend(st.query_map(params_from_iter(pats.iter()), |r| Ok((r.get::<_, String>(0)?, String::new()))).map_err(e)?.flatten());
    }
    let full = ws.join(" ");
    let mut scored: Vec<(i64, String, String)> = cands
        .into_iter()
        .filter(|(rel, _)| in_folders(rel, tops))
        .filter_map(|(rel, hash)| {
            let low = rel.to_lowercase();
            let name = low.rsplit('/').next().unwrap_or(&low);
            let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
            let stem_words = words(stem).join(" ");
            let mut score: i64 = 0;
            for w in &ws {
                if stem.contains(w.as_str()) {
                    score += 30;
                } else if low.contains(w.as_str()) {
                    score += 10;
                } else {
                    return None; // every word must appear somewhere in the path
                }
            }
            if stem_words == full {
                score += 100;
            } else if stem_words.starts_with(&full) {
                score += 40;
            }
            if is_read_only(&rel) {
                score -= 5;
            }
            score -= (rel.len() / 20) as i64;
            Some((score, rel, hash))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.len().cmp(&b.1.len())));
    let mut seen_hash: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<Value> = vec![];
    for (_, rel, hash) in scored {
        if !hash.is_empty() {
            if let Some(&i) = seen_hash.get(&hash) {
                out[i]["also_at"].as_array_mut().unwrap().push(json!(rel));
                continue;
            }
        }
        if out.len() >= limit {
            continue;
        }
        if !hash.is_empty() {
            seen_hash.insert(hash, out.len());
        }
        out.push(json!({"path": cfg.vault_path(&rel), "rel": rel, "also_at": []}));
    }
    Ok(Value::Array(out))
}

// ---------------------------------------------------------------- grep (exact text / regex)

pub fn grep(con: &Connection, cfg: &Config, pattern: &str, is_regex: bool, case_sensitive: bool,
            tops: &[String], limit: usize) -> R<Value> {
    let re = if is_regex {
        RegexBuilder::new(pattern).case_insensitive(!case_sensitive).build().map_err(|x| format!("bad regex: {x}"))?
    } else {
        RegexBuilder::new(&regex::escape(pattern)).case_insensitive(!case_sensitive).build().map_err(|x| x.to_string())?
    };
    // Plain text without a line break can be searched in the whole note at once, which is much
    // faster than line by line. A regex keeps its line-by-line meaning (^, $, \s).
    let whole = !is_regex && !pattern.is_empty() && !pattern.contains('\n');

    let _ = cfg;
    let tests = |t: &str| if whole { re.is_match(t) } else { t.lines().any(|l| re.is_match(l)) };

    // The desktop window keeps the text in memory: just look through it, on all cores.
    if let Some(s) = crate::scan::snapshot(con) {
        let mut seen = vec![false; s.texts.len()];
        let mut cands: Vec<&(String, u32)> = s.notes.iter().filter(|n| in_folders(&n.0, tops)).collect();
        cands.retain(|n| !std::mem::replace(&mut seen[n.1 as usize], true)); // one copy per identical file
        let found: Vec<&(String, u32)> = cands.into_par_iter().filter(|n| tests(&s.texts[n.1 as usize])).collect();
        let mut out = vec![];
        for (rel, i) in &found {
            if out.len() >= limit {
                break;
            }
            for (line, t) in matching_lines(&s.texts[*i as usize], &re, whole, (limit - out.len()).min(5)) {
                out.push(json!({"rel": rel, "line": line, "text": t}));
            }
        }
        return Ok(json!({"files": found.len(), "shown": out.len(), "matches": out}));
    }

    // The trigram index names the notes that can contain the pattern, without reading any text.
    // While it is still being built (right after a first open), every note is a candidate.
    let lits = if crate::index::grams_ready(con) { required_literals(pattern, is_regex) } else { None };
    let mut cands: Vec<(i64, String, String)> = {
        let map = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
        match &lits {
            Some(l) => {
                let mut st = con
                    .prepare_cached("SELECT id, rel, hash FROM notes WHERE id IN (SELECT rowid FROM grams WHERE grams MATCH ?1)")
                    .map_err(e)?;
                let v = st.query_map([trigram_query(l)], map).map_err(e)?.collect::<Result<_, _>>().map_err(e)?;
                v
            }
            None => {
                let mut st = con.prepare_cached("SELECT id, rel, hash FROM notes").map_err(e)?;
                let v = st.query_map([], map).map_err(e)?.collect::<Result<_, _>>().map_err(e)?;
                v
            }
        }
    };
    // Prefer copies outside read-only folders and keep one copy per identical file, before reading any text.
    cands.retain(|c| in_folders(&c.1, tops));
    cands.sort_by(|a, b| is_read_only(&a.1).cmp(&is_read_only(&b.1)).then_with(|| a.1.cmp(&b.1)));
    let mut seen: HashSet<String> = HashSet::with_capacity(cands.len());
    cands.retain_mut(|c| seen.insert(std::mem::take(&mut c.2)));

    // Which candidates really match? One trigram, ignoring case, is already an exact answer.
    let exact = whole && !case_sensitive && lits.is_some() && pattern.is_ascii() && pattern.len() == 3;
    if !exact {
        let ids: Vec<i64> = cands.iter().map(|c| c.0).collect();
        let yes = crate::scan::matching(con, &ids, tests)?;
        let mut it = yes.into_iter();
        cands.retain(|_| it.next().unwrap_or(false));
    }

    // Lines are only needed for the notes that fit in the list.
    let files = cands.len();
    let mut out = vec![];
    let mut st = con.prepare_cached("SELECT text FROM texts WHERE id=?1").map_err(e)?;
    for (id, rel, _) in &cands {
        if out.len() >= limit {
            break;
        }
        let mut rows = st.query([id]).map_err(e)?;
        let Some(row) = rows.next().map_err(e)? else { continue };
        let text = row.get_ref(0).map_err(e)?.as_str().unwrap_or("");
        for (line, t) in matching_lines(text, &re, whole, (limit - out.len()).min(5)) {
            out.push(json!({"rel": rel, "line": line, "text": t}));
        }
    }
    Ok(json!({"files": files, "shown": out.len(), "matches": out}))
}

/// The first `max` lines that match, as (line number from 1, trimmed text up to 200 characters).
fn matching_lines(text: &str, re: &regex::Regex, whole: bool, max: usize) -> Vec<(usize, String)> {
    let cut = |l: &str| l.trim().chars().take(200).collect::<String>();
    if !whole {
        return text.lines().enumerate().filter(|(_, l)| re.is_match(l)).take(max).map(|(i, l)| (i + 1, cut(l))).collect();
    }
    let mut out = vec![];
    let (mut line, mut at) = (1, 0); // `at` is always the start of line number `line`
    while out.len() < max {
        let Some(m) = re.find_at(text, at) else { break };
        line += text.as_bytes()[at..m.start()].iter().filter(|&&b| b == b'\n').count();
        let start = text[..m.start()].rfind('\n').map_or(0, |i| i + 1);
        let end = text[m.end()..].find('\n').map_or(text.len(), |i| m.end() + i);
        out.push((line, cut(&text[start..end])));
        if end == text.len() {
            break;
        }
        at = end + 1;
        line += 1;
    }
    out
}

/// An FTS5 query for the trigram index: notes holding every 3-letter piece of any one literal.
/// (LIKE would give the same notes, but SQLite then re-reads each note's text to check it.)
fn trigram_query(lits: &[String]) -> String {
    let one = |l: &String| {
        let c: Vec<char> = l.chars().collect();
        let mut pieces: Vec<String> = vec![];
        for w in c.windows(3) {
            let p = format!("\"{}\"", w.iter().collect::<String>().replace('"', "\"\""));
            if !pieces.contains(&p) {
                pieces.push(p);
            }
            if pieces.len() == 32 {
                break; // plenty to narrow it down; the text itself is checked afterwards
            }
        }
        format!("({})", pieces.join(" AND "))
    };
    lits.iter().map(one).collect::<Vec<_>>().join(" OR ")
}

/// Strings of 3+ characters, one of which every match must contain; None when there are none
/// (the trigram index cannot help, so grep scans every note).
fn required_literals(pattern: &str, is_regex: bool) -> Option<Vec<String>> {
    if !is_regex {
        return (pattern.chars().count() >= 3).then(|| vec![pattern.to_string()]);
    }
    use regex_syntax::hir::literal::{ExtractKind, Extractor};
    let hir = regex_syntax::Parser::new().parse(pattern).ok()?;
    let mut seq = Extractor::new().kind(ExtractKind::Prefix).extract(&hir);
    seq.optimize_for_prefix_by_preference();
    let lits = seq.literals()?;
    if lits.is_empty() || lits.len() > 16 {
        return None;
    }
    let out: Vec<String> = lits.iter().map(|l| String::from_utf8_lossy(l.as_bytes()).into_owned()).collect();
    out.iter().all(|l| l.chars().count() >= 3).then_some(out)
}

// ---------------------------------------------------------------- tags

pub fn tags(con: &Connection, cfg: &Config, tag: Option<&str>, tops: &[String], limit: usize) -> R<Value> {
    match tag {
        None => {
            let mut st = con
                .prepare_cached("SELECT tag_lower, COUNT(*) c FROM tags GROUP BY tag_lower ORDER BY c DESC LIMIT ?1")
                .map_err(e)?;
            let rows: Vec<Value> = st
                .query_map(params![limit as i64], |r| Ok(json!({"tag": r.get::<_, String>(0)?, "notes": r.get::<_, i64>(1)?})))
                .map_err(e)?
                .flatten()
                .collect();
            Ok(Value::Array(rows))
        }
        Some(t) => {
            let t = t.trim_start_matches('#').to_lowercase();
            // "area" also matches nested tags such as "area/data".
            let mut st = con
                .prepare_cached(
                    "SELECT DISTINCT n.rel, n.title, n.hash FROM tags g JOIN notes n ON n.id = g.note_id
                     WHERE g.tag_lower = ?1 OR g.tag_lower LIKE ?2 ORDER BY n.mtime DESC",
                )
                .map_err(e)?;
            let mut seen = HashSet::new();
            let mut found: Vec<(String, String, String)> = st
                .query_map(params![t, format!("{t}/%")], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
                .map_err(e)?
                .flatten()
                .filter(|(rel, _, _)| in_folders(rel, tops))
                .collect();
            // Newest first, but of identical copies keep the one outside read-only folders (stable sort).
            found.sort_by_key(|(rel, _, _)| is_read_only(rel));
            let rows: Vec<Value> = found
                .into_iter()
                .filter(|(_, _, h)| seen.insert(h.clone()))
                .take(limit)
                .map(|(rel, title, _)| json!({"path": cfg.vault_path(&rel), "rel": rel, "title": title}))
                .collect();
            Ok(Value::Array(rows))
        }
    }
}

// ---------------------------------------------------------------- name resolution

/// (id, rel, hash) of notes matching a path, file name or alias.
fn candidates(con: &Connection, name: &str) -> R<Vec<(i64, String, String)>> {
    let mut k = name.trim().replace('\\', "/");
    if k.to_lowercase().ends_with(".md") {
        k.truncate(k.len() - 3);
    }
    let k = k.to_lowercase();
    let map = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
    let mut rows: Vec<(i64, String, String)> = if k.contains('/') {
        let mut st = con.prepare_cached("SELECT id, rel, hash FROM notes WHERE rel_lower = ?1 OR rel_lower LIKE ?2").map_err(e)?;
        let v = st.query_map(params![k, format!("%/{k}")], map).map_err(e)?.flatten().collect();
        v
    } else {
        let mut st = con.prepare_cached("SELECT id, rel, hash FROM notes WHERE stem_lower = ?1").map_err(e)?;
        let v = st.query_map(params![k], map).map_err(e)?.flatten().collect();
        v
    };
    if rows.is_empty() {
        let last = k.rsplit('/').next().unwrap_or(&k).to_string();
        let mut st = con
            .prepare_cached("SELECT n.id, n.rel, n.hash FROM aliases a JOIN notes n ON n.id = a.note_id WHERE a.alias_lower = ?1")
            .map_err(e)?;
        rows = st.query_map(params![last], map).map_err(e)?.flatten().collect();
    }
    Ok(rows)
}

/// Obsidian's rule for one link: same folder as the linking note, then the shortest path.
fn pick(rows: &[(i64, String, String)], from_rel: Option<&str>) -> (i64, String, String) {
    if let Some(src) = from_rel {
        if let Some(r) = rows.iter().find(|r| folder_of(&r.1) == folder_of(src)) {
            return r.clone();
        }
    }
    rows.iter()
        .min_by_key(|r| (is_read_only(&r.1), r.1.matches('/').count(), r.1.len()))
        .cloned()
        .unwrap()
}

pub struct Resolved {
    pub id: i64,
    pub rel: String,
    pub hash: String,
    pub others: Vec<String>,
}

pub fn resolve(con: &Connection, name: &str) -> R<Resolved> {
    let rows = candidates(con, name)?;
    if rows.is_empty() {
        let mut st = con.prepare_cached("SELECT DISTINCT title FROM notes").map_err(e)?;
        let titles: Vec<String> = st.query_map([], |r| r.get(0)).map_err(e)?.flatten().collect();
        let want = name.rsplit('/').next().unwrap_or(name).to_lowercase();
        let mut close: Vec<(usize, &String)> = titles.iter().map(|t| (distance(&want, &t.to_lowercase()), t)).collect();
        close.sort();
        let hint: Vec<&str> = close.iter().take(5).filter(|(d, _)| *d <= want.len() / 2 + 1).map(|(_, t)| t.as_str()).collect();
        let hint = if hint.is_empty() { String::new() } else { format!("; closest titles: {}", hint.join(", ")) };
        return Err(format!("no note named {name:?}{hint}. Try find or search."));
    }
    let best = pick(&rows, None);
    let mut others: Vec<String> = rows.iter().filter(|r| r.2 != best.2).map(|r| r.1.clone()).collect();
    others.sort();
    Ok(Resolved { id: best.0, rel: best.1, hash: best.2, others })
}

fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Note text, from G: when that copy is newer than the mirror's.
fn load(con: &Connection, cfg: &Config, id: i64, rel: &str) -> R<(String, String)> {
    let g = PathBuf::from(cfg.vault_path(rel));
    let m = cfg.mirror.join(rel);
    let mt = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    if let (Some(gt), Some(mtm)) = (mt(&g), mt(&m)) {
        if gt > mtm + std::time::Duration::from_secs(1) {
            if let Ok(raw) = std::fs::read(&g) {
                return Ok((decode(&raw), g.to_string_lossy().into_owned()));
            }
        }
    }
    let text: String = con.query_row("SELECT text FROM texts WHERE id=?1", params![id], |r| r.get(0)).map_err(e)?;
    Ok((text, "index".into()))
}

// ---------------------------------------------------------------- read / outline

pub fn read(con: &Connection, cfg: &Config, name: &str, section: Option<&str>) -> R<Value> {
    let r = resolve(con, name)?;
    let (text, from) = load(con, cfg, r.id, &r.rel)?;
    let mut out = json!({"path": cfg.vault_path(&r.rel), "rel": r.rel, "read_from": from});
    if !r.others.is_empty() {
        out["other_matches"] = json!(r.others);
    }
    match section {
        Some(s) => {
            let note = parse(&r.rel, &text);
            let Some((a, b)) = section_span(&note, s) else {
                let heads: Vec<&str> = note.sections.iter().filter(|x| x.level > 0).map(|x| x.title.as_str()).collect();
                return Err(format!("{} has no section {s:?}; sections: {}", r.rel, heads.join(", ")));
            };
            out["section"] = json!(note.lines[a].trim_start_matches('#').trim());
            out["text"] = json!(note.lines[a..b].join("\n").trim());
        }
        None => out["text"] = json!(text),
    }
    Ok(out)
}

pub fn outline(con: &Connection, cfg: &Config, name: &str) -> R<Value> {
    let r = resolve(con, name)?;
    let (title, tags, summary, outline): (String, String, String, String) = con
        .query_row("SELECT title, tags, summary, outline FROM notes WHERE id=?1", params![r.id], |x| {
            Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?))
        })
        .map_err(e)?;
    Ok(json!({"path": cfg.vault_path(&r.rel), "rel": r.rel, "title": title,
              "tags": serde_json::from_str::<Value>(&tags).unwrap_or(json!([])),
              "summary": summary, "outline": serde_json::from_str::<Value>(&outline).unwrap_or(json!([])),
              "other_matches": r.others}))
}

// ---------------------------------------------------------------- links

/// The note a wikilink target points to, seen from `from_rel` (Obsidian's rule).
pub fn resolve_link(con: &Connection, target: &str, from_rel: &str) -> R<Option<String>> {
    let (t, _) = crate::parse::parse_link(target);
    let c = candidates(con, &t)?;
    Ok(if c.is_empty() { None } else { Some(pick(&c, Some(from_rel)).1) })
}

pub fn backlinks(con: &Connection, cfg: &Config, name: &str, limit: usize) -> R<Value> {
    let r = resolve(con, name)?;
    // Every identical copy counts as the target (a vault may keep copies of its notes).
    let mut st = con.prepare_cached("SELECT id, rel FROM notes WHERE hash=?1").map_err(e)?;
    let targets: HashMap<i64, String> = st.query_map(params![r.hash], |x| Ok((x.get(0)?, x.get(1)?))).map_err(e)?.flatten().collect();
    let mut keys: HashSet<String> = HashSet::new();
    for t in targets.values() {
        let low = t.strip_suffix(".md").unwrap_or(t).to_lowercase();
        let parts: Vec<&str> = low.split('/').collect();
        for i in 0..parts.len() {
            keys.insert(parts[i..].join("/"));
        }
    }
    for id in targets.keys() {
        let mut st = con.prepare_cached("SELECT alias_lower FROM aliases WHERE note_id=?1").map_err(e)?;
        keys.extend(st.query_map(params![id], |x| x.get::<_, String>(0)).map_err(e)?.flatten());
    }
    let keys: Vec<String> = keys.into_iter().collect();
    let sql = format!(
        "SELECT n.rel, l.target_lower, l.line_no, l.line_text FROM links l JOIN notes n ON n.id = l.src_id
         WHERE l.target_lower IN ({})",
        vec!["?"; keys.len()].join(",")
    );
    let mut st = con.prepare(&sql).map_err(e)?;
    let rows: Vec<(String, String, i64, String)> = st
        .query_map(params_from_iter(keys.iter()), |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?)))
        .map_err(e)?
        .flatten()
        .collect();
    let target_rels: HashSet<&String> = targets.values().collect();
    let mut cache: HashMap<(String, String), Option<i64>> = HashMap::new();
    let mut out: Vec<(String, i64, String)> = vec![];
    let mut seen = HashSet::new();
    for (src, target, line, text) in rows {
        if target_rels.contains(&src) {
            continue;
        }
        let ck = (target.clone(), folder_of(&src).to_string());
        if !cache.contains_key(&ck) {
            let c = candidates(con, &target)?;
            cache.insert(ck.clone(), if c.is_empty() { None } else { Some(pick(&c, Some(&src)).0) });
        }
        if let Some(Some(id)) = cache.get(&ck) {
            if targets.contains_key(id) && seen.insert((src.clone(), line)) {
                out.push((src, line, text));
            }
        }
    }
    out.sort_by(|a, b| is_read_only(&a.0).cmp(&is_read_only(&b.0)).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
    let notes: HashSet<&String> = out.iter().map(|x| &x.0).collect();
    Ok(json!({"rel": r.rel, "path": cfg.vault_path(&r.rel), "links": out.len(), "notes": notes.len(),
              "backlinks": out.iter().take(limit).map(|(s, l, t)| json!({"rel": s, "line": l + 1, "text": short_line(t)})).collect::<Vec<_>>(),
              "other_matches": r.others}))
}

/// A linking line cut to about 160 characters: enough to see the context, cheap in tokens.
fn short_line(t: &str) -> String {
    if t.chars().count() <= 160 {
        return t.to_string();
    }
    format!("{} ...", t.chars().take(160).collect::<String>().trim_end())
}

pub fn links(con: &Connection, cfg: &Config, name: &str) -> R<Value> {
    let r = resolve(con, name)?;
    let mut st = con.prepare_cached("SELECT target_lower, heading, line_no FROM links WHERE src_id=?1 ORDER BY line_no").map_err(e)?;
    let rows: Vec<(String, String, i64)> = st.query_map(params![r.id], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?))).map_err(e)?.flatten().collect();
    let mut resolved: Vec<Value> = vec![];
    let mut unresolved: Vec<String> = vec![];
    let mut seen = HashSet::new();
    for (target, heading, line) in rows {
        let c = candidates(con, &target)?;
        if c.is_empty() {
            if seen.insert(format!("?{target}")) {
                unresolved.push(target);
            }
            continue;
        }
        let p = pick(&c, Some(&r.rel));
        if seen.insert(p.1.clone()) {
            resolved.push(json!({"rel": p.1, "heading": heading, "line": line + 1}));
        }
    }
    Ok(json!({"rel": r.rel, "path": cfg.vault_path(&r.rel), "links_to": resolved, "unresolved": unresolved}))
}

// ---------------------------------------------------------------- recent

pub fn recent(con: &Connection, days: f64, tops: &[String], limit: usize) -> R<Value> {
    let since = crate::index::now() - days * 86400.0;
    let mut st = con.prepare_cached("SELECT rel, title, mtime FROM notes WHERE mtime >= ?1 ORDER BY mtime DESC").map_err(e)?;
    let rows: Vec<Value> = st
        .query_map(params![since], |x| Ok((x.get::<_, String>(0)?, x.get::<_, String>(1)?, x.get::<_, f64>(2)?)))
        .map_err(e)?
        .flatten()
        .filter(|(rel, _, _)| in_folders(rel, tops))
        .take(limit)
        .map(|(rel, title, mtime)| json!({"rel": rel, "title": title, "hours_ago": ((crate::index::now() - mtime) / 360.0).round() / 10.0}))
        .collect();
    Ok(Value::Array(rows))
}
