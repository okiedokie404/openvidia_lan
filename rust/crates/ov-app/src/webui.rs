//! Dashboard routes: the static bundle (embedded at compile time) and the `/api/*`
//! surface of `webui.py`. `/api/test-model` and `/api/validate-model` are in `prober.rs`.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::HeaderValue;
use axum::response::Response;
use axum::routing::{get, post};
use bytes::Bytes;
use futures_util::stream;
use ov_http::redact::mask_key;
use serde_json::{Value, json};

use crate::config;
use crate::forward::AppState;
use crate::proxy::json_response;

const INDEX: &[u8] = include_bytes!("../web/index.html");
const STYLES: &[u8] = include_bytes!("../web/styles.css");
const MAIN_JS: &[u8] = include_bytes!("../web/main.js");
const LOGO: &[u8] = include_bytes!("../web/logo.png");
const FAVICON: &[u8] = include_bytes!("../web/favicon.ico");

fn asset(bytes: &'static [u8], mime: &'static str) -> Response {
    let mut r = Response::new(Body::from(bytes));
    r.headers_mut()
        .insert("content-type", HeaderValue::from_static(mime));
    // The bundle is embedded in the binary under stable URLs. Without an
    // explicit policy browsers may keep an older main.js after an upgrade,
    // hiding new dashboard fields while the upgraded backend is already live.
    r.headers_mut().insert(
        "cache-control",
        HeaderValue::from_static("no-store, max-age=0"),
    );
    r
}

pub use ov_probe::validation::is_valid_model_id;

fn masked(keys: &[String]) -> Vec<String> {
    keys.iter().map(|k| mask_key(k)).collect()
}

fn save_keys(st: &AppState, keys: &[String]) -> bool {
    config::ensure_private_dir(&st.config_dir);
    let text = serde_json::to_string_pretty(keys).unwrap_or_else(|_| "[]".into());
    config::write_locked(&st.config_dir.join("keys.json"), &text).is_ok()
}

fn index_of(body: &Value, len: usize) -> Result<usize, &'static str> {
    let i = body
        .get("index")
        .and_then(Value::as_i64)
        .ok_or("index required")?;
    usize::try_from(i)
        .ok()
        .filter(|i| *i < len)
        .ok_or("index out of range")
}

fn upstream_payload(st: &AppState) -> Value {
    let endpoints = st.breaker.as_dict()["endpoints"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let total = endpoints.len();
    let healthy = endpoints
        .iter()
        .filter(|endpoint| endpoint["healthy"] == json!(true))
        .count();
    let status = if total == 0 {
        "unknown"
    } else if healthy == total {
        "ok"
    } else if healthy == 0 {
        "down"
    } else {
        "degraded"
    };
    json!({"status": status, "healthy": healthy, "total": total, "endpoints": endpoints})
}

pub const FORK_ID: &str = "okiedokie404/openvidia_lan";
pub const FORK_FEATURES: [&str; 11] = [
    "lan-access",
    "probe-pacer",
    "durable-probe-jobs",
    "super-vl-native-reasoning",
    "noarg-forced-tool-guard",
    "session-pinning",
    "traffic-loop-diagnostics",
    "cjk-aware-compaction",
    "payload-preview",
    "soft-latency-health",
    "dsh-team-awareness",
];

async fn status(State(st): State<Arc<AppState>>) -> Response {
    let (live, total) = st.pool.count_live();
    json_response(
        200,
        json!({"running": st.running.load(Ordering::Relaxed), "port": st.port, "keys": total,
            "selection_mode": st.selection_mode().as_str(),
            "cooldowns": total - live.min(total), "upstream": upstream_payload(&st),
            "keys_file_differs": crate::keycheck::state_differs(&st),
            "capacity": st.capacity_json(),
            "team": crate::route::team_status(&st),
            "build": {
                "version": env!("CARGO_PKG_VERSION"),
                "fork": FORK_ID,
                "features": FORK_FEATURES,
            }}),
    )
}

async fn stats(State(st): State<Arc<AppState>>) -> Response {
    let views = st.pool.key_views();
    let (live, total) = st.pool.count_live();
    json_response(
        200,
        json!({
            "requests": st.requests.load(Ordering::Relaxed),
            "rotations": st.pool.rotations(),
            "success": st.success.load(Ordering::Relaxed),
            "active_index": st.pool.active_index(),
            "cooldowns": total - live.min(total),
            "total_rpm": views.iter().map(|v| v.rpm).sum::<usize>(),
            "healthy": live,
            "in_flight": views.iter().map(|v| v.in_flight).sum::<u32>(),
            "aggregate_rpm_ceiling": views.iter().map(|v| v.rpm_ceiling.unwrap_or(28)).sum::<usize>(),
            "capacity": st.capacity_json(),
        }),
    )
}

async fn keys(State(st): State<Arc<AppState>>) -> Response {
    json_response(200, json!({"keys": masked(&st.pool.keys())}))
}

async fn keys_reveal(State(st): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let keys = st.pool.keys();
    match index_of(&body, keys.len()) {
        Ok(i) => json_response(200, json!({"ok": true, "key": keys[i]})),
        Err(e) => json_response(200, json!({"ok": false, "error": e})),
    }
}

async fn keys_add(State(st): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let key = body
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if key.is_empty() {
        return json_response(200, json!({"ok": false, "error": "key required"}));
    }
    let mut keys = st.pool.keys();
    if keys.contains(&key) {
        return json_response(200, json!({"ok": false, "error": "key already in pool"}));
    }
    keys.push(key);
    st.pool.set_keys(keys.clone());
    if !save_keys(&st, &keys) {
        return json_response(200, json!({"ok": false, "error": "could not save keys"}));
    }
    json_response(200, json!({"ok": true, "keys": masked(&keys)}))
}

async fn keys_remove(State(st): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let mut keys = st.pool.keys();
    match index_of(&body, keys.len()) {
        Err(e) => json_response(200, json!({"ok": false, "error": e})),
        Ok(i) => {
            keys.remove(i);
            st.pool.set_keys(keys.clone());
            if !save_keys(&st, &keys) {
                return json_response(200, json!({"ok": false, "error": "could not save keys"}));
            }
            json_response(200, json!({"ok": true, "keys": masked(&keys)}))
        }
    }
}

async fn keys_stats(State(st): State<Arc<AppState>>) -> Response {
    let mut map = serde_json::Map::new();
    for v in st.pool.key_views() {
        map.insert(
            v.index.to_string(),
            json!({
                "requests": v.requests, "success": v.success, "failed": v.failed,
                "last_served_model": v.last_served_model,
                "cooldown": if v.cooldown_remaining_s > 0.0 { (v.cooldown_remaining_s * 10.0).round() / 10.0 } else { 0.0 },
                "cooldown_reason": if v.cooldown_remaining_s > 0.0 { v.cooldown_reason.clone() } else { String::new() },
                "rpm": v.rpm, "rpm_ceiling": v.rpm_ceiling.unwrap_or(28),
                "is_valid": !v.invalid, "in_flight": v.in_flight, "consecutive_failures": v.failures,
            }),
        );
    }
    json_response(
        200,
        json!({"active_index": st.pool.active_index(), "key_stats": map}),
    )
}

async fn model_get(State(st): State<Arc<AppState>>) -> Response {
    let m = st
        .active_model
        .lock()
        .map(|m| m.clone())
        .unwrap_or_default();
    json_response(200, json!({"model": m}))
}

async fn model_set(State(st): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let Some(raw) = body.get("model").map(|m| m.as_str()).unwrap_or(Some("")) else {
        return json_response(200, json!({"ok": false, "error": "model must be a string"}));
    };
    let m = raw.trim();
    if !m.is_empty() && !is_valid_model_id(m) {
        return json_response(200, json!({"ok": false, "error": "invalid model id"}));
    }
    if let Ok(mut a) = st.active_model.lock() {
        *a = m.to_string();
    }
    config::ensure_private_dir(&st.config_dir);
    let _ = config::write_private(&st.config_dir.join("active_model"), m);
    json_response(200, json!({"ok": true, "model": m}))
}

async fn presets_get(State(st): State<Arc<AppState>>) -> Response {
    let list: Vec<String> = std::fs::read_to_string(st.config_dir.join("presets.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .unwrap_or_default();
    json_response(200, json!({"presets": list}))
}

async fn presets_set(State(st): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let Some(raw) = body.get("presets").and_then(Value::as_array) else {
        return json_response(200, json!({"ok": false, "error": "presets must be a list"}));
    };
    let ok: Vec<String> = raw
        .iter()
        .filter_map(|m| {
            m.as_str()
                .filter(|s| is_valid_model_id(s))
                .map(str::to_string)
        })
        .collect();
    if ok.len() != raw.len() {
        return json_response(
            200,
            json!({"ok": false, "error": "invalid model id in presets"}),
        );
    }
    config::ensure_private_dir(&st.config_dir);
    let text = serde_json::to_string_pretty(&ok).unwrap_or_else(|_| "[]".into());
    let _ = config::write_private(&st.config_dir.join("presets.json"), &text);
    json_response(200, json!({"ok": true}))
}

async fn model_health(State(st): State<Arc<AppState>>) -> Response {
    let map: serde_json::Map<String, Value> = st.pool.model_health().into_iter().collect();
    json_response(200, Value::Object(map))
}

/// Bundled provider logos, family to URL, for clients that list models
/// outside the `/v1/models` payload.
async fn logos_index() -> Response {
    let map: serde_json::Map<String, Value> = crate::logos::catalog()
        .into_iter()
        .map(|(family, url)| (family.to_string(), Value::String(url)))
        .collect();
    let mut out = serde_json::Map::new();
    out.insert("logos".to_string(), Value::Object(map));
    json_response(200, Value::Object(out))
}

/// Same catalog as `/api/logos`, served from the public logo path so that
/// other origin sidecars (the Team board runs on another port) can read it.
/// Only file names are exposed: the images themselves are public on loopback.
async fn logos_catalog_json() -> Response {
    let map: serde_json::Map<String, Value> = crate::logos::catalog()
        .into_iter()
        .map(|(family, url)| (family.to_string(), Value::String(url)))
        .collect();
    let body = serde_json::to_string(&Value::Object(map)).unwrap_or_else(|_| "{}".into());
    Response::builder()
        .status(200)
        .header("content-type", "application/json")
        .header("access-control-allow-origin", "*")
        .body(body.into())
        .unwrap_or_else(|_| Response::new("{}".into()))
}

/// Antigravity model list scope: favorites only, or the full catalog.
async fn cloudcode_scope_get(State(st): State<Arc<AppState>>) -> Response {
    let only = std::fs::read_to_string(st.config_dir.join("cloudcode_scope.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("only_favorites").and_then(Value::as_bool))
        .unwrap_or(false);
    json_response(200, json!({"only_favorites": only}))
}

async fn cloudcode_scope_set(State(st): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let only = body
        .get("only_favorites")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    config::ensure_private_dir(&st.config_dir);
    let text = serde_json::to_string_pretty(&json!({"only_favorites": only}))
        .unwrap_or_else(|_| "{}".into());
    let _ = config::write_private(&st.config_dir.join("cloudcode_scope.json"), &text);
    json_response(200, json!({"ok": true, "only_favorites": only}))
}

async fn stop(State(st): State<Arc<AppState>>) -> Response {
    st.running.store(false, Ordering::Relaxed);
    json_response(200, json!({"ok": true, "status": "stopped"}))
}

async fn start(State(st): State<Arc<AppState>>) -> Response {
    st.running.store(true, Ordering::Relaxed);
    json_response(200, json!({"ok": true, "status": "running"}))
}

/// The foreground owner polls `restart_requested`; the dashboard only asks.
async fn restart(State(st): State<Arc<AppState>>) -> Response {
    if !st.owner_present.load(Ordering::Relaxed) {
        return json_response(
            409,
            json!({"ok": false, "error": "restart requires the foreground process owner"}),
        );
    }
    st.restart_requested.store(true, Ordering::Relaxed);
    json_response(200, json!({"ok": true, "restarting": true}))
}

fn active(st: &AppState) -> String {
    st.active_model
        .lock()
        .map(|m| m.clone())
        .unwrap_or_default()
}

/// `GET` of one of the three `model_options.json` settings (`webui.py:253-345`).
fn setting_get(st: &AppState, key: &str, field: &str, default: &str) -> Response {
    let model = active(st);
    let opts = crate::model_options::load(&st.config_dir);
    let (value, inherited) = crate::model_options::read_setting(&opts, &model, key, default);
    json_response(
        200,
        json!({"model": model, field: value, "inherited": inherited}),
    )
}

#[allow(clippy::too_many_arguments)]
/// `POST`: validates the value, writes `model_options.json`, logs the change.
fn setting_set(
    st: &AppState,
    body: &Bytes,
    key: &str,
    field: &str,
    default: &str,
    allowed: &[&str],
    auto_value: &str,
    message: &str,
) -> Response {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let value = v.get(field).and_then(Value::as_str).unwrap_or(default);
    if !allowed.contains(&value) {
        return json_response(200, json!({"ok": false, "error": message}));
    }
    let model = v
        .get("model")
        .and_then(Value::as_str)
        .map_or_else(|| active(st), str::to_string);
    if crate::model_options::write_setting(&st.config_dir, &model, key, value, auto_value).is_err()
    {
        return json_response(
            200,
            json!({"ok": false, "error": "could not save model_options.json"}),
        );
    }
    let scope = if model.is_empty() {
        "all models"
    } else {
        &model
    };
    st.log(&format!("◆ {key}={value} for {scope}"));
    let opts = crate::model_options::load(&st.config_dir);
    let (effective, _) = crate::model_options::read_setting(&opts, &model, key, default);
    json_response(200, json!({"ok": true, "model": model, field: effective}))
}

async fn thinking_get(State(st): State<Arc<AppState>>) -> Response {
    setting_get(&st, "thinking", "mode", "auto")
}

async fn thinking_set(State(st): State<Arc<AppState>>, body: Bytes) -> Response {
    setting_set(
        &st,
        &body,
        "thinking",
        "mode",
        "auto",
        &["auto", "on", "off"],
        "auto",
        "mode must be auto, on or off",
    )
}

async fn effort_get(State(st): State<Arc<AppState>>) -> Response {
    setting_get(&st, "reasoning_effort", "effort", "auto")
}

async fn effort_set(State(st): State<Arc<AppState>>, body: Bytes) -> Response {
    setting_set(
        &st,
        &body,
        "reasoning_effort",
        "effort",
        "auto",
        &["auto", "low", "medium", "high", "max"],
        "auto",
        "effort must be auto, low, medium, high or max",
    )
}

async fn fallback_get(State(st): State<Arc<AppState>>, uri: axum::http::Uri) -> Response {
    let global = crate::guard::query_param(uri.query(), "global").as_deref() == Some("1");
    if global {
        // The auto-mode toggle reads and writes the global default: routing sends
        // requests to many models, so a per-model setting would cover one model only.
        let opts = crate::model_options::load(&st.config_dir);
        let value = match opts.get("fallback").and_then(Value::as_str) {
            Some("on") | Some("auto") => "on",
            _ => "off",
        };
        return json_response(200, json!({"global": true, "fallback": value}));
    }
    let model = crate::guard::query_param(uri.query(), "model")
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| active(&st));
    let opts = crate::model_options::load(&st.config_dir);
    // Match the swap rule exactly: `on` and the legacy `auto` both allow an
    // equal-or-stronger swap; `off` (and the default) is strict fixed.
    let value = if crate::swap::fallback_allowed(&opts, &model, None) {
        "on"
    } else {
        "off"
    };
    let inherited = opts
        .get("per_model")
        .and_then(|m| m.get(&model))
        .and_then(|p| p.get("fallback"))
        .is_none();
    json_response(
        200,
        json!({"model": model, "fallback": value, "inherited": inherited}),
    )
}

async fn fallback_set(State(st): State<Arc<AppState>>, body: Bytes) -> Response {
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let raw = v.get("fallback").and_then(Value::as_str).unwrap_or("off");
    let value = match raw {
        "off" => "off",
        // `auto` is the historical alias for `on`; both mean the same swap rule.
        "on" | "auto" => "on",
        _ => {
            return json_response(
                200,
                json!({"ok": false, "error": "fallback must be off or on"}),
            );
        }
    };
    let model = if v.get("global").and_then(Value::as_bool) == Some(true) {
        // Global default: every model not carrying its own per-model fallback.
        // No UI writes per-model `fallback` anymore, so older-build leftovers
        // would silently veto the switch the user just set; clear them.
        match crate::model_options::clear_per_model_fallback(&st.config_dir) {
            Ok(n) if n > 0 => st.log(&format!("◆ cleared {n} per-model fallback overrides")),
            Ok(_) => {}
            Err(_) => {
                return json_response(
                    200,
                    json!({"ok": false, "error": "could not save model_options.json"}),
                );
            }
        }
        String::new()
    } else {
        v.get("model")
            .and_then(Value::as_str)
            .map_or_else(|| active(&st), str::to_string)
    };
    if crate::model_options::write_setting(&st.config_dir, &model, "fallback", value, "").is_err() {
        return json_response(
            200,
            json!({"ok": false, "error": "could not save model_options.json"}),
        );
    }
    let scope = if model.is_empty() {
        "all models"
    } else {
        &model
    };
    st.log(&format!("◆ fallback={value} for {scope}"));
    json_response(200, json!({"ok": true, "model": model, "fallback": value}))
}

async fn selection_mode_get(State(st): State<Arc<AppState>>) -> Response {
    json_response(200, json!({"mode": st.selection_mode().as_str()}))
}

async fn selection_mode_set(State(st): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let mode = match body.get("mode").and_then(Value::as_str) {
        Some("auto") => config::SelectionMode::Auto,
        Some("fixed") => config::SelectionMode::Fixed,
        _ => {
            return json_response(
                200,
                json!({"ok": false, "error": "mode must be auto or fixed"}),
            );
        }
    };
    config::ensure_private_dir(&st.config_dir);
    if config::write_private(
        &st.config_dir.join(config::SELECTION_MODE_FILE),
        mode.as_str(),
    )
    .is_err()
    {
        return json_response(
            200,
            json!({"ok": false, "error": "could not save selection_mode"}),
        );
    }
    if let Ok(mut current) = st.selection_mode.lock() {
        *current = mode;
    }
    if let Ok(mut pins) = st.route_pins.lock() {
        pins.clear();
    }
    st.log(&format!("◆ selection mode = {}", mode.as_str()));
    json_response(200, json!({"ok": true, "mode": mode.as_str()}))
}

const PREVIEW_FIELDS: [&str; 14] = [
    "model",
    "reasoning_effort",
    "chat_template_kwargs",
    "temperature",
    "top_p",
    "tool_choice",
    "parallel_tool_calls",
    "max_tokens",
    "max_completion_tokens",
    "stream",
    "stop",
    "seed",
    "presence_penalty",
    "frequency_penalty",
];

fn preview_view(payload: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in PREVIEW_FIELDS {
        if let Some(value) = payload.get(key) {
            out.insert(key.to_string(), value.clone());
        }
    }
    Value::Object(out)
}

/// Read-only explanation of what a client payload becomes after its protocol
/// adapter, model options and provider normalization. Messages and tool
/// schemas are counted only, never echoed back.
fn effective_payload_preview(st: &AppState, input: &Value) -> Result<Value, String> {
    let obj = input
        .as_object()
        .ok_or_else(|| "Payload must be a JSON object.".to_string())?;
    let wrapped_protocol = obj
        .get("protocol")
        .and_then(Value::as_str)
        .filter(|p| matches!(*p, "chat_completions" | "chat" | "responses" | "anthropic" | "messages"));
    let (protocol, model, adapted) = if let Some(protocol) = wrapped_protocol {
        let model = obj
            .get("model")
            .and_then(Value::as_str)
            .ok_or_else(|| "Wrapper form requires an explicit provider/model id.".to_string())?;
        let raw = obj
            .get("payload")
            .and_then(Value::as_object)
            .ok_or_else(|| "Wrapper form requires payload to be a JSON object.".to_string())?;
        let raw = Value::Object(raw.clone());
        let adapted = match protocol {
            "chat_completions" | "chat" => {
                let mut p = raw;
                p["model"] = json!(model);
                p
            }
            "responses" => {
                let vision = crate::shims::model_has_vision(st, model);
                let mut n = 0u64;
                let mut ids = |prefix: &str| {
                    n += 1;
                    format!("{prefix}{n}")
                };
                ov_protocol::responses::build_chat_payload(&raw, model, vision, &mut ids)
            }
            "anthropic" | "messages" => {
                let vision = crate::shims::model_has_vision(st, model);
                let mut n = 0u64;
                let mut ids = |prefix: &str| {
                    n += 1;
                    format!("{prefix}{n}")
                };
                ov_protocol::anthropic::build_chat_payload(&raw, model, vision, &mut ids)
            }
            _ => return Err("Unsupported preview protocol.".to_string()),
        };
        (
            match protocol {
                "responses" => "responses",
                "anthropic" | "messages" => "anthropic",
                _ => "chat_completions",
            },
            model.to_string(),
            adapted,
        )
    } else {
        let model = obj
            .get("model")
            .and_then(Value::as_str)
            .ok_or_else(|| "A provider/model id is required.".to_string())?;
        ("chat_completions", model.to_string(), input.clone())
    };
    if !model.contains('/') || !is_valid_model_id(&model) {
        return Err("Use an explicit, valid provider/model id for the preview.".to_string());
    }
    let original = preview_view(&adapted);
    let mut effective = adapted;
    crate::model_options::apply(&st.config_dir, &mut effective);
    let profile = crate::model_profiles::get(Some(&model));
    crate::model_profiles::normalize_payload(&profile, &mut effective);
    let effective_view = preview_view(&effective);
    Ok(json!({
        "ok": true,
        "protocol": protocol,
        "model": model,
        "policy": {
            "thinking": crate::model_options::policy(&model).0,
            "reasoning_effort": crate::model_options::policy(&model).1,
        },
        "original": original,
        "effective": effective_view,
        "changed": original != effective_view,
        "messages": effective.get("messages").and_then(Value::as_array).map_or(0, Vec::len),
        "tools_declared": effective.get("tools").and_then(Value::as_array).map_or(0, Vec::len),
        "note": "Preview only; no upstream request is sent. original is after protocol translation and before model policy/normalization.",
    }))
}

async fn payload_preview(State(st): State<Arc<AppState>>, body: Bytes) -> Response {
    if body.len() > 256 * 1024 {
        return json_response(
            413,
            json!({"ok": false, "error": "Preview payload exceeds 256 KiB."}),
        );
    }
    let Ok(input) = serde_json::from_slice::<Value>(&body) else {
        return json_response(400, json!({"ok": false, "error": "Invalid JSON body."}));
    };
    match effective_payload_preview(&st, &input) {
        Ok(preview) => json_response(200, preview),
        Err(error) => json_response(400, json!({"ok": false, "error": error})),
    }
}

/// Live log stream: history first, then new events; a heartbeat comment every 2 s.
async fn logs_stream(State(st): State<Arc<AppState>>) -> Response {
    let body = Body::from_stream(stream::unfold(
        (st, 0u64, true),
        |(st, last, first)| async move {
            if !first {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            let events = st.logs.since(last);
            let last = events.last().map_or(last, |e| e.id);
            let mut out = String::new();
            for e in &events {
                out.push_str(&format!(
                    "data: {}\n\n",
                    json!({"id": e.id, "msg": e.msg, "timestamp": e.timestamp})
                ));
            }
            if events.is_empty() {
                out.push_str(": heartbeat\n\n");
            }
            Some((
                Ok::<Bytes, std::io::Error>(Bytes::from(out)),
                (st, last, false),
            ))
        },
    ));
    let mut r = Response::new(body);
    r.headers_mut().insert(
        "content-type",
        HeaderValue::from_static("text/event-stream"),
    );
    r.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-cache"));
    r
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/",
            get(|| async { asset(INDEX, "text/html; charset=utf-8") }),
        )
        .route("/styles.css", get(|| async { asset(STYLES, "text/css") }))
        .route(
            "/main.js",
            get(|| async { asset(MAIN_JS, "text/javascript") }),
        )
        .route("/logo.png", get(|| async { asset(LOGO, "image/png") }))
        .route("/logos/{file}", get(crate::logos::serve))
        .route("/logos/catalog.json", get(logos_catalog_json))
        .route(
            "/favicon.ico",
            get(|| async { asset(FAVICON, "image/x-icon") }),
        )
        .route("/api/status", get(status))
        .route("/api/stats", get(stats))
        .route("/api/keys", get(keys))
        .route("/api/keys/reveal", post(keys_reveal))
        .route("/api/keys/add", post(keys_add))
        .route("/api/keys/remove", post(keys_remove))
        .route("/api/keys/stats", get(keys_stats))
        .route("/api/model", get(model_get).post(model_set))
        .route(
            "/api/selection-mode",
            get(selection_mode_get).post(selection_mode_set),
        )
        .route("/api/presets", get(presets_get).post(presets_set))
        .route(
            "/api/cloudcode-scope",
            get(cloudcode_scope_get).post(cloudcode_scope_set),
        )
        .route("/api/logos", get(logos_index))
        .route("/api/model-health", get(model_health))
        .route("/api/stop", post(stop))
        .route("/api/start", post(start))
        .route("/api/restart", post(restart))
        .route("/api/thinking", get(thinking_get).post(thinking_set))
        .route("/api/reasoning-effort", get(effort_get).post(effort_set))
        .route("/api/fallback", get(fallback_get).post(fallback_set))
        .route("/api/payload-preview", post(payload_preview))
        .route("/api/test-model", post(crate::prober::test_model))
        .route("/api/validate-model", post(crate::prober::validate_model))
        .route("/api/model-proofs", get(crate::prober::model_proofs_get))
        .route("/api/probe/status", get(crate::prober::probe_status_get))
        .route("/api/probe/batch", post(crate::prober::probe_batch))
        .route("/api/probe/pause", post(crate::prober::probe_pause))
        .route("/api/probe/cancel", post(crate::prober::probe_cancel))
        .route("/api/probe/auto", post(crate::prober::probe_auto_set))
        .route("/api/probe/timezone", post(crate::prober::probe_timezone_sync))
        .route("/api/logs/stream", get(logs_stream))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_payload_reports_breaker_state_honestly() {
        let dir = tempfile::tempdir().unwrap();
        let st = crate::app::build_with(dir.path(), 1919, false, dir.path().join("data"))
            .unwrap()
            .state;
        assert_eq!(upstream_payload(&st)["status"], json!("ok"));
        st.breaker
            .mark_failure("https://integrate.api.nvidia.com/v1/chat/completions");
        let down = upstream_payload(&st);
        assert_eq!(down["status"], json!("down"));
        assert_eq!(down["healthy"], json!(0));
        assert_eq!(down["total"], json!(1));
    }

    #[test]
    fn model_id_rule_matches_config_py() {
        assert!(is_valid_model_id("nvidia/nemotron-3.5-bolt-e4b"));
        assert!(!is_valid_model_id(""));
        assert!(!is_valid_model_id("/leading"));
        assert!(!is_valid_model_id("has space"));
        assert!(!is_valid_model_id(&"a".repeat(129)));
        assert!(is_valid_model_id(&"a".repeat(128)));
    }

    #[test]
    fn index_validation() {
        assert_eq!(index_of(&json!({"index": 1}), 2), Ok(1));
        assert_eq!(index_of(&json!({"index": 2}), 2), Err("index out of range"));
        assert_eq!(
            index_of(&json!({"index": -1}), 2),
            Err("index out of range")
        );
        assert_eq!(index_of(&json!({}), 2), Err("index required"));
    }

    #[test]
    fn effective_payload_preview_shows_normalization_without_echoing_messages() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keys.json"), r#"["nvapi-test-key-1"]"#).unwrap();
        let st = crate::app::build_with(dir.path(), 1919, false, dir.path().join("data"))
            .unwrap()
            .state;
        let model = "nvidia/nemotron-3.5-super-vl-120b-a12b";
        let input = json!({
            "model": model,
            "messages": [{"role": "user", "content": "private prompt must not be echoed"}],
            "reasoning_effort": "medium",
            "tools": [{
                "type": "function",
                "function": {"name": "list_projects", "parameters": {"type": "object", "properties": {}}}
            }],
            "tool_choice": "required"
        });
        let preview = effective_payload_preview(&st, &input).unwrap();
        assert_eq!(preview["original"]["reasoning_effort"], "medium");
        assert_eq!(preview["effective"]["reasoning_effort"], "high");
        assert_eq!(preview["original"]["tool_choice"], "required");
        assert_eq!(preview["effective"]["tool_choice"], "auto");
        assert!(preview["effective"].get("chat_template_kwargs").is_none());
        assert!(preview["effective"].get("temperature").is_none());
        assert_eq!(preview["changed"], true);
        assert_eq!(preview["messages"], 1);
        assert_eq!(preview["tools_declared"], 1);
        assert!(!preview.to_string().contains("private prompt"));

        let unchanged = effective_payload_preview(&st, &json!({"model": model})).unwrap();
        assert_eq!(unchanged["changed"], false);
        assert!(unchanged["effective"].get("reasoning_effort").is_none());

        let wrapped = json!({
            "protocol": "responses",
            "model": model,
            "payload": {
                "input": "private responses prompt",
                "reasoning": {"effort": "high"},
                "tools": [{
                    "type": "function",
                    "name": "list_projects",
                    "parameters": {"type": "object", "properties": {}}
                }],
                "tool_choice": {"type": "function", "name": "list_projects"}
            }
        });
        let responses = effective_payload_preview(&st, &wrapped).unwrap();
        assert_eq!(responses["protocol"], "responses");
        assert_eq!(responses["effective"]["reasoning_effort"], "high");
        assert_eq!(responses["effective"]["tool_choice"], "auto");
        assert!(responses["effective"].get("chat_template_kwargs").is_none());
        assert_eq!(responses["changed"], true);
        assert_eq!(responses["messages"], 1);
        assert!(!responses.to_string().contains("private responses prompt"));
        assert!(effective_payload_preview(&st, &json!({"model": "openvidia"})).is_err());
    }
}
