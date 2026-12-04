// YouTube Study helper. Chrome starts it once per request (native messaging): one framed JSON
// request on stdin, one framed JSON reply on stdout. `install` sets it up.
mod ai;
mod install;
mod oauth;
mod shape;
mod store;

use ai::{fail, Fail};
use serde_json::{json, Value};
use std::io::{Read, Write};

const MAX_REQUEST_BYTES: u32 = 1024 * 1024;
const EXPLAIN_TIMEOUT: u64 = 90;
const MAP_TIMEOUT: u64 = 150;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("install") {
        if let Err(message) = install::run(&args[1..]) {
            eprintln!("{message}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().map(String::as_str) == Some("login-wait") && args.len() == 3 {
        oauth::wait(&args[1], &args[2]);
        return;
    }
    let reply = match read_request() {
        Ok(request) => handle(&request),
        Err(message) => json!({"ok": false, "error": message}),
    };
    let payload = serde_json::to_vec(&reply).expect("JSON reply");
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(&(payload.len() as u32).to_ne_bytes());
    let _ = out.write_all(&payload);
    let _ = out.flush();
}

fn read_request() -> Result<Value, String> {
    let mut stdin = std::io::stdin().lock();
    let mut prefix = [0u8; 4];
    stdin.read_exact(&mut prefix).map_err(|_| "Missing native message header.")?;
    let size = u32::from_ne_bytes(prefix);
    if size == 0 || size > MAX_REQUEST_BYTES {
        return Err("Native message has an invalid length.".into());
    }
    let mut payload = vec![0u8; size as usize];
    stdin.read_exact(&mut payload).map_err(|_| "Native message is incomplete.")?;
    serde_json::from_slice(&payload).map_err(|_| "Native message is not JSON.".into())
}

fn handle(request: &Value) -> Value {
    let result = match request["type"].as_str() {
        Some("ping") => Ok(json!({"ok": true, "claude": ai::claude_path().is_some(), "providers": ai::providers_status()})),
        Some("explain") => explain(request),
        Some("map") => video_map(request),
        Some("account_set") => account_set(request),
        Some("account_remove") => account_remove(request),
        Some("login_start") => sub_account(request).and_then(oauth::start),
        Some("login_status") => sub_account(request).map(|p| {
            let mut status = oauth::status(p);
            status["ok"] = json!(true);
            status["providers"] = ai::providers_status();
            status
        }),
        Some("login_cancel") => sub_account(request).map(|p| { oauth::cancel(p); json!({"ok": true}) }),
        _ => Err(fail("bad_request", "Unsupported bridge request.")),
    };
    result.unwrap_or_else(|f| {
        // A malformed request carries no code, as the Python helper's did.
        if f.code == "bad_request" {
            json!({"ok": false, "error": f.message})
        } else {
            json!({"ok": false, "code": f.code, "error": f.message})
        }
    })
}

/// Which account and model to use; Claude Code when the request doesn't say.
fn target(request: &Value) -> (String, String) {
    let provider = request["provider"].as_str().unwrap_or(ai::CLAUDE_CODE).to_string();
    let model = request["model"].as_str().map(String::from)
        .unwrap_or_else(|| ai::provider(&provider).map(|p| p.models[0].0.to_string()).unwrap_or_default());
    (provider, model)
}

fn explain(request: &Value) -> Result<Value, Fail> {
    let question = request["question"].as_str().unwrap_or("");
    let manual = request.get("manual").map_or(Some(""), Value::as_str);
    let format = request.get("format").map_or(Some("plain"), Value::as_str);
    let invalid = question.trim().is_empty() || question.chars().count() > 1600
        || !request["context"].is_object()
        || manual.map_or(true, |m| m.chars().count() > 4000)
        || !matches!(format, Some("plain" | "text" | "diagram"))
        || !(request["part"].is_null() || request["part"].is_object())
        || !(request["previous"].is_null() || request["previous"].is_object());
    if invalid {
        return Err(fail("bad_request", "Invalid question or video context."));
    }
    let mut body = json!({"question": question, "video": request["context"], "learner_supplied_quote": manual.unwrap_or("")});
    if request["part"].is_object() {
        body["video_part"] = request["part"].clone();
    }
    if let Some(prev) = request["previous"].as_object() {
        body["previous_exchange"] = json!({
            "question": shape::clean(prev.get("question"), 1600),
            "answer": shape::clean(prev.get("answer"), 6000),
        });
    }
    let prompt = body.to_string();
    let (provider, model) = target(request);
    let cap = |s: &str| s.chars().take(24000).collect::<String>();
    if format == Some("plain") {
        let answer = ai::complete(&provider, &model, &shape::plain_prompt(), &prompt, 2048, EXPLAIN_TIMEOUT)?;
        return Ok(json!({"ok": true, "answer": cap(&answer)}));
    }
    let with_diagram = format == Some("diagram");
    let raw = ai::complete(&provider, &model, &shape::structured_prompt(with_diagram), &prompt, 2048, EXPLAIN_TIMEOUT)?;
    Ok(match shape::parse_object(&raw).and_then(|o| shape::shape_answer(&o, with_diagram)) {
        Some(shaped) => json!({"ok": true, "answer": cap(&shape::plain_text(&shaped)), "structured": shaped}),
        None => json!({"ok": true, "answer": cap(&raw)}),
    })
}

fn video_map(request: &Value) -> Result<Value, Fail> {
    let too = || fail("bad_request", "The transcript is too short or too long to map.");
    let cues = request["cues"].as_array().filter(|c| (3..=8000).contains(&c.len())).ok_or_else(too)?;
    if !request["video"].is_object() {
        return Err(too());
    }
    let mut lines = Vec::with_capacity(cues.len());
    for cue in cues {
        let (Some(text), Some(seconds)) = (cue["text"].as_str(), cue["seconds"].as_f64()) else {
            return Err(fail("bad_request", "The transcript is malformed."));
        };
        lines.push(format!("[{}] {}", seconds as i64, text.chars().take(400).collect::<String>()));
    }
    let duration = request["video"]["duration"].as_f64();
    let prompt = json!({
        "title": shape::clean(request["video"].get("title"), 300),
        "duration_seconds": duration,
        "transcript": lines.join("\n"),
    }).to_string();
    let (provider, model) = target(request);
    let raw = ai::complete(&provider, &model, shape::MAP_PROMPT, &prompt, 4096, MAP_TIMEOUT)?;
    let shaped = shape::parse_object(&raw).and_then(|o| shape::shape_map(&o, duration))
        .ok_or_else(|| fail("provider", "The model returned a map that could not be read. Try again."))?;
    Ok(json!({"ok": true, "map": shaped}))
}

fn account_of(request: &Value, kind: ai::Kind) -> Result<&str, Fail> {
    let provider = request["provider"].as_str().unwrap_or("");
    match ai::provider(provider) {
        Some(p) if p.kind == kind => Ok(provider),
        _ => Err(fail("bad_request", "Unknown account.")),
    }
}

fn key_account(request: &Value) -> Result<&str, Fail> {
    account_of(request, ai::Kind::Key)
}

fn sub_account(request: &Value) -> Result<&str, Fail> {
    account_of(request, ai::Kind::OAuth)
}

fn account_set(request: &Value) -> Result<Value, Fail> {
    let provider = key_account(request)?;
    let key = request["key"].as_str().unwrap_or("").trim();
    if key.is_empty() || key.len() > 400 || key.chars().any(char::is_whitespace) {
        return Err(fail("key_format", "That doesn't look like an API key. Paste the whole key, with no spaces."));
    }
    ai::check_key(provider, key)?; // only a key the provider accepted is saved
    store::save_key(provider, key).map_err(|e| fail("provider", format!("Could not save the key: {e}")))?;
    Ok(json!({"ok": true, "providers": ai::providers_status()}))
}

/// Removes a key or signs a subscription out on this computer (the provider's session itself
/// is left alone; the learner can end it from the provider's own settings).
fn account_remove(request: &Value) -> Result<Value, Fail> {
    let provider = key_account(request).or_else(|_| sub_account(request))?;
    store::remove_key(provider).map_err(|e| fail("provider", format!("Could not remove the key: {e}")))?;
    Ok(json!({"ok": true, "providers": ai::providers_status()}))
}
