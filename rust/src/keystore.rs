//! API keys in Windows Credential Manager (generic credentials, DPAPI under the
//! user's login). Same format as the Python build (UTF-16LE blob, user name
//! "Doc2Excel", persist = local machine), so stored keys carry over.
//!
//! D2X_KEYSTORE=memory keeps keys in this process (tests); =off disables the
//! store and config.rs keeps keys in .env.

use std::collections::HashMap;
use std::sync::Mutex;

pub const MAX_CHARS: usize = 1200;

static MEMORY: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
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
        Backend::Memory => Ok(MEMORY.lock().unwrap().as_ref().and_then(|m| m.get(target).cloned()).unwrap_or_default()),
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
                m.insert(target.to_string(), value.to_string());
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

#[cfg(windows)]
mod win {
    use super::KeystoreError;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME};
    use windows::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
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
            let c = &*p;
            let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
            let units: Vec<u16> = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
            let v = String::from_utf16_lossy(&units);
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
    use super::KeystoreError;
    pub fn read(_: &str) -> Result<String, KeystoreError> {
        Ok(String::new())
    }
    pub fn write(_: &str, _: &str, _: &str) -> Result<(), KeystoreError> {
        Err(KeystoreError("Credential Manager is not available".into()))
    }
}
