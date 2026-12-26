//! The prober inside the app: a [`Transport`] that goes through the normal key rotation
//! (strict model, no provider fallback), the routes `/api/test-model` and
//! `/api/validate-model`, and the live-catalog cycle.
//!
//! Port of `webui.py:411-530` (availability check) and `proxy_app.py:476-514` (tool check),
//! with the network prober of `ov-probe` behind both.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use bytes::Bytes;
use ov_probe::clock;
use ov_probe::driver::{ProofStore, cycle_options, run_cycle};
use ov_probe::net::{BoxFuture, NetError, ProbeOptions, Reply, Transport, probe_model};
use ov_probe::validation::{ValidationStore, is_valid_model_id};
use ov_rotation::engine::KeyPool;
use serde_json::{Value, json};

use crate::forward::{AppState, Request, forward};
use crate::proxy::json_response;
use crate::upstream::OpenedBody;

/// `MODEL_PROBE_TIMEOUT = 45.0` (`webui.py:25`).
pub const AVAILABILITY_TIMEOUT: Duration = Duration::from_secs(45);
/// One probe request, body included. A reasoning model can be slow to its first byte.
pub const PROBE_CALL_TIMEOUT: Duration = Duration::from_secs(90);
/// The whole tool check (`proxy_app.py`: `probe(local, model, 60)`).
pub const VALIDATE_TIMEOUT: Duration = Duration::from_secs(60);
/// Minimum spacing between starts of consecutive upstream probe calls.
///
/// The prober makes up to 13 calls for one model, so spacing models alone does
/// not bound the request rate. At 2.5 seconds, probe calls average at most 24
/// per minute, below `ov_rotation::ladder::MAX_RPM` (28).
pub const PROBE_REQUEST_INTERVAL: Duration = Duration::from_millis(2_500);
/// Extra pause after each model, on top of the per-request pacing.
pub const PROBE_PACE_DELAY: Duration = Duration::from_secs(4);
const AUTO_PROBE_FILE: &str = "auto_probe.json";
const PROBE_JOB_FILE: &str = "probe_job.json";
const AUTO_SLOT_SECS: i64 = 6 * 3600;

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct AutoProbeConfig {
    enabled: bool,
    tz_offset_secs: i64,
    #[serde(default)]
    tz_name: Option<String>,
}

/// Durable remainder of one manual or scheduled batch. `remaining[0]` is
/// retried after a restart if the process stopped while it was in flight.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct PersistedProbeJob {
    source: String,
    remaining: Vec<String>,
    total: usize,
    completed: usize,
    passed: usize,
    failed: usize,
    paused: bool,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct ProbeStatus {
    pub running: bool,
    pub source: String,
    pub total: usize,
    pub completed: usize,
    pub passed: usize,
    pub failed: usize,
    pub current_model: Option<String>,
    pub current_step: String,
    pub last_error: Option<String>,
    /// Current probe stage (`reply`, `stream`, `tools`, ...), call counter and pause state.
    pub current_call: usize,
    pub paused: bool,
    pub cancel_requested: bool,
    pub auto_enabled: bool,
    pub tz_offset_secs: i64,
    pub tz_name: Option<String>,
    pub last_run_epoch_s: Option<u64>,
    pub next_run_epoch_s: Option<u64>,
    /// Remaining model IDs of the active durable job. Not sent to the browser.
    #[serde(skip_serializing)]
    pub pending_models: Vec<String>,
}

/// Next local 6-hour wall-clock slot (`00:00`, `06:00`, `12:00`, `18:00`) as UTC epoch seconds.
pub fn next_slot_epoch_s(now_epoch_s: u64, tz_offset_secs: i64) -> u64 {
    let local_now = now_epoch_s as i64 + tz_offset_secs;
    let next_local = (local_now.div_euclid(AUTO_SLOT_SECS) + 1) * AUTO_SLOT_SECS;
    (next_local - tz_offset_secs).max(now_epoch_s as i64 + 1) as u64
}

impl ProbeStatus {
    pub fn load(config_dir: &std::path::Path) -> Self {
        let cfg = std::fs::read_to_string(config_dir.join(AUTO_PROBE_FILE))
            .ok()
            .and_then(|s| serde_json::from_str::<AutoProbeConfig>(&s).ok())
            .unwrap_or_default();
        let now = clock::now() as u64;
        let mut status = Self {
            source: "idle".to_string(),
            current_step: "idle".to_string(),
            auto_enabled: cfg.enabled,
            tz_offset_secs: cfg.tz_offset_secs,
            tz_name: cfg.tz_name,
            next_run_epoch_s: cfg
                .enabled
                .then(|| next_slot_epoch_s(now, cfg.tz_offset_secs)),
            ..Self::default()
        };
        if let Ok(text) = std::fs::read_to_string(config_dir.join(PROBE_JOB_FILE))
            && let Ok(job) = serde_json::from_str::<PersistedProbeJob>(&text)
            && !job.remaining.is_empty()
        {
            status.running = true;
            status.source = job.source;
            status.total = job.total;
            status.completed = job.completed;
            status.passed = job.passed;
            status.failed = job.failed;
            status.paused = job.paused;
            status.pending_models = job.remaining;
            status.current_step = if job.paused { "paused" } else { "queued" }.to_string();
        }
        status
    }

    fn save_config(&self, config_dir: &std::path::Path) {
        let cfg = AutoProbeConfig {
            enabled: self.auto_enabled,
            tz_offset_secs: self.tz_offset_secs,
            tz_name: self.tz_name.clone(),
        };
        if let Ok(text) = serde_json::to_string_pretty(&cfg) {
            let _ = ov_config_core::atomic_write::atomic_write(
                &config_dir.join(AUTO_PROBE_FILE),
                &text,
                0o600,
            );
        }
    }

    /// Persist the unfinished part of a batch. A paused job survives a restart;
    /// a completed or single-model check removes the file.
    fn save_job(&self, config_dir: &std::path::Path) {
        let path = config_dir.join(PROBE_JOB_FILE);
        if self.running && self.source != "single" && !self.pending_models.is_empty() {
            let job = PersistedProbeJob {
                source: self.source.clone(),
                remaining: self.pending_models.clone(),
                total: self.total,
                completed: self.completed,
                passed: self.passed,
                failed: self.failed,
                paused: self.paused,
            };
            if let Ok(text) = serde_json::to_string_pretty(&job) {
                let _ = ov_config_core::atomic_write::atomic_write(&path, &text, 0o600);
            }
        } else {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Consume a due automatic slot. A busy scheduler skips the slot instead
    /// of firing immediately when the current job ends. Returns whether this
    /// tick should start a scheduled run.
    fn claim_due_run(&mut self, now_epoch_s: u64, busy: bool) -> bool {
        if !self.auto_enabled {
            return false;
        }
        let Some(due) = self.next_run_epoch_s else {
            self.next_run_epoch_s = Some(next_slot_epoch_s(now_epoch_s, self.tz_offset_secs));
            return false;
        };
        if now_epoch_s < due {
            return false;
        }
        self.next_run_epoch_s = Some(next_slot_epoch_s(now_epoch_s, self.tz_offset_secs));
        !busy
    }

    /// A run that crossed one or more wall-clock slots skips them; the next
    /// automatic run must fall on a boundary strictly after completion.
    fn finish_scheduled_run(&mut self, now_epoch_s: u64) {
        if self.auto_enabled {
            self.next_run_epoch_s = Some(next_slot_epoch_s(now_epoch_s, self.tz_offset_secs));
        }
    }
}

pub struct AppTransport {
    pub st: Arc<AppState>,
    pub timeout: Duration,
    track_status: bool,
    budget_blocked: AtomicBool,
    cancelled: AtomicBool,
}

impl AppTransport {
    fn new(st: Arc<AppState>, timeout: Duration, track_status: bool) -> Self {
        Self {
            st,
            timeout,
            track_status,
            budget_blocked: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PoolReadiness {
    Ready,
    Cooling,
    Throttled,
    NoUsableKeys,
}

fn pool_readiness(st: &AppState) -> PoolReadiness {
    let (live, valid) = st.pool.count_live();
    if valid == 0 {
        PoolReadiness::NoUsableKeys
    } else if st.pool.is_pool_throttled() {
        PoolReadiness::Throttled
    } else if live == 0 {
        PoolReadiness::Cooling
    } else {
        PoolReadiness::Ready
    }
}

fn pool_reason(readiness: PoolReadiness) -> &'static str {
    match readiness {
        PoolReadiness::Ready => "key pool ready",
        PoolReadiness::Cooling => "all keys are cooling down or at their RPM ceiling",
        PoolReadiness::Throttled => "the provider account is throttled",
        PoolReadiness::NoUsableKeys => "no valid API keys are available",
    }
}

/// A batch pause stops before its next upstream call. Waiting here happens
/// before the per-call timeout and before a pacer slot is consumed.
async fn wait_while_paused(st: &AppState) -> bool {
    loop {
        let (paused, cancelled) = {
            let s = st
                .probe_status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (s.paused, s.cancel_requested)
        };
        if cancelled {
            return true;
        }
        if !paused {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Serialises upstream probe calls and spaces their start times.
///
/// One instance lives in `AppState`, so manual validation, a batch job and the
/// optional live-catalog cycle share the same budget. The mutex is held while
/// waiting so concurrent callers reserve consecutive slots instead of waking
/// together.
#[derive(Debug)]
pub struct ProbePacer {
    next_start: tokio::sync::Mutex<tokio::time::Instant>,
    last_attempt_start: std::sync::Mutex<Option<tokio::time::Instant>>,
}

impl Default for ProbePacer {
    fn default() -> Self {
        Self::new()
    }
}

impl ProbePacer {
    pub fn new() -> Self {
        Self {
            next_start: tokio::sync::Mutex::new(tokio::time::Instant::now()),
            last_attempt_start: std::sync::Mutex::new(None),
        }
    }

    /// Wait for this caller's slot and return the instant the call may start.
    pub(crate) async fn acquire(&self) -> tokio::time::Instant {
        let mut next_start = self.next_start.lock().await;
        let now = tokio::time::Instant::now();
        if *next_start > now {
            tokio::time::sleep_until(*next_start).await;
        }
        let started = tokio::time::Instant::now();
        *next_start = started + PROBE_REQUEST_INTERVAL;
        *self
            .last_attempt_start
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(started);
        started
    }

    /// Start of the latest real upstream probe attempt. TTFT is measured from
    /// here so quota waiting and earlier failed rotations are not reported as
    /// model latency.
    pub(crate) fn last_attempt_start(&self) -> Option<tokio::time::Instant> {
        *self
            .last_attempt_start
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// One chunk of a probe body, or a network error. A failed read must never become an
/// empty body: the model would then be scored for `invalid_response` or
/// `stream_contract` while the fault is the upstream transport's.
fn body_chunk<T, E>(chunk: Result<Option<T>, E>) -> Result<Option<T>, NetError> {
    chunk.map_err(|_| NetError { timeout: false })
}

impl Transport for AppTransport {
    fn stage(&self, name: &'static str) {
        if !self.track_status {
            return;
        }
        let mut s = self
            .st
            .probe_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.running {
            s.current_step = name.to_string();
            s.current_call = 0;
        }
    }

    fn chat(&self, payload: Value) -> BoxFuture<'_, Result<Reply, NetError>> {
        Box::pin(async move {
            if self.track_status {
                if wait_while_paused(&self.st).await {
                    self.cancelled.store(true, Ordering::Relaxed);
                    return Err(NetError { timeout: false });
                }
            }
            let readiness = pool_readiness(&self.st);
            if readiness != PoolReadiness::Ready {
                self.budget_blocked.store(true, Ordering::Relaxed);
                return Err(NetError { timeout: false });
            }
            if self.track_status {
                let cancelled = {
                    let s = self
                        .st
                        .probe_status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    s.cancel_requested
                };
                if cancelled {
                    self.cancelled.store(true, Ordering::Relaxed);
                    return Err(NetError { timeout: false });
                }
            }
            if self.track_status {
                let mut s = self
                    .st
                    .probe_status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if s.running {
                    s.current_call += 1;
                }
            }
            let started = Instant::now();
            let headers = HeaderMap::new();
            let call = async {
                let res = forward(
                    &self.st,
                    Request {
                        method: reqwest::Method::POST,
                        path: "chat/completions",
                        payload: Some(payload),
                        options_base: None,
                        raw_body: None,
                        headers: &headers,
                        strict_model: true,
                        provider_fallback: false,
                        caller: Some("openvidia prober".to_string()),
                    },
                )
                .await;
                let f = match res {
                    Ok(f) => f,
                    Err(fail) => {
                        // A pool/account failure belongs to the key pool, not
                        // to the model being probed. probe_one checks this flag
                        // and discards the report instead of recording it.
                        if fail.deferred || pool_readiness(&self.st) != PoolReadiness::Ready {
                            self.budget_blocked.store(true, Ordering::Relaxed);
                        }
                        return Ok(Reply {
                            status: fail.status,
                            body: fail.body.to_string().into_bytes(),
                            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                            ..Reply::default()
                        });
                    }
                };
                // `forward` returns once the first committed batch is read.
                // Measure from the successful real upstream attempt so quota
                // pacing and earlier failed rotations are not model latency.
                let ttft_ms = self
                    .st
                    .probe_pacer
                    .last_attempt_start()
                    .map(|attempt| {
                        tokio::time::Instant::now()
                            .duration_since(attempt)
                            .as_secs_f64()
                            * 1000.0
                    })
                    .unwrap_or_else(|| started.elapsed().as_secs_f64() * 1000.0);
                let provider = f.provider.clone();
                let mut body: Vec<u8> = Vec::new();
                match f.opened.body {
                    OpenedBody::Raw(r) => {
                        if let Some(b) = body_chunk(r.bytes().await.map(Some))? {
                            body.extend_from_slice(&b);
                        }
                    }
                    OpenedBody::Chat { first, mut rest } => {
                        if let Some(b) = first {
                            body.extend_from_slice(&b);
                        }
                        while let Some(b) = body_chunk(rest.next().await)? {
                            body.extend_from_slice(&b);
                        }
                    }
                }
                drop(f.claim);
                Ok(Reply {
                    status: 200,
                    body,
                    provider,
                    ttft_ms: Some(ttft_ms),
                    elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                })
            };
            match tokio::time::timeout(self.timeout, call).await {
                Ok(reply) => reply,
                Err(_) => Err(NetError { timeout: true }),
            }
        })
    }
}

fn failure(code: &str, detail: &str, model: Option<&str>, status: u16) -> Response {
    let mut v = json!({"ok": false, "error": code, "detail": detail});
    if let Some(m) = model {
        v["model"] = json!(m);
    }
    json_response(status, v)
}

fn parse_model(body: &Bytes) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    v.get("model")?.as_str().map(str::to_string)
}

/// The text answer of an availability check, or the failure code of `webui.py:466-517`.
pub fn availability(status: u16, body: &[u8]) -> Result<usize, (&'static str, &'static str)> {
    match status {
        429 => Err(("rate_limited", "The provider is rate limited; retry later.")),
        408 | 504 => Err((
            "timeout",
            "The model did not answer within the probe deadline.",
        )),
        401 | 403 => Err((
            "authentication_failed",
            "The provider rejected the configured credentials.",
        )),
        400 | 404 | 413 | 422 => Err((
            "rejected",
            "The provider rejected this model or probe request.",
        )),
        s if !(200..300).contains(&s) => Err((
            "unavailable",
            "The model is temporarily unavailable through the proxy.",
        )),
        _ => {
            let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let Some(choice) = v
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|c| c.first())
                .filter(|c| c.is_object())
            else {
                return Err((
                    "invalid_response",
                    "The provider returned no valid completion choice.",
                ));
            };
            let Some(message) = choice.get("message").filter(|m| m.is_object()) else {
                return Err((
                    "invalid_response",
                    "The provider returned no valid completion message.",
                ));
            };
            let content = match message.get("content") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.as_str()),
                Some(_) => {
                    return Err((
                        "invalid_response",
                        "The provider returned an unsupported completion format.",
                    ));
                }
            };
            match content {
                Some(c) if !c.trim().is_empty() => Ok(c.chars().count()),
                _ => {
                    let has = |k: &str| {
                        message.get(k).is_some_and(|v| match v {
                            Value::Null => false,
                            Value::String(s) => !s.is_empty(),
                            Value::Array(a) => !a.is_empty(),
                            _ => true,
                        })
                    };
                    if has("tool_calls") {
                        Err((
                            "tool_only",
                            "The model returned tool calls instead of a text answer.",
                        ))
                    } else if has("reasoning_content") || has("reasoning") {
                        Err((
                            "reasoning_only",
                            "The model produced reasoning without a text answer within the probe budget.",
                        ))
                    } else {
                        Err((
                            "empty_response",
                            "The model returned no usable text answer.",
                        ))
                    }
                }
            }
        }
    }
}

/// `POST /api/test-model`: one short completion through the normal route (`webui.py:411`).
pub async fn test_model(State(st): State<Arc<AppState>>, body: Bytes) -> Response {
    let Some(model) = parse_model(&body).filter(|m| is_valid_model_id(m)) else {
        return failure(
            "invalid_request",
            "A valid model ID is required.",
            None,
            400,
        );
    };
    if st.pool.key_count() == 0 {
        return failure("no_keys", "No API keys are configured.", Some(&model), 200);
    }
    let t = AppTransport::new(st.clone(), AVAILABILITY_TIMEOUT, false);
    let payload = json!({
        "model": model,
        "messages": [{"role": "user", "content": "Reply exactly OK."}],
        "max_tokens": 256,
        "stream": false,
    });
    match t.chat(payload).await {
        Err(err) if err.timeout => failure(
            "timeout",
            "The model did not answer within the probe deadline.",
            Some(&model),
            200,
        ),
        Err(_) => {
            let readiness = pool_readiness(&st);
            if readiness != PoolReadiness::Ready {
                failure(
                    "pool_unavailable",
                    pool_reason(readiness),
                    Some(&model),
                    200,
                )
            } else {
                failure(
                    "unavailable",
                    "The availability check could not reach the model.",
                    Some(&model),
                    200,
                )
            }
        }
        Ok(r) => match availability(r.status, &r.body) {
            Ok(chars) => json_response(
                200,
                json!({
                    "ok": true,
                    "model": model,
                    "response": "Usable text completion received.",
                    "output_chars": chars
                }),
            ),
            Err((code, detail)) => failure(code, detail, Some(&model), 200),
        },
    }
}

enum ProbeOneResult {
    Checked {
        validation: Value,
        proof: Value,
        passed: bool,
    },
    /// The key pool or provider account was unavailable. Nothing was recorded,
    /// because the result says nothing about the model.
    Deferred(String),
    /// The durable job was cancelled before this model completed.
    Cancelled,
}

async fn probe_one(st: &Arc<AppState>, model: &str) -> Result<ProbeOneResult, String> {
    let t = AppTransport::new(st.clone(), PROBE_CALL_TIMEOUT, true);
    let now = clock::now();
    let report = probe_model(&t, model, &ProbeOptions::default(), now as u64).await;
    let cancel_requested = st
        .probe_status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .cancel_requested;
    if t.cancelled.load(Ordering::Relaxed) || cancel_requested {
        return Ok(ProbeOneResult::Cancelled);
    }
    if t.budget_blocked.load(Ordering::Relaxed) {
        let readiness = pool_readiness(st);
        let reason = if readiness == PoolReadiness::Ready {
            "the key pool became unavailable during the probe".to_string()
        } else {
            pool_reason(readiness).to_string()
        };
        st.log(&format!("probe deferred for {model}: {reason}; no result recorded"));
        return Ok(ProbeOneResult::Deferred(reason));
    }
    let store = ValidationStore::new(&st.config_dir);
    let row = store
        .record(model, &report.outcome)
        .map_err(|_| "Could not save this model check. Check local configuration permissions.".to_string())?;
    let passed = row.get("status").and_then(Value::as_str) == Some("passed");
    let proofs = ProofStore::new(&st.config_dir);
    let mut known = proofs.load(now as u64);
    known.insert(model.to_string(), report.proof.clone());
    let _ = proofs.save(&known);
    if report.proof.vision == Some(false) {
        let detail = report
            .proof
            .vision_detail
            .as_deref()
            .unwrap_or("no detail from the provider");
        st.log(&format!("vision check refused: {model}: {detail}"));
    }
    let proof_json = serde_json::to_value(&report.proof).unwrap_or(Value::Null);
    Ok(ProbeOneResult::Checked {
        validation: Value::Object(row),
        proof: proof_json,
        passed,
    })
}

/// `POST /api/validate-model`: the seven probes; writes `model-validation.json`
/// (`proxy_app.py:476-514`) and the proof sidecar. One check at a time.
pub async fn validate_model(State(st): State<Arc<AppState>>, body: Bytes) -> Response {
    let Some(model) = parse_model(&body).filter(|m| m.contains('/') && is_valid_model_id(m)) else {
        return json_response(
            400,
            json!({"ok": false, "error": "A valid provider/model ID is required."}),
        );
    };
    let Ok(_guard) = st.probe_lock.try_lock() else {
        return json_response(
            409,
            json!({"ok": false, "error": "A tool check is already running. Try again after it finishes."}),
        );
    };
    {
        let mut s = st
            .probe_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.running {
            return json_response(
                409,
                json!({"ok": false, "error": "A probe job is already running. Pause it or wait for it to finish."}),
            );
        }
        s.running = true;
        s.source = "single".to_string();
        s.total = 1;
        s.completed = 0;
        s.passed = 0;
        s.failed = 0;
        s.current_model = Some(model.clone());
        s.current_step = "starting".to_string();
        s.current_call = 0;
        s.paused = false;
        s.cancel_requested = false;
        s.pending_models.clear();
        s.last_error = None;
    }
    let res = probe_one(&st, &model).await;
    {
        let mut s = st
            .probe_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.running = false;
        s.current_model = None;
        s.current_step = "idle".to_string();
        s.current_call = 0;
        s.cancel_requested = false;
        match &res {
            Ok(ProbeOneResult::Checked { passed, .. }) => {
                s.completed = 1;
                if *passed {
                    s.passed = 1;
                } else {
                    s.failed = 1;
                }
                s.last_run_epoch_s = Some(clock::now() as u64);
            }
            Ok(ProbeOneResult::Deferred(reason)) => {
                s.last_error = Some(reason.clone());
            }
            Ok(ProbeOneResult::Cancelled) => {
                s.last_error = Some("cancelled before the check completed".to_string());
            }
            Err(error) => {
                s.last_error = Some(error.clone());
            }
        }
    }
    match res {
        Ok(ProbeOneResult::Checked {
            validation,
            proof,
            ..
        }) => json_response(
            200,
            json!({
                "ok": true,
                "model": model,
                "validation": validation,
                "proof": proof,
            }),
        ),
        Ok(ProbeOneResult::Deferred(reason)) => json_response(
            503,
            json!({
                "ok": false,
                "error": format!("Check deferred: {reason}. No result was recorded.")
            }),
        ),
        Ok(ProbeOneResult::Cancelled) => json_response(
            409,
            json!({"ok": false, "error": "Check was cancelled. No result was recorded."}),
        ),
        Err(msg) => json_response(503, json!({"ok": false, "error": msg})),
    }
}

/// The only batch executor. `probe_batch` and the scheduler only reserve a
/// persisted job before returning, so two requests can never both own it.
async fn run_batch_job(st: Arc<AppState>) {
    // Serialise the whole job with single checks and the live catalog. This
    // also makes the proof store's read-modify-write safe within the app.
    let _guard = st.probe_lock.lock().await;
    let (source, total) = {
        let s = st
            .probe_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (s.source.clone(), s.total)
    };
    st.log(&format!(
        "probe ({source}): starting or resuming slow check for {total} model(s)"
    ));

    loop {
        let next = {
            let mut s = st
                .probe_status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !s.running || s.pending_models.is_empty() || s.cancel_requested {
                None
            } else if s.paused {
                s.current_step = "paused".to_string();
                None
            } else {
                let model = s.pending_models[0].clone();
                s.current_model = Some(model.clone());
                s.current_step = "starting".to_string();
                s.current_call = 0;
                Some(model)
            }
        };
        let Some(model) = next else {
            break;
        };

        // Do not spend a model result while the whole pool is cooling, the
        // account is throttled, or no valid key exists.
        let ready = loop {
            let (paused, cancelled) = {
                let s = st
                    .probe_status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (s.paused, s.cancel_requested || !s.running)
            };
            if cancelled {
                break false;
            }
            if paused {
                let mut s = st
                    .probe_status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                s.current_step = "paused".to_string();
                break false;
            }
            let readiness = pool_readiness(&st);
            if readiness == PoolReadiness::Ready {
                break true;
            }
            if readiness == PoolReadiness::NoUsableKeys {
                let reason = pool_reason(readiness);
                let mut s = st
                    .probe_status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                s.paused = true;
                s.current_step = "paused".to_string();
                s.current_model = Some(model.clone());
                s.last_error = Some(format!("{model}: {reason}"));
                s.save_job(&st.config_dir);
                drop(s);
                st.log(&format!("probe paused: {reason}; no result recorded"));
                return;
            }
            {
                let mut s = st
                    .probe_status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                s.current_step = "waiting_pool".to_string();
                s.last_error = Some(format!("{model}: {}", pool_reason(readiness)));
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        };
        if !ready {
            continue;
        }

        match probe_one(&st, &model).await {
            Ok(ProbeOneResult::Checked { validation, passed, .. }) => {
                let (completed, still_pending) = {
                    let mut s = st
                        .probe_status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if s.pending_models.first().map(String::as_str) == Some(model.as_str()) {
                        s.pending_models.remove(0);
                    }
                    s.completed += 1;
                    if passed {
                        s.passed += 1;
                    } else {
                        s.failed += 1;
                        let reason = validation
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("probe_failed");
                        s.last_error = Some(format!("{model}: {reason}"));
                    }
                    s.current_model = None;
                    s.current_call = 0;
                    s.current_step = if s.pending_models.is_empty() {
                        "finishing".to_string()
                    } else {
                        "idle".to_string()
                    };
                    let completed = s.completed;
                    let still_pending = !s.pending_models.is_empty();
                    s.save_job(&st.config_dir);
                    (completed, still_pending)
                };
                if passed {
                    st.log(&format!(
                        "✓ probe ({completed}/{total}): {model} passed"
                    ));
                } else {
                    st.log(&format!(
                        "✗ probe ({completed}/{total}): {model} failed"
                    ));
                }
                if still_pending {
                    let paused = st
                        .probe_status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .paused;
                    if !paused {
                        {
                            let mut s = st
                                .probe_status
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            s.current_step = "pacing".to_string();
                        }
                        tokio::time::sleep(PROBE_PACE_DELAY).await;
                    }
                }
            }
            Ok(ProbeOneResult::Deferred(reason)) => {
                {
                    let mut s = st
                        .probe_status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    s.current_step = "waiting_pool".to_string();
                    s.last_error = Some(format!("{model}: {reason}"));
                    s.current_call = 0;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            Ok(ProbeOneResult::Cancelled) => break,
            Err(error) => {
                let mut s = st
                    .probe_status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                s.paused = true;
                s.current_step = "paused".to_string();
                s.last_error = Some(format!("{model}: {error}"));
                s.save_job(&st.config_dir);
                drop(s);
                st.log(&format!("probe paused: {model}: {error}"));
                return;
            }
        }
    }

    let finished = {
        let mut s = st
            .probe_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cancelled = s.cancel_requested && !s.pending_models.is_empty();
        if s.running && (s.pending_models.is_empty() || cancelled) {
            if cancelled {
                s.pending_models.clear();
            }
            s.running = false;
            s.paused = false;
            s.cancel_requested = false;
            s.current_model = None;
            s.current_call = 0;
            s.current_step = "idle".to_string();
            s.last_run_epoch_s = Some(clock::now() as u64);
            s.save_job(&st.config_dir);
            Some((s.passed, s.completed, cancelled))
        } else {
            s.current_step = "paused".to_string();
            s.save_job(&st.config_dir);
            None
        }
    };
    if let Some((passed, completed, cancelled)) = finished {
        if cancelled {
            st.log(&format!(
                "probe ({source}): cancelled after {completed}/{total} checked"
            ));
        } else {
            st.log(&format!(
                "probe ({source}): finished {passed}/{total} passed ({completed} checked)"
            ));
        }
    }
}

/// `GET /api/model-proofs`: extended probe proofs (context, output, vision, TTFT, tok/s).
pub async fn model_proofs_get(State(st): State<Arc<AppState>>) -> Response {
    let now = clock::now() as u64;
    let proofs = ProofStore::new(&st.config_dir).load(now);
    json_response(200, json!({"ok": true, "proofs": proofs}))
}

/// `GET /api/probe/status`: live batch/scheduled probe progress and 6-hour schedule state.
pub async fn probe_status_get(State(st): State<Arc<AppState>>) -> Response {
    let status = st
        .probe_status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    json_response(200, json!({"ok": true, "status": status}))
}

/// `POST /api/probe/batch`: enqueue selected models (or all API models when omitted) for slow sequential probing.
pub async fn probe_batch(State(st): State<Arc<AppState>>, body: Bytes) -> Response {
    if st.pool.key_count() == 0 {
        return json_response(400, json!({"ok": false, "error": "No API keys are configured."}));
    }
    let payload: Value = if body.is_empty() {
        json!({})
    } else {
        let Ok(v) = serde_json::from_slice(&body) else {
            return json_response(400, json!({"ok": false, "error": "Invalid JSON body."}));
        };
        v
    };
    let listed = match payload.get("models") {
        None => None,
        Some(Value::Array(items)) => Some(items),
        Some(_) => {
            return json_response(
                400,
                json!({"ok": false, "error": "models must be an array of model IDs."}),
            );
        }
    };
    let probe_all = listed.is_none_or(|items| items.is_empty());
    let mut seen = HashSet::new();
    let requested: Vec<String> = listed
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| id.contains('/') && is_valid_model_id(id))
        .filter(|id| seen.insert((*id).to_string()))
        .map(str::to_string)
        .collect();

    // Reserve synchronously before any network await. A second request sees
    // running == true and cannot enqueue or steal the same job.
    {
        let mut s = st
            .probe_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.running {
            return json_response(
                409,
                json!({"ok": false, "error": "A batch or scheduled check is already running or paused."}),
            );
        }
        s.running = true;
        s.source = "manual".to_string();
        s.total = requested.len();
        s.completed = 0;
        s.passed = 0;
        s.failed = 0;
        s.current_model = None;
        s.current_step = "fetching".to_string();
        s.current_call = 0;
        s.last_error = None;
        s.paused = false;
        s.cancel_requested = false;
        s.pending_models = requested.clone();
    }

    let models = if probe_all {
        let mut seen = HashSet::new();
        let fetched = fetch_api_ids(&st).await.unwrap_or_default();
        let unique: Vec<String> = fetched
            .into_iter()
            .filter(|id| seen.insert(id.clone()))
            .collect();
        let cancelled = {
            let mut s = st
                .probe_status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if s.running && s.source == "manual" && s.cancel_requested {
                s.running = false;
                s.paused = false;
                s.cancel_requested = false;
                s.pending_models.clear();
                s.current_step = "idle".to_string();
                s.last_error = Some("cancelled while fetching the model list".to_string());
                s.save_job(&st.config_dir);
                true
            } else {
                false
            }
        };
        if cancelled {
            return json_response(
                409,
                json!({"ok": false, "error": "Probe job was cancelled."}),
            );
        }
        if unique.is_empty() {
            let mut s = st
                .probe_status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if s.running && s.source == "manual" && s.pending_models.is_empty() {
                s.running = false;
                s.current_step = "idle".to_string();
                s.last_error = Some("could not fetch the API model list".to_string());
            }
            return json_response(
                400,
                json!({"ok": false, "error": "No valid models available to probe."}),
            );
        }
        unique
    } else {
        requested
    };
    if models.is_empty() {
        let mut s = st
            .probe_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.running && s.source == "manual" && s.pending_models.is_empty() {
            s.running = false;
            s.current_step = "idle".to_string();
            s.last_error = Some("no valid selected models were supplied".to_string());
        }
        return json_response(
            400,
            json!({"ok": false, "error": "No valid models selected to probe."}),
        );
    }
    let count = models.len();
    {
        let mut s = st
            .probe_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.total = count;
        s.pending_models = models;
        s.current_step = "starting".to_string();
        s.save_job(&st.config_dir);
    }
    json_response(200, json!({"ok": true, "queued": count}))
}

/// POST /api/probe/pause: pause or resume the durable manual/scheduled job.
/// The current upstream call is allowed to finish; no further calls start
/// while paused, and completed models remain recorded across a restart.
pub async fn probe_pause(State(st): State<Arc<AppState>>, body: Bytes) -> Response {
    let Ok(v) = serde_json::from_slice::<Value>(&body) else {
        return json_response(400, json!({"ok": false, "error": "Invalid JSON body."}));
    };
    let Some(paused) = v.get("paused").and_then(Value::as_bool) else {
        return json_response(
            400,
            json!({"ok": false, "error": "paused boolean is required."}),
        );
    };
    let mut s = st
        .probe_status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !s.running || s.source == "single" || s.cancel_requested {
        return json_response(
            409,
            json!({"ok": false, "error": "There is no batch or scheduled probe job to pause."}),
        );
    }
    s.paused = paused;
    s.current_step = if paused {
        "paused".to_string()
    } else if s.pending_models.is_empty() {
        "fetching".to_string()
    } else {
        "starting".to_string()
    };
    s.save_job(&st.config_dir);
    let status = s.clone();
    drop(s);
    json_response(200, json!({"ok": true, "status": status}))
}

/// POST /api/probe/cancel: stop a durable job or single check before its next
/// upstream call. Completed models remain recorded; pending models are discarded
/// and probe_job.json is removed when the durable worker acknowledges.
pub async fn probe_cancel(State(st): State<Arc<AppState>>) -> Response {
    let mut s = st
        .probe_status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !s.running {
        return json_response(
            409,
            json!({"ok": false, "error": "There is no running probe check to cancel."}),
        );
    }
    s.cancel_requested = true;
    s.paused = false;
    s.current_step = "cancelling".to_string();
    let status = s.clone();
    drop(s);
    json_response(200, json!({"ok": true, "status": status}))
}

/// `POST /api/probe/auto`: enable/disable 6-hour scheduled slow polling (`00:00/06:00/12:00/18:00` local).
pub async fn probe_auto_set(State(st): State<Arc<AppState>>, body: Bytes) -> Response {
    let Ok(v) = serde_json::from_slice::<Value>(&body) else {
        return json_response(400, json!({"ok": false, "error": "Invalid JSON body."}));
    };
    let Some(enabled) = v.get("enabled").and_then(Value::as_bool) else {
        return json_response(400, json!({"ok": false, "error": "`enabled` boolean is required."}));
    };
    let tz_min = v.get("tz_offset_min").and_then(Value::as_i64);
    let tz_name = clean_timezone_name(v.get("tz_name"));
    let now = clock::now() as u64;
    let status = {
        let mut s = st
            .probe_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.auto_enabled = enabled;
        if let Some(m) = tz_min {
            s.tz_offset_secs = m.clamp(-14 * 60, 14 * 60) * 60;
        }
        if tz_name.is_some() {
            s.tz_name = tz_name;
        }
        s.next_run_epoch_s = enabled.then(|| next_slot_epoch_s(now, s.tz_offset_secs));
        s.save_config(&st.config_dir);
        s.clone()
    };
    json_response(200, json!({"ok": true, "status": status}))
}

fn clean_timezone_name(value: Option<&Value>) -> Option<String> {
    let name = value?.as_str()?.trim();
    (!name.is_empty()
        && name.len() <= 80
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+' | b'.')))
    .then(|| name.to_string())
}

/// POST /api/probe/timezone: let the open dashboard refresh the offset after
/// a daylight-saving change. The IANA name is persisted for diagnostics and
/// future scheduling work; the server still uses the numeric offset to wake
/// without a timezone database dependency.
pub async fn probe_timezone_sync(State(st): State<Arc<AppState>>, body: Bytes) -> Response {
    let Ok(v) = serde_json::from_slice::<Value>(&body) else {
        return json_response(400, json!({"ok": false, "error": "Invalid JSON body."}));
    };
    let Some(minutes) = v.get("tz_offset_min").and_then(Value::as_i64) else {
        return json_response(
            400,
            json!({"ok": false, "error": "tz_offset_min is required."}),
        );
    };
    let offset_secs = minutes.clamp(-14 * 60, 14 * 60) * 60;
    let tz_name = clean_timezone_name(v.get("tz_name"));
    let now = clock::now() as u64;
    let status = {
        let mut s = st
            .probe_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let changed = s.tz_offset_secs != offset_secs;
        s.tz_offset_secs = offset_secs;
        if tz_name.is_some() {
            s.tz_name = tz_name;
        }
        if changed && s.auto_enabled {
            s.next_run_epoch_s = Some(next_slot_epoch_s(now, s.tz_offset_secs));
        }
        s.save_config(&st.config_dir);
        s.clone()
    };
    json_response(200, json!({"ok": true, "status": status}))
}

/// Background scheduler for the 6-hour slow all-model check (`00:00`, `06:00`, `12:00`, `18:00`).
pub fn spawn_auto_prober(st: Arc<AppState>) {
    drop(tokio::spawn(async move {
        // One-second polling also picks up a newly reserved manual job and
        // persisted jobs restored at startup without a separate queue.
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await;
        loop {
            tick.tick().await;
            let run_pending = {
                let mut s = st
                    .probe_status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if s.running && !s.pending_models.is_empty() {
                    if s.paused {
                        s.current_step = "paused".to_string();
                        false
                    } else {
                        true
                    }
                } else {
                    false
                }
            };
            if run_pending {
                run_batch_job(st.clone()).await;
                continue;
            }
            let should_run = {
                let mut s = st
                    .probe_status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let busy = s.running || st.pool.key_count() == 0;
                s.claim_due_run(clock::now() as u64, busy)
            };
            if should_run {
                let reserved = {
                    let mut s = st
                        .probe_status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if s.running {
                        false
                    } else {
                        s.running = true;
                        s.source = "scheduled".to_string();
                        s.total = 0;
                        s.completed = 0;
                        s.passed = 0;
                        s.failed = 0;
                        s.current_model = None;
                        s.current_step = "fetching".to_string();
                        s.current_call = 0;
                        s.last_error = None;
                        s.paused = false;
                        s.cancel_requested = false;
                        s.pending_models.clear();
                        true
                    }
                };
                if reserved {
                    let models = fetch_api_ids(&st).await.unwrap_or_default();
                    let cancelled = {
                        let mut s = st
                            .probe_status
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if s.running && s.source == "scheduled" && s.cancel_requested {
                            s.running = false;
                            s.paused = false;
                            s.cancel_requested = false;
                            s.pending_models.clear();
                            s.current_step = "idle".to_string();
                            s.last_error =
                                Some("cancelled while fetching the model list".to_string());
                            s.save_job(&st.config_dir);
                            true
                        } else {
                            false
                        }
                    };
                    if cancelled {
                        st.log("probe (scheduled): cancelled while fetching the model list");
                    } else if models.is_empty() {
                        st.log("probe (scheduled): could not fetch API model list; skipped");
                        let mut s = st
                            .probe_status
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if s.running && s.source == "scheduled" && s.pending_models.is_empty() {
                            s.running = false;
                            s.current_step = "idle".to_string();
                            s.last_error = Some("could not fetch the API model list".to_string());
                        }
                    } else {
                        let mut seen = HashSet::new();
                        let unique: Vec<String> = models
                            .into_iter()
                            .filter(|id| seen.insert((*id).clone()))
                            .collect();
                        {
                            let mut s = st
                                .probe_status
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            s.total = unique.len();
                            s.pending_models = unique;
                            s.current_step = "starting".to_string();
                            s.save_job(&st.config_dir);
                        }
                        run_batch_job(st.clone()).await;
                    }
                } else {
                    st.log("probe (scheduled): slot skipped because a job is active");
                }
                // A slow fetch or run may have crossed another boundary. The
                // next attempt always targets a slot strictly after this one.
                let mut s = st
                    .probe_status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                s.finish_scheduled_run(clock::now() as u64);
            }
        }
    }));
}

/// The ids `GET /models` lists, through the normal rotation.
pub async fn fetch_api_ids(st: &Arc<AppState>) -> Option<Vec<String>> {
    let headers = HeaderMap::new();
    let f = forward(
        st,
        Request {
            method: reqwest::Method::GET,
            path: "models",
            payload: None,
            options_base: None,
            raw_body: None,
            headers: &headers,
            strict_model: true,
            provider_fallback: false,
            caller: Some("openvidia prober".to_string()),
        },
    )
    .await
    .ok()?;
    let bytes = match f.opened.body {
        OpenedBody::Raw(r) => r.bytes().await.ok()?,
        OpenedBody::Chat { first, .. } => first.unwrap_or_default(),
    };
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    Some(
        v.get("data")?
            .as_array()?
            .iter()
            .filter_map(|m| m.get("id")?.as_str())
            .filter(|id| id.contains('/') && is_valid_model_id(id))
            .map(str::to_string)
            .collect(),
    )
}

/// One live-catalog cycle over the current API list. Returns how many models were probed.
pub async fn live_cycle(st: &Arc<AppState>, max_models: usize) -> Option<usize> {
    // The proof store updates with load -> insert -> save. Hold the same lock
    // as manual checks and the durable batch worker for the whole cycle so
    // two writers cannot overwrite each other's fresh proofs.
    let _guard = st.probe_lock.lock().await;
    let ids = fetch_api_ids(st).await?;
    // Do NOT truncate `ids` here. `run_cycle` hands the same list to
    // `LiveCatalog::apply_cycle`, which reads an id missing from it as retirement, so
    // a capped list would drop every model past the cap from the served catalog.
    // The cap may bound probes only, never the id list.
    if max_models > 0 && max_models < ids.len() {
        st.log(&format!(
            "live catalog: {} API models, probing all of them; a cap of {max_models} cannot shorten the catalog",
            ids.len()
        ));
    }
    let t = AppTransport::new(st.clone(), PROBE_CALL_TIMEOUT, false);
    // Take the catalog out of the lock for the whole cycle: probing awaits the network.
    let mut catalog = {
        let mut g = st
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *g)
    };
    let summary = run_cycle(
        &mut catalog,
        &ids,
        &t,
        &cycle_options(),
        &st.config_dir,
        &st.data_dir,
    )
    .await;
    for m in &summary.entered {
        st.log(&format!("＋ live catalog: {m} entered (probe passed)"));
    }
    for m in &summary.left {
        st.log(&format!(
            "－ live catalog: {m} left (not served / rejected)"
        ));
    }
    *st.live
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = catalog;
    Some(summary.probed)
}

/// `OPENVIDIA_LIVE_CATALOG=1` opts in; anything else leaves the cycle off.
pub fn live_catalog_enabled(value: Option<&str>) -> bool {
    value == Some("1")
}

/// Live-cycle policy. Defaults match the shipped opt-in: first run after 60 s,
/// then daily, all API models.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveCatalogSettings {
    pub initial: Duration,
    pub every: Duration,
    /// Zero means every API model.
    pub max_models: usize,
}

impl Default for LiveCatalogSettings {
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(60),
            every: Duration::from_secs(24 * 3600),
            max_models: 0,
        }
    }
}

fn positive_secs(value: Option<&str>) -> Option<Duration> {
    value
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(Duration::from_secs_f64)
}

/// `OPENVIDIA_LIVE_CATALOG_INTERVAL_HOURS` and
/// `OPENVIDIA_LIVE_CATALOG_MAX_MODELS`; invalid values keep the defaults.
pub fn live_catalog_settings(
    interval_hours: Option<&str>,
    max_models: Option<&str>,
) -> LiveCatalogSettings {
    let mut out = LiveCatalogSettings::default();
    if let Some(d) = positive_secs(interval_hours) {
        out.every = d * 3600;
    }
    if let Some(n) = max_models
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
    {
        out.max_models = n;
    }
    out
}

/// `true` while at least one key can still serve; the live cycle never competes
/// with a fully saturated or cooling pool.
pub fn live_cycle_has_headroom(st: &AppState) -> bool {
    let (live, total) = st.pool.count_live();
    total == 0 || live > 0
}

/// One delayed cycle, then one every `every`. Generic so paused-time tests
/// can prove the schedule without touching the network.
async fn periodic<F, Fut>(initial: Duration, every: Duration, mut tick: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    tokio::time::sleep(initial).await;
    loop {
        tick().await;
        tokio::time::sleep(every).await;
    }
}

/// Opt-in (`OPENVIDIA_LIVE_CATALOG=1`): a cycle shortly after start and then every 24 hours.
/// It spends upstream requests, so it never starts by itself.
pub fn spawn_live_catalog(st: Arc<AppState>) {
    if !live_catalog_enabled(std::env::var("OPENVIDIA_LIVE_CATALOG").ok().as_deref()) {
        return;
    }
    let settings = live_catalog_settings(
        std::env::var("OPENVIDIA_LIVE_CATALOG_INTERVAL_HOURS")
            .ok()
            .as_deref(),
        std::env::var("OPENVIDIA_LIVE_CATALOG_MAX_MODELS")
            .ok()
            .as_deref(),
    );
    tokio::spawn(periodic(settings.initial, settings.every, move || {
        let st = st.clone();
        async move {
            if !live_cycle_has_headroom(&st) {
                st.log("live catalog: pool saturated, cycle skipped");
                return;
            }
            if live_cycle(&st, settings.max_models).await.is_none() {
                st.log("live catalog: could not list the API models; will retry next cycle");
            }
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(v: Value) -> Vec<u8> {
        v.to_string().into_bytes()
    }

    // webui.py:466-517 — every status maps to the same code and sentence as the Python.
    #[test]
    fn live_catalog_is_off_unless_the_value_is_one() {
        assert!(live_catalog_enabled(Some("1")));
        for value in [None, Some(""), Some("0"), Some("true"), Some("on")] {
            assert!(!live_catalog_enabled(value), "{value:?}");
        }
    }

    #[test]
    fn live_catalog_settings_keep_defaults_on_invalid_values() {
        assert_eq!(
            live_catalog_settings(None, None),
            LiveCatalogSettings::default()
        );
        let s = live_catalog_settings(Some("6"), Some("5"));
        assert_eq!(s.every, Duration::from_secs(6 * 3600));
        assert_eq!(s.max_models, 5);
        for bad in [Some("0"), Some("-3"), Some("NaN"), Some("x")] {
            assert_eq!(
                live_catalog_settings(bad, bad),
                LiveCatalogSettings::default(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn next_slot_aligns_to_six_hour_local_boundaries() {
        // UTC+8 (28800s): 2026-01-01 14:30:00 local -> 18:00:00 local (3h30m = 12600s later)
        let tz = 8 * 3600;
        let now_utc = 1_767_249_000_u64; // 2026-01-01 06:30:00 UTC = 14:30:00 UTC+8
        let next = next_slot_epoch_s(now_utc, tz);
        assert_eq!(next - now_utc, 12_600);
        assert_eq!((next as i64 + tz).rem_euclid(AUTO_SLOT_SECS), 0);
    }

    #[test]
    fn scheduler_skips_missed_and_busy_slots() {
        let tz = 8 * 3600;
        let due = next_slot_epoch_s(1_767_249_000_u64, tz);
        let mut status = ProbeStatus {
            auto_enabled: true,
            tz_offset_secs: tz,
            next_run_epoch_s: Some(due),
            ..ProbeStatus::default()
        };

        assert!(!status.claim_due_run(due - 1, false));
        assert!(status.claim_due_run(due, false));
        let following = due + AUTO_SLOT_SECS as u64;
        assert_eq!(status.next_run_epoch_s, Some(following));

        // The scheduled job ran past the following boundary. Its next run is
        // the next boundary after completion, never the slot it missed.
        let late = following + AUTO_SLOT_SECS as u64 + 60;
        status.finish_scheduled_run(late);
        let after_overrun = status.next_run_epoch_s.unwrap();
        assert!(after_overrun > late);
        assert_eq!((after_overrun as i64 + tz).rem_euclid(AUTO_SLOT_SECS), 0);

        // A due slot occupied by another batch is skipped rather than queued
        // and fired immediately when that batch finishes.
        assert!(!status.claim_due_run(after_overrun, true));
        assert_eq!(
            status.next_run_epoch_s,
            Some(after_overrun + AUTO_SLOT_SECS as u64)
        );
        assert!(!status.claim_due_run(after_overrun + 1, false));

        status.auto_enabled = false;
        let disabled_next = status.next_run_epoch_s;
        assert!(!status.claim_due_run(after_overrun + AUTO_SLOT_SECS as u64, false));
        assert_eq!(status.next_run_epoch_s, disabled_next);
    }

    #[tokio::test(start_paused = true)]
    async fn probe_pacer_spaces_concurrent_calls_at_no_more_than_24_per_minute() {
        let pacer = ProbePacer::default();
        let origin = tokio::time::Instant::now();
        let (a, b, c) = tokio::join!(pacer.acquire(), pacer.acquire(), pacer.acquire());
        let mut starts = [
            a.duration_since(origin),
            b.duration_since(origin),
            c.duration_since(origin),
        ];
        starts.sort();
        assert_eq!(starts[0], Duration::ZERO);
        assert_eq!(starts[1], PROBE_REQUEST_INTERVAL);
        assert_eq!(starts[2], PROBE_REQUEST_INTERVAL * 2);
        assert_eq!(PROBE_REQUEST_INTERVAL * 24, Duration::from_secs(60));
    }

    #[test]
    fn paused_job_survives_a_status_reload() {
        let dir = tempfile::tempdir().unwrap();
        let mut status = ProbeStatus {
            running: true,
            source: "manual".to_string(),
            total: 3,
            completed: 1,
            passed: 1,
            failed: 0,
            paused: true,
            pending_models: vec!["vendor/two".into(), "vendor/three".into()],
            ..ProbeStatus::default()
        };
        status.save_job(dir.path());
        let loaded = ProbeStatus::load(dir.path());
        assert!(loaded.running);
        assert!(loaded.paused);
        assert_eq!(loaded.total, 3);
        assert_eq!(loaded.completed, 1);
        assert_eq!(loaded.passed, 1);
        assert_eq!(
            loaded.pending_models,
            vec!["vendor/two".to_string(), "vendor/three".to_string()]
        );

        status.running = false;
        status.paused = false;
        status.pending_models.clear();
        status.save_job(dir.path());
        assert!(!dir.path().join(PROBE_JOB_FILE).exists());
    }

    #[tokio::test]
    async fn exhausted_pool_defers_probe_without_recording_model_failure() {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keys.json"), r#"["nvapi-test-key-1"]"#).unwrap();
        let built =
            crate::app::build_with(dir.path(), 1919, false, data.path().to_path_buf()).unwrap();
        built
            .state
            .pool
            .mark_key_failed("nvapi-test-key-1", Some(429), None, Some("60"));
        assert_ne!(pool_readiness(&built.state), PoolReadiness::Ready);

        let result = probe_one(&built.state, "vendor/model").await.unwrap();
        assert!(matches!(result, ProbeOneResult::Deferred(_)));
        assert!(ValidationStore::new(dir.path()).load().is_empty());
        assert!(ProofStore::new(dir.path()).load(clock::now() as u64).is_empty());
    }

    #[tokio::test]
    async fn cancelled_single_check_discards_report_without_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keys.json"), r#"["nvapi-test-key-1"]"#).unwrap();
        let built =
            crate::app::build_with(dir.path(), 1919, false, data.path().to_path_buf()).unwrap();
        {
            let mut s = built
                .state
                .probe_status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            s.running = true;
            s.source = "single".to_string();
            s.cancel_requested = true;
        }
        let result = probe_one(&built.state, "vendor/model").await.unwrap();
        assert!(matches!(result, ProbeOneResult::Cancelled));
        assert!(ValidationStore::new(dir.path()).load().is_empty());
        assert!(ProofStore::new(dir.path()).load(clock::now() as u64).is_empty());
    }

    #[tokio::test]
    async fn batch_reservation_is_atomic_and_deduplicates_models() {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keys.json"), r#"["nvapi-test-key-1"]"#).unwrap();
        let built =
            crate::app::build_with(dir.path(), 1919, false, data.path().to_path_buf()).unwrap();
        let request = || {
            Bytes::from(
                json!({"models": ["vendor/one", "vendor/one", "vendor/two"]}).to_string(),
            )
        };
        let first = probe_batch(State(built.state.clone()), request()).await;
        assert_eq!(first.status(), 200);
        let second = probe_batch(State(built.state.clone()), request()).await;
        assert_eq!(second.status(), 409);
        let status = built
            .state
            .probe_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(status.running);
        assert_eq!(status.total, 2);
        assert_eq!(
            status.pending_models,
            vec!["vendor/one".to_string(), "vendor/two".to_string()]
        );
        assert!(dir.path().join(PROBE_JOB_FILE).exists());

        let cancel = probe_cancel(State(built.state.clone())).await;
        assert_eq!(cancel.status(), 200);
        let status = built
            .state
            .probe_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(status.cancel_requested);
        assert!(!status.paused);
        let pause = probe_pause(
            State(built.state.clone()),
            Bytes::from(r#"{"paused":true}"#),
        )
        .await;
        assert_eq!(pause.status(), 409);
    }

    #[tokio::test(start_paused = true)]
    async fn a_saturated_pool_skips_the_live_cycle() {
        use ov_rotation::engine::KeyPool;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keys.json"), r#"["nvapi-test-key-1"]"#).unwrap();
        let built =
            crate::app::build_with(dir.path(), 1919, false, dir.path().join("data")).unwrap();
        assert!(live_cycle_has_headroom(&built.state));
        built
            .state
            .pool
            .mark_key_failed("nvapi-test-key-1", Some(429), None, Some("60"));
        assert!(!live_cycle_has_headroom(&built.state));
    }

    #[tokio::test(start_paused = true)]
    async fn periodic_waits_before_the_first_cycle_and_between_cycles() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let runs = Arc::new(AtomicUsize::new(0));
        let r = runs.clone();
        let task = tokio::spawn(periodic(
            Duration::from_secs(60),
            Duration::from_secs(3600),
            move || {
                let r = r.clone();
                async move {
                    r.fetch_add(1, Ordering::Relaxed);
                }
            },
        ));
        tokio::task::yield_now().await;
        assert_eq!(runs.load(Ordering::Relaxed), 0);
        tokio::time::advance(Duration::from_secs(59)).await;
        tokio::task::yield_now().await;
        assert_eq!(runs.load(Ordering::Relaxed), 0);
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        tokio::time::advance(Duration::from_secs(3600)).await;
        tokio::task::yield_now().await;
        assert_eq!(runs.load(Ordering::Relaxed), 2);
        task.abort();
    }

    #[test]
    fn statuses_map_to_the_python_codes() {
        assert_eq!(availability(429, b"").unwrap_err().0, "rate_limited");
        assert_eq!(availability(504, b"").unwrap_err().0, "timeout");
        assert_eq!(
            availability(401, b"").unwrap_err().0,
            "authentication_failed"
        );
        assert_eq!(availability(404, b"").unwrap_err().0, "rejected");
        assert_eq!(availability(503, b"").unwrap_err().0, "unavailable");
    }

    // webui.py:476-516 — the shape of the answer decides.
    #[test]
    fn answer_shapes() {
        let ok = body(json!({"choices": [{"message": {"content": "OK"}}]}));
        assert_eq!(availability(200, &ok), Ok(2));
        let tool = body(json!({"choices": [{"message": {"content": null, "tool_calls": [{}]}}]}));
        assert_eq!(availability(200, &tool).unwrap_err().0, "tool_only");
        let thought =
            body(json!({"choices": [{"message": {"content": "", "reasoning_content": "hm"}}]}));
        assert_eq!(availability(200, &thought).unwrap_err().0, "reasoning_only");
        let empty = body(json!({"choices": [{"message": {"content": "  "}}]}));
        assert_eq!(availability(200, &empty).unwrap_err().0, "empty_response");
        assert_eq!(availability(200, b"{}").unwrap_err().0, "invalid_response");
        let bad = body(json!({"choices": [{"message": {"content": 5}}]}));
        assert_eq!(availability(200, &bad).unwrap_err().0, "invalid_response");
    }

    // R4-sonde D3/D4: a body read that breaks mid-reply is a provider fault, never
    // an empty or truncated body scored against the model.
    #[test]
    fn a_broken_body_read_is_a_network_error() {
        use crate::upstream::StreamError;

        let err =
            body_chunk(Err::<Option<Bytes>, StreamError>(StreamError::Interrupted)).unwrap_err();
        assert!(!err.timeout);
        assert!(
            body_chunk(Ok::<Option<Bytes>, StreamError>(Some(Bytes::from_static(
                b"ab"
            ))))
            .unwrap()
            .is_some()
        );
        assert!(
            body_chunk(Ok::<Option<Bytes>, StreamError>(None))
                .unwrap()
                .is_none()
        );
    }

    // R4-sonde D1: a member past `OPENVIDIA_LIVE_CATALOG_MAX_MODELS` stays in the
    // served catalog only because the full API id list reaches the cycle.
    #[tokio::test]
    async fn a_probe_cap_does_not_retire_models_past_it() {
        use ov_probe::proof::ProbeClass;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [
                    {"id": "vendor/m0"},
                    {"id": "vendor/m1"},
                    {"id": "vendor/m2"},
                    {"id": "vendor/m3"}
                ]
            })))
            .mount(&server)
            .await;
        // A 200 without a message is a rejected probe, and one rejection leaves a member
        // in place: only the id list can retire it inside this cycle.
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keys.json"), r#"["nvapi-test-key-1"]"#).unwrap();
        std::fs::write(
            dir.path().join("endpoints.json"),
            json!({"endpoints": [format!("{}/v1", server.uri())]}).to_string(),
        )
        .unwrap();
        let built =
            crate::app::build_with(dir.path(), 1919, false, data.path().to_path_buf()).unwrap();
        built
            .state
            .live
            .lock()
            .unwrap()
            .apply_cycle(&["vendor/m3".to_string()], &mut |_| ProbeClass::Passed);

        // The cap bounds probing, never the list `apply_cycle` reads as the whole catalog.
        assert!(live_cycle(&built.state, 1).await.is_some());
        assert!(built.state.live.lock().unwrap().contains("vendor/m3"));
    }
}
