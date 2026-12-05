//! Paths and settings. Settings live in a `.env` file next to the exe; the
//! in-app settings screen writes back to it. API keys (SECRET_KEYS) are kept
//! in Windows Credential Manager instead (see keystore.rs): a key found in
//! plain text in .env is moved there on the next load and its line is blanked.
//! Without Credential Manager they stay in .env.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, RwLock};

use serde_json::{json, Map, Value};

use crate::{edition, keystore};

#[cfg(not(feature = "pro"))]
pub const SECRET_KEYS: &[&str] = &["LLM_API_KEY", "VISION_API_KEY"];
#[cfg(feature = "pro")]
pub const SECRET_KEYS: &[&str] = &["LLM_API_KEY", "VISION_API_KEY", "ERP_TOKEN"];

/// Setting names in the order the Python build lists them.
#[cfg(not(feature = "pro"))]
pub const KEYS: &[&str] = &[
    "LLM_BASE_URL", "LLM_API_KEY", "LLM_MODEL", "VISION_BASE_URL", "VISION_API_KEY", "VISION_MODEL",
    "OCR_MODE", "AI_MODE", "PHOTO_ENHANCE", "WATCH_DIR", "SERVER_PORT", "UI_LANG",
];
/// Pro adds the settings of its destinations (Python: destinations/specs.py):
/// SmartAcc DynaMod (the user's own 进单整理模板 stays on this PC, DynaMod's
/// blank import templates, the import-file folder, Location ID) and the AI ERP
/// connection (address + a scan token made in the ERP).
#[cfg(feature = "pro")]
pub const KEYS: &[&str] = &[
    "LLM_BASE_URL", "LLM_API_KEY", "LLM_MODEL", "VISION_BASE_URL", "VISION_API_KEY", "VISION_MODEL",
    "OCR_MODE", "AI_MODE", "PHOTO_ENHANCE", "WATCH_DIR", "SERVER_PORT", "UI_LANG",
    "DYNAMOD_WORKBOOK", "DYNAMOD_TEMPLATE_DIR", "DYNAMOD_OUT_DIR", "DYNAMOD_LOCATION", "ERP_URL", "ERP_TOKEN",
];

pub fn default(key: &str) -> String {
    match key {
        // Text LLM that turns OCR text into a table (OpenAI-compatible endpoint).
        "LLM_BASE_URL" => "https://api.deepseek.com".into(),
        "LLM_MODEL" => "deepseek-chat".into(),
        // auto = vision if configured and online, else local OCR | local | vision
        "OCR_MODE" => "auto".into(),
        // auto = AI when online and a key is set, else offline rules | online | offline
        "AI_MODE" => "auto".into(),
        // auto = clean up photos before OCR/AI (crop page, even out lighting) | off
        "PHOTO_ENHANCE" => "auto".into(),
        "WATCH_DIR" => docs_home().join("Inbox").to_string_lossy().into_owned(),
        "SERVER_PORT" => "8765".into(),
        "UI_LANG" => "zh".into(),
        #[cfg(feature = "pro")]
        "DYNAMOD_TEMPLATE_DIR" => r"C:\SmartAcc\DynaMod\Import Template".into(),
        #[cfg(feature = "pro")]
        "DYNAMOD_OUT_DIR" => r"C:\Opp".into(),
        #[cfg(feature = "pro")]
        "DYNAMOD_LOCATION" => "HQ".into(),
        _ => String::new(),
    }
}

pub fn is_key(k: &str) -> bool {
    KEYS.contains(&k)
}

pub fn is_secret(k: &str) -> bool {
    SECRET_KEYS.contains(&k)
}

// ---------------------------------------------------------------- paths
struct Paths {
    base: PathBuf,
    data: PathBuf,
    inbox: PathBuf,
    state: PathBuf,
}

static PATHS: OnceLock<RwLock<Paths>> = OnceLock::new();

fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => p,
    }
}

fn paths() -> &'static RwLock<Paths> {
    PATHS.get_or_init(|| {
        let base = std::env::var_os("D2X_BASE_DIR")
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)))
            .unwrap_or_else(|| PathBuf::from("."));
        let base = std::fs::canonicalize(&base).map(strip_verbatim).unwrap_or(base);
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(home);
        let data = local.join(edition::APP_ID);
        RwLock::new(Paths { base, inbox: data.join("inbox"), state: data.join("state.json"), data })
    })
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(|| ".".into())
}

pub fn base_dir() -> PathBuf {
    paths().read().unwrap().base.clone()
}
pub fn env_path() -> PathBuf {
    base_dir().join(".env")
}
pub fn data_dir() -> PathBuf {
    paths().read().unwrap().data.clone()
}
pub fn inbox_dir() -> PathBuf {
    paths().read().unwrap().inbox.clone()
}
pub fn state_path() -> PathBuf {
    paths().read().unwrap().state.clone()
}
pub fn docs_home() -> PathBuf {
    home().join("Documents").join(edition::APP_ID)
}

/// CLI mode keeps its documents in a throw-away folder.
pub fn use_temp_data(dir: &Path) {
    let mut p = paths().write().unwrap();
    p.inbox = dir.join("inbox");
    p.state = dir.join("state.json");
}

// ---------------------------------------------------------------- values
static LOCK: Mutex<()> = Mutex::new(());
static VALUES: RwLock<Option<BTreeMap<String, String>>> = RwLock::new(None);

pub fn parse_env(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || !line.contains('=') {
            continue;
        }
        let (k, v) = line.split_once('=').unwrap();
        let mut v = v.trim();
        if v.len() >= 2 && (v.starts_with('"') && v.ends_with('"') || v.starts_with('\'') && v.ends_with('\'')) {
            v = &v[1..v.len() - 1];
        }
        out.insert(k.trim().to_string(), v.to_string());
    }
    out
}

fn read_env_file() -> String {
    let t = std::fs::read_to_string(env_path()).unwrap_or_default();
    t.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(t)
}

/// Credential name, one set of keys per settings file (install folder).
fn target(key: &str) -> String {
    format!("{}:{}:{}", edition::APP_ID, key, base_dir().display())
}

/// Set KEY=value in .env, keeping comments and unknown lines. Caller holds LOCK.
fn write_env_lines(updates: &BTreeMap<String, String>, append: bool) {
    let text = read_env_file();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut pending = updates.clone();
    for line in lines.iter_mut() {
        let s = line.trim();
        if !s.is_empty() && !s.starts_with('#') && s.contains('=') {
            let k = s.split_once('=').unwrap().0.trim().to_string();
            if let Some(v) = pending.remove(&k) {
                *line = format!("{k}={v}");
            }
        }
    }
    if append {
        // Keep the caller's order stable: settings order, then anything else.
        for k in KEYS {
            if let Some(v) = pending.remove(*k) {
                lines.push(format!("{k}={v}"));
            }
        }
        for (k, v) in pending {
            lines.push(format!("{k}={v}"));
        }
    }
    let _ = std::fs::write(env_path(), lines.join("\n") + "\n");
}

/// Put keys into Credential Manager. False when it is unavailable or fails;
/// the caller then keeps .env.
fn store_secrets(secrets: &BTreeMap<String, String>) -> bool {
    if !keystore::available() {
        return false;
    }
    for (k, v) in secrets {
        let comment = format!("{} {} ({})", edition::APP_ID, k, base_dir().display());
        if let Err(e) = keystore::put(&target(k), v, &comment) {
            eprintln!("keystore: {e}");
            return false;
        }
    }
    true
}

pub fn key_storage() -> &'static str {
    if keystore::available() {
        "credman"
    } else {
        "env"
    }
}

pub fn load() -> BTreeMap<String, String> {
    let _g = LOCK.lock().unwrap();
    let mut vals: BTreeMap<String, String> = KEYS.iter().map(|k| (k.to_string(), default(k))).collect();
    let file_vals = parse_env(&read_env_file());
    for (k, v) in &file_vals {
        vals.insert(k.clone(), v.clone());
    }
    // Plain-text keys in .env (hand-edited, or from an older version): move
    // them into Credential Manager and blank them in the file.
    let mut plain: BTreeMap<String, String> = SECRET_KEYS
        .iter()
        .filter_map(|k| file_vals.get(*k).filter(|v| !v.is_empty()).map(|v| (k.to_string(), v.clone())))
        .collect();
    if !plain.is_empty() && store_secrets(&plain) {
        write_env_lines(&plain.keys().map(|k| (k.clone(), String::new())).collect(), false);
        plain.clear();
    }
    if keystore::available() {
        for k in SECRET_KEYS {
            if !plain.contains_key(*k) {
                let v = keystore::get(&target(k)).unwrap_or_else(|e| {
                    eprintln!("keystore: {e}");
                    String::new()
                });
                vals.insert(k.to_string(), v);
            }
        }
    }
    for k in KEYS {
        // D2X_<KEY> environment variables override .env (testing)
        if let Ok(v) = std::env::var(format!("D2X_{k}")) {
            if !v.is_empty() {
                vals.insert(k.to_string(), v);
            }
        }
    }
    for k in ["WATCH_DIR", "SERVER_PORT", "UI_LANG", "OCR_MODE", "AI_MODE", "PHOTO_ENHANCE", "LLM_BASE_URL", "LLM_MODEL"] {
        if vals.get(k).map_or(true, |v| v.is_empty()) {
            vals.insert(k.to_string(), default(k));
        }
    }
    *VALUES.write().unwrap() = Some(vals.clone());
    vals
}

pub fn get(key: &str) -> String {
    if VALUES.read().unwrap().is_none() {
        load();
    }
    VALUES.read().unwrap().as_ref().and_then(|v| v.get(key).cloned()).unwrap_or_else(|| default(key))
}

/// Update settings in .env, keeping comments and unknown lines intact.
/// API keys go to Credential Manager (an empty value deletes the key).
pub fn save(updates: &BTreeMap<String, String>) {
    {
        let _g = LOCK.lock().unwrap();
        let mut pending: BTreeMap<String, String> =
            updates.iter().filter(|(k, _)| is_key(k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        let secrets: BTreeMap<String, String> =
            pending.iter().filter(|(k, _)| is_secret(k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        if !secrets.is_empty() && store_secrets(&secrets) {
            for k in secrets.keys() {
                pending.remove(k);
            }
            if env_path().exists() {
                write_env_lines(&secrets.keys().map(|k| (k.clone(), String::new())).collect(), false);
            }
        }
        if !pending.is_empty() {
            write_env_lines(&pending, true);
        }
    }
    load();
}

/// Settings for the UI. Secrets are never sent back, only whether set.
pub fn public_settings() -> Value {
    let vals = load();
    let mut out = Map::new();
    for k in KEYS {
        if !is_secret(k) {
            out.insert(k.to_string(), json!(vals.get(*k).cloned().unwrap_or_default()));
        }
    }
    for k in SECRET_KEYS {
        out.insert(format!("{k}_SET"), json!(vals.get(*k).is_some_and(|v| !v.is_empty())));
    }
    out.insert("ENV_PATH".into(), json!(env_path().to_string_lossy()));
    out.insert("KEY_STORAGE".into(), json!(key_storage()));
    Value::Object(out)
}

pub fn ensure_dirs() {
    let _ = std::fs::create_dir_all(inbox_dir());
    let w = get("WATCH_DIR");
    if !w.is_empty() {
        let _ = std::fs::create_dir_all(w);
    }
}
