//! Paths and settings. ONE set per Windows user, whatever folder the exe runs
//! from: `%LOCALAPPDATA%\<settings id>\settings.env`, and API keys
//! (SECRET_KEYS) in Windows Credential Manager as `<settings id>:<KEY>`.
//! A key found in plain text in the file is moved to Credential Manager on the
//! next load and its line is blanked; without Credential Manager keys stay in
//! the file.
//!
//! Up to 1.5.x both lived beside the exe (`<exe folder>\.env`, credentials
//! `Doc2Excel:<KEY>:<exe folder>`), so a copy run from another folder (a test
//! build in dist\, a portable exe, another install folder) had its own, empty
//! settings. The first load without settings.env moves the old ones over: for
//! every key the newest credential or plain-text value, for every setting the
//! newest non-default value from any old .env (see `merge_legacy`).
//!
//! Development builds use their own settings id (see edition::settings_id).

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
    "DYNAMOD_WORKBOOK", "DYNAMOD_TEMPLATE_DIR", "DYNAMOD_OUT_DIR", "DYNAMOD_LOCATION", "DYNAMOD_STOCK_FILE", "ERP_URL", "ERP_TOKEN",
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
    settings: PathBuf,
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
        let data = local.join(edition::settings_id());
        // D2X_SETTINGS_DIR: tests keep their settings file in a temp folder
        let settings = std::env::var_os("D2X_SETTINGS_DIR").map(PathBuf::from).unwrap_or_else(|| data.clone());
        RwLock::new(Paths {
            base,
            settings: settings.join(SETTINGS_FILE),
            inbox: data.join("inbox"),
            state: data.join("state.json"),
            data,
        })
    })
}

pub const SETTINGS_FILE: &str = "settings.env";

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(|| ".".into())
}

/// The folder the exe runs from.
pub fn base_dir() -> PathBuf {
    paths().read().unwrap().base.clone()
}
/// The settings file (per Windows user, not per exe folder).
pub fn env_path() -> PathBuf {
    paths().read().unwrap().settings.clone()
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

fn read_text(path: &Path) -> String {
    let t = std::fs::read_to_string(path).unwrap_or_default();
    t.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(t)
}

fn read_env_file() -> String {
    read_text(&env_path())
}

/// Credential name of a key: one per Windows user and settings id.
fn target(key: &str) -> String {
    format!("{}:{}", edition::settings_id(), key)
}

/// Set KEY=value in the settings file, keeping comments and unknown lines. Caller holds LOCK.
fn write_env_lines(updates: &BTreeMap<String, String>, append: bool) {
    write_lines_at(&env_path(), updates, append)
}

fn write_lines_at(path: &Path, updates: &BTreeMap<String, String>, append: bool) {
    let text = read_text(path);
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
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, lines.join("\n") + "\n");
}

/// Put keys into Credential Manager. False when it is unavailable or fails;
/// the caller then keeps .env.
fn store_secrets(secrets: &BTreeMap<String, String>) -> bool {
    if !keystore::available() {
        return false;
    }
    for (k, v) in secrets {
        let comment = format!("{} {}", edition::NAME, k);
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

// ---------------------------------------------------------------- moving old per-folder settings

/// A key found in an old per-folder credential `<id>:<KEY>:<folder>`.
#[derive(Clone, Debug)]
pub(crate) struct OldKey {
    pub key: String,
    pub value: String,
    pub written: u64,
}

/// `<id>:<KEY>:<folder>` -> (KEY, folder); None for anything else (including
/// the new `<id>:<KEY>`). The folder itself contains ':' (C:\...).
pub(crate) fn parse_old_target(prefix: &str, target: &str) -> Option<(String, String)> {
    let rest = target.strip_prefix(prefix)?;
    let (key, folder) = rest.split_once(':')?;
    (is_secret(key) && !folder.is_empty()).then(|| (key.to_string(), folder.to_string()))
}

/// What to carry over from the old places. `envs`: each old .env as parsed,
/// with its modification time; `keys`: old per-folder credentials.
/// * a setting: the newest .env that has it set to something other than the
///   default (an installer-made .env full of defaults never wins);
/// * a key: the most recently written value, credential or plain text.
pub(crate) fn merge_legacy(
    envs: &[(BTreeMap<String, String>, u64)],
    keys: &[OldKey],
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut newest_first: Vec<&(BTreeMap<String, String>, u64)> = envs.iter().collect();
    newest_first.sort_by(|a, b| b.1.cmp(&a.1));
    let mut settings = BTreeMap::new();
    for k in KEYS.iter().filter(|k| !is_secret(k)) {
        let found = newest_first.iter().find_map(|(vals, _)| {
            vals.get(*k).map(|v| v.trim()).filter(|v| !v.is_empty() && *v != default(k)).map(str::to_string)
        });
        if let Some(v) = found {
            settings.insert(k.to_string(), v);
        }
    }
    let mut secrets = BTreeMap::new();
    for k in SECRET_KEYS {
        let creds = keys.iter().filter(|o| o.key == *k && !o.value.is_empty()).map(|o| (o.value.as_str(), o.written));
        let plain = envs.iter().filter_map(|(vals, t)| vals.get(*k).filter(|v| !v.is_empty()).map(|v| (v.as_str(), *t)));
        if let Some((v, _)) = creds.chain(plain).max_by_key(|(_, t)| *t) {
            secrets.insert(k.to_string(), v.to_string());
        }
    }
    (settings, secrets)
}

fn mtime_secs(p: &Path) -> u64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// First load without a settings file: build it from the old per-folder
/// settings (the .env beside this exe and beside every exe that ever stored a
/// key) and move their keys to the per-user names. Old files and credentials
/// stay (an older version still finds them) except that plain-text keys in
/// old .env files are blanked once they are safely in Credential Manager.
/// Caller holds LOCK.
fn migrate_legacy() {
    let prefix = format!("{}:", edition::settings_id());
    let mut old_keys = Vec::new();
    let mut folders: Vec<PathBuf> = vec![base_dir()];
    match keystore::list(&prefix) {
        Ok(entries) => {
            for e in entries {
                if let Some((key, folder)) = parse_old_target(&prefix, &e.target) {
                    folders.push(PathBuf::from(&folder));
                    old_keys.push(OldKey { key, value: e.value, written: e.written });
                }
            }
        }
        Err(e) => eprintln!("settings: could not list old keys: {e}"),
    }
    let mut seen = std::collections::HashSet::new();
    let mut envs: Vec<(PathBuf, BTreeMap<String, String>, u64)> = Vec::new();
    for f in folders {
        let p = f.join(".env");
        if p.is_file() && seen.insert(p.to_string_lossy().to_lowercase()) {
            envs.push((p.clone(), parse_env(&read_text(&p)), mtime_secs(&p)));
        }
    }
    let parsed: Vec<(BTreeMap<String, String>, u64)> = envs.iter().map(|(_, v, t)| (v.clone(), *t)).collect();
    let (settings, secrets) = merge_legacy(&parsed, &old_keys);
    let in_store = secrets.is_empty() || store_secrets(&secrets);
    let mut lines = vec![
        format!("# {} settings (one set per Windows user). Edit in the app: Settings.", edition::NAME),
        format!("# API keys are in Windows Credential Manager as {}:<KEY>.", edition::settings_id()),
    ];
    if !envs.is_empty() || !old_keys.is_empty() {
        lines.push(format!(
            "# Moved from older versions: {} setting(s), {} key(s), from {}.",
            settings.len(),
            secrets.len(),
            envs.iter().map(|(p, _, _)| p.display().to_string()).collect::<Vec<_>>().join(", ")
        ));
    }
    for k in KEYS {
        if let Some(v) = settings.get(*k) {
            lines.push(format!("{k}={v}"));
        } else if !in_store {
            if let Some(v) = secrets.get(*k) {
                lines.push(format!("{k}={v}")); // no Credential Manager: keys stay in the file
            }
        }
    }
    let path = env_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&path, lines.join("\n") + "\n") {
        eprintln!("settings: cannot write {}: {e}", path.display());
        return;
    }
    if in_store {
        for (p, vals, _) in &envs {
            let blank: BTreeMap<String, String> = SECRET_KEYS
                .iter()
                .filter(|k| vals.get(**k).is_some_and(|v| !v.is_empty()))
                .map(|k| (k.to_string(), String::new()))
                .collect();
            if !blank.is_empty() {
                write_lines_at(p, &blank, false);
            }
        }
    }
    eprintln!(
        "settings: created {} ({} setting(s), {} key(s) from {} old file(s) / {} old key entries)",
        path.display(),
        settings.len(),
        secrets.len(),
        envs.len(),
        old_keys.len()
    );
}

pub fn load() -> BTreeMap<String, String> {
    let _g = LOCK.lock().unwrap();
    if !env_path().exists() {
        migrate_legacy();
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)], t: u64) -> (BTreeMap<String, String>, u64) {
        (pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), t)
    }
    fn old(key: &str, value: &str, written: u64) -> OldKey {
        OldKey { key: key.into(), value: value.into(), written }
    }

    #[test]
    fn old_target_names() {
        let p = "Doc2Excel:";
        assert_eq!(
            parse_old_target(p, r"Doc2Excel:LLM_API_KEY:F:\dev\doc2excel\dist"),
            Some(("LLM_API_KEY".into(), r"F:\dev\doc2excel\dist".into()))
        );
        assert_eq!(parse_old_target(p, "Doc2Excel:LLM_API_KEY"), None, "new per-user name is not old");
        assert_eq!(parse_old_target(p, r"Doc2Excel:NOT_A_KEY:C:\x"), None);
        assert_eq!(parse_old_target(p, r"Doc2Excel-dev:LLM_API_KEY:C:\x"), None, "dev builds stay apart");
    }

    // The case that broke: the user's real settings were in an old test-build
    // folder; the installed app's .env was newer but full of defaults.
    #[test]
    fn real_settings_win_over_a_newer_file_of_defaults() {
        let dist = env(&[("LLM_MODEL", "deepseek-flash"), ("VISION_MODEL", "gemini-3.5-flash-lite"), ("UI_LANG", "en")], 100);
        let installed = env(&[("LLM_MODEL", "deepseek-chat"), ("VISION_MODEL", ""), ("OCR_MODE", "auto")], 200);
        let (s, k) = merge_legacy(&[installed, dist], &[old("LLM_API_KEY", "sk-real", 90)]);
        assert_eq!(s.get("LLM_MODEL").map(String::as_str), Some("deepseek-flash"));
        assert_eq!(s.get("VISION_MODEL").map(String::as_str), Some("gemini-3.5-flash-lite"));
        assert_eq!(s.get("UI_LANG").map(String::as_str), Some("en"));
        assert!(!s.contains_key("OCR_MODE"), "defaults are not copied");
        assert_eq!(k.get("LLM_API_KEY").map(String::as_str), Some("sk-real"));
    }

    #[test]
    fn newest_change_wins() {
        let a = env(&[("LLM_MODEL", "model-old")], 100);
        let b = env(&[("LLM_MODEL", "model-new"), ("VISION_API_KEY", "vk-plain")], 300);
        let keys = [old("LLM_API_KEY", "sk-a", 50), old("LLM_API_KEY", "sk-b", 250), old("VISION_API_KEY", "vk-cred", 200)];
        let (s, k) = merge_legacy(&[a, b], &keys);
        assert_eq!(s.get("LLM_MODEL").map(String::as_str), Some("model-new"));
        assert_eq!(k.get("LLM_API_KEY").map(String::as_str), Some("sk-b"), "newest credential");
        assert_eq!(k.get("VISION_API_KEY").map(String::as_str), Some("vk-plain"), "newer plain text beats older credential");
    }

    #[test]
    fn nothing_old_means_nothing_moved() {
        let (s, k) = merge_legacy(&[], &[]);
        assert!(s.is_empty() && k.is_empty());
        let (s, k) = merge_legacy(&[env(&[("LLM_API_KEY", ""), ("LLM_MODEL", "deepseek-chat")], 1)], &[old("LLM_API_KEY", "", 5)]);
        assert!(s.is_empty() && k.is_empty(), "empty values and defaults are ignored");
    }
}
