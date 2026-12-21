//! Tests on the small sample vault written to a temporary folder.
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

use crate::config::Config;
use crate::{index, parse, tools};

static SETUP: OnceLock<std::path::PathBuf> = OnceLock::new();
static LOCK: Mutex<()> = Mutex::new(());

const GUIDE: &str = r#"---
tags:
  - guide
  - datastore
---
# Guide One

<!-- tldr:start -->
> [!tldr] TL;DR
> - Lock sessions before writing.
> - Retry with backoff.
<!-- tldr:end -->

Long body about datastore session lock handling.

## 1. Locks
Text about locks, linking back to [[Alpha]] and [[Project A]].

| a | b |
|---|---|
| x | [[Alpha\|alpha table]] |

```
[[NotALink]] inside code
```
"#;
const ALPHA: &str = r#"---
tags: [project, alpha]
aliases: [Project A]
---

# Alpha

Alpha is the datastore migration project for the lobby.

## Decisions
- Use session locking for the datastore.

### Sub point
Detail under decisions.

## What failed
See [[Guide One#Locks|the guide]] and [[Shared]].
"#;

/// The sample vault. `Copies` is a read-only folder holding a second copy of the guide.
fn write_vault(root: &std::path::Path) {
    for (rel, text) in [
        ("Library/Guides/Guide One.md", GUIDE),
        ("Library/Shared.md", "# Shared\nLibrary copy of shared. ![[Alpha]]\n"),
        ("Projects/Alpha.md", ALPHA),
        ("Projects/Shared.md", "# Shared\nProjects copy of shared, different content.\n"),
        ("Copies/Old/Guide One.md", GUIDE),
    ] {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
}

/// A fresh index over the sample vault, read from a mirror; the vault folder itself does not exist.
fn setup() -> (Config, Connection) {
    let tmp = SETUP.get_or_init(|| {
        let tmp = std::env::temp_dir().join(format!("amber-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        write_vault(&tmp.join("mirror"));
        let missing = tmp.join("missing");
        let settings = json!({"vault": missing, "vaults": {missing.to_str().unwrap(): {"mirror": tmp.join("mirror"), "index": tmp.join("index.db"), "read_only": ["Copies"]}}});
        std::fs::write(tmp.join("config.json"), settings.to_string()).unwrap();
        std::env::set_var("AMBER_CONFIG", tmp.join("config.json"));
        tmp
    });
    let cfg = Config::load();
    assert!(cfg.mirror.starts_with(tmp));
    let mut con = index::open(&cfg).unwrap();
    index::update(&mut con, &cfg).unwrap();
    index::build_grams(&con).unwrap(); // as the CLI, MCP server and window do after an update
    (cfg, con)
}

fn run(con: &mut Connection, cfg: &Config, tool: &str, a: Value) -> Value {
    tools::run(con, cfg, tool, &a).unwrap_or_else(|e| panic!("{tool} failed: {e}"))
}
fn rels(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|h| h["rel"].as_str().unwrap().to_string()).collect()
}

#[test]
fn link_forms() {
    assert_eq!(parse::parse_link("Note#Head|Alias"), ("Note".into(), "Head".into()));
    assert_eq!(parse::parse_link("Alpha\\|alpha table"), ("Alpha".into(), "".into()));
    assert_eq!(parse::parse_link("Folder/Note.md"), ("Folder/Note".into(), "".into()));
}

#[test]
fn parse_fixture_note() {
    let raw = GUIDE.as_bytes();
    let n = parse::parse("Library/Guides/Guide One.md", &parse::decode(raw));
    let targets: Vec<&str> = n.links.iter().map(|l| l.target.as_str()).collect();
    assert!(!targets.contains(&"NotALink"), "links inside code fences are skipped");
    assert_eq!(targets.iter().filter(|t| **t == "Alpha").count(), 2);
    assert_eq!(n.tags, vec!["guide", "datastore"]);
    assert!(n.summary.starts_with("- Lock sessions"));
}

#[test]
fn search_dedupes_and_prefers_originals() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (cfg, mut con) = setup();
    let v = run(&mut con, &cfg, "search", json!({"query": "datastore session lock"}));
    assert_eq!(v[0]["rel"], "Library/Guides/Guide One.md");
    assert_eq!(v[0]["also_at"], json!(["Copies/Old/Guide One.md"]));
    // operator characters never reach FTS5 raw
    run(&mut con, &cfg, "search", json!({"query": "datastore -\"lock\" AND (x:y) *"}));
    let only = run(&mut con, &cfg, "search", json!({"query": "datastore", "in": "Projects"}));
    assert!(rels(&only).iter().all(|r| r.starts_with("Projects/")) && !rels(&only).is_empty());
}

#[test]
fn find_by_name_and_grep() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (cfg, mut con) = setup();
    let v = run(&mut con, &cfg, "find", json!({"name": "guide one"}));
    assert_eq!(rels(&v), vec!["Library/Guides/Guide One.md"]);
    assert_eq!(v[0]["also_at"], json!(["Copies/Old/Guide One.md"]));
    let g = run(&mut con, &cfg, "grep", json!({"pattern": "SESSION LOCKING"}));
    assert_eq!(g["matches"][0]["rel"], "Projects/Alpha.md");
    assert_eq!(g["matches"][0]["line"], 11, "grep lines count the frontmatter");
    let r = run(&mut con, &cfg, "grep", json!({"pattern": r"\[\[Alpha", "regex": true}));
    assert_eq!(r["files"], 2, "Library guide and Library/Shared; the copy is folded");
}

#[test]
fn tags_nested_and_counts() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (cfg, mut con) = setup();
    let v = run(&mut con, &cfg, "tags", json!({"tag": "#datastore"}));
    assert_eq!(rels(&v), vec!["Library/Guides/Guide One.md"]);
    let all = run(&mut con, &cfg, "tags", json!({}));
    assert!(all.as_array().unwrap().iter().any(|t| t["tag"] == "guide" && t["notes"] == 2));
}

#[test]
fn read_sections_aliases_and_ambiguity() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (cfg, mut con) = setup();
    let r = run(&mut con, &cfg, "read", json!({"note": "Alpha", "section": "Decisions"}));
    let t = r["text"].as_str().unwrap();
    assert!(t.contains("session locking") && t.contains("Sub point") && !t.contains("What failed"));
    assert_eq!(run(&mut con, &cfg, "read", json!({"note": "Guide One", "section": "Locks"}))["section"], "1. Locks");
    assert_eq!(run(&mut con, &cfg, "read", json!({"note": "Project A"}))["rel"], "Projects/Alpha.md");
    let amb = run(&mut con, &cfg, "read", json!({"note": "Shared"}));
    assert_eq!(amb["rel"], "Library/Shared.md");
    assert_eq!(amb["other_matches"], json!(["Projects/Shared.md"]));
    let err = tools::run(&mut con, &cfg, "read", &json!({"note": "Alpah"})).unwrap_err();
    assert!(err.contains("closest titles: Alpha"), "{err}");
}

#[test]
fn backlinks_and_links_resolve_like_obsidian() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (cfg, mut con) = setup();
    let b = run(&mut con, &cfg, "backlinks", json!({"note": "Alpha"}));
    let mut srcs: Vec<String> = b["backlinks"].as_array().unwrap().iter().map(|x| x["rel"].as_str().unwrap().into()).collect();
    srcs.sort();
    assert_eq!(srcs, vec!["Copies/Old/Guide One.md", "Copies/Old/Guide One.md",
                          "Library/Guides/Guide One.md", "Library/Guides/Guide One.md", "Library/Shared.md"]);
    // Alpha's [[Shared]] resolves to the copy in its own folder.
    let p = run(&mut con, &cfg, "backlinks", json!({"note": "Projects/Shared"}));
    assert_eq!(p["backlinks"][0]["rel"], "Projects/Alpha.md");
    assert_eq!(run(&mut con, &cfg, "backlinks", json!({"note": "Library/Shared"}))["links"], 0);
    let g = run(&mut con, &cfg, "backlinks", json!({"note": "Guide One"}));
    assert_eq!(g["backlinks"][0]["line"], 17, "link lines count the frontmatter");
    let l = run(&mut con, &cfg, "links", json!({"note": "Alpha"}));
    let to: Vec<&str> = l["links_to"].as_array().unwrap().iter().map(|x| x["rel"].as_str().unwrap()).collect();
    assert_eq!(to, vec!["Library/Guides/Guide One.md", "Projects/Shared.md"]);
}

#[test]
fn incremental_update() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (cfg, mut con) = setup();
    let p = cfg.mirror.join("Projects").join("New.md");
    std::fs::write(&p, "# New\nA zebra note.\n").unwrap();
    let s = index::update(&mut con, &cfg).unwrap();
    assert_eq!((s.added, s.changed, s.removed), (1, 0, 0));
    assert_eq!(rels(&run(&mut con, &cfg, "search", json!({"query": "zebra"}))), vec!["Projects/New.md"]);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(&p, "# New\nA giraffe note now.\n").unwrap();
    let s = index::update(&mut con, &cfg).unwrap();
    assert_eq!((s.added, s.changed, s.removed), (0, 1, 0));
    assert!(run(&mut con, &cfg, "search", json!({"query": "zebra"})).as_array().unwrap().is_empty());
    // The trigram index follows edits: the old text is gone, the new text is found.
    assert_eq!(run(&mut con, &cfg, "grep", json!({"pattern": "zebra"}))["files"], 0);
    assert_eq!(run(&mut con, &cfg, "grep", json!({"pattern": "GIRAFFE NOTE"}))["files"], 1);
    std::fs::remove_file(&p).unwrap();
    assert_eq!(index::update(&mut con, &cfg).unwrap().removed, 1);
}

#[test]
fn grep_prefilter_edge_cases() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (cfg, mut con) = setup();
    // Shorter than a trigram: falls back to scanning every note.
    assert!(run(&mut con, &cfg, "grep", json!({"pattern": "x"}))["files"].as_u64().unwrap() >= 1);
    // Regex with a fixed prefix uses the index; one without (".*") scans; both find the line.
    let a = run(&mut con, &cfg, "grep", json!({"pattern": r"session lock\w+", "regex": true}));
    let b = run(&mut con, &cfg, "grep", json!({"pattern": r".*ion lock\w+", "regex": true}));
    assert_eq!(a["matches"], b["matches"]);
    assert_eq!(a["files"], 1);
    // Underscore and percent are literal text, not LIKE wildcards, in the final answer.
    assert_eq!(run(&mut con, &cfg, "grep", json!({"pattern": "lock_ing"}))["files"], 0);
    // Case-sensitive search still filters through the case-insensitive index correctly.
    assert_eq!(run(&mut con, &cfg, "grep", json!({"pattern": "Session locking", "case_sensitive": true}))["files"], 0);
    assert_eq!(run(&mut con, &cfg, "grep", json!({"pattern": "session locking", "case_sensitive": true}))["files"], 1);
}

#[test]
fn folder_tree_pages_and_counts() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (_cfg, con) = setup();
    let root = crate::ui::list_folder(&con, "", 0, 100).unwrap();
    let names: Vec<&str> = root["items"].as_array().unwrap().iter().map(|i| i["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["Copies", "Library", "Projects"]);
    assert_eq!(root["items"][1]["notes"], 2, "Library holds 2 notes in total (one in a subfolder)");
    let lib = crate::ui::list_folder(&con, "Library", 0, 100).unwrap();
    assert_eq!((lib["folders"].as_i64(), lib["notes"].as_i64()), (Some(1), Some(1)));
    // paging across the folder/note boundary
    let p1 = crate::ui::list_folder(&con, "Library", 1, 1).unwrap();
    assert_eq!(p1["items"][0]["rel"], "Library/Shared.md");
    let n = crate::ui::note(&con, &_cfg, "Projects/Alpha.md").unwrap();
    assert_eq!(n["truncated"], false);
    assert!(n["text"].as_str().unwrap().contains("# Alpha"));
}

#[test]
fn graph_edges_resolve_like_obsidian() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (_cfg, con) = setup();
    let g = crate::graph::graph(&con, 1000).unwrap();
    let nodes: Vec<String> = g["nodes"].as_array().unwrap().iter().map(|n| n[0].as_str().unwrap().to_string()).collect();
    let e: Vec<u64> = g["edges"].as_array().unwrap().iter().map(|x| x.as_u64().unwrap()).collect();
    let pairs: std::collections::HashSet<(String, String)> =
        e.chunks(2).map(|p| (nodes[p[0] as usize].clone(), nodes[p[1] as usize].clone())).collect();
    let has = |a: &str, b: &str| pairs.contains(&(a.to_string(), b.to_string()));
    assert!(has("Projects/Alpha.md", "Library/Guides/Guide One.md"));
    assert!(has("Projects/Alpha.md", "Projects/Shared.md"), "same-folder copy wins");
    assert!(!has("Projects/Alpha.md", "Library/Shared.md"));
    assert!(has("Library/Guides/Guide One.md", "Projects/Alpha.md"), "alias [[Project A]] and [[Alpha]]");
    assert!(has("Library/Shared.md", "Projects/Alpha.md"), "embeds count");
    assert_eq!(g["total_nodes"], 5);
    // The compact form for the window holds the same data.
    let raw = crate::graph::build(&con, 1000).unwrap();
    let b = raw.to_bytes();
    let u = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let head: Value = serde_json::from_slice(&b[4..4 + u(0) as usize]).unwrap();
    let (n, m, at) = (head["nodes"].as_u64().unwrap() as usize, head["links"].as_u64().unwrap() as usize, 4 + u(0) as usize);
    assert_eq!((at % 4, n), (0, nodes.len()));
    assert_eq!((0..m * 2).map(|i| u(at + 8 * n + 4 * i) as u64).collect::<Vec<_>>(), e);
    assert_eq!(std::str::from_utf8(&b[at + 8 * n + 8 * m..]).unwrap().split('\n').collect::<Vec<_>>(), nodes);
    // A cap keeps the most-linked notes.
    let small = crate::graph::graph(&con, 2).unwrap();
    assert_eq!(small["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(small["nodes"][0][0], "Projects/Alpha.md");
}

#[test]
fn grep_works_while_exact_text_index_is_pending() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (cfg, mut con) = setup();
    con.execute("INSERT OR REPLACE INTO meta VALUES ('grams_built', '0')", []).unwrap();
    con.execute("INSERT INTO grams(grams) VALUES('delete-all')", []).unwrap();
    assert!(!crate::index::grams_ready(&con));
    let scan = run(&mut con, &cfg, "grep", json!({"pattern": "session locking"}));
    assert_eq!(scan["files"], 1, "falls back to scanning");
    assert!(crate::index::build_grams(&con).unwrap());
    let fast = run(&mut con, &cfg, "grep", json!({"pattern": "session locking"}));
    assert_eq!(scan["matches"], fast["matches"]);
}

/// The three ways to search exact text (in memory, trigram index, full scan) must agree.
#[test]
fn grep_paths_agree() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (cfg, mut con) = setup();
    let p = cfg.mirror.join("Projects").join("Odd.md");
    std::fs::write(&p, "say \"hi\" there\r\nCAF\u{c9} 100%_x\n\nabcabc last line without newline").unwrap();
    index::update(&mut con, &cfg).unwrap();
    let cases = [("the", false), ("a", false), ("\"hi\"", false), ("caf\u{e9}", false), ("100%_x", false), ("abcabc", false),
        ("newline", false), ("there\nCAF", false), ("Session Locking", false), ("^# ", true), (r"lock\w+", true), ("line$", true), ("nothing-like-this", false)];
    let all = |con: &mut Connection| -> Vec<Value> {
        cases.iter().flat_map(|(p, re)| [false, true].map(|cs| (p, re, cs)))
            .flat_map(|(p, re, cs)| [json!({"pattern": p, "regex": re, "case_sensitive": cs}), json!({"pattern": p, "regex": re, "case_sensitive": cs, "in": ["Copies"]})])
            .map(|a| run(con, &cfg, "grep", a)).collect()
    };
    assert!(crate::scan::snapshot(&con).is_none());
    assert!(index::grams_ready(&con));
    let indexed = all(&mut con);
    crate::scan::refresh_snapshot(&con).unwrap();
    assert!(crate::scan::snapshot(&con).is_some());
    let memory = all(&mut con);
    assert!(indexed == memory, "trigram index and memory disagree");
    let quoted = run(&mut con, &cfg, "grep", json!({"pattern": "\"hi\""}));
    assert_eq!((quoted["files"].as_u64(), quoted["matches"][0]["line"].as_u64()), (Some(1), Some(1)));
    let last = run(&mut con, &cfg, "grep", json!({"pattern": "abcabc"}));
    assert_eq!(last["matches"][0]["line"], 4);
    // A change makes the copy in memory out of date at once, never wrong answers.
    std::fs::remove_file(&p).unwrap();
    index::update(&mut con, &cfg).unwrap();
    assert!(crate::scan::snapshot(&con).is_none());
    assert_eq!(run(&mut con, &cfg, "grep", json!({"pattern": "abcabc"}))["files"], 0);
    con.execute("INSERT OR REPLACE INTO meta VALUES ('grams_built', '0')", []).unwrap();
    let scanned = all(&mut con);
    // Back to the index as it was: it followed the edit and the removal without a rebuild.
    con.execute("INSERT OR REPLACE INTO meta VALUES ('grams_built', '1')", []).unwrap();
    assert!(scanned == all(&mut con), "trigram index and full scan disagree after an edit");
}

#[test]
fn choosing_a_vault_keeps_other_settings() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (cfg, _con) = setup();
    let file = std::env::var("AMBER_CONFIG").unwrap();
    let before = std::fs::read_to_string(&file).unwrap();
    let other = cfg.mirror.join("Library");
    assert!(crate::config::choose_vault(&cfg.mirror.join("nope")).is_err());
    crate::config::choose_vault(&other).unwrap();
    let new = Config::load();
    assert_eq!((new.vault.as_path(), new.mirror.as_path(), new.name().as_str()), (other.as_path(), other.as_path(), "Library"));
    assert_ne!(new.db, cfg.db, "each vault has its own index");
    crate::config::choose_vault(&cfg.mirror).unwrap();
    let kept: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(kept["vaults"], serde_json::from_str::<Value>(&before).unwrap()["vaults"]);
    std::fs::write(&file, before).unwrap();
}

/// Name search must not go quiet when the name index no longer matches the notes.
#[test]
fn damaged_indexes_are_repaired() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (cfg, mut con) = setup();
    let names = |con: &mut Connection| rels(&run(con, &cfg, "find", json!({"name": "alpha"})));
    assert_eq!(names(&mut con), vec!["Projects/Alpha.md"]);
    // As a program that does not know these indexes would leave them: one entry too many, one missing.
    con.execute("INSERT INTO paths(rowid, rel_lower) VALUES (999999, 'projects/alpha old')", []).unwrap();
    con.execute("INSERT INTO paths(paths, rowid, rel_lower) SELECT 'delete', id, rel_lower FROM notes WHERE rel='Projects/Alpha.md'", []).unwrap();
    con.execute("INSERT INTO grams(grams, rowid, text) SELECT 'delete', id, text FROM texts WHERE id=(SELECT id FROM notes WHERE rel='Projects/Alpha.md')", []).unwrap();
    index::update(&mut con, &cfg).unwrap();
    index::build_grams(&con).unwrap();
    assert_eq!(names(&mut con), vec!["Projects/Alpha.md"]);
    assert_eq!(run(&mut con, &cfg, "grep", json!({"pattern": "session locking"}))["files"], 1);
}

/// Agents and the window update the same index at the same time.
#[test]
fn updates_at_the_same_time() {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (cfg, mut con) = setup();
    let dir = cfg.mirror.join("Busy");
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..60 {
        std::fs::write(dir.join(format!("Busy {i}.md")), format!("# Busy {i}\nbuzzword {i}\n")).unwrap();
    }
    let all_update = || {
        std::thread::scope(|s| {
            let hs: Vec<_> = (0..4).map(|_| s.spawn(|| index::update(&mut index::open(&cfg).unwrap(), &cfg).map(|_| ()))).collect();
            for h in hs {
                h.join().unwrap().unwrap();
            }
        })
    };
    all_update();
    index::build_grams(&con).unwrap();
    assert_eq!(run(&mut con, &cfg, "grep", json!({"pattern": "buzzword"}))["files"], 60);
    std::fs::remove_dir_all(&dir).unwrap();
    all_update();
    assert_eq!(run(&mut con, &cfg, "grep", json!({"pattern": "buzzword"}))["files"], 0);
    let notes: i64 = con.query_row("SELECT count(*) FROM notes", [], |r| r.get(0)).unwrap();
    assert_eq!(notes, 5);
    assert_eq!(rels(&run(&mut con, &cfg, "find", json!({"name": "alpha"}))), vec!["Projects/Alpha.md"]);
}
