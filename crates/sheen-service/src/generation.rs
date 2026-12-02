//! Generate an effect pack from a natural-language prompt.
//!
//! Flow: prompt -> model -> parse the two files -> validate with the CLI
//! (`check` and `preview`) -> return the diagnostics and retry, up to the
//! configured attempt limit. Only a pack that passes validation is reported
//! as `validated`; everything else is `failed` with its diagnostics.
//!
//! The model client and the validator are traits, so the retry and status
//! logic can be tested without a network or a GPU.

use std::path::PathBuf;
use std::process::Command;

/// How many generation attempts to make when `SHEEN_LLM_MAX_ATTEMPTS` is unset.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 3;

const SYSTEM_PROMPT: &str = "You generate Sheen effect packs. Reply with ONLY a JSON object \
of the form {\"manifest\": <manifest.json text>, \"shader\": <effect.wgsl text>}. \
The shader must define `fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32>` \
and return premultiplied color (rgb already multiplied by alpha). The manifest must have \
id, name, description, graph (additive|emissive|refractive|feedback) and a params array \
whose keys are exactly the extra fields of the shader's `Params` struct beyond resolution/time. \
No prose, no explanation, just the JSON.";

/// What the user asked for, plus an optional pack to start from. Only text: no
/// pixels, no screen content, ever leaves this process.
#[derive(Debug, Clone)]
pub struct GenerationRequest {
    pub prompt: String,
    pub context_pack: Option<String>,
}

/// The three states a generation can be in. `Generated` (produced but not yet
/// validated) is deliberately distinct from `Validated`.
#[allow(dead_code)] // full taxonomy; some states are only produced on specific paths/tests
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenStatus {
    Generated,
    Validated,
    Failed,
}

impl GenStatus {
    /// Stable name for JSON.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Generated => "generated",
            Self::Validated => "validated",
            Self::Failed => "failed",
        }
    }
}

/// The outcome of a generation attempt run.
#[derive(Debug, Clone)]
pub struct GenerationResult {
    pub status: GenStatus,
    pub attempts: u32,
    pub diagnostics: Vec<String>,
    pub manifest: Option<String>,
    pub shader: Option<String>,
}

/// A classified LLM failure. Kept distinct so a network/auth problem is never
/// reported as "the pack failed to generate".
#[allow(dead_code)] // the full taxonomy is part of the reported error codes
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmError {
    Unconfigured,
    Auth,
    RateLimited,
    Timeout,
    Network(String),
    Output(String),
}

impl LlmError {
    /// Stable code, in the same family as the rest of the CLI/HTTP errors.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unconfigured => "llm_unconfigured",
            Self::Auth => "llm_auth",
            Self::RateLimited => "llm_rate_limited",
            Self::Timeout => "llm_timeout",
            Self::Network(_) => "llm_network",
            Self::Output(_) => "llm_output_invalid",
        }
    }
}

/// The one thing the generator needs from an LLM.
pub trait LlmClient {
    fn complete(&self, system: &str, user: &str) -> Result<String, LlmError>;
}

/// Validate a candidate pack. The real one shells out to `sheen check` + `sheen
/// preview`; tests use a mock.
pub trait Validator {
    fn validate(&self, manifest: &str, shader: &str) -> Result<(), String>;
}

/// Read the retry budget from `SHEEN_LLM_MAX_ATTEMPTS`, defaulting to 3.
#[must_use]
pub fn max_attempts_from_env() -> u32 {
    std::env::var("SHEEN_LLM_MAX_ATTEMPTS")
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|n| *n >= 1)
        .unwrap_or(DEFAULT_MAX_ATTEMPTS)
}

fn user_prompt(request: &GenerationRequest, previous_error: Option<&str>) -> String {
    let mut prompt = String::new();
    prompt.push_str("Request: ");
    prompt.push_str(&request.prompt);
    prompt.push('\n');
    if let Some(context) = &request.context_pack {
        prompt.push_str("Start from this pack:\n");
        prompt.push_str(context);
        prompt.push('\n');
    }
    if let Some(error) = previous_error {
        prompt.push_str("Your previous attempt failed validation: ");
        prompt.push_str(error);
        prompt.push_str("\nFix it and return valid JSON only.\n");
    }
    prompt
}

fn strip_fence(text: &str) -> &str {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("```json") {
        return rest.trim_end_matches("```").trim();
    }
    if let Some(rest) = trimmed.strip_prefix("```") {
        return rest.trim_end_matches("```").trim();
    }
    trimmed
}

/// Pull the two files out of the model's reply.
fn parse_candidate(content: &str) -> Result<(String, String), String> {
    let value: serde_json::Value = serde_json::from_str(strip_fence(content))
        .map_err(|err| format!("model did not return JSON: {err}"))?;
    let manifest = value.get("manifest").ok_or("missing `manifest`")?;
    let shader = value
        .get("shader")
        .ok_or("missing `shader`")?
        .as_str()
        .ok_or("`shader` must be a string")?;
    let manifest_text = match manifest {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    Ok((manifest_text, shader.to_owned()))
}

/// Run the generate → parse → validate → retry loop. Returns `Validated` only
/// when validation passed; otherwise `Failed` with every attempt's diagnostic.
pub fn generate(
    client: &dyn LlmClient,
    validator: &dyn Validator,
    request: &GenerationRequest,
    max_attempts: u32,
) -> GenerationResult {
    let max = max_attempts.max(1);
    let mut diagnostics = Vec::new();
    let mut previous_error: Option<String> = None;
    let mut made = 0;

    for attempt in 1..=max {
        made = attempt;
        let user = user_prompt(request, previous_error.as_deref());
        match client.complete(SYSTEM_PROMPT, &user) {
            Ok(content) => match parse_candidate(&content) {
                Ok((manifest, shader)) => match validator.validate(&manifest, &shader) {
                    Ok(()) => {
                        return GenerationResult {
                            status: GenStatus::Validated,
                            attempts: attempt,
                            diagnostics,
                            manifest: Some(manifest),
                            shader: Some(shader),
                        };
                    }
                    Err(err) => {
                        diagnostics.push(format!("attempt {attempt}: validation failed: {err}"));
                        previous_error = Some(err);
                    }
                },
                Err(err) => {
                    diagnostics.push(format!("attempt {attempt}: {err}"));
                    previous_error = Some(err);
                }
            },
            Err(err) => {
                diagnostics.push(format!("attempt {attempt}: {}", err.code()));
                // Missing key or bad credentials will not fix themselves.
                if matches!(err, LlmError::Unconfigured | LlmError::Auth) {
                    break;
                }
                previous_error = Some(err.code().to_owned());
            }
        }
    }

    GenerationResult {
        status: GenStatus::Failed,
        attempts: made,
        diagnostics,
        manifest: None,
        shader: None,
    }
}

/// OpenAI-compatible chat-completions client, configured from `LLM_*` env vars.
pub struct OpenAiClient {
    key: String,
    base: String,
    model: String,
    timeout: std::time::Duration,
}

/// LLM connection settings, either from the environment or the desktop app's
/// saved configuration.
#[derive(Debug, Clone)]
pub struct LlmConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub timeout_secs: u64,
}

impl LlmConfig {
    /// Read `LLM_API_KEY` / `LLM_BASE_URL` / `LLM_MODEL` from the environment.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let api_key = std::env::var("LLM_API_KEY")
            .ok()
            .filter(|key| !key.trim().is_empty())?;
        Some(Self {
            api_key,
            base_url: std::env::var("LLM_BASE_URL")
                .unwrap_or_else(|_| "https://api.openai.com/v1".to_owned()),
            model: std::env::var("LLM_MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_owned()),
            timeout_secs: std::env::var("SHEEN_LLM_TIMEOUT")
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .unwrap_or(60),
        })
    }
}

impl OpenAiClient {
    /// Build from an explicit config, or `None` when the key is empty.
    #[must_use]
    pub fn from_config(config: &LlmConfig) -> Option<Self> {
        let key = config.api_key.trim();
        if key.is_empty() {
            return None;
        }
        let base = config.base_url.trim();
        let base = if base.is_empty() {
            "https://api.openai.com/v1"
        } else {
            base
        };
        let model = config.model.trim();
        let model = if model.is_empty() {
            "gpt-4o-mini"
        } else {
            model
        };
        Some(Self {
            key: key.to_owned(),
            base: base.to_owned(),
            model: model.to_owned(),
            timeout: std::time::Duration::from_secs(config.timeout_secs.max(1)),
        })
    }

    /// Build from the environment, or `None` when no key is configured.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        Self::from_config(&LlmConfig::from_env()?)
    }
}

impl LlmClient for OpenAiClient {
    fn complete(&self, system: &str, user: &str) -> Result<String, LlmError> {
        let url = format!("{}/chat/completions", self.base.trim_end_matches('/'));
        let body = serde_json::json!({
            "model": self.model,
            "temperature": 0.7,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user }
            ]
        });
        let agent = ureq::AgentBuilder::new().timeout(self.timeout).build();
        let response = agent
            .post(&url)
            .set("Authorization", &format!("Bearer {}", self.key))
            .set("Content-Type", "application/json")
            .send_string(&body.to_string());
        match response {
            Ok(resp) => {
                let text = resp
                    .into_string()
                    .map_err(|err| LlmError::Output(err.to_string()))?;
                let value: serde_json::Value =
                    serde_json::from_str(&text).map_err(|err| LlmError::Output(err.to_string()))?;
                value
                    .get("choices")
                    .and_then(|choices| choices.get(0))
                    .and_then(|choice| choice.get("message"))
                    .and_then(|message| message.get("content"))
                    .and_then(|content| content.as_str())
                    .map(str::to_owned)
                    .ok_or_else(|| LlmError::Output("no choices[0].message.content".to_owned()))
            }
            Err(ureq::Error::Status(401, _)) => Err(LlmError::Auth),
            Err(ureq::Error::Status(429, _)) => Err(LlmError::RateLimited),
            Err(ureq::Error::Status(code, _)) => Err(LlmError::Network(format!("http {code}"))),
            Err(ureq::Error::Transport(transport)) => {
                if transport.to_string().to_lowercase().contains("timed out") {
                    Err(LlmError::Timeout)
                } else {
                    Err(LlmError::Network(transport.to_string()))
                }
            }
        }
    }
}

/// The real validator: writes the two files to a temp dir and runs `sheen check`
/// then `sheen preview`. Both must pass before a result counts as validated.
pub struct RealValidator {
    sheen: PathBuf,
}

impl RealValidator {
    /// Bind to the `sheen` binary (sibling of this executable, or `SHEEN_BIN`).
    #[must_use]
    pub fn new() -> Self {
        Self { sheen: sheen_bin() }
    }

    fn run(&self, args: &[&str]) -> Result<(), String> {
        let output = Command::new(&self.sheen)
            .args(args)
            .output()
            .map_err(|err| format!("cannot run sheen: {err}"))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        }
    }
}

impl Default for RealValidator {
    fn default() -> Self {
        Self::new()
    }
}

impl Validator for RealValidator {
    fn validate(&self, manifest: &str, shader: &str) -> Result<(), String> {
        let dir =
            std::env::temp_dir().join(format!("sheen-gen-{}-{}", std::process::id(), now_nanos()));
        std::fs::create_dir_all(&dir).map_err(|err| format!("cannot stage candidate: {err}"))?;
        std::fs::write(dir.join("manifest.json"), manifest).map_err(|err| err.to_string())?;
        std::fs::write(dir.join("effect.wgsl"), shader).map_err(|err| err.to_string())?;
        let result = self
            .run(&["check", &path_str(&dir), "--json"])
            .and_then(|()| {
                self.run(&[
                    "preview",
                    &path_str(&dir),
                    "-o",
                    &path_str(&dir.join("preview.png")),
                    "--json",
                ])
            });
        let _ = std::fs::remove_dir_all(&dir);
        result
    }
}

fn path_str(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

fn now_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct MockClient {
        responses: Vec<Result<String, LlmError>>,
        calls: Cell<usize>,
    }

    impl LlmClient for MockClient {
        fn complete(&self, _system: &str, _user: &str) -> Result<String, LlmError> {
            let index = self.calls.get();
            self.calls.set(index + 1);
            self.responses
                .get(index)
                .cloned()
                .unwrap_or_else(|| Err(LlmError::Network("exhausted".into())))
        }
    }

    struct MockValidator {
        fail_times: Cell<u32>,
    }

    impl Validator for MockValidator {
        fn validate(&self, _manifest: &str, _shader: &str) -> Result<(), String> {
            let remaining = self.fail_times.get();
            if remaining > 0 {
                self.fail_times.set(remaining - 1);
                Err("bad WGSL".into())
            } else {
                Ok(())
            }
        }
    }

    fn request() -> GenerationRequest {
        GenerationRequest {
            prompt: "梦幻泡泡".into(),
            context_pack: None,
        }
    }

    const VALID: &str = r#"{"manifest":"{}","shader":"@fragment fn fs_main(){ }"}"#;

    fn client(responses: Vec<Result<String, LlmError>>) -> MockClient {
        MockClient {
            responses,
            calls: Cell::new(0),
        }
    }

    #[test]
    fn retries_then_fails_on_invalid_output() {
        let c = client(vec![
            Ok("not json".into()),
            Ok("still not".into()),
            Ok("nope".into()),
        ]);
        let v = MockValidator {
            fail_times: Cell::new(0),
        };
        let result = generate(&c, &v, &request(), 3);
        assert_eq!(result.status, GenStatus::Failed);
        assert_eq!(result.attempts, 3);
        assert_eq!(result.diagnostics.len(), 3);
        assert!(result.manifest.is_none());
    }

    #[test]
    fn first_valid_is_validated() {
        let c = client(vec![Ok(VALID.into())]);
        let v = MockValidator {
            fail_times: Cell::new(0),
        };
        let result = generate(&c, &v, &request(), 3);
        assert_eq!(result.status, GenStatus::Validated);
        assert_eq!(result.attempts, 1);
        assert!(result.manifest.is_some());
    }

    #[test]
    fn bad_wgsl_retries_to_n_then_fails() {
        let c = client(vec![Ok(VALID.into()), Ok(VALID.into()), Ok(VALID.into())]);
        let v = MockValidator {
            fail_times: Cell::new(99),
        };
        let result = generate(&c, &v, &request(), 3);
        assert_eq!(result.status, GenStatus::Failed);
        assert_eq!(result.attempts, 3);
    }

    #[test]
    fn generated_is_not_validated_on_failure() {
        let c = client(vec![Ok(VALID.into())]);
        let v = MockValidator {
            fail_times: Cell::new(1),
        };
        let result = generate(&c, &v, &request(), 1);
        assert_ne!(result.status, GenStatus::Validated);
        assert!(result.manifest.is_none());
    }

    #[test]
    fn auth_error_stops_early() {
        let c = client(vec![Err(LlmError::Auth)]);
        let v = MockValidator {
            fail_times: Cell::new(0),
        };
        let result = generate(&c, &v, &request(), 3);
        assert_eq!(result.status, GenStatus::Failed);
        assert_eq!(result.attempts, 1);
        assert_eq!(c.calls.get(), 1);
    }

    #[test]
    fn error_codes_are_distinct() {
        assert_eq!(LlmError::Unconfigured.code(), "llm_unconfigured");
        assert_eq!(LlmError::Auth.code(), "llm_auth");
        assert_eq!(LlmError::RateLimited.code(), "llm_rate_limited");
        assert_eq!(LlmError::Timeout.code(), "llm_timeout");
        assert_eq!(LlmError::Output("x".into()).code(), "llm_output_invalid");
    }
}
