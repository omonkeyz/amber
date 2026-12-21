//! MCP server over stdio: newline-delimited JSON-RPC 2.0. Logs go to stderr only.
use serde_json::{json, Value};
use std::io::{BufRead, Write};

use amber::config::Config;
use amber::index;
use amber::tools::{self, TOOLS};

const FRESH_SECS: f64 = 30.0;

pub fn serve(cfg: &Config) -> Result<(), String> {
    if !cfg.configured() {
        return Err(index::NO_VAULT.into());
    }
    let mut con = index::open(cfg).map_err(|e| e.to_string())?;
    if let Err(e) = index::ensure_fresh(&mut con, cfg, FRESH_SECS) {
        eprintln!("amber: index update failed: {e}");
    }
    // Keep the index fresh on a second connection, so a tool call never waits for a rescan.
    // SQLite's WAL mode lets the tool calls keep reading while this thread writes.
    std::thread::spawn(|| {
        let cfg = Config::load();
        let Ok(mut bg) = index::open(&cfg) else { return };
        loop {
            std::thread::sleep(std::time::Duration::from_secs(FRESH_SECS as u64));
            if let Err(e) = index::ensure_fresh(&mut bg, &cfg, FRESH_SECS) {
                eprintln!("amber: background index update failed: {e}");
            }
        }
    });
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                reply(&mut stdout, json!({"jsonrpc": "2.0", "id": null,
                    "error": {"code": -32700, "message": format!("parse error: {e}")}}));
                continue;
            }
        };
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let Some(id) = id else { continue }; // notifications (e.g. notifications/initialized) get no reply
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let result: Result<Value, (i64, String)> = match method {
            "initialize" => Ok(json!({
                "protocolVersion": params.get("protocolVersion").cloned().unwrap_or(json!("2025-06-18")),
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "amber", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Amber searches the user's vault of Markdown notes. Use search for topics, find for names, \
                    grep for exact text, then read with a section to keep answers small."
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": TOOLS.iter().map(|t| json!({
                "name": t.name, "description": t.description, "inputSchema": (t.schema)()
            })).collect::<Vec<_>>()})),
            "tools/call" => {
                let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let t0 = index::now();
                let out = tools::run(&mut con, cfg, &name, &args);
                eprintln!("amber: {name} {:.0} ms", (index::now() - t0) * 1000.0);
                Ok(match out {
                    Ok(v) => json!({"content": [{"type": "text", "text": v.to_string()}], "isError": false}),
                    Err(msg) => json!({"content": [{"type": "text", "text": msg}], "isError": true}),
                })
            }
            _ => Err((-32601, format!("method not found: {method}"))),
        };
        let resp = match result {
            Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
            Err((code, message)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
        };
        reply(&mut stdout, resp);
    }
    Ok(())
}

fn reply(out: &mut impl Write, v: Value) {
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}
