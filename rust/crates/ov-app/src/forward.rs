//! The path of one upstream request through the whole stack: endpoint choice
//! (`EndpointBreaker`), key rotation (`rotation_phase`), the gate, and the opt-in
//! provider fallback. Port of the body of `proxy_handler` in `proxy_app.py`.
//!
//! The automatic model swap (`swap.rs`, port of `failover.py`) happens here, exactly where
//! `proxy_app.py:845-880` and `:960-985` do it: on an open circuit before the request, on a
//! queue deadline after the first rotation, on a read-timeout exhaustion, on an image
//! refused by a text-only model and on a 404. A read timeout means no byte reached the
//! client, so the one swap replay of it is safe; the image refusal replays for the same
//! reason (an image can only land on a model with a vision proof, see `swap.rs`).
//! The `model_options.json` toggle is applied to the payload of a swapped request
//! (`proxy_app.py:865`).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::http::HeaderMap as AxumHeaders;
use bytes::Bytes;
use ov_http::breaker::EndpointBreaker;
use ov_http::client::Upstream;
use ov_http::provider::{load_provider_configs_from_env, try_fallback};
use ov_rotation::engine::{FailureClassTag, KeyPool, Outcome, PhaseConfig, rotation_phase};
use ov_rotation::taxonomy::detail_from_body;
use serde_json::{Value, json};

use crate::embeddings::EmbeddingCache;
use crate::model_options;
use crate::pool::NativePool;
use crate::route::request_has_image;
use crate::routing::Routing;
use crate::swap::{self, Failover};
use crate::upstream::{ChatSender, Opened, OpenedBody, forwarded_from};

pub const MAX_ROTATE_ATTEMPTS: usize = 5;
/// Upper bound on in-request model swap hops when every swap target is not
/// served either (404). Each hop excludes every model already tried.
pub const MAX_SWAP_HOPS: usize = 4;
pub const MODEL_PROBE_TIMEOUT: Duration = Duration::from_secs(90);
pub const MIN_LIVE_FRACTION: f64 = 0.05;
pub const QUEUE_RETRY_AFTER_S: u64 = 15;
pub const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

pub struct AppState {
    pub pool: Arc<NativePool>,
    pub up: Upstream,
    pub breaker: EndpointBreaker,
    pub emb: Mutex<EmbeddingCache>,
    pub config_dir: PathBuf,
    /// Per-user data directory: the failover log lives here.
    pub data_dir: PathBuf,
    pub port: u16,
    pub active_model: Mutex<String>,
    pub selection_mode: Mutex<crate::config::SelectionMode>,
    pub routing: Mutex<Routing>,
    /// Opt-in alias pins keyed by x-openvidia-session + alias + agent.
    pub route_pins: Mutex<std::collections::HashMap<String, (String, std::time::Instant)>>,
    pub traffic: Arc<crate::traffic::TrafficStore>,
    pub running: AtomicBool,
    pub requests: AtomicU64,
    pub success: AtomicU64,
    pub logs: Arc<crate::logbuf::LogBuffer>,
    /// Mirror log lines to stderr, as systemd and the journal expect.
    pub echo_logs: bool,
    pub json_logs: bool,
    /// Models admitted by probes (`ov-probe`); empty until a cycle has run.
    pub live: Mutex<ov_probe::live::LiveCatalog>,
    /// Optional Build metadata, one shared one-hour cache (`build-catalog.json`).
    pub catalog: Arc<crate::catalog::BuildCatalog>,
    /// One tool check at a time (`/api/validate-model`).
    pub probe_lock: tokio::sync::Mutex<()>,
    /// Live progress and 6-hour schedule state for batch/auto model probing.
    pub probe_status: Mutex<crate::prober::ProbeStatus>,
    /// Shared rate gate for every upstream request made by the model prober.
    pub probe_pacer: crate::prober::ProbePacer,
    /// Summarising compaction: rolling cache and background jobs.
    pub compactor: crate::compact::Compactor,
    pub restart_requested: AtomicBool,
    /// True when a foreground process owns this proxy and can restart it.
    pub owner_present: AtomicBool,
    /// Optional cap on concurrent forwarded requests; `0` means no cap.
    pub max_in_flight: usize,
    pub in_flight: Arc<AtomicU64>,
    /// Dynamic cap applied while the host one-minute load average is above the threshold.
    pub load_cap: LoadCap,
}

pub const LOAD_THRESHOLD_DEFAULT: f64 = 16.0;
pub const LOAD_MAX_IN_FLIGHT_DEFAULT: usize = 3;

/// Host-load admission policy. The owner decided on 18 December 2026 that
/// soliso must not run more than three OpenVidia agents while its load is above 16.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadCap {
    pub threshold: f64,
    pub max_in_flight: usize,
}

impl LoadCap {
    pub fn from_env() -> Self {
        Self {
            threshold: positive_f64(
                std::env::var("OPENVIDIA_LOAD_THRESHOLD").ok().as_deref(),
                LOAD_THRESHOLD_DEFAULT,
            ),
            max_in_flight: load_max_in_flight(
                std::env::var("OPENVIDIA_LOAD_MAX_IN_FLIGHT")
                    .ok()
                    .as_deref(),
            ),
        }
    }

    pub fn active(&self, load1: Option<f64>) -> bool {
        self.threshold > 0.0
            && self.max_in_flight > 0
            && load1.is_some_and(|value| value.is_finite() && value > self.threshold)
    }
}

fn positive_f64(value: Option<&str>, default: f64) -> f64 {
    value
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(default)
}

/// The load cap is deliberately bounded at 3: the rule says "at most 3".
pub fn load_max_in_flight(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0 && *n <= LOAD_MAX_IN_FLIGHT_DEFAULT)
        .unwrap_or(LOAD_MAX_IN_FLIGHT_DEFAULT)
}

/// Reads the one-minute load average from `/proc/loadavg`-style text.
pub fn parse_load1(text: &str) -> Option<f64> {
    text.split_whitespace()
        .next()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
}

pub fn host_load1_from(path: &str) -> Option<f64> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| parse_load1(&text))
}

pub fn host_load1() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        host_load1_from("/proc/loadavg")
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// The load cap can only tighten the configured limit, never loosen it.
/// `configured == 0` means the static cap is off, which is the shipped default.
pub fn effective_in_flight_limit(configured: usize, load1: Option<f64>, cap: &LoadCap) -> usize {
    if cap.active(load1) {
        if configured == 0 {
            cap.max_in_flight
        } else {
            configured.min(cap.max_in_flight)
        }
    } else {
        configured
    }
}

/// Admission permit for the optional in-flight cap. Dropping it, including on
/// client disconnect or task cancellation, gives the slot back.
#[derive(Debug)]
pub struct InFlightPermit {
    counter: Arc<AtomicU64>,
}

impl Drop for InFlightPermit {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

/// `OPENVIDIA_MAX_IN_FLIGHT`: a positive integer enables the cap, anything else
/// keeps it off, so the shipped behaviour stays unbounded.
pub fn max_in_flight(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(0)
}

pub fn try_acquire_slot(
    limit: usize,
    counter: &Arc<AtomicU64>,
) -> Result<Option<InFlightPermit>, Failure> {
    if limit == 0 {
        return Ok(None);
    }
    let current = counter.fetch_add(1, Ordering::Relaxed);
    if current >= limit as u64 {
        counter.fetch_sub(1, Ordering::Relaxed);
        return Err(Failure {
            status: 429,
            body: json!({
                "error": "proxy concurrency limit reached; retry shortly",
                "limit": limit
            }),
            retry_after: Some(5),
            deferred: true,
        });
    }
    Ok(Some(InFlightPermit {
        counter: counter.clone(),
    }))
}

pub fn try_acquire_in_flight(st: &AppState) -> Result<Option<InFlightPermit>, Failure> {
    let limit = effective_in_flight_limit(st.max_in_flight, host_load1(), &st.load_cap);
    try_acquire_slot(limit, &st.in_flight)
}

impl AppState {
    pub fn capacity_json(&self) -> Value {
        let load1 = host_load1();
        let effective = effective_in_flight_limit(self.max_in_flight, load1, &self.load_cap);
        json!({
            "load1": load1,
            "load_threshold": self.load_cap.threshold,
            "load_max_in_flight": self.load_cap.max_in_flight,
            "load_cap_active": self.load_cap.active(load1),
            "configured_max_in_flight": self.max_in_flight,
            "effective_max_in_flight": effective,
            "in_flight": self.in_flight.load(Ordering::Relaxed),
        })
    }
}

impl AppState {
    pub fn log(&self, line: &str) {
        crate::logbuf::emit(&self.logs, line, self.echo_logs, self.json_logs);
    }

    pub fn default_model(&self) -> String {
        let active = self
            .active_model
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if !active.is_empty() {
            return active;
        }
        crate::config::first_preset(&self.config_dir).unwrap_or_default()
    }

    pub fn selection_mode(&self) -> crate::config::SelectionMode {
        *self
            .selection_mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Releases the key's in-flight claim when the response body is done or dropped.
pub struct Claim {
    pool: Arc<NativePool>,
    key: String,
}

impl Drop for Claim {
    fn drop(&mut self) {
        if !self.key.is_empty() {
            self.pool.end_in_flight(&self.key);
        }
    }
}

pub struct Forwarded {
    pub opened: Opened,
    pub claim: Claim,
    pub model: String,
    /// Set when an alternative provider answered.
    pub provider: Option<String>,
    /// Set when the proxy answered with another model than the one requested.
    pub swap: Option<Failover>,
    /// Slot in the optional concurrency cap; held until the reply is done.
    pub permit: Option<InFlightPermit>,
}

#[derive(Debug)]
pub struct Failure {
    pub status: u16,
    pub body: Value,
    pub retry_after: Option<u64>,
    /// True when the proxy or the whole key pool could not attempt the
    /// request. Model probes must not save this as a model failure.
    pub deferred: bool,
}

impl Failure {
    fn new(status: u16, msg: impl Into<String>) -> Self {
        Self {
            status,
            body: json!({"error": msg.into()}),
            retry_after: None,
            deferred: false,
        }
    }

    fn global(status: u16, msg: impl Into<String>) -> Self {
        Self {
            deferred: true,
            ..Self::new(status, msg)
        }
    }
}

pub struct Request<'a> {
    pub method: reqwest::Method,
    /// Path below the upstream base, e.g. `chat/completions`.
    pub path: &'a str,
    pub payload: Option<Value>,
    /// The payload as it was before `model_options::apply` ran for the first
    /// model. A swap resets to it, so the previous model's injected fields
    /// (`chat_template_kwargs`, per-model `extra_payload`, effort payloads)
    /// do not ride along into a target that may reject them with a 400 the
    /// request itself never caused.
    pub options_base: Option<Value>,
    pub raw_body: Option<Bytes>,
    pub headers: &'a AxumHeaders,
    pub strict_model: bool,
    /// The route may try the opt-in provider fallback before any output. The
    /// protocol shims set it for non-streaming requests; a streaming shim
    /// already wrote protocol events, so it must not replay.
    pub provider_fallback: bool,
    /// Who is asking, already as a log label. The lines of rotation carry it:
    /// a cancellation without a name is unattributable days later.
    pub caller: Option<String>,
}

/// Port of `_upstream_error_message` / `_failure_message`.
/// Top-level field names of the outgoing payload, never values: the shape of
/// what the model rejected, without echoing request content to the log.
fn payload_keys(req: &Request<'_>) -> String {
    req.payload
        .as_ref()
        .and_then(Value::as_object)
        .map(|o| {
            let mut keys: Vec<&str> = o.keys().map(String::as_str).collect();
            keys.sort_unstable();
            keys.join(", ")
        })
        .unwrap_or_else(|| "no payload".to_string())
}

pub fn error_message(outcome: &Outcome, fallback: &str) -> String {
    let detail = detail_from_body(&outcome.body);
    let status = outcome.status;
    if outcome.class == Some(FailureClassTag::Deterministic) {
        return match (status, detail.is_empty()) {
            (Some(s), false) => format!("upstream rejected the request ({s}): {detail}"),
            (Some(s), true) => format!("upstream rejected the request with {s}"),
            (None, false) => format!("upstream rejected the request: {detail}"),
            (None, true) => "upstream rejected the request".to_string(),
        };
    }
    if detail.is_empty() {
        return match status {
            Some(s) if s != 0 => format!("{fallback} (last upstream status {s})"),
            _ => fallback.to_string(),
        };
    }
    match status {
        Some(s) if s != 0 => format!("upstream {s}: {detail}"),
        _ => detail,
    }
}

/// Whether a request rejection names the image input rather than the request:
/// a text-only model answering an image needs this signal, not the client.
fn image_refusal(body: &str) -> bool {
    let lower = body.to_lowercase();
    [
        "image",
        "multimodal",
        "multi-modal",
        "vision",
        "modality",
        "input_image",
        "image_url",
        "圖片",
        "图片",
        "图像",
        "圖像",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

pub fn queue_message(model: &str) -> String {    format!(
        "{model} is queued on NVIDIA (queue deadline reached); retry in {QUEUE_RETRY_AFTER_S} seconds"
    )
}

pub fn circuit_message(model: &str, retry_after: u64, reason: &str) -> String {
    format!("{model} is down (circuit open), {reason}; retry in {retry_after} seconds")
}

fn phase_config(model: &str, probe: bool) -> PhaseConfig {
    let profile = crate::model_profiles::get(Some(model));
    PhaseConfig {
        max_attempts: MAX_ROTATE_ATTEMPTS,
        read_timeout: profile.read_timeout,
        probe_timeout: probe.then_some(MODEL_PROBE_TIMEOUT),
        max_529_retries: profile.max_529_retries,
        backoff_529: profile.backoff_529,
    }
}

/// The probe deadline exists to detect a dead model quickly, not to cut a model that
/// already answered. A model with a clean recent record uses its own profile timeout
/// (13 Dec: kimi was cut at 90 s on every first attempt, while its profile allows 180 s).
fn phase_config_for(pool: &NativePool, model: &str, probe: bool) -> PhaseConfig {
    let mut cfg = phase_config(model, probe);
    if cfg.probe_timeout.is_some() && pool.answered_recently(model) {
        cfg.probe_timeout = None;
    }
    cfg
}

/// Run one catch-all request through endpoints, rotation and provider fallback.
pub async fn forward(st: &Arc<AppState>, req: Request<'_>) -> Result<Forwarded, Failure> {
    forward_inner(st, req, true).await
}

/// Responses and Messages use the model profile from their first attempt.
pub async fn forward_protocol(st: &Arc<AppState>, req: Request<'_>) -> Result<Forwarded, Failure> {
    forward_inner(st, req, false).await
}

async fn forward_inner(
    st: &Arc<AppState>,
    mut req: Request<'_>,
    initial_probe: bool,
) -> Result<Forwarded, Failure> {
    let mut permit = try_acquire_in_flight(st)?;
    let mut swap: Option<Failover> = None;
    let mut model = req
        .payload
        .as_ref()
        .and_then(|p| p.get("model"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let is_chat = req.path.ends_with("chat/completions");
    let streaming_chat = is_chat
        && req
            .payload
            .as_ref()
            .and_then(|p| p.get("stream"))
            .and_then(Value::as_bool)
            == Some(true);
    // An image request must only land on a model with a vision proof — including
    // the fallback target of a swap.
    let vision_request = req.payload.as_ref().is_some_and(request_has_image);
    // `_rotation_phase` normalizes every JSON payload with the profile of the model
    // the client named, then re-serializes it (`responses_shim.py:259-267`). The
    // handler's own payload stays untouched, as in Python: provider fallback and
    // dashboard switches read it later.
    let profile = crate::model_profiles::get(Some(&model));
    let mut body = match (&req.raw_body, &req.payload) {
        (_, Some(p)) if p.is_object() => {
            let mut normalized = p.clone();
            crate::model_profiles::normalize_payload(&profile, &mut normalized);
            Some(Bytes::from(
                serde_json::to_vec(&normalized)
                    .map_err(|_| Failure::new(400, "invalid payload"))?,
            ))
        }
        (Some(raw), _) => Some(raw.clone()),
        _ => None,
    };

    let mut candidates = st.pool.candidates(&model);
    if candidates.is_empty() {
        st.log("✗ No valid keys available");
        if req.provider_fallback
            && let Some(mut f) = provider_fallback(st, &req, &model).await
        {
            f.permit = permit.take();
            return Ok(f);
        }
        return Err(Failure::global(503, "no valid keys available"));
    }

    if !model.is_empty() && st.pool.is_model_circuit_open(&model) {
        let retry = st.pool.circuit_retry_after_s(&model);
        let mut refused = "";
        let opts = model_options::load(&st.config_dir);
        if !swap::fallback_allowed(&opts, &model, strict_header(&req)) {
            st.log(&format!("🔴 {model} circuit OPEN, fallback=off → 503"));
            refused = "fallback disabled";
        } else {
            let pool = st.pool.clone();
            let target = swap::pick_fallback_vision(
                &st.config_dir,
                &|m| pool.is_model_unavailable(m),
                &model,
                vision_request,
                false,
            );
            match target {
                Some(t) if req.payload.as_ref().is_some_and(Value::is_object) => {
                    st.log(&format!("🔴 {model} circuit OPEN → failover to {t}"));
                    swap = Some(Failover {
                        requested: model.clone(),
                        served: t.clone(),
                        reason: "circuit",
                    });
                    body = switch_model(st, &mut req, &t);
                    model = t;
                    candidates = st.pool.candidates(&model);
                }
                _ => {
                    st.log(&format!("🔴 {model} circuit OPEN, no allowed fallback"));
                    refused = "no equal-or-stronger fallback available";
                }
            }
        }
        if !refused.is_empty() {
            if req.provider_fallback
                && let Some(mut f) = provider_fallback(st, &req, &model).await
            {
                f.permit = permit.take();
                return Ok(f);
            }
            return Err(Failure {
                status: 503,
                body: json!({"error": circuit_message(&model, retry, refused)}),
                retry_after: Some(retry),
                deferred: false,
            });
        }
    }

    let (live, total) = st.pool.count_live();
    let saturated =
        total > 0 && (live as f64) < (1.0f64).max((total as f64 * MIN_LIVE_FRACTION).floor());
    let mut last_status: u16 = if saturated { 429 } else { 503 };
    if saturated {
        st.log(&format!(
            "⚠ pool saturated ({live}/{total} live) → skip rotation"
        ));
    }

    let mut eligible: HashSet<String> = candidates.iter().map(|(_, k)| k.clone()).collect();
    let forward_headers = forwarded_from(req.headers);
    let mut outcome = Outcome::default();
    let mut found: Option<(Opened, String, String)> = None; // opened, key, endpoint url

    let endpoints = st.breaker.candidates_or_all();
    let mut last_url = String::new();
    // One read-timeout swap per request, like the queue-deadline swap.
    let mut timeout_swapped = false;
    for endpoint in endpoints {
        let url = format!("{endpoint}{}", req.path);
        last_url = url.clone();
        let mut res = rotate_once(
            st,
            &req,
            &url,
            &model,
            &eligible,
            body.clone(),
            &forward_headers,
            streaming_chat,
            initial_probe,
        )
        .await;
        if res.outcome.class == Some(FailureClassTag::QueueTimeout) && is_chat {
            // `proxy_app.py:960-985`: a queue deadline swaps the model once, when allowed.
            let opts = model_options::load(&st.config_dir);
            let target = if swap::fallback_allowed(&opts, &model, strict_header(&req)) {
                let pool = st.pool.clone();
                swap::pick_fallback_vision(
                    &st.config_dir,
                    &|m| pool.is_model_unavailable(m),
                    &model,
                    vision_request,
                    false,
                )
            } else {
                None
            };
            if let Some(t) = target {
                let fresh = st.pool.candidates(&t);
                if !fresh.is_empty() && req.payload.as_ref().is_some_and(Value::is_object) {
                    st.log(&format!("⇄ {model} queue deadline → {t}"));
                    swap = Some(Failover {
                        requested: model.clone(),
                        served: t.clone(),
                        reason: "queue",
                    });
                    body = switch_model(st, &mut req, &t);
                    model = t;
                    eligible = fresh.iter().map(|(_, k)| k.clone()).collect();
                    res = rotate_once(
                        st,
                        &req,
                        &url,
                        &model,
                        &eligible,
                        body.clone(),
                        &forward_headers,
                        streaming_chat,
                        initial_probe,
                    )
                    .await;
                }
            }
        } else if res.resp.is_none()
            && res.outcome.status == Some(504)
            && res.outcome.class.is_none()
            && !timeout_swapped
        {
            // Our own read deadline expired on every attempt with no first byte:
            // nothing reached the client, so the one swap replay of it is safe.
            // Without this, a model that hangs (or times out on a large image's
            // prefill) burns its full read timeout on every request until the
            // circuit opens three failures later.
            timeout_swapped = true;
            let opts = model_options::load(&st.config_dir);
            let allowed = swap::fallback_allowed(&opts, &model, strict_header(&req));
            let target = if allowed {
                let pool = st.pool.clone();
                swap::pick_fallback_vision(
                    &st.config_dir,
                    &|m| pool.is_model_unavailable(m),
                    &model,
                    vision_request,
                    false,
                )
            } else {
                None
            };
            if target.is_none() {
                let why = if !allowed {
                    "fallback off".to_string()
                } else if vision_request {
                    "no preset or passing model carries a fresh vision proof".to_string()
                } else {
                    "no preset or passing model of an equal or stronger class".to_string()
                };
                st.log(&format!("⇄ {model} read timeout without a swap: {why}"));
            }
            if let Some(t) = target {
                let fresh = st.pool.candidates(&t);
                if fresh.is_empty() {
                    st.log(&format!("⇄ {t} has no usable key pool; no swap"));
                }
                if !fresh.is_empty() && req.payload.as_ref().is_some_and(Value::is_object) {
                    st.log(&format!("⇄ {model} read timeout → {t}"));
                    swap = Some(Failover {
                        requested: model.clone(),
                        served: t.clone(),
                        reason: "timeout",
                    });
                    body = switch_model(st, &mut req, &t);
                    model = t;
                    eligible = fresh.iter().map(|(_, k)| k.clone()).collect();
                    res = rotate_once(
                        st,
                        &req,
                        &url,
                        &model,
                        &eligible,
                        body.clone(),
                        &forward_headers,
                        streaming_chat,
                        initial_probe,
                    )
                    .await;
                }
            }
        }
        outcome = res.outcome;
        if let Some((opened, key, _idx)) = res.resp {
            st.breaker.mark_success(&url);
            found = Some((opened, key, url));
            break;
        }
        let status = outcome.status.unwrap_or(0);
        let dead = status >= 500 && status != 504;
        let transient = matches!(
            outcome.class,
            Some(FailureClassTag::Exhausted) | Some(FailureClassTag::QueueTimeout)
        );
        if dead && !transient {
            st.breaker.mark_failure(&url);
        }
        if matches!(
            outcome.class,
            Some(FailureClassTag::Deterministic) | Some(FailureClassTag::QueueTimeout)
        ) {
            break;
        }
    }

    if let Some((opened, key, _url)) = found {
        st.success.fetch_add(1, Ordering::Relaxed);
        if is_chat && let Some(sw) = &swap {
            swap::record(&st.data_dir, sw);
        }
        return Ok(Forwarded {
            opened,
            claim: Claim {
                pool: st.pool.clone(),
                key,
            },
            model,
            provider: None,
            swap,
            permit,
        });
    }

    if let Some(s) = outcome.status.filter(|s| *s != 0) {
        last_status = s;
    }
    let exempt = matches!(
        outcome.class,
        Some(FailureClassTag::Exhausted) | Some(FailureClassTag::QueueTimeout)
    );
    if !exempt {
        record_final_model_failure(&st.pool, &model, &outcome);
    }
    if outcome.class == Some(FailureClassTag::Deterministic) {
        // The rejection states the real window ("maximum context length is N"): keep it.
        crate::compact::note_context_limit(&st.config_dir, &model, &outcome.body);
        // An image handed to a text-only model is refused with a 400/422 that names
        // the image, not the request. One vision-guarded swap turns that into an
        // answer when a proven vision model exists; every other rejection (context
        // length, bad tools, malformed body) is about the request and returns as is.
        if vision_request
            && image_refusal(&outcome.body)
            && req.payload.as_ref().is_some_and(Value::is_object)
        {
            let opts = model_options::load(&st.config_dir);
            let target = if swap::fallback_allowed(&opts, &model, strict_header(&req)) {
                let pool = st.pool.clone();
                swap::pick_fallback_vision(
                    &st.config_dir,
                    &|m| pool.is_model_unavailable(m),
                    &model,
                    true,
                    false,
                )
            } else {
                None
            };
            if let Some(t) = target {
                let fresh = st.pool.candidates(&t);
                if !fresh.is_empty() {
                    st.log(&format!("⇄ {model} refused image input → failover to {t}"));
                    swap = Some(Failover {
                        requested: model.clone(),
                        served: t.clone(),
                        reason: "vision",
                    });
                    body = switch_model(st, &mut req, &t);
                    model = t;
                    eligible = fresh.iter().map(|(_, k)| k.clone()).collect();
                    let retried = rotate_once(
                        st,
                        &req,
                        &last_url,
                        &model,
                        &eligible,
                        body.clone(),
                        &forward_headers,
                        streaming_chat,
                        initial_probe,
                    )
                    .await;
                    if let Some((opened, key, _idx)) = retried.resp {
                        st.breaker.mark_success(&last_url);
                        st.success.fetch_add(1, Ordering::Relaxed);
                        return Ok(Forwarded {
                            opened,
                            claim: Claim {
                                pool: st.pool.clone(),
                                key,
                            },
                            model,
                            provider: None,
                            swap,
                            permit,
                        });
                    }
                }
            }
        }
        // A rejection from a model reached by an earlier swap is about that
        // model, not the request the client sent (Step timed out, Qwen refused
        // the payload). The original request was never rejected; give the next
        // equal-or-stronger candidate one chance, excluding both models tried.
        if let Some(sw) = &swap && req.payload.as_ref().is_some_and(Value::is_object) {
            let requested = sw.requested.clone();
            let opts = model_options::load(&st.config_dir);
            if swap::fallback_allowed(&opts, &requested, strict_header(&req)) {
                let pool = st.pool.clone();
                let tried: HashSet<String> =
                    [requested.clone(), model.clone()].into_iter().collect();
                let target = swap::pick_fallback_vision(
                    &st.config_dir,
                    &|m| pool.is_model_unavailable(m) || tried.contains(m),
                    &requested,
                    vision_request,
                    false,
                );
                if let Some(t) = target {
                    let fresh = st.pool.candidates(&t);
                    if !fresh.is_empty() {
                        st.log(&format!("⇄ {model} rejected the request → failover to {t}"));
                        let next_swap = Failover {
                            requested: requested.clone(),
                            served: t.clone(),
                            reason: "rejection",
                        };
                        body = switch_model(st, &mut req, &t);
                        eligible = fresh.iter().map(|(_, k)| k.clone()).collect();
                        let retried = rotate_once(
                            st,
                            &req,
                            &last_url,
                            &t,
                            &eligible,
                            body.clone(),
                            &forward_headers,
                            streaming_chat,
                            initial_probe,
                        )
                        .await;
                        if let Some((opened, key, _idx)) = retried.resp {
                            st.breaker.mark_success(&last_url);
                            st.success.fetch_add(1, Ordering::Relaxed);
                            if is_chat {
                                swap::record(&st.data_dir, &next_swap);
                            }
                            return Ok(Forwarded {
                                opened,
                                claim: Claim {
                                    pool: st.pool.clone(),
                                    key,
                                },
                                model: t,
                                provider: None,
                                swap: Some(next_swap),
                                permit,
                            });
                        }
                        st.log(&format!(
                            "⇄ {t} also failed after the rejection swap (HTTP {})",
                            retried.outcome.status.unwrap_or(0)
                        ));
                    }
                }
            }
        }
        // A rejection that reaches the client was invisible in the dashboard log:
        // after a model swap the agent only sees "invalid request", with no way
        // to tell which field the swapped-to model disliked. Log the body.
        if outcome.class == Some(FailureClassTag::Deterministic) {
            let detail: String = outcome.body.chars().take(200).collect();
            let why = if detail.is_empty() {
                format!("status {last_status}")
            } else {
                detail
            };
            st.log(&format!("request rejected by {model}: {why}"));
            st.log(&format!(
                "  rejected payload fields: {}",
                payload_keys(&req)
            ));
        }
        return Err(Failure {
            status: if last_status == 0 { 400 } else { last_status },
            body: json!({"error": error_message(&outcome, "request rejected"), "last_upstream_status": last_status}),
            retry_after: None,
            deferred: false,
        });
    }
    let mut not_served_hops = 0usize;
    let mut not_served_requested: Option<String> = None;
    let mut not_served_dead_end = String::new();
    if outcome.class == Some(FailureClassTag::NotServed) {
        // The engine already tried every eligible key for this model. Remember the
        // 404 for routing/pins/swap targets, but never as a circuit strike.
        if !model.is_empty() {
            st.pool.mark_model_not_served(&model);
        }
        // The floor stays the model the client originally reached by this swap
        // chain (`swap.requested`), not an intermediate target that turned out
        // not to be served either.
        let requested = swap
            .as_ref()
            .map_or_else(|| model.clone(), |s| s.requested.clone());
        not_served_requested = Some(requested.clone());
        let opts = model_options::load(&st.config_dir);
        let allowed = swap::fallback_allowed(&opts, &requested, strict_header(&req));
        let mut tried: HashSet<String> = HashSet::new();
        tried.insert(requested.clone());
        tried.insert(model.clone());
        while allowed
            && not_served_hops < MAX_SWAP_HOPS
            && (outcome.class == Some(FailureClassTag::NotServed)
                || (not_served_hops > 0 && outcome.class == Some(FailureClassTag::Deterministic)))
            && req.payload.as_ref().is_some_and(Value::is_object)
        {
            let pool = st.pool.clone();
            let unavailable = |m: &str| pool.is_model_unavailable(m) || tried.contains(m);
            let Some(t) = swap::pick_fallback_vision(
                &st.config_dir,
                &unavailable,
                &requested,
                vision_request,
                true,
            ) else {
                not_served_dead_end = swap::fallback_dead_end(
                    &st.config_dir,
                    &unavailable,
                    &requested,
                    vision_request,
                );
                break;
            };
            if tried.contains(&t) {
                break;
            }
            tried.insert(t.clone());
            let fresh = st.pool.candidates(&t);
            if fresh.is_empty() {
                st.log(&format!(
                    "⇄ {t} has no usable key pool; trying the next fallback"
                ));
                continue;
            }
            let opts = model_options::load(&st.config_dir);
            let verb = if swap::is_weaker(&t, &requested, &opts) {
                "downgrade to"
            } else {
                "failover to"
            };
            // Name the actual outcome of the previous hop. After a 400 on the
            // swapped-to model this is not a 404; blaming "not served" would
            // send the reader hunting for a model death that never happened.
            let why = match outcome.class {
                Some(FailureClassTag::NotServed) => "not served (404)".to_string(),
                Some(FailureClassTag::Deterministic) => {
                    format!("rejected the swapped payload (HTTP {last_status})")
                }
                _ => "failed".to_string(),
            };
            st.log(&format!("⇄ {model} {why} → {verb} {t}"));
            let next_swap = Failover {
                requested: requested.clone(),
                served: t.clone(),
                reason: "not-served",
            };
            body = switch_model(st, &mut req, &t);
            model = t;
            eligible = fresh.iter().map(|(_, k)| k.clone()).collect();
            let retried = rotate_once(
                st,
                &req,
                &last_url,
                &model,
                &eligible,
                body.clone(),
                &forward_headers,
                streaming_chat,
                initial_probe,
            )
            .await;
            not_served_hops += 1;
            if let Some((opened, key, _idx)) = retried.resp {
                st.breaker.mark_success(&last_url);
                st.success.fetch_add(1, Ordering::Relaxed);
                if is_chat {
                    swap::record(&st.data_dir, &next_swap);
                }
                swap = Some(next_swap);
                return Ok(Forwarded {
                    opened,
                    claim: Claim {
                        pool: st.pool.clone(),
                        key,
                    },
                    model,
                    provider: None,
                    swap,
                    permit,
                });
            }
            outcome = retried.outcome;
            if let Some(s) = outcome.status.filter(|s| *s != 0) {
                last_status = s;
            }
            if outcome.class == Some(FailureClassTag::NotServed) && !model.is_empty() {
                st.pool.mark_model_not_served(&model);
            }
        }
    }
    // The other silent dead end: a 404 that reaches the client after the 404
    // swap found nothing (or the swapped-to model is not served either). The
    // agent reports "invalid request" and the dashboard showed nothing between
    // the swap line and the end. Name the dead end. Logged after the provider
    // fallback attempt, so a rescue is not misreported.
    if req.provider_fallback
        && !streaming_chat
        && let Some(mut f) = provider_fallback(st, &req, &model).await
    {
        f.permit = permit.take();
        return Ok(f);
    }
    if outcome.class == Some(FailureClassTag::Deterministic) {
        // The 404 swap reached a model that rejected the payload: name the model
        // and the body instead of returning an unattributed "invalid request".
        let detail: String = outcome.body.chars().take(200).collect();
        let why = if detail.is_empty() {
            format!("status {last_status}")
        } else {
            detail
        };
        let hops = if not_served_hops > 0 {
            format!(" after {not_served_hops} swap hop(s)")
        } else {
            String::new()
        };
        st.log(&format!("request rejected by {model}{hops}: {why}"));
        st.log(&format!(
            "  rejected payload fields: {}",
            payload_keys(&req)
        ));
        return Err(Failure {
            status: if last_status == 0 { 400 } else { last_status },
            body: json!({"error": error_message(&outcome, "request rejected"), "last_upstream_status": last_status}),
            retry_after: None,
            deferred: false,
        });
    }
    if outcome.class == Some(FailureClassTag::NotServed) {
        let opts = model_options::load(&st.config_dir);
        let requested = not_served_requested.as_deref().unwrap_or(&model);
        let detail = if not_served_dead_end.is_empty() {
            String::new()
        } else {
            format!(": {}", not_served_dead_end)
        };
        let why = if !swap::fallback_allowed(&opts, requested, strict_header(&req)) {
            "fallback off".to_string()
        } else if not_served_hops == 0 {
            format!("no usable swap candidate, not even a downgrade{detail}")
        } else {
            format!("no further fallback after {not_served_hops} hop(s), not even a downgrade{detail}")
        };
        if not_served_hops == 0 {
            st.log(&format!(
                "⇄ {model} not served (404) without a swap: {why}"
            ));
        } else {
            st.log(&format!(
                "⇄ swap target {model} not served (404) as well; {why}"
            ));
        }
    }
    if outcome.class == Some(FailureClassTag::QueueTimeout) {
        return Err(Failure {
            status: 503,
            body: json!({"error": queue_message(&model), "last_upstream_status": 503}),
            retry_after: Some(QUEUE_RETRY_AFTER_S),
            deferred: false,
        });
    }
    if st.pool.is_pool_throttled() {
        return Err(Failure {
            status: 429,
            body: json!({
                "error": "upstream rate limit applies to the whole account, not to individual keys — rotating cannot help. Retry shortly.",
                "last_upstream_status": 429
            }),
            retry_after: Some(15),
            deferred: true,
        });
    }
    let mut msg = String::from("all keys exhausted");
    if !model.is_empty() {
        msg.push_str(&format!(" for {model}"));
        if st.pool.is_model_circuit_open(&model) {
            msg.push_str(" (circuit open — will auto-failover on next request)");
        }
    }
    let (live, valid) = st.pool.count_live();
    Err(Failure {
        status: last_status,
        body: json!({"error": error_message(&outcome, &msg), "last_upstream_status": last_status}),
        retry_after: None,
        deferred: valid == 0 || live == 0 || st.pool.is_pool_throttled(),
    })
}

fn strict_header(req: &Request<'_>) -> Option<&'static str> {
    req.strict_model.then_some("1")
}

/// The single model failure for a whole phase. A 504 is our own read timeout,
/// so it counts as `too_slow`; the engine leaves this registration to us.
/// A request rejection (400/404/...) and an attempt that never reached the
/// provider say nothing about the model, so they never score it.
fn record_final_model_failure(pool: &NativePool, model: &str, outcome: &Outcome) {
    if model.is_empty() {
        return;
    }
    let Some(status) = outcome.status else {
        return;
    };
    if ov_rotation::taxonomy::classify(status, Some(outcome.body.as_bytes())).is_deterministic() {
        return;
    }
    pool.record_model_result(
        model,
        ov_rotation::engine::ModelResult {
            status,
            too_slow: status == 504,
            ..Default::default()
        },
    );
}

/// Point the request at `target`, reset the payload to its pre-apply state,
/// re-apply the thinking options for that model
/// (`config.apply_model_options`, `proxy_app.py:865`) and return the new body.
fn switch_model(st: &AppState, req: &mut Request<'_>, target: &str) -> Option<Bytes> {
    let payload = req.payload.as_mut()?;
    let previous = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if previous != target {
        // The handler applied the first model's options into this payload:
        // `reasoning_effort`, per-model `extra_payload` (`chat_template_kwargs`,
        // sampling) and effort payloads. Those fields belong to the previous
        // model, and a target may reject them with a 400 the request never
        // caused — the measured qwen4 case. Reset to the pre-apply snapshot and
        // let the target's own options apply fresh. Only two things may have
        // legitimately changed since the snapshot: the message list (compaction)
        // and `stream_options` (usage injection) — both are kept.
        if let Some(base) = req.options_base.as_ref()
            && let (Some(base_obj), Some(obj)) = (base.as_object(), payload.as_object_mut())
        {
            obj.retain(|key, value| match base_obj.get(key) {
                Some(base_value) => {
                    key == "messages" || key == "stream_options" || value == base_value
                }
                None => key == "messages" || key == "stream_options",
            });
        }
        // Without a snapshot (protocol shims, compaction continuations) the
        // narrow case is still handled: a native `reasoning_effort` written for
        // the previous model (Step, GLM, MiniMax, ...) does not belong in the
        // payload of a generic-template target and some NIM models reject the
        // unknown field; drop it before the target's own options apply.
        if req.options_base.is_none()
            && model_options::sets_reasoning_effort(&previous)
            && !model_options::sets_reasoning_effort(target)
            && let Some(object) = payload.as_object_mut()
        {
            object.remove("reasoning_effort");
        }
    }
    payload["model"] = json!(target);
    model_options::apply(&st.config_dir, payload);
    req.raw_body = None;
    // The next rotation call normalizes with the new model's profile; the stored
    // payload stays as the handler wrote it, as in Python.
    let mut outbound = payload.clone();
    crate::model_profiles::normalize_payload(
        &crate::model_profiles::get(Some(target)),
        &mut outbound,
    );
    serde_json::to_vec(&outbound).ok().map(Bytes::from)
}

#[allow(clippy::too_many_arguments)]
async fn rotate_once(
    st: &Arc<AppState>,
    req: &Request<'_>,
    url: &str,
    model: &str,
    eligible: &HashSet<String>,
    body: Option<Bytes>,
    forward_headers: &reqwest::header::HeaderMap,
    streaming_chat: bool,
    initial_probe: bool,
) -> ov_rotation::engine::PhaseResult<Opened> {
    let sender = ChatSender {
        client: &st.up.client,
        gate: &st.up.gate,
        probe_pacer: (req.caller.as_deref() == Some("openvidia prober"))
            .then_some(&st.probe_pacer),
        method: req.method.clone(),
        url: url.to_string(),
        body,
        forward: forward_headers.clone(),
        prepare_chat_stream: streaming_chat,
        idle: st.up.between_chunks,
    };
    let log_tag = if req.path == "models" {
        "models"
    } else {
        "catch-all"
    };
    rotation_phase(
        &*st.pool,
        &sender,
        model,
        eligible,
        &phase_config_for(&st.pool, model, initial_probe),
        log_tag,
        req.caller.as_deref().unwrap_or_default(),
    )
    .await
}

/// Opt-in alternative providers. Skipped for strict-model requests; never used after output began.
async fn provider_fallback(
    st: &Arc<AppState>,
    req: &Request<'_>,
    model: &str,
) -> Option<Forwarded> {
    if req.strict_model {
        return None;
    }
    let payload = match req.payload.as_ref()? {
        Value::Object(m) => m.clone(),
        _ => return None,
    };
    for provider in load_provider_configs_from_env(&st.config_dir) {
        let Some(resp) = try_fallback(&st.up.client, &payload, &provider).await else {
            continue;
        };
        st.log(&format!("⇄ fallback → {}", provider.name));
        st.success.fetch_add(1, Ordering::Relaxed);
        return Some(Forwarded {
            opened: Opened {
                headers: resp.headers().clone(),
                body: OpenedBody::Raw(resp),
            },
            claim: Claim {
                pool: st.pool.clone(),
                key: String::new(),
            },
            model: model.to_string(),
            provider: Some(provider.name.clone()),
            swap: None,
            permit: None,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_refusal_matches_the_image_sentence_only() {
        assert!(image_refusal(
            "this model does not support image input"
        ));
        assert!(image_refusal("Invalid value for 'image_url'"));
        assert!(image_refusal("multimodal inputs are not accepted"));
        // A context window or a bad tool call is about the request, not the image.
        assert!(!image_refusal(
            "This model's maximum context length is 4096 tokens"
        ));
        assert!(!image_refusal("tools must be an array"));
        assert!(!image_refusal(""));
    }

    #[test]
    fn load_cap_never_loosens_the_static_limit() {
        let cap = LoadCap {
            threshold: 16.0,
            max_in_flight: 3,
        };
        assert_eq!(effective_in_flight_limit(0, None, &cap), 0);
        assert_eq!(effective_in_flight_limit(0, Some(16.0), &cap), 0);
        assert_eq!(effective_in_flight_limit(0, Some(16.1), &cap), 3);
        assert_eq!(effective_in_flight_limit(2, Some(18.0), &cap), 2);
        assert_eq!(effective_in_flight_limit(5, Some(18.0), &cap), 3);
        assert_eq!(effective_in_flight_limit(5, Some(4.0), &cap), 5);
        assert_eq!(
            effective_in_flight_limit(
                5,
                Some(18.0),
                &LoadCap {
                    threshold: 16.0,
                    max_in_flight: 0
                }
            ),
            5
        );
        let disabled = LoadCap {
            threshold: 0.0,
            max_in_flight: 3,
        };
        assert!(!disabled.active(Some(99.0)));
        assert_eq!(parse_load1("18.42 12.00 8.10 1/900 12345\n"), Some(18.42));
        assert_eq!(parse_load1("nope 12.00"), None);
        assert_eq!(parse_load1("-1 2 3"), None);
    }

    #[test]
    fn load_cap_env_defaults_and_bounds() {
        let cap = LoadCap {
            threshold: positive_f64(Some("16"), 16.0),
            max_in_flight: load_max_in_flight(Some("3")),
        };
        assert_eq!(cap.threshold, 16.0);
        assert_eq!(cap.max_in_flight, 3);
        assert_eq!(positive_f64(Some("0"), 16.0), 16.0);
        assert_eq!(positive_f64(Some("x"), 16.0), 16.0);
        assert_eq!(load_max_in_flight(None), 3);
        assert_eq!(load_max_in_flight(Some("0")), 3);
        assert_eq!(load_max_in_flight(Some("9")), 3);
        assert_eq!(load_max_in_flight(Some("2")), 2);
    }

    #[test]
    fn an_in_flight_cap_is_opt_in_and_releases_on_drop() {
        assert_eq!(max_in_flight(None), 0);
        for bad in [Some("0"), Some("-2"), Some("x")] {
            assert_eq!(max_in_flight(bad), 0, "{bad:?}");
        }
        assert_eq!(max_in_flight(Some("3")), 3);

        let counter = Arc::new(AtomicU64::new(0));
        let first = try_acquire_slot(2, &counter).unwrap();
        let second = try_acquire_slot(2, &counter).unwrap();
        assert!(first.is_some() && second.is_some());
        let denied = try_acquire_slot(2, &counter).expect_err("third must be refused");
        assert_eq!(denied.status, 429);
        assert_eq!(denied.retry_after, Some(5));
        drop(first);
        let reused = try_acquire_slot(2, &counter).unwrap();
        assert!(reused.is_some());
        assert_eq!(counter.load(Ordering::Relaxed), 2);
        drop(second);
        drop(reused);
        assert_eq!(counter.load(Ordering::Relaxed), 0);
        assert!(try_acquire_slot(0, &counter).unwrap().is_none());
    }

    #[test]
    fn catch_all_uses_the_initial_probe_timeout() {
        for model in ["moonshotai/kimi-k3.1-pro", "minimaxai/minimax-m3.1-flash"] {
            let cfg = phase_config(model, true);
            assert_eq!(cfg.probe_timeout, Some(MODEL_PROBE_TIMEOUT));
            assert_eq!(
                cfg.read_timeout,
                crate::model_profiles::get(Some(model)).read_timeout
            );
        }
    }

    #[test]
    fn responses_and_messages_use_the_profile_from_the_first_attempt() {
        for (model, seconds) in [
            ("moonshotai/kimi-k3.1-pro", 180),
            ("minimaxai/minimax-m3.1-flash", 60),
            ("z-ai/glm-5.3-flash", 120),
        ] {
            let cfg = phase_config(model, false);
            assert_eq!(cfg.probe_timeout, None);
            assert_eq!(cfg.read_timeout, Duration::from_secs(seconds));
        }
    }

    #[test]
    fn a_read_timeout_is_registered_once_as_too_slow() {
        let pool = crate::pool::NativePool::new(vec!["k0".into()], Box::new(|_| {}));
        let outcome = Outcome {
            status: Some(504),
            body: String::new(),
            class: None,
        };
        record_final_model_failure(&pool, "vendor/m", &outcome);
        let health = pool.model_health();
        let (_, h) = &health[0];
        assert_eq!(h["consecutive_failures"], json!(0));
        assert_eq!(h["too_slow"], json!(1));
        assert_eq!(h["slow_streak"], json!(1));
        assert_eq!(h["gateway_timeouts"], json!(0));
    }

    #[test]
    fn a_rejected_request_never_scores_the_model() {
        let pool = crate::pool::NativePool::new(vec!["k0".into()], Box::new(|_| {}));
        let rejected = Outcome {
            status: Some(400),
            body: r#"{"message":"maximum context length exceeded"}"#.into(),
            class: Some(FailureClassTag::Deterministic),
        };
        record_final_model_failure(&pool, "vendor/m", &rejected);
        assert!(pool.model_health().is_empty());

        let overloaded = Outcome {
            status: Some(503),
            body: r#"{"message":"Service temporarily overloaded"}"#.into(),
            class: None,
        };
        record_final_model_failure(&pool, "vendor/m", &overloaded);
        assert_eq!(pool.model_health()[0].1["consecutive_failures"], json!(1));
    }

    /// A model that already answered keeps its profile timeout: the 90 s probe deadline
    /// exists to find a dead model, not to cut a working one (kimi lost 20 calls to it).
    #[test]
    fn a_model_that_answered_keeps_its_profile_timeout() {
        let pool = crate::pool::NativePool::new(vec!["k0".into()], Box::new(|_| {}));
        let unknown = phase_config_for(&pool, "moonshotai/kimi-k3.1-pro", true);
        assert_eq!(unknown.probe_timeout, Some(MODEL_PROBE_TIMEOUT));
        pool.record_model_result(
            "moonshotai/kimi-k3.1-pro",
            ov_rotation::engine::ModelResult {
                ok: true,
                ttft: Some(1.0),
                ..Default::default()
            },
        );
        let known = phase_config_for(&pool, "moonshotai/kimi-k3.1-pro", true);
        assert_eq!(known.probe_timeout, None);
        assert_eq!(known.read_timeout, Duration::from_secs(180));
    }

    /// A failure puts the short probe deadline back: the model has to prove itself again.
    #[test]
    fn a_model_that_just_failed_probes_again() {
        let pool = crate::pool::NativePool::new(vec!["k0".into()], Box::new(|_| {}));
        pool.record_model_result(
            "vendor/m",
            ov_rotation::engine::ModelResult {
                ok: true,
                ttft: Some(1.0),
                ..Default::default()
            },
        );
        pool.record_model_result(
            "vendor/m",
            ov_rotation::engine::ModelResult {
                status: 503,
                ..Default::default()
            },
        );
        assert_eq!(
            phase_config_for(&pool, "vendor/m", true).probe_timeout,
            Some(MODEL_PROBE_TIMEOUT)
        );
    }

    /// Protocol shims never had a probe deadline, and still do not get one.
    #[test]
    fn protocol_shims_never_probe() {
        let pool = crate::pool::NativePool::new(vec!["k0".into()], Box::new(|_| {}));
        for model in ["moonshotai/kimi-k3.1-pro", "vendor/m"] {
            assert_eq!(
                phase_config_for(&pool, model, false).probe_timeout,
                None,
                "{model}"
            );
        }
    }
}
