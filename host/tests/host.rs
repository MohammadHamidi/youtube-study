// End-to-end checks of the built helper through its real stdin/stdout framing.
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_youtube-study-host");

fn call(home: &Path, request: &[u8]) -> Value {
    let mut child = Command::new(BIN).arg("chrome-extension://origin/").env("YOUTUBE_STUDY_HOME", home)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(request).unwrap();
    let out = child.wait_with_output().unwrap().stdout;
    let size = u32::from_ne_bytes(out[..4].try_into().unwrap()) as usize;
    assert_eq!(size, out.len() - 4, "reply length prefix must match the body");
    serde_json::from_slice(&out[4..]).unwrap()
}

fn framed(value: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(value).unwrap();
    [(body.len() as u32).to_ne_bytes().to_vec(), body].concat()
}

fn temp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ys-host-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn malformed_requests_fail_before_any_model_runs() {
    let home = temp("bad");
    assert_eq!(call(&home, &[2, 0, 0, 0, b'{', b'}']), json!({"ok": false, "error": "Unsupported bridge request."}));
    assert_eq!(call(&home, &[0, 0, 0, 0]), json!({"ok": false, "error": "Native message has an invalid length."}));
    let reply = call(&home, &framed(&json!({"type": "explain", "question": "", "context": {}})));
    assert_eq!(reply["error"], "Invalid question or video context.");
}

#[test]
fn accounts_never_echo_keys_and_reject_bad_input_without_saving() {
    let home = temp("accounts");
    std::fs::write(home.join("accounts.json"), r#"{"openai": {"key": "sk-secret-123456"}}"#).unwrap();
    let ping = call(&home, &framed(&json!({"type": "ping"})));
    let openai = ping["providers"].as_array().unwrap().iter().find(|p| p["id"] == "openai").unwrap();
    assert_eq!(openai["connected"], true);
    assert_eq!(openai["hint"], "…3456");
    assert!(!ping.to_string().contains("sk-secret"), "a reply must never contain a key");

    let spaced = call(&home, &framed(&json!({"type": "account_set", "provider": "google", "key": "two words"})));
    assert_eq!(spaced["code"], "key_format");
    let unknown = call(&home, &framed(&json!({"type": "account_set", "provider": "claude_code", "key": "x"})));
    assert_eq!(unknown["error"], "Unknown account.");
    assert!(!std::fs::read_to_string(home.join("accounts.json")).unwrap().contains("google"));

    let removed = call(&home, &framed(&json!({"type": "account_remove", "provider": "openai"})));
    assert_eq!(removed["providers"][2]["connected"], false);
    let ask = call(&home, &framed(&json!({"type": "explain", "question": "Why?", "context": {}, "provider": "openai", "model": "gpt-6.1-sol"})));
    assert_eq!(ask["code"], "no_account");
}

#[cfg(unix)]
#[test]
fn claude_code_round_trip_with_structured_answer() {
    use std::os::unix::fs::PermissionsExt;
    let home = temp("claude");
    let claude = home.join("mock claude");
    let reply = r#"{"lead": "پاسخ", "paragraphs": ["ok"], "example": {"caption": "c", "diagram": {"steps": [{"label": "a"}, {"label": "b"}]}}}"#;
    std::fs::write(&claude, format!(
        "#!/bin/sh\ncase \"$*\" in *--safe-mode*--tools\\ \\ --disallowedTools\\ \\**) ;; *) echo bad args >&2; exit 3;; esac\n\
         input=$(cat)\ncase \"$input\" in *'\"seconds\":103'*) ;; *) exit 4;; esac\n\
         printf '%s' '{{\"result\": {}}}'\n", serde_json::to_string(reply).unwrap())).unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(home.join("config.json"), json!({"claude": claude, "path": std::env::var("PATH").unwrap()}).to_string()).unwrap();

    let answer = call(&home, &framed(&json!({"type": "explain", "question": "چی؟", "context": {"seconds": 103}, "format": "diagram"})));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["structured"]["lead"], "پاسخ");
    assert_eq!(answer["structured"]["example"]["diagram"]["steps"].as_array().unwrap().len(), 2);
    assert_eq!(call(&home, &framed(&json!({"type": "ping"})))["claude"], true);
}

#[cfg(unix)]
#[test]
fn install_writes_manifest_config_and_a_copy_of_the_helper() {
    let root = temp("install");
    let out = Command::new(BIN).args(["install", &"a".repeat(32), "--claude", "/bin/sh"])
        .env("HOME", &root).env("XDG_DATA_HOME", root.join("data")).env("CHROME_CONFIG_HOME", root.join("chrome"))
        .output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let (data, manifests) = if cfg!(target_os = "macos") {
        (root.join("Library/Application Support/YouTube Study"), root.join("Library/Application Support/Google/Chrome/NativeMessagingHosts"))
    } else {
        (root.join("data/youtube-study"), root.join("chrome/google-chrome/NativeMessagingHosts"))
    };
    let manifest: Value = serde_json::from_str(&std::fs::read_to_string(manifests.join("com.youtube_study.claude.json")).unwrap()).unwrap();
    assert_eq!(manifest["allowed_origins"], json!([format!("chrome-extension://{}/", "a".repeat(32))]));
    assert!(Path::new(manifest["path"].as_str().unwrap()).is_file());
    let config: Value = serde_json::from_str(&std::fs::read_to_string(data.join("config.json")).unwrap()).unwrap();
    assert!(config["claude"].as_str().unwrap().ends_with("sh"));
    let bad = Command::new(BIN).args(["install", "not-an-id"]).env("HOME", &root).output().unwrap();
    assert!(!bad.status.success());
}

fn call_with(home: &Path, env: &[(&str, &str)], request: &Value) -> Value {
    let mut command = Command::new(BIN);
    command.arg("chrome-extension://origin/").env("YOUTUBE_STUDY_HOME", home).stdin(Stdio::piped()).stdout(Stdio::piped());
    for (k, v) in env {
        command.env(k, v);
    }
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(&framed(request)).unwrap();
    let out = child.wait_with_output().unwrap().stdout;
    serde_json::from_slice(&out[4..]).unwrap()
}

/// A stand-in for the provider's token endpoint: answers every POST with fixed tokens.
fn fake_token_server() -> String {
    use std::io::{BufRead, BufReader, Read};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" { break; }
                if let Some(v) = line.to_lowercase().strip_prefix("content-length:") { length = v.trim().parse().unwrap_or(0); }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let reply = r#"{"access_token":"at-secret-1","refresh_token":"rt-secret-1","expires_in":3600,"account":{"email_address":"me@example.com"}}"#;
            let mut stream = stream;
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
        }
    });
    format!("http://127.0.0.1:{port}/token")
}

/// Plays the browser: follows the redirect back to the helper's callback.
fn browser_returns(url: &str, code: &str, state: &str) -> String {
    use std::io::Read;
    let auth = url::Url::parse(url).unwrap();
    let redirect = auth.query_pairs().find(|(k, _)| k == "redirect_uri").unwrap().1.into_owned();
    let redirect = url::Url::parse(&redirect).unwrap();
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", redirect.port().unwrap())).unwrap();
    write!(stream, "GET {}?code={code}&state={state} HTTP/1.1\r\nHost: localhost\r\n\r\n", redirect.path()).unwrap();
    let mut page = String::new();
    let _ = stream.read_to_string(&mut page);
    page
}

fn wait_for(home: &Path, env: &[(&str, &str)], want: &str) -> Value {
    for _ in 0..50 {
        let status = call_with(home, env, &json!({"type": "login_status", "provider": "claude_sub"}));
        if status["state"] == want { return status; }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("sign-in never reached {want}");
}

#[test]
fn subscription_sign_in_round_trip_keeps_tokens_in_the_helper() {
    let home = temp("signin");
    let token_url = fake_token_server();
    let env = [("YOUTUBE_STUDY_TOKEN_URL", token_url.as_str())];
    let start = call_with(&home, &env, &json!({"type": "login_start", "provider": "claude_sub"}));
    let url = start["url"].as_str().expect("a sign-in page").to_string();
    assert!(url.starts_with("https://claude.ai/oauth/authorize?") && url.contains("code_challenge_method=S256"), "{url}");
    assert_eq!(call_with(&home, &env, &json!({"type": "login_status", "provider": "claude_sub"}))["state"], "pending");

    let state = url::Url::parse(&url).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned();
    assert!(browser_returns(&url, "the-code", &state).contains("You're signed in"));
    let done = wait_for(&home, &env, "done");
    assert_eq!(done["label"], "me@example.com");
    let claude = done["providers"].as_array().unwrap().iter().find(|p| p["id"] == "claude_sub").unwrap().clone();
    assert_eq!((claude["connected"].clone(), claude["kind"].clone(), claude["hint"].clone()), (json!(true), json!("oauth"), json!("me@example.com")));
    let ping = call_with(&home, &env, &json!({"type": "ping"}));
    assert!(!ping.to_string().contains("secret"), "tokens must never reach the extension");
    assert!(std::fs::read_to_string(home.join("accounts.json")).unwrap().contains("rt-secret-1"));

    // A redirect carrying someone else's state is refused and saves nothing new.
    let again = call_with(&home, &env, &json!({"type": "login_start", "provider": "claude_sub"}));
    assert!(browser_returns(again["url"].as_str().unwrap(), "x", "forged").contains("out of date"));
    assert_eq!(wait_for(&home, &env, "error")["code"], "denied");

    // Cancelling makes the waiting helper let go of its port.
    let third = call_with(&home, &env, &json!({"type": "login_start", "provider": "claude_sub"}));
    call_with(&home, &env, &json!({"type": "login_cancel", "provider": "claude_sub"}));
    let port = url::Url::parse(&url::Url::parse(third["url"].as_str().unwrap()).unwrap().query_pairs()
        .find(|(k, _)| k == "redirect_uri").unwrap().1).unwrap().port().unwrap();
    let mut closed = false;
    for _ in 0..30 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_err() { closed = true; break; }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(closed, "the cancelled sign-in should stop listening");

    let out = call_with(&home, &env, &json!({"type": "account_remove", "provider": "claude_sub"}));
    assert_eq!(out["providers"].as_array().unwrap().iter().find(|p| p["id"] == "claude_sub").unwrap()["connected"], false);
    assert_eq!(call_with(&home, &env, &json!({"type": "login_start", "provider": "anthropic"}))["error"], "Unknown account.");
}
