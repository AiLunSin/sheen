//! MCP server for the `sheen` CLI.
//!
//! Speaks JSON-RPC 2.0 over stdio (one JSON object per line) and exposes six
//! tools that map one-to-one to CLI commands. Each tool runs
//! `sheen <cmd> --json` and returns that output unchanged.
//!
//! The binary is found via `SHEEN_BIN`, next to this executable, or on `PATH`.
//! Run it from an MCP host as `{"command": "sheen-mcp"}`.

mod server;

use std::io::{BufRead, Write};

use serde_json::json;

fn main() {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();

    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<serde_json::Value>(trimmed) {
            Ok(request) => server::handle(&request),
            Err(err) => Some(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32700, "message": format!("parse error: {err}") }
            })),
        };
        if let Some(response) = response {
            let _ = writeln!(stdout, "{response}");
            let _ = stdout.flush();
        }
    }
}
