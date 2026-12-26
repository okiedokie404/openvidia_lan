//! The reqwest side of the rotation engine: one send to one key, and the chat SSE
//! stream that commits only complete events (`_chat_stream_bytes` of `proxy_app.py`).

use std::time::Duration;

use bytes::Bytes;
use ov_http::upstream_utils::UpstreamGate;
use ov_protocol::sse::{FrameSplitter, MAX_FRAME_BYTES};
use ov_rotation::engine::{SendResult, Sender};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

/// Client headers forwarded upstream (`CLIENT_FWD_HEADERS`).
pub const FORWARDED_HEADERS: [&str; 4] = ["content-type", "accept", "x-request-id", "x-trace-id"];
/// Response headers never copied to the client.
pub const STRIPPED_RESPONSE_HEADERS: [&str; 4] = [
    "content-encoding",
    "transfer-encoding",
    "content-length",
    "connection",
];
const ERROR_BODY_LIMIT: usize = 64 * 1024;
const ERROR_BODY_WAIT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub enum StreamError {
    /// The upstream ended or broke before `[DONE]`.
    Interrupted,
    TooLarge,
    /// The upstream answered 200 but its first event is an error payload.
    Provider(String),
}

/// Chat SSE that yields committed frames only; comments alone never commit.
pub struct ChatStream {
    resp: reqwest::Response,
    splitter: FrameSplitter,
    pending: Vec<u8>,
    finished: bool,
    /// True once a batch was handed to the caller: from then on it cannot be replayed.
    emitted: bool,
    idle: Duration,
}

impl ChatStream {
    pub fn new(resp: reqwest::Response, idle: Duration) -> Self {
        Self {
            resp,
            splitter: FrameSplitter::new(),
            pending: Vec::new(),
            finished: false,
            emitted: false,
            idle,
        }
    }

    /// Next batch of whole frames, `Ok(None)` after `[DONE]`.
    pub async fn next(&mut self) -> Result<Option<Bytes>, StreamError> {
        if self.finished {
            return Ok(None);
        }
        loop {
            let chunk = match tokio::time::timeout(self.idle, self.resp.chunk()).await {
                Ok(Ok(Some(c))) => c,
                _ => return Err(StreamError::Interrupted),
            };
            let frames = self
                .splitter
                .push(&chunk)
                .map_err(|_| StreamError::TooLarge)?;
            let mut out: Vec<u8> = Vec::new();
            for f in frames {
                // Some NVIDIA NIM backends answer 200 and report the rejection as
                // the first SSE event (`data: {"error": ...}`). Before any batch
                // reached the caller that is a failure, not an opened stream: it
                // must be logged, classified and left to rotation/swap.
                if !self.emitted && let Some(payload) = sse_error_payload(&f) {
                    return Err(StreamError::Provider(payload));
                }
                self.pending.extend_from_slice(&f.raw);
                if self.pending.len() > MAX_FRAME_BYTES * 4 {
                    return Err(StreamError::TooLarge);
                }
                if self.splitter.committed() {
                    out.append(&mut self.pending);
                }
                if f.is_done() {
                    self.finished = true;
                    break;
                }
            }
            if !out.is_empty() {
                self.emitted = true;
                return Ok(Some(Bytes::from(out)));
            }
            if self.finished {
                return Ok(None);
            }
        }
    }
}

/// An accepted (HTTP 200) upstream response.
pub struct Opened {
    pub headers: HeaderMap,
    pub body: OpenedBody,
}

pub enum OpenedBody {
    /// Chat stream with its first committed batch already read.
    Chat {
        first: Option<Bytes>,
        rest: ChatStream,
    },
    Raw(reqwest::Response),
}

/// Everything needed to send one request to one endpoint with a given key.
pub struct ChatSender<'a> {
    pub client: &'a reqwest::Client,
    pub gate: &'a UpstreamGate,
    /// Present only for model-prober callers; covers every real upstream
    /// attempt including key rotation and 529 retries.
    pub probe_pacer: Option<&'a crate::prober::ProbePacer>,
    pub method: reqwest::Method,
    pub url: String,
    pub body: Option<Bytes>,
    pub forward: HeaderMap,
    /// Wait for the first SSE event before accepting a 200 (chat completions with `stream`).
    pub prepare_chat_stream: bool,
    pub idle: Duration,
}

impl Sender for ChatSender<'_> {
    type Resp = Opened;

    async fn send(&self, key: &str, _idx: usize, timeout: Duration) -> SendResult<Opened> {
        if let Some(pacer) = self.probe_pacer {
            let _slot = pacer.acquire().await;
        }
        let _permit = self.gate.acquire().await;
        let Ok(auth) = HeaderValue::from_str(&format!("Bearer {key}")) else {
            return SendResult::Other("key is not a valid header value".into());
        };
        let mut req = self
            .client
            .request(self.method.clone(), &self.url)
            .headers(self.forward.clone())
            .header("Authorization", auth)
            .header("User-Agent", "openvidia/2.0");
        if !self.forward.contains_key("content-type") {
            req = req.header("Content-Type", "application/json");
        }
        if let Some(b) = &self.body {
            req = req.body(b.clone());
        }
        let resp = match tokio::time::timeout(timeout, req.send()).await {
            Err(_) => return SendResult::ReadTimeout,
            Ok(Err(e)) if e.is_timeout() => return SendResult::ReadTimeout,
            // Every transport failure (connect, reset, broken body) is a network
            // fault: `Other` stays for a malformed local key header, never for
            // cooling a healthy key.
            Ok(Err(e)) => return SendResult::Connect(describe(&e)),
            Ok(Ok(r)) => r,
        };
        let status = resp.status().as_u16();
        if status != 200 {
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let body = tokio::time::timeout(ERROR_BODY_WAIT, resp.bytes())
                .await
                .ok()
                .and_then(Result::ok)
                .map(|b| b.slice(..b.len().min(ERROR_BODY_LIMIT)).to_vec())
                .unwrap_or_default();
            return SendResult::Failure {
                status,
                body,
                retry_after,
            };
        }
        let headers = resp.headers().clone();
        if self.prepare_chat_stream {
            let mut rest = ChatStream::new(resp, self.idle);
            return match rest.next().await {
                Ok(Some(first)) => SendResult::Success(Opened {
                    headers,
                    body: OpenedBody::Chat {
                        first: Some(first),
                        rest,
                    },
                }),
                Err(StreamError::Provider(payload)) => SendResult::Failure {
                    status: sse_error_status(&payload),
                    body: payload.into_bytes(),
                    retry_after: None,
                },
                _ => SendResult::Interrupted("upstream stream interrupted before output".into()),
            };
        }
        SendResult::Success(Opened {
            headers,
            body: OpenedBody::Raw(resp),
        })
    }
}

/// Transport error text without the URL (which could carry a query token).
fn describe(e: &reqwest::Error) -> String {
    let kind = if e.is_connect() {
        "connect error"
    } else if e.is_timeout() {
        "timeout"
    } else if e.is_body() {
        "body error"
    } else if e.is_decode() {
        "decode error"
    } else {
        "request error"
    };
    kind.to_string()
}

pub fn forwarded_from(headers: &axum::http::HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for name in FORWARDED_HEADERS {
        if let Some(v) = headers.get(name)
            && let (Ok(n), Ok(v)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_bytes(v.as_bytes()),
            )
        {
            out.insert(n, v);
        }
    }
    out
}

/// Error payload in the body of an SSE `data:` line. Besides OpenAI's
/// `{"error": ...}` this accepts a bare `{"detail"/"message": ...}` object with
/// no chat-completion fields (the shape FastAPI/NIM frontends use).
pub fn sse_json_error(data: &str) -> Option<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(data) else {
        return None;
    };
    if value.get("error").is_some_and(|error| !error.is_null()) {
        return Some(data.to_string());
    }
    let has_chat_fields = value.get("choices").is_some() || value.get("usage").is_some();
    let has_error_text = value
        .get("detail")
        .is_some_and(|detail| !detail.is_null())
        || value
            .get("message")
            .is_some_and(|message| !message.is_null());
    (has_error_text && !has_chat_fields).then(|| data.to_string())
}

/// The `data:` payload of an in-band SSE error frame, if this frame reports one.
pub fn sse_error_payload(frame: &ov_protocol::sse::Frame) -> Option<String> {
    let data = frame.data.as_deref()?;
    if let Some(payload) = sse_json_error(data) {
        return Some(payload);
    }
    if frame.event.as_deref() == Some("error") && !data.trim().is_empty() {
        return Some(data.to_string());
    }
    None
}

/// Human sentence of an in-band SSE error payload, bounded for logs.
pub fn sse_error_detail(payload: &str) -> String {
    let cut = |text: &str| text.chars().take(300).collect::<String>();
    let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
        return cut(payload);
    };
    let error = value.get("error");
    match error {
        Some(serde_json::Value::String(text)) => cut(text),
        Some(serde_json::Value::Object(object)) => {
            if let Some(text) = ["message", "detail", "type"]
                .iter()
                .find_map(|key| object.get(*key).and_then(serde_json::Value::as_str))
            {
                cut(text)
            } else {
                cut(payload)
            }
        }
        _ => ["message", "detail", "type"]
            .iter()
            .find_map(|key| value.get(*key).and_then(serde_json::Value::as_str))
            .map(cut)
            .unwrap_or_else(|| cut(payload)),
    }
}

/// The HTTP status an in-band SSE error corresponds to, so the rotation
/// taxonomy treats a rejection as a request error and a server fault as a
/// model failure instead of mistaking the 200 for a success.
pub fn sse_error_status(payload: &str) -> u16 {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
        return 400;
    };
    let object = value.get("error").unwrap_or(&value);
    let code = object
        .get("code")
        .and_then(serde_json::Value::as_u64)
        .or_else(|| value.get("code").and_then(serde_json::Value::as_u64));
    if let Some(code) = code && (400..=599).contains(&code) {
        return code as u16;
    }
    let kind = ["type", "code"]
        .iter()
        .find_map(|key| object.get(*key).and_then(serde_json::Value::as_str))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let message = sse_error_detail(payload).to_ascii_lowercase();
    if kind.contains("rate_limit") || message.contains("rate limit") {
        return 429;
    }
    if kind.contains("not_found") || message.contains("not found") {
        return 404;
    }
    if kind.contains("server_error")
        || kind.contains("internal")
        || kind.contains("overloaded")
        || kind.contains("service_unavailable")
    {
        return 502;
    }
    400
}

/// SSE error event that also terminates a half-received upstream event.
pub fn stream_error(message: &str) -> Bytes {
    let err = serde_json::json!({"error": {"message": message, "type": "upstream_error"}});
    Bytes::from(format!("\n\ndata: {err}\n\ndata: [DONE]\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_error_closes_the_open_event_and_the_stream() {
        let b = stream_error("x");
        let s = String::from_utf8_lossy(&b);
        assert!(s.starts_with("\n\ndata: {"));
        assert!(s.ends_with("data: [DONE]\n\n"));
        assert!(s.contains("upstream_error"));
    }

    #[test]
    fn an_in_band_sse_error_is_recognised_before_output() {
        let frame = |data: &str, event: Option<&str>| ov_protocol::sse::Frame {
            raw: data.as_bytes().to_vec(),
            event: event.map(str::to_string),
            data: Some(data.to_string()),
        };
        let invalid = frame(
            r#"{"error":{"message":"invalid request: reasoning_effort not allowed","type":"invalid_request_error"}}"#,
            None,
        );
        let payload = sse_error_payload(&invalid).unwrap();
        assert_eq!(sse_error_status(&payload), 400);
        assert!(sse_error_detail(&payload).contains("reasoning_effort"));
        let server = frame(
            r#"{"error":{"message":"backend unavailable","type":"server_error"}}"#,
            None,
        );
        assert_eq!(sse_error_status(&sse_error_payload(&server).unwrap()), 502);
        let event = frame(r#"{"message":"broken"}"#, Some("error"));
        assert!(sse_error_payload(&event).is_some());
        let detail = frame(r#"{"detail":"invalid request"}"#, None);
        assert!(sse_error_payload(&detail).is_some());
        let chunk = frame(
            r#"{"choices":[{"delta":{"content":"hi"}}],"message":"x"}"#,
            None,
        );
        assert!(sse_error_payload(&chunk).is_none());
        let normal = frame(r#"{"choices":[{"delta":{"content":"hi"}}]}"#, None);
        assert!(sse_error_payload(&normal).is_none());
        let done = frame("[DONE]", None);
        assert!(sse_error_payload(&done).is_none());
    }

    #[test]
    fn only_allowed_headers_are_forwarded() {
        let mut h = axum::http::HeaderMap::new();
        h.insert("authorization", "Bearer client-secret".parse().unwrap());
        h.insert("content-type", "application/json".parse().unwrap());
        h.insert("x-request-id", "abc".parse().unwrap());
        let f = forwarded_from(&h);
        assert!(f.contains_key("content-type") && f.contains_key("x-request-id"));
        assert!(!f.contains_key("authorization"));
    }
}
