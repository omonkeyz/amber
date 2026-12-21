//! One table of tools shared by the command line and the MCP server.
use rusqlite::Connection;
use serde_json::{json, Value};

use crate::config::Config;
use crate::query::{self, R};

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: fn() -> Value,
    /// Positional CLI arguments, in order, mapped to these schema keys.
    pub positional: &'static [&'static str],
}

fn s(desc: &str) -> Value {
    json!({"type": "string", "description": desc})
}
fn n(desc: &str) -> Value {
    json!({"type": "number", "description": desc})
}
fn b(desc: &str) -> Value {
    json!({"type": "boolean", "description": desc})
}
fn obj(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required})
}
const IN: &str = "Only these top folders, comma separated, e.g. \"Projects,Guides\"";

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "search",
        description: "Find the best notes for a topic (ranked full-text search). Returns each note's path, \
            short summary and section list, not the whole note. Start here for questions about a topic.",
        schema: || obj(json!({"query": s("Words to search for"), "in": s(IN), "limit": n("Max notes, default 5")}), &["query"]),
        positional: &["query"],
    },
    Tool {
        name: "find",
        description: "Find notes and files by name or path (every word must appear in the path). \
            Use when you know roughly what a note is called.",
        schema: || obj(json!({"name": s("Part of a file name or path"), "in": s(IN), "limit": n("Max results, default 10")}), &["name"]),
        positional: &["name"],
    },
    Tool {
        name: "grep",
        description: "Find exact text (or a regex) in every note, with the matching lines. \
            Use for API names, error messages, paths, or anything you need character for character.",
        schema: || obj(json!({"pattern": s("Text to find"), "regex": b("Treat pattern as a regex"),
                              "case_sensitive": b("Match case, default false"), "in": s(IN),
                              "limit": n("Max matching lines, default 40")}), &["pattern"]),
        positional: &["pattern"],
    },
    Tool {
        name: "tags",
        description: "With a tag: notes carrying it (nested tags included, \"area\" finds \"area/data\"). \
            Without: the most used tags with counts.",
        schema: || obj(json!({"tag": s("Tag, with or without #"), "in": s(IN), "limit": n("Max results, default 30")}), &[]),
        positional: &["tag"],
    },
    Tool {
        name: "read",
        description: "Read a note by path, file name or alias. Pass section (a heading such as \"Decisions\") \
            to get only that part, which is much cheaper than the whole note.",
        schema: || obj(json!({"note": s("Path, file name or alias"), "section": s("Heading to read")}), &["note"]),
        positional: &["note"],
    },
    Tool {
        name: "outline",
        description: "A note's summary, tags and heading tree, to choose which section to read.",
        schema: || obj(json!({"note": s("Path, file name or alias")}), &["note"]),
        positional: &["note"],
    },
    Tool {
        name: "backlinks",
        description: "Notes that link to a note, each with the line holding the link.",
        schema: || obj(json!({"note": s("Path, file name or alias"), "limit": n("Max links, default 20")}), &["note"]),
        positional: &["note"],
    },
    Tool {
        name: "links",
        description: "Notes a note links to (resolved the way Obsidian does), plus links that point nowhere.",
        schema: || obj(json!({"note": s("Path, file name or alias")}), &["note"]),
        positional: &["note"],
    },
    Tool {
        name: "recent",
        description: "Notes changed in the last few days, newest first.",
        schema: || obj(json!({"days": n("How far back, default 7"), "in": s(IN), "limit": n("Max notes, default 20")}), &[]),
        positional: &[],
    },
    Tool {
        name: "index",
        description: "Update the index from the vault mirror now (it also updates on its own).",
        schema: || obj(json!({}), &[]),
        positional: &[],
    },
];

fn str_arg<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
}
fn num_arg(a: &Value, k: &str, d: f64) -> f64 {
    a.get(k).and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).unwrap_or(d)
}
fn bool_arg(a: &Value, k: &str) -> bool {
    a.get(k).map(|v| v.as_bool().unwrap_or_else(|| v.as_str() == Some("true"))).unwrap_or(false)
}
fn tops(a: &Value) -> Vec<String> {
    str_arg(a, "in").map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default()
}
fn need<'a>(a: &'a Value, k: &str) -> R<&'a str> {
    str_arg(a, k).ok_or_else(|| format!("missing argument: {k}"))
}

pub fn run(con: &mut Connection, cfg: &Config, name: &str, a: &Value) -> R<Value> {
    match name {
        "index" => crate::index::update(con, cfg).and_then(|s| { crate::index::build_grams(con)?; Ok(json!(s)) }),
        "search" => query::search(con, cfg, need(a, "query")?, &tops(a), num_arg(a, "limit", 5.0) as usize),
        "find" => query::find(con, cfg, need(a, "name")?, &tops(a), num_arg(a, "limit", 10.0) as usize),
        "grep" => query::grep(con, cfg, need(a, "pattern")?, bool_arg(a, "regex"), bool_arg(a, "case_sensitive"),
                              &tops(a), num_arg(a, "limit", 40.0) as usize),
        "tags" => query::tags(con, cfg, str_arg(a, "tag"), &tops(a), num_arg(a, "limit", 30.0) as usize),
        "read" => query::read(con, cfg, need(a, "note")?, str_arg(a, "section")),
        "outline" => query::outline(con, cfg, need(a, "note")?),
        "backlinks" => query::backlinks(con, cfg, need(a, "note")?, num_arg(a, "limit", 20.0) as usize),
        "links" => query::links(con, cfg, need(a, "note")?),
        "recent" => query::recent(con, num_arg(a, "days", 7.0), &tops(a), num_arg(a, "limit", 20.0) as usize),
        _ => Err(format!("unknown tool {name:?}")),
    }
}
