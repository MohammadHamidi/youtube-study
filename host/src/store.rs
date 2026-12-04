// The helper's own folder: config.json (where Claude Code is) and accounts.json (API keys).
// Keys live only here, never in Chrome; replies to the extension carry a masked hint instead.
use serde_json::{json, Map, Value};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// YOUTUBE_STUDY_HOME wins (tests, development); otherwise the folder holding this binary,
/// which after `install` is the per-user data folder.
pub fn home() -> PathBuf {
    if let Some(dir) = std::env::var_os("YOUTUBE_STUDY_HOME") {
        return PathBuf::from(dir);
    }
    std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("."))
}

pub fn read_json(name: &str) -> Map<String, Value> {
    fs::read_to_string(home().join(name)).ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// Written to a temporary file then renamed, so a crash never leaves half a key file.
/// On Unix the file is readable by this user only.
pub fn write_json(name: &str, value: &Map<String, Value>) -> std::io::Result<()> {
    let dir = home();
    fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!(".{name}.tmp"));
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(serde_json::to_string_pretty(&Value::Object(value.clone()))?.as_bytes())?;
    file.sync_all()?;
    fs::rename(tmp, dir.join(name))
}

pub fn key_for(provider: &str) -> Option<String> {
    read_json("accounts.json").get(provider)?.get("key")?.as_str().map(String::from)
}

/// Runs `f` while holding the accounts lock, so separate helper processes (Chrome starts one per
/// request) never interleave a read-modify-write of accounts.json or spend one refresh token twice.
/// A lock older than a minute is from a process that died and is taken over.
pub fn with_lock<T>(f: impl FnOnce() -> T) -> T {
    let dir = home();
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(".accounts.lock");
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut held = false;
    while Instant::now() < deadline {
        if fs::OpenOptions::new().write(true).create_new(true).open(&path).is_ok() {
            held = true;
            break;
        }
        let stale = fs::metadata(&path).and_then(|m| m.modified())
            .map(|t| t.elapsed().unwrap_or_default() > Duration::from_secs(60)).unwrap_or(false);
        if stale {
            let _ = fs::remove_file(&path);
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    struct Release(Option<PathBuf>);
    impl Drop for Release {
        fn drop(&mut self) {
            if let Some(p) = &self.0 {
                let _ = fs::remove_file(p);
            }
        }
    }
    let _release = Release(held.then_some(path));
    f()
}

pub fn update_accounts(change: impl FnOnce(&mut Map<String, Value>)) -> std::io::Result<()> {
    with_lock(|| {
        let mut accounts = read_json("accounts.json");
        change(&mut accounts);
        write_json("accounts.json", &accounts)
    })
}

pub fn save_key(provider: &str, key: &str) -> std::io::Result<()> {
    update_accounts(|a| { a.insert(provider.into(), json!({ "key": key })); })
}

pub fn remove_key(provider: &str) -> std::io::Result<()> {
    update_accounts(|a| { a.remove(provider); })
}

/// "…a1b2": enough to tell two keys apart, never enough to use one.
pub fn hint(key: &str) -> String {
    let tail: String = key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn hint_shows_only_the_last_four() {
        assert_eq!(super::hint("sk-abcdef123456"), "…3456");
        assert_eq!(super::hint("ab"), "…ab");
    }
}
