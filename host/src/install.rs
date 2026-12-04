// `youtube-study-host install <extension-id> [--claude PATH]`: copy this binary to the per-user
// data folder, remember where Claude Code is, and register the helper with Chrome.
use crate::store;
use serde_json::{json, Map};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const HOST: &str = "com.youtube_study.claude";

pub fn run(args: &[String]) -> Result<(), String> {
    let id = args.first().ok_or("Usage: youtube-study-host install <extension-id> [--claude PATH]")?;
    if id.len() != 32 || !id.chars().all(|c| ('a'..='p').contains(&c)) {
        return Err("Copy the 32-letter extension ID from chrome://extensions.".into());
    }
    let wanted = args.windows(2).find(|w| w[0] == "--claude").map(|w| w[1].clone()).unwrap_or_else(|| "claude".into());
    let claude = which(&wanted);
    let (data, manifest_dir) = folders()?;
    fs::create_dir_all(&data).map_err(|e| format!("Could not create {}: {e}", data.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&data, fs::Permissions::from_mode(0o700));
    }

    let binary = data.join(if cfg!(windows) { "youtube-study-host.exe" } else { "youtube-study-host" });
    let me = env::current_exe().map_err(|e| e.to_string())?;
    if fs::canonicalize(&me).ok() != fs::canonicalize(&binary).ok() {
        // Remove first: overwriting a running or signed binary in place can fail.
        let _ = fs::remove_file(&binary);
        fs::copy(&me, &binary).map_err(|e| format!("Could not copy the helper to {}: {e}", binary.display()))?;
    }
    for old in ["host.py", "launch", "launch.bat"] {
        let _ = fs::remove_file(data.join(old)); // the Python helper this binary replaces
    }

    std::env::set_var("YOUTUBE_STUDY_HOME", &data);
    let mut config: Map<String, serde_json::Value> = store::read_json("config.json"); // keep earlier settings
    config.insert("claude".into(), json!(claude.as_ref().map(|p| p.display().to_string())));
    config.insert("path".into(), json!(env::var("PATH").unwrap_or_default()));
    // Gemini sign-in uses Google's installed-app client, supplied like 9Router's .env does.
    for (var, key) in [("GOOGLE_OAUTH_CLIENT_ID", "google_client_id"), ("GOOGLE_OAUTH_CLIENT_SECRET", "google_client_secret")] {
        if let Ok(value) = env::var(var) {
            if !value.is_empty() {
                config.insert(key.into(), json!(value));
            }
        }
    }
    store::write_json("config.json", &config).map_err(|e| format!("Could not save the helper settings: {e}"))?;

    let manifest = json!({
        "name": HOST,
        "description": "YouTube Study helper",
        "path": binary.display().to_string(),
        "type": "stdio",
        "allowed_origins": [format!("chrome-extension://{id}/")],
    });
    fs::create_dir_all(&manifest_dir).map_err(|e| e.to_string())?;
    let manifest_path = manifest_dir.join(format!("{HOST}.json"));
    fs::write(&manifest_path, serde_json::to_string_pretty(&manifest).unwrap() + "\n")
        .map_err(|e| format!("Could not write {}: {e}", manifest_path.display()))?;
    register(&manifest_path)?;

    println!("Registered YouTube Study at {}", manifest_path.display());
    match claude {
        Some(path) => println!("Claude Code: {}", path.display()),
        None => println!("Claude Code wasn't found, so only your connected API accounts will work. Install Claude Code and run this again to use it."),
    }
    if config.get("google_client_id").is_none() {
        println!("Gemini sign-in is off: set GOOGLE_OAUTH_CLIENT_ID and GOOGLE_OAUTH_CLIENT_SECRET (the values 9Router uses) and run this again to turn it on.");
    }
    Ok(())
}

/// (data folder, Chrome's NativeMessagingHosts folder). Environment overrides keep tests off
/// the real Chrome profile.
fn folders() -> Result<(PathBuf, PathBuf), String> {
    let home = || env::var_os("HOME").map(PathBuf::from).ok_or("HOME is not set.");
    if cfg!(windows) {
        let data = match env::var_os("YOUTUBE_STUDY_INSTALL_ROOT") {
            Some(root) => PathBuf::from(root),
            None => PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is not set.")?).join("YouTube Study"),
        };
        return Ok((data.clone(), data)); // the registry points Chrome at the manifest
    }
    if cfg!(target_os = "macos") {
        let home = home()?;
        return Ok((home.join("Library/Application Support/YouTube Study"),
                   home.join("Library/Application Support/Google/Chrome/NativeMessagingHosts")));
    }
    let base = |var: &str, fallback: &str| -> Result<PathBuf, String> {
        Ok(env::var_os(var).map(PathBuf::from).unwrap_or(home()?.join(fallback)))
    };
    let chrome = env::var_os("CHROME_CONFIG_HOME").map(PathBuf::from).map_or_else(|| base("XDG_CONFIG_HOME", ".config"), Ok)?;
    Ok((base("XDG_DATA_HOME", ".local/share")?.join("youtube-study"), chrome.join("google-chrome/NativeMessagingHosts")))
}

fn register(manifest: &Path) -> Result<(), String> {
    if !cfg!(windows) || env::var_os("YOUTUBE_STUDY_INSTALL_ROOT").is_some() {
        return Ok(());
    }
    let key = format!(r"HKCU\Software\Google\Chrome\NativeMessagingHosts\{HOST}");
    let ok = std::process::Command::new("reg")
        .args(["add", &key, "/ve", "/t", "REG_SZ", "/d", &manifest.display().to_string(), "/f"])
        .status().map(|s| s.success()).unwrap_or(false);
    if ok { Ok(()) } else { Err("Could not write the Chrome native messaging registry key for the current user.".into()) }
}

/// The program as the shell would find it: a path as given, else the first match on PATH
/// (trying PATHEXT on Windows, where Claude Code may be claude.cmd).
fn which(program: &str) -> Option<PathBuf> {
    let direct = PathBuf::from(program);
    if direct.components().count() > 1 {
        return direct.is_file().then(|| fs::canonicalize(&direct).unwrap_or(direct));
    }
    let exts: Vec<String> = if cfg!(windows) {
        env::var("PATHEXT").unwrap_or(".EXE;.CMD;.BAT".into()).split(';').map(String::from).collect()
    } else {
        vec![String::new()]
    };
    let mut dirs: Vec<PathBuf> = env::var_os("PATH").map(|p| env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(home) = env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/bin")); // where Claude Code's installer puts it
    }
    dirs.iter().flat_map(|d| exts.iter().map(move |e| d.join(format!("{program}{e}")))).find(|p| p.is_file())
}

