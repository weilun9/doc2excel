//! Self-update from GitHub Releases (this edition's own repository).
//!
//! check()   -> asks the GitHub API for the latest release and compares versions.
//! install() -> downloads Doc2Excel-Setup-<ver>.exe, verifies its size and the
//!              sha256 digest GitHub reports for the asset, starts it detached
//!              with "/S /RESTART" (silent install, then relaunch) and exits.
//!
//! Only HTTPS download URLs for this repository on github.com are accepted.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{edition, llm};

pub fn api_url() -> String {
    format!("https://api.github.com/repos/{}/releases/latest", edition::REPO)
}

fn user_agent() -> String {
    format!("{}-updater", edition::APP_ID)
}

/// "v1.10.2" -> [1, 10, 2]; trailing zeros dropped (1.2 == 1.2.0).
pub fn parse_version(s: &str) -> Option<Vec<u64>> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    if s.is_empty() || !s.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let mut parts: Vec<u64> = s.split('.').map(|p| p.parse().unwrap_or(u64::MAX)).collect();
    while parts.len() > 1 && *parts.last().unwrap() == 0 {
        parts.pop();
    }
    Some(parts)
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!((parse_version(latest), parse_version(current)), (Some(l), Some(c)) if l > c)
}

pub fn allowed_url(u: &str) -> bool {
    let Ok(url) = url::Url::parse(u) else { return false };
    let prefix = format!("/{}/releases/download/", edition::REPO);
    url.scheme() == "https"
        && url.host_str().is_some_and(|h| h.eq_ignore_ascii_case("github.com"))
        && matches!(url.port(), None | Some(443))
        && url.username().is_empty()
        && url.password().is_none()
        && url.path().starts_with(&prefix)
        && !url.path().contains("..")
        && !u.contains("..")
}

/// Latest release info. Err when GitHub can't be read.
pub fn check(current: &str, fetch: &dyn Fn(&str) -> Result<String, String>) -> Result<Value, String> {
    if current == "dev" {
        return Ok(json!({"current": current, "dev": true, "update": false}));
    }
    let rel: Value = serde_json::from_str(&fetch(&api_url()).map_err(|e| format!("GitHub: {e}"))?)
        .map_err(|e| format!("GitHub: {e}"))?;
    let latest = rel.get("tag_name").and_then(Value::as_str).unwrap_or("").trim_start_matches(['v', 'V']).to_string();
    let mut info = json!({
        "current": current, "latest": latest, "update": false,
        "notes": rel.get("body").and_then(Value::as_str).unwrap_or(""),
        "page": rel.get("html_url").and_then(Value::as_str).unwrap_or(""),
    });
    if parse_version(&latest).is_none() || !is_newer(&latest, current) {
        return Ok(info);
    }
    let name = format!("{}-{}.exe", edition::SETUP_PREFIX, latest);
    let asset = rel
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find(|x| x.get("name").and_then(Value::as_str) == Some(name.as_str())));
    let Some(asset) = asset else { return Ok(info) }; // release without an installer
    info["update"] = json!(true);
    info["asset"] = json!(name);
    info["url"] = asset.get("browser_download_url").cloned().unwrap_or(json!(""));
    info["size"] = json!(asset.get("size").and_then(Value::as_u64).unwrap_or(0));
    info["digest"] = asset.get("digest").cloned().unwrap_or(json!(""));
    Ok(info)
}

fn fetch_text(url: &str) -> Result<String, String> {
    let r = llm::http_client(Duration::from_secs(15))
        .get(url)
        .header("User-Agent", user_agent())
        .header("Accept", "application/vnd.github+json")
        .send()
        .map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("HTTP Error {}", r.status().as_u16()));
    }
    r.text().map_err(|e| e.to_string())
}

/// Download the installer and verify size + sha256. Deletes it on mismatch.
pub fn download(info: &Value, dest_dir: &Path, progress: &dyn Fn(u64, u64), open: &dyn Fn(&str) -> Result<Box<dyn Read>, String>) -> Result<PathBuf, String> {
    let url = info.get("url").and_then(Value::as_str).unwrap_or("");
    let size = info.get("size").and_then(Value::as_u64).unwrap_or(0);
    let digest = info.get("digest").and_then(Value::as_str).unwrap_or("");
    if !allowed_url(url) {
        return Err(format!("refused download URL: {url}"));
    }
    let want = digest
        .strip_prefix("sha256:")
        .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or("release asset has no sha256 digest")?
        .to_lowercase();
    if size == 0 {
        return Err("release asset has no size".into());
    }
    let asset = info.get("asset").and_then(Value::as_str).unwrap_or("");
    if asset.is_empty() || Path::new(asset).file_name().map(|n| n.to_string_lossy() != asset).unwrap_or(true) {
        return Err("bad asset name".into());
    }
    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let path = dest_dir.join(asset);
    let result = (|| -> Result<(), String> {
        let mut r = open(url)?;
        let mut f = std::fs::File::create(&path).map_err(|e| e.to_string())?;
        let mut h = Sha256::new();
        let mut done = 0u64;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = r.read(&mut buf).map_err(|e| format!("download failed: {e}"))?;
            if n == 0 {
                break;
            }
            done += n as u64;
            if done > size {
                return Err("download is larger than expected".into());
            }
            h.update(&buf[..n]);
            f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            progress(done, size);
        }
        if done != size {
            return Err(format!("size mismatch: got {done} bytes, expected {size}"));
        }
        let got: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if got != want {
            return Err("sha256 mismatch: the download is damaged or was tampered with".into());
        }
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

fn open_download(url: &str) -> Result<Box<dyn Read>, String> {
    let r = llm::http_client(Duration::from_secs(600))
        .get(url)
        .header("User-Agent", user_agent())
        .send()
        .map_err(|e| format!("download failed: {e}"))?;
    if !r.status().is_success() {
        return Err(format!("download failed: HTTP Error {}", r.status().as_u16()));
    }
    Ok(Box::new(r))
}

/// Run the installer as an independent process that outlives this app.
fn launch_installer(path: &Path) -> Result<(), String> {
    let mut cmd = std::process::Command::new(path);
    cmd.args(["/S", "/RESTART"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED: u32 = 0x0000_0008 | 0x0000_0200; // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        cmd.creation_flags(DETACHED | 0x0100_0000); // + CREATE_BREAKAWAY_FROM_JOB
        if cmd.spawn().is_ok() {
            return Ok(());
        }
        cmd.creation_flags(DETACHED);
    }
    cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
}

struct State {
    info: Option<Value>,
    state: Value,
}

/// Holds the last check result and the state of a running install, for the
/// /api/update/* endpoints. install() only ever uses what check() found.
#[derive(Clone)]
pub struct Updater {
    pub current: String,
    s: Arc<Mutex<State>>,
}

impl Updater {
    pub fn new() -> Updater {
        Updater {
            current: edition::VERSION.to_string(),
            s: Arc::new(Mutex::new(State { info: None, state: json!({"state": "idle", "done": 0, "total": 0, "error": ""}) })),
        }
    }

    pub fn check(&self) -> Result<Value, String> {
        let info = check(&self.current, &fetch_text)?;
        self.s.lock().unwrap().info = Some(info.clone());
        Ok(info)
    }

    pub fn status(&self) -> Value {
        let mut st = self.s.lock().unwrap().state.clone();
        st["current"] = json!(self.current);
        st
    }

    /// Start the download + install in the background. False if there is no
    /// checked update or one is already running.
    pub fn install(&self) -> bool {
        let info = {
            let mut s = self.s.lock().unwrap();
            let Some(info) = s.info.clone().filter(|i| i.get("update") == Some(&json!(true))) else { return false };
            if matches!(s.state.get("state").and_then(Value::as_str), Some("downloading" | "installing")) {
                return false;
            }
            s.state = json!({"state": "downloading", "done": 0, "total": info.get("size").cloned().unwrap_or(json!(0)), "error": ""});
            info
        };
        let me = self.clone();
        std::thread::spawn(move || {
            let folder = std::env::temp_dir().join("doc2excel_update");
            if let Ok(rd) = std::fs::read_dir(&folder) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if n.starts_with(&format!("{}-", edition::SETUP_PREFIX)) && n.ends_with(".exe") {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
            let progress = |done: u64, total: u64| {
                let mut s = me.s.lock().unwrap();
                s.state["done"] = json!(done);
                s.state["total"] = json!(total);
            };
            let res = download(&info, &folder, &progress, &open_download).and_then(|p| {
                me.s.lock().unwrap().state["state"] = json!("installing");
                launch_installer(&p)
            });
            match res {
                Ok(()) => {
                    // exit so the installer can replace the exe (it waits for our lock)
                    std::thread::sleep(Duration::from_millis(1700));
                    std::process::exit(0);
                }
                Err(e) => {
                    let mut s = me.s.lock().unwrap();
                    s.state["state"] = json!("error");
                    s.state["error"] = json!(e);
                }
            }
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("1.10.0", "1.9.9"));
        assert!(!is_newer("1.2", "1.2.0"));
        assert!(!is_newer("garbage", "1.0.0"));
        assert_eq!(parse_version("v1.2.0"), Some(vec![1, 2]));
    }

    #[test]
    fn only_this_repositorys_release_downloads() {
        let ok = format!("https://github.com/{}/releases/download/v1.0.0/Doc2Excel-Setup-1.0.0.exe", edition::REPO);
        assert!(allowed_url(&ok));
        assert!(!allowed_url(&ok.replace("https", "http")));
        assert!(!allowed_url("https://github.com/evil/repo/releases/download/v1/x.exe"));
        assert!(!allowed_url(&ok.replace("github.com", "github.com.evil.io")));
        assert!(!allowed_url(&format!("https://github.com/{}/releases/download/../../x.exe", edition::REPO)));
    }

    #[test]
    fn check_finds_the_installer_and_digest() {
        let rel = json!({"tag_name": "v9.0.0", "html_url": "p", "assets": [
            {"name": "Doc2Excel-Setup-9.0.0.exe", "browser_download_url": "u", "size": 5, "digest": "sha256:00"}]});
        let info = check("1.0.0", &|_| Ok(rel.to_string())).unwrap();
        assert_eq!(info["update"], json!(true));
        assert_eq!(info["size"], json!(5));
        assert_eq!(check("dev", &|_| Err("no".into())).unwrap()["dev"], json!(true));
    }

    #[test]
    fn download_rejects_a_tampered_file() {
        let body = b"hello".to_vec();
        let info = json!({"url": format!("https://github.com/{}/releases/download/v1/Doc2Excel-Setup-1.exe", edition::REPO),
            "size": 5, "asset": "Doc2Excel-Setup-1.exe", "digest": format!("sha256:{}", "0".repeat(64))});
        let dir = std::env::temp_dir().join(format!("d2x_upd_{}", std::process::id()));
        let r = download(&info, &dir, &|_, _| {}, &|_| Ok(Box::new(std::io::Cursor::new(body.clone()))));
        assert!(r.unwrap_err().contains("sha256 mismatch"));
        assert!(!dir.join("Doc2Excel-Setup-1.exe").exists());
    }
}
