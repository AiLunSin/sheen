//! Sheen Studio desktop app (Tauri 2).
//!
//! The UI is React + Vite (`ui/dist`). Every action is a Tauri command that
//! shells out to the `sheen` CLI with `--json` and returns its payload, so the
//! desktop app and the CLI share one contract. There is no local HTTP server
//! and no token.
//!
//! LLM settings: the API key lives in the Windows Credential Manager; the base
//! URL and model live in `%APPDATA%\Sheen Studio\config.json`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::Command;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod credentials;

const PREVIEW_PNG: &str = "sheen-studio-preview.png";
const DEFAULT_LLM_BASE: &str = "https://api.openai.com/v1";
const DEFAULT_LLM_MODEL: &str = "gpt-4o-mini";

fn log_line(message: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("sheen-studio.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{message}");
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

fn call(args: &[String]) -> (i32, String) {
    log_line(&format!("sheen {}", args.join(" ")));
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

fn payload(code: i32, stdout: String) -> Value {
    if stdout.trim().is_empty() {
        return json!({"ok": code == 0});
    }
    serde_json::from_str(&stdout).unwrap_or_else(|_| json!({"ok": code == 0, "raw": stdout}))
}

fn push_arg(args: &mut Vec<String>, flag: &str, value: Option<String>) {
    if let Some(value) = value {
        args.push(flag.to_owned());
        args.push(value);
    }
}

fn push_params(args: &mut Vec<String>, params: Option<Value>) {
    if let Some(object) = params.and_then(|value| value.as_object().cloned()) {
        for (key, value) in object {
            args.push("--param".to_owned());
            args.push(format!("{key}={}", param_text(&value)));
        }
    }
}

/// A color (or any multi-value) param arrives as a JSON array; join with commas
/// so the CLI sees `r,g,b,a`.
fn param_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join(","),
        other => other.to_string(),
    }
}

fn number_arg(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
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

fn preview_png_path() -> PathBuf {
    std::env::temp_dir().join(PREVIEW_PNG)
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredSettings {
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Serialize)]
struct LlmSettingsView {
    base_url: String,
    model: String,
    has_key: bool,
}

fn config_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
        .join("Sheen Studio")
        .join("config.json")
}

fn load_settings() -> StoredSettings {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_settings(settings: &StoredSettings) -> Result<(), String> {
    let path = config_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    }
    let text = serde_json::to_string_pretty(settings).map_err(|err| err.to_string())?;
    std::fs::write(path, text).map_err(|err| err.to_string())
}

fn llm_key() -> Option<String> {
    credentials::read()
        .ok()
        .flatten()
        .filter(|key| !key.trim().is_empty())
}

fn current_llm_config() -> Option<sheen_service::LlmConfig> {
    let api_key = llm_key()?;
    let stored = load_settings();
    Some(sheen_service::LlmConfig {
        api_key,
        base_url: stored
            .base_url
            .unwrap_or_else(|| DEFAULT_LLM_BASE.to_owned()),
        model: stored.model.unwrap_or_else(|| DEFAULT_LLM_MODEL.to_owned()),
        timeout_secs: 60,
    })
}

fn llm_settings_view() -> LlmSettingsView {
    let stored = load_settings();
    LlmSettingsView {
        base_url: stored
            .base_url
            .unwrap_or_else(|| DEFAULT_LLM_BASE.to_owned()),
        model: stored.model.unwrap_or_else(|| DEFAULT_LLM_MODEL.to_owned()),
        has_key: llm_key().is_some(),
    }
}

#[tauri::command]
fn list_effects() -> Value {
    let (code, stdout) = call(&["list".to_owned(), "--json".to_owned()]);
    payload(code, stdout)
}

#[tauri::command]
fn plan_effect(id: String) -> Value {
    let (code, stdout) = call(&["plan".to_owned(), id, "--json".to_owned()]);
    payload(code, stdout)
}

#[tauri::command]
fn check_effect(id: String) -> Value {
    let (code, stdout) = call(&["check".to_owned(), id, "--json".to_owned()]);
    payload(code, stdout)
}

#[tauri::command]
async fn preview_effect(
    id: String,
    params: Option<Value>,
    size: Option<String>,
    desktop: Option<String>,
    time: Option<f64>,
    frames: Option<f64>,
    click: Option<bool>,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut args = vec!["preview".to_owned(), id];
        push_arg(&mut args, "--size", size);
        push_arg(&mut args, "--desktop", desktop);
        if let Some(time) = time {
            push_arg(&mut args, "--time", Some(number_arg(time)));
        }
        if let Some(frames) = frames {
            push_arg(&mut args, "--frames", Some(number_arg(frames)));
        }
        push_params(&mut args, params);
        if click.unwrap_or(false) {
            args.push("--click".to_owned());
        }
        let png = preview_png_path();
        args.push("-o".to_owned());
        args.push(png.to_string_lossy().into_owned());
        args.push("--json".to_owned());
        let (code, stdout) = call(&args);
        Ok(payload(code, stdout))
    })
    .await
    .map_err(|err| err.to_string())?
}

#[tauri::command]
async fn run_effect(
    id: String,
    seconds: Option<f64>,
    placement: Option<String>,
    params: Option<Value>,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut args = vec!["run".to_owned(), id];
        if let Some(seconds) = seconds {
            push_arg(&mut args, "--seconds", Some(number_arg(seconds)));
        }
        push_arg(&mut args, "--placement", placement);
        push_params(&mut args, params);
        args.push("--json".to_owned());
        let (code, stdout) = call(&args);
        Ok(payload(code, stdout))
    })
    .await
    .map_err(|err| err.to_string())?
}

/// Update declared parameter defaults and write the manifest back, rolling back
/// if `sheen check` then fails, so a bad save never sticks.
#[tauri::command]
fn save_effect(id: String, params: Value) -> Value {
    let dir = pack_dir(&id);
    let manifest_path = dir.join("manifest.json");
    let original = match std::fs::read_to_string(&manifest_path) {
        Ok(text) => text,
        Err(err) => {
            return json!({"ok": false, "error": {"code": "pack_missing", "message": format!("cannot read manifest for `{id}`: {err}")}});
        }
    };
    let mut manifest: Value = match serde_json::from_str(&original) {
        Ok(value) => value,
        Err(err) => {
            return json!({"ok": false, "error": {"code": "bad_manifest", "message": err.to_string()}});
        }
    };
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
        return json!({"ok": false, "error": {"code": "io_error", "message": err.to_string()}});
    }
    let (code, stdout) = call(&["check".to_owned(), id, "--json".to_owned()]);
    if code != 0 {
        let _ = std::fs::write(&manifest_path, original);
    }
    payload(code, stdout)
}

#[tauri::command]
async fn generate_effect(prompt: String, context_pack: Option<String>) -> Result<Value, String> {
    let config = current_llm_config();
    tauri::async_runtime::spawn_blocking(move || {
        let (_configured, _validated, value) =
            sheen_service::generate_json_with(&prompt, context_pack, config);
        value
    })
    .await
    .map_err(|err| err.to_string())
}

#[tauri::command]
fn frame_png() -> Result<String, String> {
    let bytes = std::fs::read(preview_png_path()).map_err(|err| err.to_string())?;
    Ok(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

#[tauri::command]
fn llm_settings() -> LlmSettingsView {
    llm_settings_view()
}

#[tauri::command]
fn save_llm_settings(
    base_url: String,
    model: String,
    api_key: Option<String>,
) -> Result<LlmSettingsView, String> {
    let mut stored = load_settings();
    stored.base_url = Some(base_url.trim().to_owned());
    stored.model = Some(model.trim().to_owned());
    save_settings(&stored)?;
    if let Some(key) = api_key {
        let key = key.trim();
        if !key.is_empty() {
            credentials::write(key)?;
        }
    }
    Ok(llm_settings_view())
}

#[tauri::command]
fn clear_llm_key() -> Result<LlmSettingsView, String> {
    credentials::delete()?;
    Ok(llm_settings_view())
}

#[tauri::command]
async fn test_llm_connection() -> Result<Value, String> {
    let Some(config) = current_llm_config() else {
        return Ok(json!({"ok": false, "error": "llm_unconfigured"}));
    };
    tauri::async_runtime::spawn_blocking(move || match sheen_service::test_llm(config) {
        Ok(reply) => json!({"ok": true, "reply": reply}),
        Err(code) => json!({"ok": false, "error": code}),
    })
    .await
    .map_err(|err| err.to_string())
}

fn main() {
    log_line("sheen-studio starting");
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            list_effects,
            plan_effect,
            check_effect,
            preview_effect,
            run_effect,
            save_effect,
            generate_effect,
            frame_png,
            llm_settings,
            save_llm_settings,
            clear_llm_key,
            test_llm_connection
        ])
        .run(tauri::generate_context!())
        .expect("run sheen-studio");
}
