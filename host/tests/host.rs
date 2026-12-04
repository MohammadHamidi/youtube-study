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
