// Subscription sign-in, ported from 9Router (src/lib/oauth/providers, open-sse/executors):
// the learner signs in with Claude Pro/Max, ChatGPT (through Codex) or a Google account the
// same way those companies' own command-line apps do, and the helper keeps the tokens fresh.
//
// 9Router marks all three as a risk: these sessions are not licensed for use outside the official
// apps, and an account may be restricted. The panel shows that before anyone signs in.
use crate::ai::{fail, http_fail, Fail, Provider};
use crate::store;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::rand::SecureRandom;
use serde_json::{json, Map, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const CLAUDE: &str = "claude_sub";
pub const CHATGPT: &str = "chatgpt";
pub const GEMINI: &str = "gemini_sub";
const LOGIN_MINUTES: u64 = 5;

const CLAUDE_SYSTEM: &str = "You are Claude Code, Anthropic's official CLI for Claude.";
const CLAUDE_CLI_VERSION: &str = "2.1.322";
const CODEX_CLI_VERSION: &str = "0.167.1";
const GEMINI_CLI_VERSION: &str = "0.34.0";

struct Login {
    client_id: &'static str,
    authorize: &'static str,
    token: &'static str,
    scope: &'static str,
    port: u16, // 0 = any free port
    path: &'static str,
    /// Refresh this long before expiry (9Router's refreshLeadMs).
    lead_secs: u64,
}

fn login(provider: &str) -> Option<Login> {
    Some(match provider {
        CLAUDE => Login {
            client_id: "9d1c250a-e61b-44d9-88ed-5944d1962f5e",
            authorize: "https://claude.ai/oauth/authorize",
            token: "https://api.anthropic.com/v1/oauth/token",
            scope: "org:create_api_key user:profile user:inference",
            port: 0, path: "/callback", lead_secs: 4 * 3600,
        },
        // Codex only accepts its registered redirect, so the port is fixed. Its refresh tokens are
        // single-use: reusing a rotated one signs the whole ChatGPT session out, hence the short lead.
        CHATGPT => Login {
            client_id: "app_EMoamEEZ73f0CkXaXp7hrann",
            authorize: "https://auth.openai.com/oauth/authorize",
            token: "https://auth.openai.com/oauth/token",
            scope: "openid profile email offline_access",
            port: 1455, path: "/auth/callback", lead_secs: 600,
        },
        GEMINI => Login {
            client_id: "", // from config, like 9Router's GOOGLE_OAUTH_CLIENT_ID
            authorize: "https://accounts.google.com/o/oauth2/v2/auth",
            token: "https://oauth2.googleapis.com/token",
            scope: "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile",
            port: 0, path: "/callback", lead_secs: 300,
        },
        _ => return None,
    })
}

/// Google's installed-app client for Gemini CLI. 9Router reads it from GOOGLE_OAUTH_CLIENT_ID and
/// GOOGLE_OAUTH_CLIENT_SECRET; `install` copies those into config.json so no value lives in code.
fn google_client() -> Option<(String, String)> {
    let config = store::read_json("config.json");
    let pick = |env: &str, key: &str| std::env::var(env).ok().filter(|v| !v.is_empty())
        .or_else(|| config.get(key).and_then(Value::as_str).map(String::from)).filter(|v| !v.is_empty());
    Some((pick("GOOGLE_OAUTH_CLIENT_ID", "google_client_id")?, pick("GOOGLE_OAUTH_CLIENT_SECRET", "google_client_secret")?))
}

pub fn ready(provider: &str) -> bool {
    provider != GEMINI || google_client().is_some()
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn random(len: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    ring::rand::SystemRandom::new().fill(&mut bytes).expect("system random");
    bytes
}

/// (verifier, challenge) for PKCE S256 (RFC 7636).
pub fn pkce() -> (String, String) {
    let verifier = URL_SAFE_NO_PAD.encode(random(32));
    (verifier.clone(), challenge(&verifier))
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()))
}

/// Claims inside a JWT (no signature check: only used to read the account id and email the
/// provider itself just sent us over TLS).
pub fn jwt_claims(token: &str) -> Value {
    token.split('.').nth(1)
        .and_then(|part| URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null)
}

/* ---------------- sign-in ---------------- */

fn status_file(provider: &str) -> String {
    format!("login-{provider}.json")
}

/// Starts a sign-in: a background copy of the helper waits for the browser's redirect, and this
/// returns the provider's sign-in page for the panel to open.
pub fn start(provider: &str) -> Result<Value, Fail> {
    login(provider).ok_or_else(|| fail("bad_request", "Unknown account."))?;
    if !ready(provider) {
        return Err(fail("setup", "Gemini sign-in needs Google's client settings. Run the install command again with GOOGLE_OAUTH_CLIENT_ID and GOOGLE_OAUTH_CLIENT_SECRET set, as for 9Router."));
    }
    let id = URL_SAFE_NO_PAD.encode(random(9));
    // A new id makes any earlier waiter for this account give up (and free Codex's fixed port).
    write_status(provider, json!({"id": id, "state": "pending", "started": now()}));
    let me = std::env::current_exe().map_err(|e| fail("launch", e.to_string()))?;
    let mut command = std::process::Command::new(me);
    command.args(["login-wait", provider, &id])
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0); // outlives this request when Chrome closes it
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0000_0008 | 0x0000_0200); // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
    }
    let mut child = command.spawn().map_err(|e| fail("launch", format!("Could not start the sign-in helper: {e}")))?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().expect("piped")).read_line(&mut line).ok();
    let first: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
    match first["url"].as_str() {
        Some(url) => Ok(json!({"ok": true, "url": url})),
        None => Err(fail(if first["code"] == "busy" { "busy" } else { "launch" },
            first["error"].as_str().unwrap_or("The sign-in helper stopped before it was ready.").to_string())),
    }
}

/// `youtube-study-host login-wait <provider> <id>`: the background half of a sign-in.
pub fn wait(provider: &str, id: &str) {
    let Some(cfg) = login(provider) else { return };
    let say = |v: Value| {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{v}");
        let _ = out.flush();
    };
    let listener = bind(cfg.port);
    let Some(listener) = listener else {
        let message = format!("Port {} is in use, so the sign-in can't receive its answer. Close Codex or 9Router if they're signing in, then try again.", cfg.port);
        say(json!({"code": "busy", "error": message}));
        write_status(provider, json!({"id": id, "state": "error", "code": "busy", "message": message}));
        return;
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(cfg.port);
    let redirect = format!("http://localhost:{port}{}", cfg.path);
    let state = URL_SAFE_NO_PAD.encode(random(24));
    let (verifier, code_challenge) = pkce();
    say(json!({"url": authorize_url(provider, &cfg, &redirect, &state, &code_challenge)}));

    let outcome = receive(&listener, provider, id, &state);
    let result = match outcome {
        Err(None) => return, // replaced by a newer sign-in or cancelled
        Err(Some(f)) => Err(f),
        Ok(code) => exchange(provider, &cfg, &code, &redirect, &verifier, &state),
    };
    match result {
        Ok(label) => write_status(provider, json!({"id": id, "state": "done", "label": label})),
        Err(f) => write_status(provider, json!({"id": id, "state": "error", "code": f.code, "message": f.message})),
    }
}

fn bind(port: u16) -> Option<TcpListener> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
            return Some(listener);
        }
        if Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(200)); // an earlier waiter may still be letting go
    }
}

fn authorize_url(provider: &str, cfg: &Login, redirect: &str, state: &str, code_challenge: &str) -> String {
    let client = if provider == GEMINI { google_client().map(|c| c.0).unwrap_or_default() } else { cfg.client_id.to_string() };
    let mut params: Vec<(&str, String)> = vec![
        ("client_id", client), ("response_type", "code".into()), ("redirect_uri", redirect.into()),
        ("scope", cfg.scope.into()), ("state", state.into()),
    ];
    match provider {
        CLAUDE => params.extend([("code", "true".into()), ("code_challenge", code_challenge.into()), ("code_challenge_method", "S256".into())]),
        CHATGPT => params.extend([("code_challenge", code_challenge.into()), ("code_challenge_method", "S256".into()),
            ("id_token_add_organizations", "true".into()), ("codex_cli_simplified_flow", "true".into()), ("originator", "codex_cli_rs".into())]),
        _ => params.extend([("access_type", "offline".into()), ("prompt", "consent".into())]),
    }
    url::Url::parse_with_params(cfg.authorize, params).map(String::from).unwrap_or_default()
}

/// Waits for the browser to land on the callback. Err(None) means this sign-in was superseded.
fn receive(listener: &TcpListener, provider: &str, id: &str, state: &str) -> Result<String, Option<Fail>> {
    listener.set_nonblocking(true).ok();
    let deadline = Instant::now() + Duration::from_secs(LOGIN_MINUTES * 60);
    let mut last_check = Instant::now();
    loop {
        if Instant::now() > deadline {
            return Err(Some(fail("expired", "The sign-in page wasn't finished within 5 minutes. Start again.")));
        }
        if last_check.elapsed() > Duration::from_millis(500) {
            last_check = Instant::now();
            let current = store::read_json(&status_file(provider));
            if current.get("id").and_then(Value::as_str) != Some(id) || current.get("state").and_then(Value::as_str) != Some("pending") {
                return Err(None);
            }
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if let Some(query) = read_callback(stream_clone(&stream)) {
                    let pairs: Map<String, Value> = url::form_urlencoded::parse(query.as_bytes())
                        .map(|(k, v)| (k.into_owned(), Value::String(v.into_owned()))).collect();
                    let text = |k: &str| pairs.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                    if !text("error").is_empty() {
                        page(stream, false, "The sign-in was cancelled or refused. You can close this tab.");
                        return Err(Some(fail("denied", format!("The provider said: {}", text("error_description").if_empty(&text("error"))))));
                    }
                    let code = text("code");
                    // Claude may append "#state" to the code.
                    let got_state = if text("state").is_empty() { code.split('#').nth(1).unwrap_or("").to_string() } else { text("state") };
                    if code.is_empty() || got_state != state {
                        page(stream, false, "This sign-in link is out of date. Go back to YouTube Study and start again.");
                        return Err(Some(fail("denied", "The sign-in answer didn't match this request. Start again.")));
                    }
                    page(stream, true, "You're signed in. You can close this tab and go back to YouTube Study.");
                    return Ok(code.split('#').next().unwrap_or("").to_string());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

trait IfEmpty {
    fn if_empty(self, other: &str) -> String;
}
impl IfEmpty for String {
    fn if_empty(self, other: &str) -> String {
        if self.is_empty() { other.to_string() } else { self }
    }
}

fn stream_clone(stream: &TcpStream) -> TcpStream {
    stream.set_nonblocking(false).ok();
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    stream.try_clone().expect("socket clone")
}

/// The query string of `GET /callback?...` or `/auth/callback?...`; None for other paths.
fn read_callback(stream: TcpStream) -> Option<String> {
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let target = line.split_whitespace().nth(1)?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    (path == "/callback" || path == "/auth/callback").then(|| query.to_string())
}

fn page(mut stream: TcpStream, ok: bool, message: &str) {
    let body = format!("<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\">\
        <title>YouTube Study</title><body style=\"font:16px system-ui;margin:0;display:grid;place-items:center;min-height:100vh;\
        background:#f3f3f1;color:#161616\"><main style=\"max-width:28rem;padding:32px;border-radius:18px;background:#fff;\
        box-shadow:0 0 0 1px rgba(0,0,0,.09)\"><h1 style=\"font-size:20px;margin:0 0 8px\">{}</h1><p style=\"margin:0;line-height:1.5\">{}</p></main></body></html>",
        if ok { "Signed in" } else { "Not signed in" }, message);
    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

fn write_status(provider: &str, value: Value) {
    if let Value::Object(map) = value {
        let _ = store::write_json(&status_file(provider), &map);
    }
}

pub fn status(provider: &str) -> Value {
    let s = store::read_json(&status_file(provider));
    let mut state = s.get("state").and_then(Value::as_str).unwrap_or("none").to_string();
    let started = s.get("started").and_then(Value::as_u64).unwrap_or(0);
    if state == "pending" && now() > started + LOGIN_MINUTES * 60 + 30 {
        state = "error".into(); // the waiter died without saying so
    }
    json!({"state": state, "code": s.get("code"), "message": s.get("message"), "label": s.get("label")})
}

pub fn cancel(provider: &str) {
    write_status(provider, json!({"id": "cancelled", "state": "cancelled"}));
}

fn token_url(cfg: &Login) -> String {
    // Lets the tests stand in for the provider's token server.
    std::env::var("YOUTUBE_STUDY_TOKEN_URL").unwrap_or_else(|_| cfg.token.to_string())
}

/// Swaps the browser's code for tokens, fetches what each provider needs, and saves the account.
/// Returns a label such as the account's email.
fn exchange(provider: &str, cfg: &Login, code: &str, redirect: &str, verifier: &str, state: &str) -> Result<String, Fail> {
    let p = crate::ai::provider(provider).expect("known provider");
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).build();
    let request = agent.post(&token_url(cfg)).set("Accept", "application/json");
    let response = match provider {
        CLAUDE => request.send_json(json!({"code": code, "state": state, "grant_type": "authorization_code",
            "client_id": cfg.client_id, "redirect_uri": redirect, "code_verifier": verifier})),
        CHATGPT => request.send_form(&[("grant_type", "authorization_code"), ("client_id", cfg.client_id),
            ("code", code), ("redirect_uri", redirect), ("code_verifier", verifier)]),
        _ => {
            let (id, secret) = google_client().ok_or_else(|| fail("setup", "Google's client settings are missing."))?;
            request.send_form(&[("grant_type", "authorization_code"), ("client_id", &id), ("client_secret", &secret),
                ("code", code), ("redirect_uri", redirect)])
        }
    };
    let tokens: Value = response.map_err(|e| http_fail(p, e))?.into_json()
        .map_err(|_| fail("provider", "The sign-in answer could not be read."))?;
    let access = tokens["access_token"].as_str().ok_or_else(|| fail("provider", "The sign-in didn't return a token."))?;
    let mut account = Map::new();
    account.insert("access".into(), access.into());
    account.insert("refresh".into(), tokens["refresh_token"].clone());
    account.insert("expires_at".into(), json!(now() + tokens["expires_in"].as_u64().unwrap_or(3600)));
    let label = match provider {
        CHATGPT => {
            let claims = jwt_claims(tokens["id_token"].as_str().unwrap_or(""));
            let auth = &claims["https://api.openai.com/auth"];
            let account_id = auth["chatgpt_account_id"].as_str().or(claims["account_id"].as_str()).unwrap_or("");
            if account_id.is_empty() {
                return Err(fail("provider", "ChatGPT didn't say which account this is. Sign in again."));
            }
            account.insert("account_id".into(), account_id.into());
            let plan = auth["chatgpt_plan_type"].as_str().unwrap_or("");
            let email = claims["email"].as_str().unwrap_or("");
            [email, plan].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
        }
        GEMINI => {
            let email = agent.get("https://www.googleapis.com/oauth2/v1/userinfo?alt=json").set("Authorization", &format!("Bearer {access}"))
                .call().ok().and_then(|r| r.into_json::<Value>().ok()).and_then(|v| v["email"].as_str().map(String::from)).unwrap_or_default();
            account.insert("project".into(), gemini_project(&agent, access)?.into());
            email
        }
        _ => tokens["account"]["email_address"].as_str().unwrap_or("").to_string(),
    };
    account.insert("label".into(), label.clone().into());
    store::update_accounts(|accounts| { accounts.insert(provider.into(), json!({"oauth": account})); })
        .map_err(|e| fail("provider", format!("Could not save the sign-in: {e}")))?;
    Ok(if label.is_empty() { "Signed in".into() } else { label })
}

/// The Google Cloud project Code Assist uses for this account, as 9Router's projectId.js finds it.
fn gemini_project(agent: &ureq::Agent, access: &str) -> Result<String, Fail> {
    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => 2, ("macos", _) => 1, ("linux", "aarch64") => 4, ("linux", _) => 3, ("windows", _) => 5, _ => 0,
    };
    let metadata = json!({"ideType": 9, "platform": platform, "pluginType": 2});
    let post = |action: &str, body: Value| agent.post(&format!("https://cloudcode-pa.googleapis.com/v1internal:{action}"))
        .set("Authorization", &format!("Bearer {access}")).set("User-Agent", "google-api-nodejs-client/9.15.1")
        .set("X-Goog-Api-Client", "google-cloud-sdk vscode_cloudshelleditor/0.1").set("Client-Metadata", &metadata.to_string())
        .send_json(body).ok().and_then(|r| r.into_json::<Value>().ok()).unwrap_or(Value::Null);
    let project = |v: &Value| v.as_str().map(String::from).or_else(|| v["id"].as_str().map(String::from)).filter(|s| !s.trim().is_empty());
    let loaded = post("loadCodeAssist", json!({"metadata": metadata}));
    if let Some(id) = project(&loaded["cloudaicompanionProject"]) {
        return Ok(id);
    }
    let tier = loaded["allowedTiers"].as_array().into_iter().flatten()
        .find(|t| t["isDefault"] == true).and_then(|t| t["id"].as_str()).unwrap_or("legacy-tier").to_string();
    for _ in 0..3 {
        let onboard = post("onboardUser", json!({"tierId": tier, "metadata": metadata}));
        if onboard["done"] == true {
            if let Some(id) = project(&onboard["response"]["cloudaicompanionProject"]) {
                return Ok(id);
            }
        }
        std::thread::sleep(Duration::from_secs(5));
    }
    Err(fail("provider", "Google didn't set up Gemini Code Assist for this account. Sign in once with the Gemini CLI, then try again."))
}

/* ---------------- tokens ---------------- */

/// A usable access token, refreshed first when it is close to expiring. The refresh runs under the
/// accounts lock and re-reads the file inside it, so two requests never spend one refresh token.
fn fresh_account(provider: &str, force: bool) -> Result<Map<String, Value>, Fail> {
    let p = crate::ai::provider(provider).expect("known provider");
    let cfg = login(provider).expect("oauth provider");
    store::with_lock(|| {
        let accounts = store::read_json("accounts.json");
        let account = accounts.get(provider).and_then(|a| a["oauth"].as_object()).cloned()
            .ok_or_else(|| fail("no_account", format!("{} isn't signed in.", p.name)))?;
        let expires = account.get("expires_at").and_then(Value::as_u64).unwrap_or(0);
        if !force && now() + cfg.lead_secs < expires {
            return Ok(account);
        }
        let refresh = account.get("refresh").and_then(Value::as_str)
            .ok_or_else(|| fail("reauth", format!("Your {} sign-in has expired. Sign in again.", p.name)))?;
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).build();
        let request = agent.post(&token_url(&cfg)).set("Accept", "application/json");
        let response = match provider {
            CLAUDE => request.send_json(json!({"grant_type": "refresh_token", "refresh_token": refresh, "client_id": cfg.client_id})),
            CHATGPT => request.send_form(&[("grant_type", "refresh_token"), ("refresh_token", refresh), ("client_id", cfg.client_id), ("scope", cfg.scope)]),
            _ => {
                let (id, secret) = google_client().ok_or_else(|| fail("setup", "Google's client settings are missing."))?;
                request.send_form(&[("grant_type", "refresh_token"), ("refresh_token", refresh), ("client_id", &id), ("client_secret", &secret)])
            }
        };
        let tokens: Value = match response {
            Ok(r) => r.into_json().map_err(|_| fail("provider", "The refreshed sign-in could not be read."))?,
            Err(ureq::Error::Status(_, _)) => return Err(fail("reauth", format!("Your {} sign-in has expired or was signed out. Sign in again.", p.name))),
            Err(e) => return Err(http_fail(p, e)),
        };
        let mut updated = account.clone();
        updated.insert("access".into(), tokens["access_token"].clone());
        if let Some(r) = tokens["refresh_token"].as_str() {
            updated.insert("refresh".into(), r.into()); // providers rotate it; the old one is now spent
        }
        updated.insert("expires_at".into(), json!(now() + tokens["expires_in"].as_u64().unwrap_or(3600)));
        let mut all = store::read_json("accounts.json");
        all.insert(provider.into(), json!({"oauth": updated.clone()}));
        store::write_json("accounts.json", &all).map_err(|e| fail("provider", format!("Could not save the refreshed sign-in: {e}")))?;
        Ok(updated)
    })
}

/// One model call on a subscription, retried once with a refreshed token if it is refused.
pub fn complete(p: &Provider, model: &str, system: &str, prompt: &str, max_tokens: u32, timeout: u64) -> Result<String, Fail> {
    let account = fresh_account(p.id, false)?;
    match call(p, &account, model, system, prompt, max_tokens, timeout) {
        Err(f) if f.code == "auth" => {
            let account = fresh_account(p.id, true)?;
            call(p, &account, model, system, prompt, max_tokens, timeout)
                .map_err(|f| if f.code == "auth" { fail("reauth", format!("{} refused the sign-in. Sign in again.", p.name)) } else { f })
        }
        other => other,
    }
}

fn call(p: &Provider, account: &Map<String, Value>, model: &str, system: &str, prompt: &str, max_tokens: u32, timeout: u64) -> Result<String, Fail> {
    let access = account.get("access").and_then(Value::as_str).unwrap_or("");
    let bearer = format!("Bearer {access}");
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(timeout)).build();
    match p.id {
        CLAUDE => {
            let reply: Value = agent.post("https://api.anthropic.com/v1/messages?beta=true")
                .set("Authorization", &bearer).set("anthropic-version", "2023-06-01")
                .set("anthropic-beta", "claude-code-20250219,oauth-2025-04-20")
                .set("User-Agent", &format!("claude-cli/{CLAUDE_CLI_VERSION} (external, sdk-cli)")).set("x-app", "cli")
                .send_json(json!({"model": model, "max_tokens": max_tokens,
                    "system": [{"type": "text", "text": CLAUDE_SYSTEM}, {"type": "text", "text": system}],
                    "messages": [{"role": "user", "content": prompt}]}))
                .map_err(|e| http_fail(p, e))?.into_json().map_err(|_| unreadable(p))?;
            nonempty(p, reply["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect())
        }
        CHATGPT => {
            let session = URL_SAFE_NO_PAD.encode(random(12));
            let response = agent.post("https://chatgpt.com/backend-api/codex/responses")
                .set("Authorization", &bearer).set("ChatGPT-Account-ID", account.get("account_id").and_then(Value::as_str).unwrap_or(""))
                .set("originator", "codex_cli_rs").set("User-Agent", &format!("codex_cli_rs/{CODEX_CLI_VERSION}"))
                .set("version", CODEX_CLI_VERSION).set("session_id", &session).set("Accept", "text/event-stream")
                .send_json(json!({"model": model, "instructions": system, "store": false, "stream": true,
                    "reasoning": {"effort": "low"},
                    "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": prompt}]}]}))
                .map_err(|e| http_fail(p, e))?;
            nonempty(p, read_codex_stream(p, response.into_reader())?)
        }
        _ => {
            let reply: Value = agent.post("https://cloudcode-pa.googleapis.com/v1internal:generateContent")
                .set("Authorization", &bearer)
                .set("User-Agent", &format!("GeminiCLI/{GEMINI_CLI_VERSION}/{model} ({}; {}; terminal)", std::env::consts::OS, std::env::consts::ARCH))
                .set("X-Goog-Api-Client", "google-genai-sdk/1.41.0 gl-node/v22.19.0")
                .send_json(json!({"project": account.get("project"), "model": model, "request": {
                    "systemInstruction": {"parts": [{"text": system}]},
                    "contents": [{"role": "user", "parts": [{"text": prompt}]}],
                    "generationConfig": {"maxOutputTokens": max_tokens}}}))
                .map_err(|e| http_fail(p, e))?.into_json().map_err(|_| unreadable(p))?;
            nonempty(p, reply["response"]["candidates"][0]["content"]["parts"].as_array().into_iter().flatten()
                .filter_map(|c| c["text"].as_str()).collect())
        }
    }
}

/// The answer text from Codex's event stream: the deltas, or the final message if no delta came.
pub fn read_codex_stream(p: &Provider, reader: impl Read) -> Result<String, Fail> {
    let mut text = String::new();
    let mut final_text = String::new();
    for line in BufReader::new(reader).lines().map_while(Result::ok) {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else { continue };
        let Ok(event) = serde_json::from_str::<Value>(data) else { continue };
        match event["type"].as_str().unwrap_or("") {
            "response.output_text.delta" => text.push_str(event["delta"].as_str().unwrap_or("")),
            "response.completed" => {
                final_text = event["response"]["output"].as_array().into_iter().flatten()
                    .flat_map(|o| o["content"].as_array().cloned().unwrap_or_default())
                    .filter_map(|c| c["text"].as_str().map(String::from)).collect();
            }
            "response.failed" | "error" => {
                let message = event["response"]["error"]["message"].as_str().or(event["message"].as_str()).unwrap_or("The answer failed.");
                let code = if message.to_lowercase().contains("usage limit") || message.to_lowercase().contains("rate limit") { "quota" } else { "provider" };
                return Err(fail(code, format!("{} said: {message}", p.name)));
            }
            _ => {}
        }
    }
    Ok(if text.is_empty() { final_text } else { text })
}

fn nonempty(p: &Provider, text: String) -> Result<String, Fail> {
    let text = text.trim().to_string();
    if text.is_empty() { Err(fail("provider", format!("{} returned an empty answer.", p.name))) } else { Ok(text) }
}

fn unreadable(p: &Provider) -> Fail {
    fail("provider", format!("{} sent a reply that could not be read.", p.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_base64url_sha256() {
        assert_eq!(challenge("dBjftJeZ4CVP-mJ92K9bXR3NOv5L2-XL6eA4rjtwxmc"), "wQk69O97sEejo_tOvq_7CF7G6tYBiiE_zfGGUt_eKtA"); // checked against Python hashlib
        let (v, c) = pkce();
        assert_eq!(v.len(), 43);
        assert_eq!(challenge(&v), c);
    }

    #[test]
    fn jwt_claims_reads_the_chatgpt_account() {
        let payload = URL_SAFE_NO_PAD.encode(r#"{"email":"a@b.c","https://api.openai.com/auth":{"chatgpt_account_id":"acc-1","chatgpt_plan_type":"plus"}}"#);
        let claims = jwt_claims(&format!("h.{payload}.sig"));
        assert_eq!(claims["https://api.openai.com/auth"]["chatgpt_account_id"], "acc-1");
        assert!(jwt_claims("not-a-jwt").is_null());
    }

    #[test]
    fn codex_stream_collects_text_and_spots_limits() {
        let p = crate::ai::provider(CHATGPT).unwrap();
        let stream = "event: x\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Hel\"}\n\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"lo\"}\ndata: [DONE]\n";
        assert_eq!(read_codex_stream(p, stream.as_bytes()).unwrap(), "Hello");
        let done = "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"content\":[{\"type\":\"output_text\",\"text\":\"Final\"}]}]}}\n";
        assert_eq!(read_codex_stream(p, done.as_bytes()).unwrap(), "Final");
        let limit = "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"You've hit your usage limit\"}}}\n";
        assert_eq!(read_codex_stream(p, limit.as_bytes()).unwrap_err().code, "quota");
    }

    #[test]
    fn authorize_urls_carry_pkce_and_the_redirect() {
        let cfg = login(CHATGPT).unwrap();
        let url = authorize_url(CHATGPT, &cfg, "http://localhost:1455/auth/callback", "st", "ch");
        assert!(url.starts_with("https://auth.openai.com/oauth/authorize?"));
        assert!(url.contains("code_challenge=ch") && url.contains("state=st") && url.contains("originator=codex_cli_rs"));
        assert!(url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback"));
    }
}
