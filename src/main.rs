//! amber: fast agent tools for a vault of Markdown notes (such as an Obsidian vault).
//!
//!   amber <tool> [positional] [--key value] [--json]     e.g. amber search datastore session lock
//!   amber mcp                                             MCP server on stdio (for Claude Code)
mod mcp;

use amber::{config, index, tools};

use serde_json::{json, Map, Value};

/// CLI index freshness: re-check the mirror at most every 5 minutes.
const CLI_FRESH_SECS: f64 = 300.0;

fn usage() -> String {
    let mut s = String::from("amber: fast agent tools for a vault of Markdown notes\n\nUsage: amber <tool> [args] [--json]\n       amber vault [folder]   show or choose the vault\n       amber mcp              MCP server on stdio, for AI agents\n\nTools:\n");
    for t in tools::TOOLS {
        let first = t.description.split(". ").next().unwrap_or("");
        s.push_str(&format!("  {:<10} {}\n", t.name, first));
    }
    s.push_str("\nOptions: --in Projects,Guides  --limit N  --section NAME  --regex  --case-sensitive  --days N  --json\n");
    s
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = config::Config::load();
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        print!("{}", usage());
        return;
    };
    if cmd == "vault" {
        if args.len() > 1 {
            if let Err(e) = config::choose_vault(std::path::Path::new(&args[1..].join(" "))) {
                eprintln!("amber: {e}");
                std::process::exit(1);
            }
        }
        let cfg = config::Config::load();
        println!("{}", if cfg.configured() { cfg.vault.display().to_string() } else { index::NO_VAULT.into() });
        return;
    }
    if cmd == "mcp" {
        if let Err(e) = mcp::serve(&cfg) {
            eprintln!("amber: {e}");
            std::process::exit(1);
        }
        return;
    }
    if matches!(cmd, "-h" | "--help" | "help") {
        print!("{}", usage());
        return;
    }
    let Some(tool) = tools::TOOLS.iter().find(|t| t.name == cmd) else {
        eprintln!("amber: unknown tool {cmd:?}\n\n{}", usage());
        std::process::exit(2);
    };

    // --key value, --flag, and the rest joined as the first positional argument.
    let mut map = Map::new();
    let mut as_json = false;
    let mut words: Vec<String> = vec![];
    let mut i = 1;
    while i < args.len() {
        let a = &args[i];
        if a == "--json" {
            as_json = true;
        } else if let Some(k) = a.strip_prefix("--") {
            let key = k.replace('-', "_");
            if matches!(key.as_str(), "regex" | "case_sensitive") {
                map.insert(key, json!(true));
            } else if i + 1 < args.len() {
                map.insert(key, json!(args[i + 1]));
                i += 1;
            }
        } else {
            words.push(a.clone());
        }
        i += 1;
    }
    if let Some(p) = tool.positional.first() {
        if !words.is_empty() && !map.contains_key(*p) {
            map.insert((*p).to_string(), json!(words.join(" ")));
        }
    }
    let a = Value::Object(map);

    if !cfg.configured() {
        eprintln!("amber: {}", index::NO_VAULT);
        std::process::exit(1);
    }
    let mut con = match index::open(&cfg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("amber: cannot open index {}: {e}", cfg.db.display());
            std::process::exit(1);
        }
    };
    if tool.name != "index" {
        if let Err(e) = index::ensure_fresh(&mut con, &cfg, CLI_FRESH_SECS) {
            eprintln!("amber: {e}");
        }
    }
    match tools::run(&mut con, &cfg, tool.name, &a) {
        Ok(v) if as_json => println!("{v}"),
        Ok(v) => print_human(tool.name, &v),
        Err(e) => {
            if as_json {
                println!("{}", json!({"error": e}));
            } else {
                eprintln!("error: {e}");
            }
            std::process::exit(2);
        }
    }
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

fn print_human(tool: &str, v: &Value) {
    match tool {
        _ if (tool == "search" || tool == "find" || tool == "tags")
            && (tool != "tags" || v.get(0).map(|x| x.get("path").is_some()).unwrap_or(false)) =>
        {
            let arr = v.as_array().unwrap();
            if arr.is_empty() {
                println!("no matches");
            }
            for (i, h) in arr.iter().enumerate() {
                println!("{}. {}", i + 1, s(h, "path"));
                if !s(h, "summary").is_empty() {
                    for ln in s(h, "summary").lines() {
                        println!("   {}", ln.trim());
                    }
                }
                if let Some(secs) = h.get("sections").and_then(|x| x.as_array()).filter(|a| !a.is_empty()) {
                    let names: Vec<&str> = secs.iter().filter_map(|x| x.as_str()).collect();
                    println!("   sections: {}", names.join(" | "));
                }
                if let Some(also) = h.get("also_at").and_then(|x| x.as_array()).filter(|a| !a.is_empty()) {
                    let names: Vec<&str> = also.iter().filter_map(|x| x.as_str()).collect();
                    println!("   also at: {}", names.join(", "));
                }
            }
        }
        "tags" => {
            for t in v.as_array().into_iter().flatten() {
                println!("{:>5}  #{}", t.get("notes").and_then(|x| x.as_i64()).unwrap_or(0), s(t, "tag"));
            }
        }
        "grep" => {
            for m in v["matches"].as_array().into_iter().flatten() {
                println!("{}:{}  {}", s(m, "rel"), m["line"], s(m, "text"));
            }
            println!("({} lines shown, {} files matched)", v["shown"], v["files"]);
        }
        "read" => {
            println!("# {}", s(v, "path"));
            if let Some(o) = v.get("other_matches").and_then(|x| x.as_array()) {
                let names: Vec<&str> = o.iter().filter_map(|x| x.as_str()).collect();
                println!("# (other notes with this name: {})", names.join(", "));
            }
            println!("{}", s(v, "text"));
        }
        "outline" => {
            println!("{}\n{}", s(v, "path"), s(v, "summary"));
            for h in v["outline"].as_array().into_iter().flatten() {
                let lvl = h[0].as_u64().unwrap_or(1) as usize;
                println!("{}{} {}", "  ".repeat(lvl - 1), "#".repeat(lvl), h[1].as_str().unwrap_or(""));
            }
        }
        "backlinks" => {
            println!("{} links from {} notes to {}", v["links"], v["notes"], s(v, "rel"));
            for b in v["backlinks"].as_array().into_iter().flatten() {
                let t: String = s(b, "text").chars().take(140).collect();
                println!("  {}:{}  {}", s(b, "rel"), b["line"], t);
            }
        }
        "links" => {
            for l in v["links_to"].as_array().into_iter().flatten() {
                println!("  -> {}", s(l, "rel"));
            }
            for u in v["unresolved"].as_array().into_iter().flatten() {
                println!("  ?? {}", u.as_str().unwrap_or(""));
            }
        }
        "recent" => {
            for r in v.as_array().into_iter().flatten() {
                println!("{:>6}h ago  {}", r["hours_ago"], s(r, "rel"));
            }
        }
        _ => println!("{}", serde_json::to_string_pretty(v).unwrap_or_default()),
    }
}

