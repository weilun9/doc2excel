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

/// Busy or briefly failing services (Gemini answers 503 "high demand" often):
/// the call is tried once more after a short wait instead of failing the page.
const RETRY_WAIT: Duration = Duration::from_secs(2);
const RETRY_WAIT_MAX: Duration = Duration::from_secs(10);

/// How long to wait before trying again, or None when the error is final.
fn retry_wait(status: u16, retry_after: Option<&str>) -> Option<Duration> {
    if !matches!(status, 429 | 500 | 502 | 503 | 504) {
        return None;
    }
    let wait = retry_after
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(Duration::from_secs_f64)
        .unwrap_or(RETRY_WAIT); // missing, or an HTTP date: not worth parsing for one retry
    Some(wait.min(RETRY_WAIT_MAX))
}

/// Runs `send` (status, body, Retry-After), and once more after a busy reply.
fn with_retry(
    mut send: impl FnMut() -> Result<(u16, String, Option<String>), LlmError>,
    sleep: impl Fn(Duration),
) -> Result<(u16, String), LlmError> {
    let (status, text, retry_after) = send()?;
    match retry_wait(status, retry_after.as_deref()) {
        Some(wait) => {
            sleep(wait);
            send().map(|(s, t, _)| (s, t))
        }
        None => Ok((status, text)),
    }
}

fn read_reply(resp: reqwest::blocking::Response) -> Result<(u16, String, Option<String>), LlmError> {
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let text = resp.text().map_err(|e| LlmError(format!("Network error: {e}")))?;
    Ok((status, text, retry_after))
}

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

fn gemini_host(base_url: &str) -> Option<url::Url> {
    url::Url::parse(base_url).ok().filter(|u| u.host_str().is_some_and(|h| h.eq_ignore_ascii_case("generativelanguage.googleapis.com")))
}

/// Gemini through its OpenAI-compatible endpoint (.../v1beta/openai).
pub fn is_gemini_openai(base_url: &str) -> bool {
    gemini_host(base_url).is_some_and(|u| u.path().to_lowercase().contains("/openai"))
}

/// Gemini's own API (https://generativelanguage.googleapis.com[/v1]).
pub fn is_gemini_native(base_url: &str) -> bool {
    gemini_host(base_url).is_some_and(|u| !u.path().to_lowercase().contains("/openai"))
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
    if is_gemini_openai(base_url) {
        // Gemini 2.5-4 think before answering and bill the thinking as output.
        // "low" is accepted by every one of them ("minimal" is refused by some).
        body["reasoning_effort"] = json!("low");
    }
    let send = |body: &Value| -> Result<(u16, String), LlmError> {
        with_retry(
            || {
                let resp = http_client(Duration::from_secs(timeout_s))
                    .post(&url)
                    .bearer_auth(api_key)
                    .json(body)
                    .send()
                    .map_err(|e| LlmError(format!("Network error: {e}")))?;
                read_reply(resp)
            },
            std::thread::sleep,
        )
    };
    let (mut status, mut text) = send(&body)?;
    if status == 400 && json_mode {
        // Some OpenAI-compatible services (and some vision models) refuse
        // response_format: ask again without it; the prompt still asks for JSON.
        body.as_object_mut().unwrap().remove("response_format");
        (status, text) = send(&body)?;
    }
    if !(200..300).contains(&status) {
        let detail: String = text.chars().take(300).collect();
        return Err(LlmError(format!("HTTP {status}: {detail}")));
    }
    let data: Value = serde_json::from_str(&text)
        .map_err(|_| LlmError(format!("Unexpected response: {}", text.chars().take(300).collect::<String>())))?;
    match data.pointer("/choices/0/message/content") {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(Value::Null) => Ok(String::new()),
        _ => Err(LlmError(format!("Unexpected response: {}", data.to_string().chars().take(300).collect::<String>()))),
    }
}

/// One call to Gemini's Interactions API: a prompt plus one JPEG, answered as
/// JSON that follows `schema`. `base_url` is https://generativelanguage.googleapis.com
/// (optionally with /v1 or /v1beta). The request is not stored by Google.
#[allow(clippy::too_many_arguments)]
pub fn gemini_interaction(
    base_url: &str,
    api_key: &str,
    model: &str,
    prompt: &str,
    jpeg_b64: &str,
    schema: Value,
    timeout_s: u64,
    max_tokens: u32,
) -> Result<String, LlmError> {
    let url = gemini_interactions_url(base_url);
    let body = json!({
        "model": model,
        "store": false,
        "input": [
            {"type": "text", "text": prompt},
            {"type": "image", "data": jpeg_b64, "mime_type": "image/jpeg", "resolution": "high"},
        ],
        "generation_config": {"max_output_tokens": max_tokens, "thinking_level": "low"},
        "response_format": {"type": "text", "mime_type": "application/json", "schema": schema},
    });
    let (status, text) = with_retry(
        || {
            let resp = http_client(Duration::from_secs(timeout_s))
                .post(&url)
                .header("x-goog-api-key", api_key)
                .json(&body)
                .send()
                .map_err(|e| LlmError(format!("Network error: {e}")))?;
            read_reply(resp)
        },
        std::thread::sleep,
    )?;
    if !(200..300).contains(&status) {
        let detail: String = text.chars().take(300).collect();
        return Err(LlmError(format!("HTTP {status}: {detail}")));
    }
    let data: Value = serde_json::from_str(&text)
        .map_err(|_| LlmError(format!("Unexpected response: {}", text.chars().take(300).collect::<String>())))?;
    interaction_text(&data)
        .ok_or_else(|| LlmError(format!("Unexpected response: {}", data.to_string().chars().take(300).collect::<String>())))
}

fn gemini_interactions_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/interactions") {
        base.to_string()
    } else if base.ends_with("/v1") || base.ends_with("/v1beta") {
        format!("{base}/interactions")
    } else {
        format!("{base}/v1/interactions")
    }
}

/// The model's answer: the text parts of the "model_output" steps (a thinking
/// model's first step can be a "thought", so the steps are searched).
fn interaction_text(data: &Value) -> Option<String> {
    let out: String = data
        .get("steps")
        .and_then(Value::as_array)?
        .iter()
        .filter(|s| s.get("type").and_then(Value::as_str) == Some("model_output"))
        .flat_map(|s| s.get("content").and_then(Value::as_array).into_iter().flatten())
        .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|c| c.get("text").and_then(Value::as_str))
        .collect();
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn busy_replies_are_retried_once() {
        use std::cell::RefCell;
        assert_eq!(retry_wait(503, None), Some(RETRY_WAIT));
        assert_eq!(retry_wait(429, Some("3")), Some(Duration::from_secs(3)));
        assert_eq!(retry_wait(503, Some("600")), Some(RETRY_WAIT_MAX));
        assert_eq!(retry_wait(503, Some("Wed, 21 Oct 2026 07:28:00 GMT")), Some(RETRY_WAIT));
        assert_eq!(retry_wait(400, None), None);
        assert_eq!(retry_wait(401, None), None);

        let run = |replies: Vec<u16>| {
            let left = RefCell::new(replies);
            let waits = RefCell::new(Vec::new());
            let out = with_retry(
                || Ok((left.borrow_mut().remove(0), String::new(), None)),
                |d| waits.borrow_mut().push(d),
            );
            (out.unwrap().0, left.into_inner().len(), waits.into_inner().len())
        };
        assert_eq!(run(vec![503, 200]), (200, 0, 1));
        assert_eq!(run(vec![503, 503, 200]), (503, 1, 1)); // only one retry
        assert_eq!(run(vec![401, 200]), (401, 1, 0)); // a final error is not retried
        assert_eq!(run(vec![200, 200]), (200, 1, 0));
    }

    use super::*;

    #[test]
    fn gemini_endpoints_are_told_apart() {
        assert!(is_gemini_openai("https://generativelanguage.googleapis.com/v1beta/openai/"));
        assert!(!is_gemini_native("https://generativelanguage.googleapis.com/v1beta/openai"));
        assert!(is_gemini_native("https://generativelanguage.googleapis.com"));
        assert!(is_gemini_native("https://generativelanguage.googleapis.com/v1"));
        assert!(!is_gemini_native("https://api.deepseek.com"));
        assert!(!is_gemini_openai("https://evil.example/generativelanguage.googleapis.com/openai"));
    }

    #[test]
    fn interactions_url() {
        let h = "https://generativelanguage.googleapis.com";
        assert_eq!(gemini_interactions_url(h), format!("{h}/v1/interactions"));
        assert_eq!(gemini_interactions_url(&format!("{h}/v1beta/")), format!("{h}/v1beta/interactions"));
        assert_eq!(gemini_interactions_url(&format!("{h}/v1/interactions")), format!("{h}/v1/interactions"));
    }

    #[test]
    fn interaction_answer_skips_thoughts() {
        let data = json!({"steps": [
            {"type": "thought", "content": [{"type": "text", "text": "hmm"}]},
            {"type": "model_output", "content": [{"type": "text", "text": "{\"a\""}, {"type": "text", "text": ": 1}"}]},
        ]});
        assert_eq!(interaction_text(&data).as_deref(), Some("{\"a\": 1}"));
        assert_eq!(interaction_text(&json!({"steps": []})), None);
    }
}
