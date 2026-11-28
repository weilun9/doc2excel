//! Minimal OpenAI-compatible chat client and a network check.

use std::collections::HashMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::config;

static NET_CACHE: Mutex<Option<HashMap<String, (Instant, bool)>>> = Mutex::new(None);

/// True if the API host accepts a TCP connection. Cached for 20 seconds.
pub fn is_reachable(base_url: &str) -> bool {
    let Ok(u) = url::Url::parse(base_url) else { return false };
    let Some(host) = u.host_str() else { return false };
    let port = u.port_or_known_default().unwrap_or(443);
    let key = format!("{host}:{port}");
    if let Some((t, ok)) = NET_CACHE.lock().unwrap().as_ref().and_then(|c| c.get(&key).copied()) {
        if t.elapsed() < Duration::from_secs(20) {
            return ok;
        }
    }
    let ok = (host, port)
        .to_socket_addrs()
        .ok()
        .and_then(|mut a| a.next())
        .is_some_and(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(2500)).is_ok());
    NET_CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, (Instant::now(), ok));
    ok
}

pub fn text_llm_ready() -> bool {
    !config::get("LLM_API_KEY").is_empty() && !config::get("LLM_BASE_URL").is_empty() && !config::get("LLM_MODEL").is_empty()
}

pub fn vision_ready() -> bool {
    !config::get("VISION_API_KEY").is_empty()
        && !config::get("VISION_BASE_URL").is_empty()
        && !config::get("VISION_MODEL").is_empty()
}

#[derive(Debug)]
pub struct LlmError(pub String);
impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for LlmError {}

/// HTTPS client for every outgoing request. native-tls uses Windows' own
/// certificate checks (SChannel), which fetch missing root certificates the
/// way browsers do. Certificates are always verified.
pub fn http_client(timeout: Duration) -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(15))
        .build()
        .expect("HTTP client")
}

pub fn chat(
    base_url: &str,
    api_key: &str,
    model: &str,
    messages: Value,
    json_mode: bool,
    timeout_s: u64,
    max_tokens: u32,
) -> Result<String, LlmError> {
    let mut url = base_url.trim_end_matches('/').to_string();
    if !url.ends_with("/chat/completions") {
        url.push_str("/chat/completions");
    }
    let mut body = json!({"model": model, "messages": messages, "temperature": 0, "max_tokens": max_tokens});
    if json_mode {
        body["response_format"] = json!({"type": "json_object"});
    }
    let resp = http_client(Duration::from_secs(timeout_s))
        .post(&url)
        .bearer_auth(api_key)
        .json(&body)
        .send()
        .map_err(|e| LlmError(format!("Network error: {e}")))?;
    let status = resp.status();
    let text = resp.text().map_err(|e| LlmError(format!("Network error: {e}")))?;
    if !status.is_success() {
        let detail: String = text.chars().take(300).collect();
        return Err(LlmError(format!("HTTP {}: {detail}", status.as_u16())));
    }
    let data: Value = serde_json::from_str(&text)
        .map_err(|_| LlmError(format!("Unexpected response: {}", text.chars().take(300).collect::<String>())))?;
    match data.pointer("/choices/0/message/content") {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(Value::Null) => Ok(String::new()),
        _ => Err(LlmError(format!("Unexpected response: {}", data.to_string().chars().take(300).collect::<String>()))),
    }
}
