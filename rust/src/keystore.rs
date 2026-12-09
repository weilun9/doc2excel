//! API keys in Windows Credential Manager (generic credentials, DPAPI under the
//! user's login). Same format as the Python build (UTF-16LE blob, user name
//! "Doc2Excel", persist = local machine), so stored keys carry over; `list`
//! finds the old per-folder entries config.rs moves to per-user names.
//!
//! D2X_KEYSTORE=memory keeps keys in this process (tests); =off disables the
//! store and config.rs keeps keys in .env.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

pub const MAX_CHARS: usize = 1200;

/// memory backend: target -> (value, write sequence number standing in for a time)
static MEMORY: Mutex<Option<HashMap<String, (String, u64)>>> = Mutex::new(None);
static SEQ: AtomicU64 = AtomicU64::new(1);
static CACHE: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

#[derive(Debug)]
pub struct KeystoreError(pub String);
impl std::fmt::Display for KeystoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(PartialEq)]
enum Backend {
    CredMan,
    Memory,
    None,
}

fn backend() -> Backend {
    match std::env::var("D2X_KEYSTORE").unwrap_or_default().to_lowercase().as_str() {
        "memory" => Backend::Memory,
        "off" => Backend::None,
        _ if cfg!(windows) => Backend::CredMan,
        _ => Backend::None,
    }
}

pub fn available() -> bool {
    backend() != Backend::None
}

pub fn get(target: &str) -> Result<String, KeystoreError> {
    match backend() {
        Backend::Memory => Ok(MEMORY.lock().unwrap().as_ref().and_then(|m| m.get(target).map(|v| v.0.clone())).unwrap_or_default()),
        Backend::None => Ok(String::new()),
        Backend::CredMan => {
            if let Some(v) = CACHE.lock().unwrap().as_ref().and_then(|m| m.get(target).cloned()) {
                return Ok(v);
            }
            let v = win::read(target)?;
            CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(target.to_string(), v.clone());
            Ok(v)
        }
    }
}

/// Store a value; an empty value deletes the entry.
pub fn put(target: &str, value: &str, comment: &str) -> Result<(), KeystoreError> {
    if value.chars().count() > MAX_CHARS {
        return Err(KeystoreError("key is too long for Credential Manager".into()));
    }
    match backend() {
        Backend::Memory => {
            let mut m = MEMORY.lock().unwrap();
            let m = m.get_or_insert_with(HashMap::new);
            if value.is_empty() {
                m.remove(target);
            } else {
                m.insert(target.to_string(), (value.to_string(), SEQ.fetch_add(1, Ordering::SeqCst)));
            }
            Ok(())
        }
        Backend::None => Err(KeystoreError("Credential Manager is not available".into())),
        Backend::CredMan => {
            let r = win::write(target, value, comment);
            if let Some(c) = CACHE.lock().unwrap().as_mut() {
                c.remove(target);
            }
            r
        }
    }
}

/// One stored entry: target name, value, when it was last written (seconds
/// since 1970; the memory backend uses an increasing counter instead).
pub struct Entry {
    pub target: String,
    pub value: String,
    pub written: u64,
}

/// Every entry whose target starts with `prefix` (old per-folder keys, for
/// moving them to the per-user names). Empty when there is no store.
pub fn list(prefix: &str) -> Result<Vec<Entry>, KeystoreError> {
    match backend() {
        Backend::Memory => Ok(MEMORY
            .lock()
            .unwrap()
            .as_ref()
            .map(|m| {
                m.iter()
                    .filter(|(t, _)| t.starts_with(prefix))
                    .map(|(t, (v, s))| Entry { target: t.clone(), value: v.clone(), written: *s })
                    .collect()
            })
            .unwrap_or_default()),
        Backend::None => Ok(Vec::new()),
        Backend::CredMan => win::list(prefix),
    }
}

#[cfg(windows)]
mod win {
    use super::{Entry, KeystoreError};
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME};
    use windows::Win32::Security::Credentials::{
        CredDeleteW, CredEnumerateW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn blob_text(c: &CREDENTIALW) -> String {
        if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
            return String::new();
        }
        let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
        let units: Vec<u16> = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        String::from_utf16_lossy(&units)
    }

    /// FILETIME (100 ns since 1601) -> seconds since 1970.
    fn unix_secs(ft: FILETIME) -> u64 {
        let t = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
        t.saturating_sub(116_444_736_000_000_000) / 10_000_000
    }

    pub fn list(prefix: &str) -> Result<Vec<Entry>, KeystoreError> {
        let filter = wide(&format!("{prefix}*"));
        let mut count: u32 = 0;
        let mut creds: *mut *mut CREDENTIALW = std::ptr::null_mut();
        let mut out = Vec::new();
        unsafe {
            if let Err(e) = CredEnumerateW(PCWSTR(filter.as_ptr()), None, &mut count, &mut creds) {
                if e.code() == ERROR_NOT_FOUND.to_hresult() {
                    return Ok(out);
                }
                return Err(KeystoreError(format!("Credential Manager list failed: {}", e.message())));
            }
            for i in 0..count as usize {
                let c = &**creds.add(i);
                if c.Type != CRED_TYPE_GENERIC {
                    continue;
                }
                let target = c.TargetName.to_string().unwrap_or_default();
                if target.starts_with(prefix) {
                    out.push(Entry { target, value: blob_text(c), written: unix_secs(c.LastWritten) });
                }
            }
            CredFree(creds as *const _);
        }
        Ok(out)
    }

    pub fn read(target: &str) -> Result<String, KeystoreError> {
        let t = wide(target);
        let mut p: *mut CREDENTIALW = std::ptr::null_mut();
        unsafe {
            if let Err(e) = CredReadW(PCWSTR(t.as_ptr()), CRED_TYPE_GENERIC, None, &mut p) {
                if e.code() == ERROR_NOT_FOUND.to_hresult() {
                    return Ok(String::new());
                }
                return Err(KeystoreError(format!("Credential Manager read failed: {}", e.message())));
            }
            let v = blob_text(&*p);
            CredFree(p as *const _);
            Ok(v)
        }
    }

    pub fn write(target: &str, value: &str, comment: &str) -> Result<(), KeystoreError> {
        let mut t = wide(target);
        unsafe {
            if value.is_empty() {
                return match CredDeleteW(PCWSTR(t.as_ptr()), CRED_TYPE_GENERIC, None) {
                    Ok(()) => Ok(()),
                    Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
                    Err(e) => Err(KeystoreError(format!("Credential Manager write failed: {}", e.message()))),
                };
            }
            let mut blob: Vec<u8> = value.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
            let mut user = wide("Doc2Excel");
            let short: String = comment.chars().take(250).collect();
            let mut com = wide(&short);
            let cred = CREDENTIALW {
                Flags: CRED_FLAGS(0),
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR(t.as_mut_ptr()),
                Comment: PWSTR(com.as_mut_ptr()),
                LastWritten: FILETIME::default(),
                CredentialBlobSize: blob.len() as u32,
                CredentialBlob: blob.as_mut_ptr(),
                Persist: CRED_PERSIST_LOCAL_MACHINE, // this PC only, never roams
                AttributeCount: 0,
                Attributes: std::ptr::null_mut(),
                TargetAlias: PWSTR::null(),
                UserName: PWSTR(user.as_mut_ptr()),
            };
            CredWriteW(&cred, 0).map_err(|e| KeystoreError(format!("Credential Manager write failed: {}", e.message())))
        }
    }
}

#[cfg(not(windows))]
mod win {
    use super::{Entry, KeystoreError};
    pub fn list(_: &str) -> Result<Vec<Entry>, KeystoreError> {
        Ok(Vec::new())
    }
    pub fn read(_: &str) -> Result<String, KeystoreError> {
        Ok(String::new())
    }
    pub fn write(_: &str, _: &str, _: &str) -> Result<(), KeystoreError> {
        Err(KeystoreError("Credential Manager is not available".into()))
    }
}
