// Where an answer comes from: Claude Code on this computer, or one of the learner's own API
// accounts. Providers and models follow OmniRouter's catalog (src/omni/data/models.yaml):
// one key per provider, a model list per provider, one call shape per provider.
use crate::{oauth, store};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(PartialEq)]
pub enum Kind {
    Cli,   // Claude Code on this computer
    OAuth, // a subscription the learner signs into (ported from 9Router)
    Key,   // an API key
}

pub struct Provider {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: Kind,
    pub models: &'static [(&'static str, &'static str)],
}

pub const CLAUDE_CODE: &str = "claude_code";

// shortcut: models are fixed here; re-copy from 9Router's registry (subscriptions) and
// OmniRouter's catalog (API keys) when they change.
pub const PROVIDERS: &[Provider] = &[
    Provider { id: CLAUDE_CODE, name: "Claude Code", kind: Kind::Cli, models: &[("default", "Claude Code")] },
    Provider { id: oauth::CLAUDE, name: "Claude Pro/Max", kind: Kind::OAuth, models: &[
        ("claude-sonnet-5-5", "Claude Sonnet 5.5"), ("claude-opus-5-5", "Claude Opus 5.5"), ("claude-haiku-5-5", "Claude Haiku 5.5")] },
    Provider { id: oauth::CHATGPT, name: "ChatGPT", kind: Kind::OAuth, models: &[
        ("gpt-5.6-sol", "GPT 5.6 Sol"), ("gpt-5.6-terra", "GPT 5.6 Terra"), ("gpt-5.6-luna", "GPT 5.6 Luna")] },
    Provider { id: oauth::GEMINI, name: "Gemini (Google account)", kind: Kind::OAuth, models: &[
        ("gemini-2.5-pro", "Gemini 2.5 Pro"), ("gemini-2.5-flash", "Gemini 2.5 Flash"), ("gemini-3.1-pro-preview", "Gemini 3.1 Pro Preview")] },
    Provider { id: "anthropic", name: "Claude API", kind: Kind::Key, models: &[
        ("claude-sonnet-5-5", "Claude Sonnet 5.5"), ("claude-opus-5-5", "Claude Opus 5.5"), ("claude-haiku-5-5", "Claude Haiku 5.5")] },
    Provider { id: "openai", name: "OpenAI", kind: Kind::Key, models: &[("gpt-6.1-sol", "GPT-6.1 Sol"), ("gpt-6-luna", "GPT-6 Luna")] },
    Provider { id: "google", name: "Google Gemini", kind: Kind::Key, models: &[("gemini-4-argon", "Gemini 4 Argon"), ("gemini-3.8-flash", "Gemini 3.8 Flash")] },
    Provider { id: "together_ai", name: "Together AI", kind: Kind::Key, models: &[("Qwen/Qwen3-235B-A22B-Instruct-2507-tput", "Qwen3 235B")] },
];

/// A failure the panel can act on. `code` picks the panel's message; `message` is the detail.
#[derive(Debug)]
pub struct Fail {
    pub code: &'static str,
    pub message: String,
}

pub fn fail(code: &'static str, message: impl Into<String>) -> Fail {
    Fail { code, message: message.into() }
}

pub fn provider(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

pub fn claude_path() -> Option<String> {
    let path = store::read_json("config.json").get("claude")?.as_str()?.to_string();
    std::path::Path::new(&path).is_file().then_some(path)
}

/// Every provider with whether it is usable now; keys appear only as a masked hint.
pub fn providers_status() -> Value {
    let accounts = store::read_json("accounts.json");
    let list: Vec<Value> = PROVIDERS.iter().map(|p| {
        let key = accounts.get(p.id).and_then(|a| a["key"].as_str());
        let signed_in = accounts.get(p.id).and_then(|a| a["oauth"].as_object());
        let connected = match p.kind { Kind::Cli => claude_path().is_some(), Kind::OAuth => signed_in.is_some(), Kind::Key => key.is_some() };
        let hint = match p.kind {
            Kind::OAuth => signed_in.and_then(|a| a.get("label")).and_then(Value::as_str).map(String::from),
            _ => key.map(store::hint),
        };
        json!({
            "id": p.id, "name": p.name, "connected": connected,
            "kind": match p.kind { Kind::Cli => "cli", Kind::OAuth => "oauth", Kind::Key => "key" },
            "ready": oauth::ready(p.id),
            "hint": hint,
            "models": p.models.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
        })
    }).collect();
    Value::Array(list)
}

/// One model call. `system` is the instruction, `prompt` the learner's request as JSON text.
pub fn complete(provider_id: &str, model: &str, system: &str, prompt: &str, max_tokens: u32, timeout: u64) -> Result<String, Fail> {
    let p = provider(provider_id).ok_or_else(|| fail("bad_request", "Unknown account."))?;
    if !p.models.iter().any(|(id, _)| *id == model) {
        return Err(fail("model", format!("{} has no model called {model}.", p.name)));
    }
    if p.kind == Kind::Cli {
        return run_claude(system, prompt, timeout);
    }
    if p.kind == Kind::OAuth {
        return oauth::complete(p, model, system, prompt, max_tokens, timeout);
    }
    let key = store::key_for(p.id).ok_or_else(|| fail("no_account", format!("{} isn't connected.", p.name)))?;
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(timeout)).build();
    let reply = match p.id {
        "anthropic" => send(p, agent.post("https://api.anthropic.com/v1/messages")
            .set("x-api-key", &key).set("anthropic-version", "2023-06-01"),
            json!({"model": model, "max_tokens": max_tokens, "system": system,
                   "messages": [{"role": "user", "content": prompt}]}))?,
        "google" => send(p, agent.post(&format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"))
            .set("x-goog-api-key", &key),
            json!({"systemInstruction": {"parts": [{"text": system}]},
                   "contents": [{"role": "user", "parts": [{"text": prompt}]}],
                   "generationConfig": {"maxOutputTokens": max_tokens}}))?,
        _ => send(p, agent.post(&format!("{}/chat/completions", openai_base(p.id)))
            .set("Authorization", &format!("Bearer {key}")),
            json!({"model": model, "max_tokens": max_tokens,
                   "messages": [{"role": "system", "content": system}, {"role": "user", "content": prompt}]}))?,
    };
    let text = match p.id {
        "anthropic" => reply["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect::<String>(),
        "google" => reply["candidates"][0]["content"]["parts"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect(),
        _ => reply["choices"][0]["message"]["content"].as_str().unwrap_or("").to_string(),
    };
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err(fail("provider", format!("{} returned an empty answer.", p.name)));
    }
    Ok(text)
}

/// Checks a key with the provider's free model-list call before it is saved.
pub fn check_key(provider_id: &str, key: &str) -> Result<(), Fail> {
    let p = provider(provider_id).filter(|p| p.kind == Kind::Key).ok_or_else(|| fail("bad_request", "Unknown account."))?;
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(20)).build();
    let request = match p.id {
        "anthropic" => agent.get("https://api.anthropic.com/v1/models").set("x-api-key", key).set("anthropic-version", "2023-06-01"),
        "google" => agent.get("https://generativelanguage.googleapis.com/v1beta/models").set("x-goog-api-key", key),
        _ => agent.get(&format!("{}/models", openai_base(p.id))).set("Authorization", &format!("Bearer {key}")),
    };
    request.call().map(|_| ()).map_err(|e| http_fail(p, e))
}

fn openai_base(id: &str) -> &'static str {
    if id == "together_ai" { "https://api.together.xyz/v1" } else { "https://api.openai.com/v1" }
}

fn send(p: &Provider, request: ureq::Request, body: Value) -> Result<Value, Fail> {
    let response = request.send_json(body).map_err(|e| http_fail(p, e))?;
    response.into_json().map_err(|_| fail("provider", format!("{} sent a reply that could not be read.", p.name)))
}

pub fn http_fail(p: &Provider, error: ureq::Error) -> Fail {
    match error {
        ureq::Error::Status(status, response) => {
            let body = response.into_string().unwrap_or_default();
            let detail = serde_json::from_str::<Value>(&body).ok()
                .and_then(|v| v["error"]["message"].as_str().or(v["message"].as_str()).map(String::from))
                .unwrap_or_else(|| body.chars().take(300).collect());
            let lower = detail.to_lowercase();
            // Gemini answers a bad key with 400 rather than 401.
            let code = match status {
                401 | 403 => "auth",
                400 if lower.contains("api key") || lower.contains("api_key") => "auth",
                402 | 429 => "quota",
                404 => "model",
                _ => "provider",
            };
            fail(code, format!("{} said ({status}): {detail}", p.name))
        }
        ureq::Error::Transport(t) => {
            let text = t.to_string();
            if text.contains("timed out") || text.contains("Timeout") {
                fail("timeout", format!("{} took too long to answer.", p.name))
            } else {
                fail("network", format!("Couldn't reach {}: {text}", p.name))
            }
        }
    }
}

/// Claude Code with every tool off and nothing saved, in an empty temporary folder.
fn run_claude(system: &str, prompt: &str, timeout: u64) -> Result<String, Fail> {
    let claude = claude_path().ok_or_else(|| fail("launch", "Claude Code wasn't found when the helper was installed. Install it, sign in, and run the setup command again."))?;
    let mut args: Vec<String> = ["-p", "--output-format", "json", "--safe-mode", "--no-chrome", "--tools", "",
        "--disallowedTools", "*", "--strict-mcp-config", "--mcp-config", r#"{"mcpServers":{}}"#,
        "--no-session-persistence", "--system-prompt", system].iter().map(|s| s.to_string()).collect();
    if cfg!(windows) && (claude.to_lowercase().ends_with(".cmd") || claude.to_lowercase().ends_with(".bat")) {
        // cmd.exe ends a command at a raw newline, so a .cmd shim gets one-line arguments.
        for arg in args.iter_mut() {
            *arg = arg.split_whitespace().collect::<Vec<_>>().join(" ");
        }
    }
    let workdir = std::env::temp_dir().join(format!("youtube-study-{}", std::process::id()));
    std::fs::create_dir_all(&workdir).map_err(|e| fail("launch", e.to_string()))?;
    let mut command = Command::new(&claude);
    command.args(&args).current_dir(&workdir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(path) = store::read_json("config.json").get("path").and_then(Value::as_str) {
        command.env("PATH", path); // Chrome starts the helper with a bare PATH; Claude Code needs node.
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flashes up.
    }
    let result = run_with_timeout(command, prompt, timeout);
    let _ = std::fs::remove_dir_all(&workdir);
    let (status, stdout, stderr) = result?;
    let output: Value = serde_json::from_str(&stdout).unwrap_or(Value::Null);
    let answer = output["result"].as_str().map(str::trim).unwrap_or("");
    if !status || output["is_error"].as_bool().unwrap_or(false) || answer.is_empty() {
        // Claude Code's own words (a sign-in or model problem) are what the learner needs to fix it.
        let said: String = format!("{} {answer}", stderr.trim()).trim().chars().rev().take(400).collect::<Vec<_>>().into_iter().rev().collect();
        let mut message = "Claude Code could not answer. In a terminal, check claude auth status and run claude -p 'Say hello'. Update Claude Code if the CLI flags are unavailable.".to_string();
        if !said.is_empty() {
            message.push_str(&format!("\n\nClaude Code said: {said}"));
        }
        return Err(fail("claude", message));
    }
    Ok(answer.to_string())
}

fn run_with_timeout(mut command: Command, input: &str, timeout: u64) -> Result<(bool, String, String), Fail> {
    let mut child = command.spawn().map_err(|_| fail("launch", "Could not start Claude Code. Run the setup command again."))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let input = input.to_string();
    let writer = std::thread::spawn(move || { let _ = stdin.write_all(input.as_bytes()); });
    let mut stdout = child.stdout.take().expect("piped stdout");
    let reader = std::thread::spawn(move || { let mut s = String::new(); let _ = stdout.read_to_string(&mut s); s });
    let mut stderr = child.stderr.take().expect("piped stderr");
    let errors = std::thread::spawn(move || { let mut s = String::new(); let _ = stderr.read_to_string(&mut s); s });
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let _ = writer.join();
                return Ok((status.success(), reader.join().unwrap_or_default(), errors.join().unwrap_or_default()));
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(fail("timeout", "Claude Code took too long. Try again."));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_model_and_missing_key_fail_before_any_call() {
        std::env::set_var("YOUTUBE_STUDY_HOME", std::env::temp_dir().join("ys-ai-test-empty"));
        assert_eq!(complete("openai", "nope", "s", "p", 10, 5).unwrap_err().code, "model");
        assert_eq!(complete("openai", "gpt-6.1-sol", "s", "p", 10, 5).unwrap_err().code, "no_account");
        assert_eq!(complete("mystery", "x", "s", "p", 10, 5).unwrap_err().code, "bad_request");
    }

    #[test]
    fn catalog_has_unique_providers() {
        let mut ids: Vec<_> = PROVIDERS.iter().map(|p| p.id).collect();
        ids.dedup();
        assert_eq!(ids.len(), PROVIDERS.len());
    }
}
