//! Local HTTP server for the Sheen web UI.
//!
//! Every `/api/*` response is the output of `sheen <cmd> --json`, forwarded
//! unchanged, so the GUI and the CLI share one contract. Static assets come
//! from `sheen-gui`.
//!
//! The server binds `127.0.0.1` on a random port with a one-shot token. The
//! printed URL carries the token, which the browser sends as `X-Sheen-Token`
//! or `?token=`.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};
use tiny_http::{Header, Method, Response, Server};

mod generation;

fn main() {
    let bind = std::env::var("SHEEN_UI_BIND").unwrap_or_else(|_| "127.0.0.1:0".to_owned());
    let listener = TcpListener::bind(&bind).unwrap_or_else(|err| {
        eprintln!("cannot bind {bind}: {err}");
        std::process::exit(1);
    });
    let addr = listener.local_addr().expect("local addr");
    let token = std::env::var("SHEEN_UI_TOKEN").unwrap_or_else(|_| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{:x}{:x}", std::process::id(), nanos)
    });
    println!("sheen-service listening on http://{addr}/?token={token}");
    let server = Server::from_listener(listener, None).expect("tiny_http server");
    // One thread per request: `/api/run` blocks until the overlay stops, and a
    // single-threaded loop would freeze `/api/frame` behind it. The token is
    // cheap to clone and moves with its request.
    for request in server.incoming_requests() {
        let token = token.clone();
        std::thread::spawn(move || handle(request, &token));
    }
}

fn handle(mut request: tiny_http::Request, token: &str) {
    let method = request.method().clone();
    let url = request.url().to_owned();
    let (path, query) = url
        .split_once('?')
        .map_or((url.as_str(), ""), |(p, q)| (p, q));

    if method == Method::Get && matches!(path, "/" | "/index.html") {
        return respond(
            request,
            200,
            "text/html; charset=utf-8",
            sheen_gui::INDEX_HTML.as_bytes(),
        );
    }
    if method == Method::Get && path == "/app.js" {
        return respond(
            request,
            200,
            "text/javascript",
            sheen_gui::APP_JS.as_bytes(),
        );
    }
    if method == Method::Get && path == "/style.css" {
        return respond(request, 200, "text/css", sheen_gui::STYLE_CSS.as_bytes());
    }

    if path.starts_with("/api/") {
        let header_ok = request
            .headers()
            .iter()
            .any(|h| h.field.equiv("X-Sheen-Token") && h.value.as_str() == token);
        let query_ok = query
            .split('&')
            .any(|kv| kv.strip_prefix("token=") == Some(token));
        if !header_ok && !query_ok {
            return respond_json(
                request,
                401,
                json!({"ok": false, "error": {"code": "unauthorized", "message": "missing or wrong token", "hint": "open the URL printed by sheen-service (it carries the token)"}}),
            );
        }
    }

    let mut body = String::new();
    let _ = request.as_reader().read_to_string(&mut body);

    if method == Method::Get
        && let Some(id) = path.strip_prefix("/api/effects/")
    {
        return plan(request, id);
    }

    match (method, path) {
        (Method::Get, "/api/effects") => proxy(request, &["list", "--json"]),
        (Method::Get, "/api/schema") => proxy(request, &["schema", "--json"]),
        (Method::Post, "/api/preview") => preview(request, &body),
        (Method::Post, "/api/run") => run(request, &body),
        (Method::Post, "/api/generate") => generate_route(request, &body),
        (Method::Post, "/api/check") => check(request, &body),
        (Method::Post, "/api/save") => save(request, &body),
        (Method::Get, "/api/frame") => serve_frame(request),
        _ => respond_json(
            request,
            404,
            json!({"ok": false, "error": {"code": "not_found", "message": format!("no route {url}")}}),
        ),
    }
}

fn proxy(request: tiny_http::Request, args: &[&str]) {
    let argv: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let (code, stdout) = run_sheen(&argv);
    respond_sheen(request, code, stdout);
}

fn preview(request: tiny_http::Request, body: &str) {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let Some(id) = value.get("id").and_then(Value::as_str) else {
        return respond_json(
            request,
            400,
            json!({"ok": false, "error": {"code": "bad_request", "message": "missing id"}}),
        );
    };
    let mut args = vec!["preview".to_owned(), id.to_owned()];
    for (key, flag) in [
        ("size", "--size"),
        ("desktop", "--desktop"),
        ("cursor", "--cursor"),
        ("compare_with", "--compare-with"),
    ] {
        if let Some(s) = value.get(key).and_then(Value::as_str) {
            args.push(flag.to_owned());
            args.push(s.to_owned());
        }
    }
    for (key, flag) in [
        ("time", "--time"),
        ("frames", "--frames"),
        ("every", "--every"),
    ] {
        if let Some(n) = value.get(key).and_then(Value::as_f64) {
            args.push(flag.to_owned());
            args.push(number_arg(n));
        }
    }
    if let Some(params) = value.get("params").and_then(Value::as_object) {
        for (key, val) in params {
            args.push("--param".to_owned());
            args.push(format!("{key}={}", param_text(val)));
        }
    }
    if value.get("click").and_then(Value::as_bool).unwrap_or(false) {
        args.push("--click".to_owned());
    }
    if value
        .get("compare")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        args.push("--compare".to_owned());
    }
    let png = preview_png_path();
    args.push("-o".to_owned());
    args.push(png.to_string_lossy().into_owned());
    args.push("--json".to_owned());
    let (code, stdout) = run_sheen(&args);
    respond_sheen(request, code, stdout);
}

fn run(request: tiny_http::Request, body: &str) {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let Some(id) = value.get("id").and_then(Value::as_str) else {
        return respond_json(
            request,
            400,
            json!({"ok": false, "error": {"code": "bad_request", "message": "missing id"}}),
        );
    };
    let mut args = vec!["run".to_owned(), id.to_owned()];
    if let Some(n) = value.get("seconds").and_then(Value::as_f64) {
        args.push("--seconds".to_owned());
        args.push(number_arg(n));
    }
    for (key, flag) in [
        ("placement", "--placement"),
        ("size", "--size"),
        ("desktop", "--desktop"),
    ] {
        if let Some(s) = value.get(key).and_then(Value::as_str) {
            args.push(flag.to_owned());
            args.push(s.to_owned());
        }
    }
    // Cross-band regions: an array of "x,y,w,h[@band]" strings or
    // {"x":..,"y":..,"w":..,"h":..,"z":"below_windows"} objects, plus the
    // explicit multi-window acceptance flag.
    if value
        .get("multi_window")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        args.push("--multi-window".to_owned());
    }
    if let Some(regions) = value.get("regions").and_then(Value::as_array) {
        for region in regions {
            let spec = match region {
                Value::String(spec) => spec.clone(),
                Value::Object(object) => {
                    let number = |key: &str| object.get(key).and_then(Value::as_u64);
                    let (Some(x), Some(y), Some(w), Some(h)) =
                        (number("x"), number("y"), number("w"), number("h"))
                    else {
                        return respond_json(
                            request,
                            400,
                            json!({"ok": false, "error": {"code": "bad_request", "message": "each region needs x, y, w and h"}}),
                        );
                    };
                    let band = object
                        .get("z")
                        .or_else(|| object.get("band"))
                        .and_then(Value::as_str)
                        .map(|band| format!("@{band}"))
                        .unwrap_or_default();
                    format!("{x},{y},{w},{h}{band}")
                }
                _ => {
                    return respond_json(
                        request,
                        400,
                        json!({"ok": false, "error": {"code": "bad_request", "message": "regions must be strings or objects"}}),
                    );
                }
            };
            args.push("--region".to_owned());
            args.push(spec);
        }
    }
    if let Some(params) = value.get("params").and_then(Value::as_object) {
        for (key, val) in params {
            args.push("--param".to_owned());
            args.push(format!("{key}={}", param_text(val)));
        }
    }
    args.push("--json".to_owned());
    let (code, stdout) = run_sheen(&args);
    respond_sheen(request, code, stdout);
}

fn plan(request: tiny_http::Request, id: &str) {
    let (code, stdout) = run_sheen(&["plan".to_owned(), id.to_owned(), "--json".to_owned()]);
    respond_sheen(request, code, stdout);
}

fn check(request: tiny_http::Request, body: &str) {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let Some(id) = value.get("id").and_then(Value::as_str) else {
        return respond_json(
            request,
            400,
            json!({"ok": false, "error": {"code": "bad_request", "message": "missing id"}}),
        );
    };
    let (code, stdout) = run_sheen(&["check".to_owned(), id.to_owned(), "--json".to_owned()]);
    respond_sheen(request, code, stdout);
}

/// Update declared parameter defaults and write the manifest back, rolling back
/// if `sheen check` then fails, so a bad save never sticks.
fn save(request: tiny_http::Request, body: &str) {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let Some(id) = value.get("id").and_then(Value::as_str) else {
        return respond_json(
            request,
            400,
            json!({"ok": false, "error": {"code": "bad_request", "message": "missing id"}}),
        );
    };
    let dir = pack_dir(id);
    let manifest_path = dir.join("manifest.json");
    let original = match std::fs::read_to_string(&manifest_path) {
        Ok(text) => text,
        Err(err) => {
            return respond_json(
                request,
                400,
                json!({"ok": false, "error": {"code": "pack_missing", "message": format!("cannot read manifest for `{id}`: {err}")}}),
            );
        }
    };
    let mut manifest: Value = match serde_json::from_str(&original) {
        Ok(value) => value,
        Err(err) => {
            return respond_json(
                request,
                400,
                json!({"ok": false, "error": {"code": "bad_manifest", "message": err.to_string()}}),
            );
        }
    };
    let params = value.get("params").cloned().unwrap_or_else(|| json!({}));
    if let Some(entries) = manifest.get_mut("params").and_then(Value::as_array_mut) {
        for entry in entries.iter_mut() {
            let Some(key) = entry.get("key").and_then(Value::as_str) else {
                continue;
            };
            if let Some(new_default) = params.get(key) {
                entry["default"] = new_default.clone();
            }
        }
    }
    let serialized = serde_json::to_string_pretty(&manifest).unwrap_or_else(|_| original.clone());
    if let Err(err) = std::fs::write(&manifest_path, &serialized) {
        return respond_json(
            request,
            500,
            json!({"ok": false, "error": {"code": "io_error", "message": err.to_string()}}),
        );
    }
    let (code, stdout) = run_sheen(&["check".to_owned(), id.to_owned(), "--json".to_owned()]);
    if code != 0 {
        let _ = std::fs::write(&manifest_path, original);
    }
    respond_sheen(request, code, stdout);
}

fn generate_route(request: tiny_http::Request, body: &str) {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let Some(prompt) = value.get("prompt").and_then(Value::as_str) else {
        return respond_json(
            request,
            400,
            json!({"ok": false, "error": {"code": "bad_request", "message": "missing prompt"}}),
        );
    };
    let Some(client) = generation::OpenAiClient::from_env() else {
        return respond_json(
            request,
            200,
            json!({
                "ok": false,
                "status": "failed",
                "generated": false,
                "validated": false,
                "error": {
                    "code": "llm_unconfigured",
                    "message": "no LLM configured",
                    "hint": "set LLM_API_KEY / LLM_BASE_URL / LLM_MODEL; the manual editor and CLI remain available"
                },
                "gaps": [{"id": "llm", "summary": "no LLM configured"}]
            }),
        );
    };
    let generation_request = generation::GenerationRequest {
        prompt: prompt.to_owned(),
        context_pack: value
            .get("context_pack")
            .and_then(Value::as_str)
            .map(str::to_owned),
    };
    let validator = generation::RealValidator::new();
    let result = generation::generate(
        &client,
        &validator,
        &generation_request,
        generation::max_attempts_from_env(),
    );
    let validated = result.status == generation::GenStatus::Validated;
    respond_json(
        request,
        if validated { 200 } else { 422 },
        json!({
            "ok": validated,
            "status": result.status.name(),
            "generated": result.manifest.is_some(),
            "validated": validated,
            "attempts": result.attempts,
            "diagnostics": result.diagnostics,
            "manifest": result.manifest,
            "shader": result.shader
        }),
    );
}

fn pack_dir(id: &str) -> PathBuf {
    let path = std::path::Path::new(id);
    if path.is_dir() {
        return path.to_path_buf();
    }
    std::env::current_dir()
        .unwrap_or_default()
        .join("packs")
        .join(id)
}

fn serve_frame(request: tiny_http::Request) {
    match std::fs::read(preview_png_path()) {
        Ok(bytes) => respond(request, 200, "image/png", &bytes),
        Err(_) => respond_json(
            request,
            404,
            json!({"ok": false, "error": {"code": "no_frame", "message": "no preview rendered yet"}}),
        ),
    }
}

fn number_arg(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

/// Render a JSON param value as the string `--param key=value` expects.
///
/// A color (or any multi-value) param arrives as a JSON array; join with commas
/// so the CLI's parser sees `r,g,b,a`. `Value::to_string()` would emit `[...]`,
/// which `parse_color` rejects — that broke previewing the `spectrum` pack from
/// the web UI.
fn param_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join(","),
        other => other.to_string(),
    }
}

fn preview_png_path() -> PathBuf {
    std::env::temp_dir().join("sheen-service-preview.png")
}

fn run_sheen(args: &[String]) -> (i32, String) {
    match Command::new(sheen_bin()).args(args).output() {
        Ok(output) => (
            output.status.code().unwrap_or(1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        ),
        Err(err) => (
            1,
            json!({"ok": false, "error": {"code": "sheen_launch_failed", "message": err.to_string()}})
                .to_string(),
        ),
    }
}

fn sheen_bin() -> PathBuf {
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

fn status_for(code: i32) -> u16 {
    match code {
        0 => 200,
        1 => 400,
        2 => 422,
        3 => 501,
        4 => 502,
        _ => 500,
    }
}

fn respond_sheen(request: tiny_http::Request, code: i32, stdout: String) {
    let body = if stdout.trim().is_empty() {
        json!({ "ok": code == 0 }).to_string()
    } else {
        stdout
    };
    respond(
        request,
        status_for(code),
        "application/json",
        body.as_bytes(),
    );
}

fn respond_json(request: tiny_http::Request, status: u16, value: Value) {
    respond(
        request,
        status,
        "application/json",
        value.to_string().as_bytes(),
    );
}

fn respond(request: tiny_http::Request, status: u16, content_type: &str, bytes: &[u8]) {
    let header = Header::from_bytes("Content-Type", content_type).expect("valid header");
    let response = Response::from_data(bytes.to_vec())
        .with_status_code(status)
        .with_header(header);
    let _ = request.respond(response);
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_array_param_joins_with_commas() {
        // The web UI sends a color as a JSON array; the CLI wants r,g,b,a.
        assert_eq!(
            param_text(&json!([0.25, 0.6, 1.0, 1.0])),
            "0.25,0.6,1.0,1.0"
        );
    }

    #[test]
    fn scalar_and_string_params_pass_through() {
        assert_eq!(param_text(&json!(5)), "5");
        assert_eq!(param_text(&json!(true)), "true");
        assert_eq!(param_text(&json!("bars")), "bars");
    }
}
