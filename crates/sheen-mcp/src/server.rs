//! JSON-RPC dispatch and the six tools, each a thin shim over `sheen <cmd> --json`.

use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

/// The MCP protocol version this server speaks.
pub const PROTOCOL_VERSION: &str = "2024-11-05";

/// Every tool this server exposes, with an input schema matching `sheen schema`.
#[must_use]
pub fn tool_catalog() -> Vec<Value> {
    vec![
        tool(
            "sheen_list_effects",
            "List available effect packs (a `sheen list --json` shim).",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        ),
        tool(
            "sheen_create_effect",
            "Scaffold a working effect pack in ./packs/<id> (a `sheen new` shim).",
            json!({
                "type": "object",
                "properties": { "id": { "type": "string", "description": "pack id / folder name" } },
                "required": ["id"]
            }),
        ),
        tool(
            "sheen_check_effect",
            "Validate a pack: manifest, WGSL types, binding contract (a `sheen check` shim).",
            json!({
                "type": "object",
                "properties": { "id": { "type": "string", "description": "effect id or pack path" } },
                "required": ["id"]
            }),
        ),
        tool(
            "sheen_plan_effect",
            "Render graph (declared vs implemented), params, uniform layout (a `sheen plan` shim).",
            json!({
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }),
        ),
        tool(
            "sheen_preview_effect",
            "Render a PNG, a multi-frame sequence, or a before/after montage (a `sheen preview` shim).",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "out": { "type": "string", "description": "output PNG path" },
                    "size": { "type": "string", "description": "WxH, e.g. 1280x720" },
                    "time": { "type": "number", "description": "seconds on the last frame" },
                    "frames": { "type": "integer", "description": "frames to simulate" },
                    "desktop": { "type": "string", "description": "PNG path, or `live` for a screen grab" },
                    "cursor": { "type": "string", "description": "x,y normalised 0..1" },
                    "click": { "type": "boolean" },
                    "every": { "type": "integer", "description": "write every Nth frame" },
                    "compare": { "type": "boolean", "description": "write a before/after montage" },
                    "compare_with": { "type": "string", "description": "a,b frame numbers" }
                },
                "required": ["id"]
            }),
        ),
        tool(
            "sheen_run_effect",
            "Run the transparent click-through overlay for N seconds (a `sheen run` shim).",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "size": { "type": "string" },
                    "desktop": { "type": "string" },
                    "seconds": { "type": "number", "description": "run length; required so the call cannot block the MCP host forever" },
                    "dump": { "type": "string" }
                },
                "required": ["id", "seconds"]
            }),
        ),
    ]
}

fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    json!({ "name": name, "description": description, "inputSchema": input_schema })
}

/// Handle one JSON-RPC request. Returns `None` for notifications (no reply).
#[must_use]
pub fn handle(request: &Value) -> Option<Value> {
    let id = request.get("id").cloned();
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
    match method {
        "initialize" => Some(ok(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "sheen-mcp", "version": env!("CARGO_PKG_VERSION") }
            }),
        )),
        "tools/list" => Some(ok(id, json!({ "tools": tool_catalog() }))),
        "tools/call" => Some(call_tool(
            id,
            request.get("params").cloned().unwrap_or(Value::Null),
        )),
        other if other.starts_with("notifications/") || other == "initialized" => None,
        other => Some(err(id, -32601, format!("method not found: {other}"))),
    }
}

fn call_tool(id: Option<Value>, params: Value) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    match dispatch(name, &args) {
        Ok((exit_ok, stdout)) => {
            let text = if stdout.trim().is_empty() {
                json!({ "ok": exit_ok }).to_string()
            } else {
                stdout
            };
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{ "type": "text", "text": text }],
                    "isError": !exit_ok
                }
            })
        }
        Err(message) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{
                    "type": "text",
                    "text": json!({ "ok": false, "error": { "code": "mcp_error", "message": message } }).to_string()
                }],
                "isError": true
            }
        }),
    }
}

/// Translate a tool call into `sheen` argv (without `--json`, added at the end).
fn dispatch(name: &str, args: &Value) -> Result<(bool, String), String> {
    let mut argv: Vec<String> = match name {
        "sheen_list_effects" => vec!["list".into()],
        "sheen_create_effect" => vec!["new".into(), required(args, "id")?],
        "sheen_check_effect" => vec!["check".into(), required(args, "id")?],
        "sheen_plan_effect" => vec!["plan".into(), required(args, "id")?],
        "sheen_preview_effect" => {
            let mut argv = vec!["preview".into(), required(args, "id")?];
            push_opt(&mut argv, args, "--out", "out");
            push_opt(&mut argv, args, "--size", "size");
            push_num(&mut argv, args, "--time", "time");
            push_num(&mut argv, args, "--frames", "frames");
            push_opt(&mut argv, args, "--desktop", "desktop");
            push_opt(&mut argv, args, "--cursor", "cursor");
            push_num(&mut argv, args, "--every", "every");
            push_opt(&mut argv, args, "--compare-with", "compare_with");
            if args.get("click").and_then(Value::as_bool).unwrap_or(false) {
                argv.push("--click".into());
            }
            if args
                .get("compare")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                argv.push("--compare".into());
            }
            argv
        }
        "sheen_run_effect" => {
            let mut argv = vec!["run".into(), required(args, "id")?];
            push_opt(&mut argv, args, "--size", "size");
            push_opt(&mut argv, args, "--desktop", "desktop");
            let seconds = args.get("seconds").and_then(Value::as_f64).ok_or(
                "sheen_run_effect requires a finite `seconds` (an open-ended run would block the host)",
            )?;
            argv.push("--seconds".into());
            argv.push(seconds.to_string());
            push_opt(&mut argv, args, "--dump", "dump");
            argv
        }
        other => return Err(format!("unknown tool: {other}")),
    };
    argv.push("--json".into());
    run_sheen(&argv)
}

fn required(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing required argument `{key}`"))
}

fn push_opt(argv: &mut Vec<String>, args: &Value, flag: &str, key: &str) {
    if let Some(value) = args.get(key).and_then(Value::as_str) {
        argv.push(flag.to_owned());
        argv.push(value.to_owned());
    }
}

fn push_num(argv: &mut Vec<String>, args: &Value, flag: &str, key: &str) {
    if let Some(value) = args.get(key).and_then(Value::as_f64) {
        argv.push(flag.to_owned());
        argv.push(value.to_string());
    }
}

/// Run `sheen` with `argv`, capturing stdout. `Ok((success, stdout))` on a normal
/// exit (any code); `Err` only when the binary cannot be launched at all.
fn run_sheen(argv: &[String]) -> Result<(bool, String), String> {
    let binary = sheen_binary();
    let output = Command::new(&binary).args(argv).output().map_err(|err| {
        format!(
            "cannot run `{}` (set SHEEN_BIN to the sheen binary): {err}",
            binary.display()
        )
    })?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    Ok((output.status.success(), stdout))
}

/// Locate the `sheen` binary: `SHEEN_BIN`, then a sibling of this executable, then
/// `sheen` on PATH.
fn sheen_binary() -> PathBuf {
    if let Ok(path) = std::env::var("SHEEN_BIN") {
        return PathBuf::from(path);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for name in ["sheen.exe", "sheen"] {
            let candidate = dir.join(name);
            if candidate.exists() {
                return candidate;
            }
        }
    }
    PathBuf::from("sheen")
}

fn ok(id: Option<Value>, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn err(id: Option<Value>, code: i32, message: String) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_list_has_the_six_tools() {
        let response = handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
            .expect("tools/list replies");
        let tools = response["result"]["tools"].as_array().expect("a tool list");
        assert_eq!(tools.len(), 6);
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        for expected in [
            "sheen_list_effects",
            "sheen_create_effect",
            "sheen_check_effect",
            "sheen_plan_effect",
            "sheen_preview_effect",
            "sheen_run_effect",
        ] {
            assert!(names.contains(&expected), "missing {expected}");
        }
    }

    #[test]
    fn initialize_reports_the_protocol_version() {
        let response = handle(&json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize" }))
            .expect("initialize replies");
        assert_eq!(response["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert!(response["result"]["capabilities"]["tools"].is_object());
    }

    #[test]
    fn unknown_tool_is_a_structured_error() {
        let response = handle(&json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "nope", "arguments": {} }
        }))
        .expect("tools/call replies");
        assert_eq!(response["result"]["isError"], true);
    }

    #[test]
    fn a_notification_gets_no_reply() {
        assert!(
            handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none()
        );
    }

    #[test]
    fn run_requires_seconds_so_it_cannot_block_the_host() {
        let schema = tool_catalog()
            .into_iter()
            .find(|tool| tool["name"] == "sheen_run_effect")
            .expect("run tool");
        let required = schema["inputSchema"]["required"]
            .as_array()
            .expect("required list");
        assert!(required.iter().any(|value| value == "seconds"));
        let err = dispatch("sheen_run_effect", &json!({ "id": "rain" })).unwrap_err();
        assert!(err.contains("seconds"), "{err}");
    }
}
