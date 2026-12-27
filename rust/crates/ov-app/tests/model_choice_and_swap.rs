//! Defects measured live on 2026-12-07: the model named by the client was ignored on
//! `/v1/messages` and `/v1/responses`, and an end-of-life model (410) or an open circuit
//! never swapped to a model that works. Upstream is a wiremock server; every directory is
//! a temporary one.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use ov_app::app::{Built, build_with};
use ov_rotation::engine::{KeyPool, ModelResult};
use serde_json::{Value, json};
use tower::ServiceExt;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const DEAD: &str = "deepseek-ai/deepseek-v4-flash";
const ALIVE: &str = "thinkingmachines/inkling-2-small";
const LIGHTNING: &str = "nvidia/nemotron-3.5-lightning-30b-a3b";
const KIMI: &str = "moonshotai/kimi-k3.1-pro";
const ULTRA: &str = "nvidia/nemotron-3-ultra-550b-a55b";
const QWEN: &str = "qwen/qwen4-35b-a3b";
const ACCOUNT_404_BODY: &str = r#"{"detail":"Function '8c5526a6-7ce6-4d65-b5d6-62c72144cf15': Not found for account 'SV2rVST_9wevV3XrdYAj-OE6H7XgFgiWVfbQPcGKavM'"}"#;

struct Env {
    _dir: tempfile::TempDir,
    _data: tempfile::TempDir,
    data_path: std::path::PathBuf,
    built: Built,
    server: MockServer,
}

async fn env(active: &str, options: Option<Value>, presets: Value) -> Env {
    env_full(active, options, presets, None).await
}

async fn env_with_routing(routing: Value) -> Env {
    env_full(ALIVE, None, json!([]), Some(routing)).await
}

async fn env_fixed(active: &str, routing: Option<Value>) -> Env {
    env_full_with(active, None, json!([]), routing, Some("fixed")).await
}

async fn env_full(
    active: &str,
    options: Option<Value>,
    presets: Value,
    routing: Option<Value>,
) -> Env {
    env_full_with(active, options, presets, routing, None).await
}

async fn env_full_with(
    active: &str,
    options: Option<Value>,
    presets: Value,
    routing: Option<Value>,
    selection_mode: Option<&str>,
) -> Env {
    env_full_keys(
        active,
        options,
        presets,
        routing,
        selection_mode,
        r#"["nvapi-test-key-1"]"#,
    )
    .await
}

async fn env_full_keys(
    active: &str,
    options: Option<Value>,
    presets: Value,
    routing: Option<Value>,
    selection_mode: Option<&str>,
    keys: &str,
) -> Env {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("keys.json"), keys).unwrap();
    std::fs::write(dir.path().join("active_model"), active).unwrap();
    std::fs::write(dir.path().join("presets.json"), presets.to_string()).unwrap();
    std::fs::write(
        dir.path().join("endpoints.json"),
        json!({"endpoints": [format!("{}/v1", server.uri())]}).to_string(),
    )
    .unwrap();
    if let Some(o) = options {
        std::fs::write(dir.path().join("model_options.json"), o.to_string()).unwrap();
    }
    if let Some(r) = routing {
        std::fs::write(dir.path().join("instradamento.json"), r.to_string()).unwrap();
    }
    if let Some(mode) = selection_mode {
        std::fs::write(dir.path().join("selection_mode"), mode).unwrap();
    }
    let data_path = data.path().to_path_buf();
    let built = build_with(dir.path(), 1919, false, data_path.clone()).unwrap();
    Env {
        _dir: dir,
        _data: data,
        data_path,
        built,
        server,
    }
}

fn chat_ok(model: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "model": model,
        "choices": [{"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant", "content": "hello"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
    }))
}

async fn post(app: &Router, uri: &str, body: Value) -> (u16, axum::http::HeaderMap, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("host", "localhost:1919")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, value)
}

async fn post_text(app: &Router, uri: &str, body: Value) -> (u16, axum::http::HeaderMap, String) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("host", "localhost:1919")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8_lossy(&bytes).into_owned())
}

async fn mount_model(server: &MockServer, model: &str, template: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_partial_json(json!({"model": model})))
        .respond_with(template)
        .mount(server)
        .await;
}

async fn get_guarded(app: &Router, uri: &str, token: &str) -> (u16, Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("host", "localhost:1919")
        .header(ov_app::guard::TOKEN_HEADER, token)
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn served_traffic_is_measured_and_exposed_without_prompts() {
    let e = env(ALIVE, None, json!([])).await;
    mount_model(&e.server, ALIVE, chat_ok(ALIVE)).await;
    let (status, _, body) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({"model": ALIVE, "messages": [{"role": "user", "content": "zebra-prompt-9f3"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let token = std::fs::read_to_string(&e.built.token_path).unwrap();
    let (status, traffic) = get_guarded(&e.built.router, "/ops/traffic", token.trim()).await;
    assert_eq!(status, 200, "{traffic}");
    let row = &traffic["models"][0];
    assert_eq!(row["model"], ALIVE);
    assert_eq!(row["samples"], 1);
    assert_eq!(row["complete"], 1);
    assert_eq!(row["completion_tokens"], 1);
    assert!(
        !traffic.to_string().contains("zebra-prompt-9f3"),
        "no prompt content in metrics"
    );
}

// Defect 1. `/v1/messages` with an explicit NVIDIA model runs on that model, not on the
// (retired) active one.
#[tokio::test]
async fn messages_uses_the_model_in_the_request() {
    let e = env(DEAD, None, json!([])).await;
    mount_model(
        &e.server,
        DEAD,
        ResponseTemplate::new(410).set_body_string("end of life"),
    )
    .await;
    mount_model(&e.server, ALIVE, chat_ok(ALIVE)).await;
    let (status, _, body) = post(
        &e.built.router,
        "/v1/messages",
        json!({"model": ALIVE, "max_tokens": 16,
               "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["type"], json!("message"));
}

// Defect 1, Codex side.
#[tokio::test]
async fn responses_uses_the_model_in_the_request() {
    let e = env(DEAD, None, json!([])).await;
    mount_model(
        &e.server,
        DEAD,
        ResponseTemplate::new(410).set_body_string("end of life"),
    )
    .await;
    mount_model(&e.server, ALIVE, chat_ok(ALIVE)).await;
    let (status, headers, body) = post(
        &e.built.router,
        "/v1/responses",
        json!({"model": ALIVE, "input": "hi"}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        headers
            .get("x-openvidia-served-model")
            .unwrap()
            .to_str()
            .unwrap(),
        ALIVE
    );
}

// A client alias (`claude-*`, `gpt-*`, `openvidia`) has no provider prefix and still means
// "the model the user selected" (`anthropic_shim.py:195-198`).
#[tokio::test]
async fn client_aliases_still_use_the_active_model() {
    let e = env(ALIVE, None, json!([])).await;
    mount_model(&e.server, ALIVE, chat_ok(ALIVE)).await;
    let (status, _, body) = post(
        &e.built.router,
        "/v1/messages",
        json!({"model": "claude-sonnet-4-5", "max_tokens": 16,
               "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
}

fn automatic_routes() -> Value {
    json!({"rotte": {
        "classification:easy:short": [{"agente": "", "modello": LIGHTNING}],
        "code:easy:short": [{"agente": "", "modello": ALIVE}],
        "code:medium:short": [{"agente": "", "modello": ALIVE}],
        "reasoning:hard:short": [{"agente": "", "modello": KIMI}]
    }})
}

fn last_served(e: &Env) -> String {
    let text = std::fs::read_to_string(e.data_path.join("traffic.jsonl")).unwrap();
    let last: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    last["served_model"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn aliases_are_routed_from_the_request_content_on_every_protocol() {
    let cases = [
        (
            "/v1/chat/completions",
            json!({"model": "openvidia", "messages": [{"role": "user", "content": "Classifica questo testo come positivo, negativo o neutro: servizio gentile. Rispondi solo con l'etichetta."}]}),
            LIGHTNING,
        ),
        (
            "/v1/messages",
            json!({"model": "claude-sonnet-4-5", "max_tokens": 16, "messages": [{"role": "user", "content": "Classifica questo testo come positivo, negativo o neutro: servizio gentile. Rispondi solo con l'etichetta."}]}),
            LIGHTNING,
        ),
        (
            "/v1/responses",
            json!({"model": "gpt-5", "input": "Scrivi una funzione Python chiamata somma che accetta a e b."}),
            ALIVE,
        ),
        (
            "/v1/chat/completions",
            json!({"model": "openvidia", "messages": [{"role": "user", "content": "Analizza e dimostra con attenzione perché questa architettura distribuita è sicura."}]}),
            KIMI,
        ),
    ];
    for (uri, body, expected) in cases {
        let e = env_with_routing(automatic_routes()).await;
        mount_model(&e.server, expected, chat_ok(expected)).await;
        let requested = body["model"].clone();
        let (status, _, out) = post(&e.built.router, uri, body).await;
        assert_eq!(status, 200, "{uri}: {out}");
        let text = std::fs::read_to_string(e.data_path.join("traffic.jsonl")).unwrap();
        let last: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(last["requested_model"], requested, "{uri}");
        assert_eq!(last["served_model"], json!(expected), "{uri}");
    }
}

#[tokio::test]
async fn explicit_models_bypass_only_automatic_classification() {
    let e = env_with_routing(automatic_routes()).await;
    mount_model(&e.server, ALIVE, chat_ok(ALIVE)).await;
    let (status, _, out) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({"model": ALIVE, "messages": [{"role": "user", "content": "Classifica questo testo come positivo o negativo. Rispondi solo con l'etichetta."}]}),
    )
    .await;
    assert_eq!(status, 200, "{out}");
}

#[tokio::test]
async fn legacy_italian_route_keys_still_route_to_the_canonical_english_keys() {
    let e = env_with_routing(json!({"rotte": {
        "codice:medio:breve": [{"agente": "", "modello": KIMI}]
    }}))
    .await;
    mount_model(&e.server, KIMI, chat_ok(KIMI)).await;
    let (status, _, out) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({
            "model": "openvidia",
            "messages": [{"role": "user", "content": "Fix this bug"}],
            "tools": [{"type": "function", "function": {"name": "read_file"}}]
        }),
    )
    .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(last_served(&e), KIMI);
}

#[tokio::test]
async fn fixed_mode_uses_the_active_model_for_every_alias() {
    let e = env_fixed(ALIVE, Some(automatic_routes())).await;
    mount_model(&e.server, ALIVE, chat_ok(ALIVE)).await;
    let text = "Classifica questo testo come positivo, negativo o neutro. Rispondi solo con l'etichetta.";
    let cases = [
        (
            "/v1/chat/completions",
            json!({"model": "openvidia", "messages": [{"role": "user", "content": text}]}),
        ),
        (
            "/v1/messages",
            json!({"model": "claude-sonnet-4-5", "max_tokens": 16,
                   "messages": [{"role": "user", "content": text}]}),
        ),
        (
            "/v1/responses",
            json!({"model": "gpt-5", "input": text}),
        ),
    ];
    for (uri, body) in cases {
        let (status, _, out) = post(&e.built.router, uri, body).await;
        assert_eq!(status, 200, "{uri}: {out}");
        assert_eq!(last_served(&e), ALIVE, "{uri}");
    }
}

#[tokio::test]
async fn fixed_mode_failure_strategy_off_returns_503_and_on_swaps() {
    let opts_off = json!({"fallback": "off", "model_classes": {DEAD: "strong", ALIVE: "strong"}});
    let e = env_full_with(DEAD, Some(opts_off), json!([ALIVE]), None, Some("fixed")).await;
    mount_model(&e.server, ALIVE, chat_ok(ALIVE)).await;
    for _ in 0..3 {
        e.built.state.pool.record_model_result(
            DEAD,
            ModelResult {
                status: 410,
                ..ModelResult::default()
            },
        );
    }
    assert!(e.built.state.pool.is_model_circuit_open(DEAD));
    let body = json!({"model": "openvidia", "messages": [{"role": "user", "content": "hi"}]});
    let (status, _, out) = post(&e.built.router, "/v1/chat/completions", body.clone()).await;
    assert_eq!(status, 503, "{out}");
    assert!(out["error"].as_str().unwrap().contains("fallback disabled"));

    let opts_on = json!({"fallback": "on", "model_classes": {DEAD: "strong", ALIVE: "strong"}});
    std::fs::write(
        e.built.state.config_dir.join("model_options.json"),
        opts_on.to_string(),
    )
    .unwrap();
    let (status, headers, out) = post(&e.built.router, "/v1/chat/completions", body).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(
        headers
            .get("x-openvidia-served-model")
            .unwrap()
            .to_str()
            .unwrap(),
        ALIVE
    );
}

#[tokio::test]
async fn route_order_falls_back_to_an_equal_or_stronger_model() {
    const GLM: &str = "z-ai/glm-5.3-flash";
    const QWEN: &str = "qwen/qwen4-35b-a3b";
    let routes = json!({"rotte": {
        "code:medium:short": [{"agente": "", "modello": GLM}]
    }});
    let e = env_full_with(ALIVE, None, json!([QWEN]), Some(routes), None).await;
    mount_model(&e.server, QWEN, chat_ok(QWEN)).await;
    for _ in 0..3 {
        e.built.state.pool.record_model_result(
            GLM,
            ModelResult {
                status: 410,
                ..ModelResult::default()
            },
        );
    }
    assert!(e.built.state.pool.is_model_circuit_open(GLM));
    let (status, headers, out) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({
            "model": "openvidia",
            "messages": [{"role": "user", "content": "Fix this bug"}],
            "tools": [{"type": "function", "function": {"name": "read_file"}}]
        }),
    )
    .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(
        headers
            .get("x-openvidia-served-model")
            .unwrap()
            .to_str()
            .unwrap(),
        QWEN
    );
}

#[tokio::test]
async fn fixed_mode_explicit_model_and_manual_route_header_still_work() {
    let e = env_fixed(
        ALIVE,
        Some(json!({"rotte": {
            "code:hard:short": [{"agente": "", "modello": LIGHTNING}]
        }})),
    )
    .await;
    mount_model(&e.server, KIMI, chat_ok(KIMI)).await;
    mount_model(&e.server, LIGHTNING, chat_ok(LIGHTNING)).await;
    let (status, _, out) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({"model": KIMI, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(last_served(&e), KIMI);

    let req = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("host", "localhost:1919")
        .header("content-type", "application/json")
        .header("x-openvidia-route", "codice:difficile:breve")
        .body(Body::from(
            json!({"model": "openvidia", "messages": [{"role": "user", "content": "hi"}]})
                .to_string(),
        ))
        .unwrap();
    let resp = e.built.router.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let out: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(status, 200, "{out}");
    assert_eq!(last_served(&e), LIGHTNING);
}

#[tokio::test]
async fn instradamento_changes_apply_without_a_restart() {
    let e = env_with_routing(json!({"rotte": {
        "code:medium:short": [{"agente": "", "modello": ALIVE}]
    }}))
    .await;
    mount_model(&e.server, ALIVE, chat_ok(ALIVE)).await;
    mount_model(&e.server, KIMI, chat_ok(KIMI)).await;
    let body = json!({
        "model": "openvidia",
        "messages": [{"role": "user", "content": "Fix this bug"}],
        "tools": [{"type": "function", "function": {"name": "read_file"}}]
    });
    let (status, _, out) = post(&e.built.router, "/v1/chat/completions", body.clone()).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(last_served(&e), ALIVE);

    std::fs::write(
        e.built.state.config_dir.join("instradamento.json"),
        json!({"rotte": {
            "code:medium:short": [{"agente": "", "modello": KIMI}]
        }})
        .to_string(),
    )
    .unwrap();
    let (status, _, out) = post(&e.built.router, "/v1/chat/completions", body).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(last_served(&e), KIMI);
}

// DSH Team gives every worker its own Session id in `prompt_cache_key` when
// compat.promptCacheKeyMode is enabled. Team mode keeps that id inside
// OpenVidia for a stable lease, spreads concurrent workers over the proven
// route candidates, and never forwards the synthetic field to NVIDIA.
#[tokio::test]
async fn dsh_team_sessions_are_spread_pinned_and_transport_field_is_stripped() {
    let e = env_with_routing(json!({"rotte": {
        "code:medium:short": [
            {"agente": "", "modello": ALIVE},
            {"agente": "", "modello": KIMI},
            {"agente": "", "modello": LIGHTNING}
        ]
    }}))
    .await;
    mount_model(&e.server, ALIVE, chat_ok(ALIVE)).await;
    mount_model(&e.server, KIMI, chat_ok(KIMI)).await;
    mount_model(&e.server, LIGHTNING, chat_ok(LIGHTNING)).await;

    let body = |session: &str| {
        json!({
            "model": "openvidia",
            "prompt_cache_key": session,
            "messages": [{"role": "user", "content": "Fix this bug"}],
            "tools": [{"type": "function", "function": {"name": "read_file"}}]
        })
    };
    let post_team = |payload: Value| {
        let request = Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("host", "localhost:1919")
            .header("content-type", "application/json")
            .header("x-openvidia-team", "1")
            .header("x-openvidia-agent", "dsh")
            .body(Body::from(payload.to_string()))
            .unwrap();
        e.built.router.clone().oneshot(request)
    };

    let mut first_session_model = String::new();
    let mut picks = Vec::new();
    for n in 0..3 {
        let response = post_team(body(&format!("dsh-session-{n}"))).await.unwrap();
        let status = response.status().as_u16();
        let served = response
            .headers()
            .get("x-openvidia-served-model")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(status, 200, "session {n}");
        if n == 0 {
            first_session_model = served.clone();
        }
        picks.push(served);
    }
    let mut expected = vec![ALIVE.to_string(), KIMI.to_string(), LIGHTNING.to_string()];
    expected.sort();
    picks.sort();
    assert_eq!(picks, expected, "three new workers must occupy three distinct leases");

    // A later turn of the same Agent Session keeps its first model.
    let response = post_team(body("dsh-session-0")).await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(
        response
            .headers()
            .get("x-openvidia-served-model")
            .and_then(|v| v.to_str().ok()),
        Some(first_session_model.as_str())
    );

    let team = ov_app::route::team_status(&e.built.state);
    assert_eq!(team["team_pins"], 3, "{team}");

    // A dead pinned model loses its lease; the same session rebalances onto
    // another usable candidate on its next turn.
    for _ in 0..3 {
        e.built.state.pool.record_model_result(
            &first_session_model,
            ModelResult {
                status: 500,
                ..ModelResult::default()
            },
        );
    }
    assert!(e.built.state.pool.is_model_unavailable(&first_session_model));
    let response = post_team(body("dsh-session-0")).await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let replacement = response
        .headers()
        .get("x-openvidia-served-model")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert_ne!(replacement, first_session_model);
    let team = ov_app::route::team_status(&e.built.state);
    assert_eq!(team["team_pins"], 3, "replacement refreshes the same session lease: {team}");

    let received = e.server.received_requests().await.unwrap_or_default();
    assert_eq!(received.len(), 5, "every request reached the upstream mock");
    for request in received {
        let sent: Value = serde_json::from_slice(&request.body).unwrap();
        assert!(
            sent.get("prompt_cache_key").is_none(),
            "OpenVidia lease key leaked upstream: {sent}"
        );
    }
}

// Defect 2. An open circuit with `fallback: auto` swaps to a model of an equal class
// (`proxy_app.py:845-880`), names the swap in the headers and logs it.
#[tokio::test]
async fn open_circuit_swaps_to_a_working_model() {
    let opts = json!({"fallback": "auto", "model_classes": {DEAD: "strong", ALIVE: "strong"}});
    let e = env(DEAD, Some(opts), json!([ALIVE])).await;
    mount_model(&e.server, ALIVE, chat_ok(ALIVE)).await;
    for _ in 0..3 {
        e.built.state.pool.record_model_result(
            DEAD,
            ModelResult {
                status: 410,
                ..ModelResult::default()
            },
        );
    }
    assert!(e.built.state.pool.is_model_circuit_open(DEAD));
    let (status, headers, body) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({"model": DEAD, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        headers
            .get("x-openvidia-served-model")
            .unwrap()
            .to_str()
            .unwrap(),
        ALIVE
    );
    assert_eq!(
        headers
            .get("x-openvidia-failover")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("{DEAD} -> {ALIVE}; motivo=circuit")
    );
    let log = std::fs::read_to_string(e.data_path.join("failover.jsonl")).unwrap();
    assert!(log.contains(ALIVE) && log.contains("circuit"));
}

// Defect 2, the exact reported case: the retired model answers 410 "end of life" until its
// circuit opens, then the next request is served by the working model.
#[tokio::test]
async fn end_of_life_410_ends_in_a_swap() {
    let opts = json!({"fallback": "auto", "model_classes": {DEAD: "strong", ALIVE: "strong"}});
    let e = env(DEAD, Some(opts), json!([ALIVE])).await;
    mount_model(
        &e.server,
        DEAD,
        ResponseTemplate::new(410).set_body_json(json!({"detail": "end of life"})),
    )
    .await;
    mount_model(&e.server, ALIVE, chat_ok(ALIVE)).await;
    let mut served = None;
    for _ in 0..8 {
        let (status, headers, _) = post(
            &e.built.router,
            "/v1/chat/completions",
            json!({"model": DEAD, "messages": [{"role": "user", "content": "hi"}]}),
        )
        .await;
        if status == 200 {
            served = headers
                .get("x-openvidia-served-model")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            break;
        }
        assert_ne!(status, 200);
    }
    assert_eq!(
        served.as_deref(),
        Some(ALIVE),
        "the 410 model must be swapped out"
    );
}

// Protocol paths fall back to a configured provider before any output, and name
// the provider in the header; their streaming forms never replay.
#[tokio::test]
async fn protocol_paths_try_the_configured_provider() {
    for uri in ["/v1/messages", "/v1/responses"] {
        let e = env(ALIVE, None, json!([])).await;
        mount_model(
            &e.server,
            ALIVE,
            ResponseTemplate::new(429).set_body_json(json!({"detail": "rate"})),
        )
        .await;
        let provider = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(chat_ok("fallback/model"))
            .mount(&provider)
            .await;
        std::fs::write(
            e.built.state.config_dir.join("providers.json"),
            json!([{"name": "other", "base_url": format!("{}/v1", provider.uri()),
                    "api_key_env": "PATH", "models": {"fallback/model": ALIVE}}])
            .to_string(),
        )
        .unwrap();
        let body = if uri == "/v1/messages" {
            json!({"model": ALIVE, "max_tokens": 16,
                   "messages": [{"role": "user", "content": "hi"}]})
        } else {
            json!({"model": ALIVE, "input": "hi"})
        };
        let (status, headers, out) = post(&e.built.router, uri, body).await;
        assert_eq!(status, 200, "{uri}: {out}");
        assert_eq!(
            headers
                .get("x-openvidia-provider")
                .and_then(|v| v.to_str().ok()),
            Some("other"),
            "{uri}"
        );
    }
}

// `fallback: off` (the shipped default) keeps the honest 503 with Retry-After
// (`failover.py:168-177`; the strict header is covered by `swap.rs` unit tests).
#[tokio::test]
async fn swap_is_refused_when_off() {
    let e = env(DEAD, None, json!([ALIVE])).await;
    mount_model(&e.server, ALIVE, chat_ok(ALIVE)).await;
    for _ in 0..3 {
        e.built.state.pool.record_model_result(
            DEAD,
            ModelResult {
                status: 410,
                ..ModelResult::default()
            },
        );
    }
    let (status, headers, body) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({"model": DEAD, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, 503);
    assert!(headers.get("retry-after").is_some());
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("fallback disabled")
    );
}

// 13 Dec, the measured case: `moonshotai/kimi-k3.1-pro` answered 404 ("404 page not found")
// to 15.9k requests in one hour while `stepfun-ai/step-5-preview`, the configured
// `fallback_to` target, was healthy. A 404 is not a bad request: the provider does not
// serve the model right now, so the configured fallback has to answer instead.
#[tokio::test]
async fn a_404_reaches_the_configured_fallback() {
    const TARGET: &str = "stepfun-ai/step-5-preview";
    let opts = json!({
        "fallback": "on",
        "per_model": {KIMI: {"fallback_to": [TARGET]}},
    });
    let e = env(KIMI, Some(opts), json!([KIMI])).await;
    mount_model(
        &e.server,
        KIMI,
        ResponseTemplate::new(404).set_body_string("404 page not found"),
    )
    .await;
    mount_model(&e.server, TARGET, chat_ok(TARGET)).await;
    let (status, headers, body) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({"model": KIMI, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        headers
            .get("x-openvidia-served-model")
            .unwrap()
            .to_str()
            .unwrap(),
        TARGET
    );
    assert_eq!(
        headers
            .get("x-openvidia-failover")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("{KIMI} -> {TARGET}; motivo=not-served")
    );
    let log = std::fs::read_to_string(e.data_path.join("failover.jsonl")).unwrap();
    assert!(log.contains("not-served"), "{log}");
}

// 26 Dec: `nvidia/nemotron-3-ultra-550b-a55b` answered `Function ... Not found
// for account` on every key and the swap died with "no preset or passing model
// of an equal or stronger class": no fallback_to, no frontier preset. The
// routing table is now a candidate source and a `not-served` swap may
// downgrade as a last resort, so the request lands on the working model the
// user actually assigned.
#[tokio::test]
async fn a_404_on_nemotron_ultra_downgrades_to_a_routing_model() {
    let opts = json!({"fallback": "on"});
    let routing = json!({"rotte": {"code:easy:any": [{"modello": LIGHTNING}]}});
    let e = env_full_with(ULTRA, Some(opts), json!([]), Some(routing), None).await;
    mount_model(
        &e.server,
        ULTRA,
        ResponseTemplate::new(404).set_body_string(ACCOUNT_404_BODY),
    )
    .await;
    mount_model(&e.server, LIGHTNING, chat_ok(LIGHTNING)).await;
    let (status, headers, body) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({"model": ULTRA, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        headers
            .get("x-openvidia-served-model")
            .unwrap()
            .to_str()
            .unwrap(),
        LIGHTNING
    );
    assert_eq!(
        headers
            .get("x-openvidia-failover")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("{ULTRA} -> {LIGHTNING}; motivo=not-served")
    );
    let log = std::fs::read_to_string(e.data_path.join("failover.jsonl")).unwrap();
    assert!(log.contains("not-served"), "{log}");
}

// 26 Dec, the follow-up measured incident: the 404 downgrade landed on
// `qwen/qwen4-35b-a3b`, which answered 400 "Invalid request", and the chain
// ended there with the client holding an unexplained 400. A swapped-to model
// that rejects the payload is one more dead candidate, not the end: the chain
// hops to the next one, still bounded by MAX_SWAP_HOPS.
#[tokio::test]
async fn a_400_on_a_swap_target_hops_to_the_next_candidate() {
    let opts = json!({"fallback": "on"});
    let e = env_full_with(ULTRA, Some(opts), json!([QWEN, LIGHTNING]), None, None).await;
    mount_model(
        &e.server,
        ULTRA,
        ResponseTemplate::new(404).set_body_string(ACCOUNT_404_BODY),
    )
    .await;
    mount_model(
        &e.server,
        QWEN,
        ResponseTemplate::new(400).set_body_string(r#"{"error":{"message":"Invalid request"}}"#),
    )
    .await;
    mount_model(&e.server, LIGHTNING, chat_ok(LIGHTNING)).await;
    let (status, headers, body) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({"model": ULTRA, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        headers
            .get("x-openvidia-served-model")
            .unwrap()
            .to_str()
            .unwrap(),
        LIGHTNING
    );
    assert_eq!(
        headers
            .get("x-openvidia-failover")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("{ULTRA} -> {LIGHTNING}; motivo=not-served")
    );
    let log = std::fs::read_to_string(e.data_path.join("failover.jsonl")).unwrap();
    assert!(log.contains("not-served"), "{log}");
}

// 26 Dec, the measured qwen4 400: the handler had applied nemotron-ultra's
// shipped per-model options (`extra_payload`: chat_template_kwargs,
// temperature 1.0, top_p 0.95) into the payload, the swap reused them, and
// qwen4-35b answered `400 Invalid request` for fields it never asked for. A
// swap resets to the pre-apply payload, so only the target's own options run.
#[tokio::test]
async fn a_swap_does_not_carry_the_previous_models_applied_options() {
    let opts = json!({"fallback": "on"});
    let e = env_full_with(ULTRA, Some(opts), json!([QWEN]), None, None).await;
    mount_model(
        &e.server,
        ULTRA,
        ResponseTemplate::new(404).set_body_string(ACCOUNT_404_BODY),
    )
    .await;
    mount_model(&e.server, QWEN, chat_ok(QWEN)).await;
    let (status, _, body) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({"model": ULTRA, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let requests = e.server.received_requests().await.unwrap_or_default();
    let payloads: Vec<Value> = requests
        .iter()
        .filter_map(|r| serde_json::from_slice(&r.body).ok())
        .collect();
    let ultra = payloads
        .iter()
        .find(|v| v["model"] == json!(ULTRA))
        .expect("ultra request");
    // Sanity: the shipped per-model defaults were applied on the way in.
    assert!(ultra.get("chat_template_kwargs").is_some(), "{ultra}");
    assert_eq!(ultra["temperature"], json!(1.0), "{ultra}");
    let qwen = payloads
        .iter()
        .find(|v| v["model"] == json!(QWEN))
        .expect("qwen request");
    assert!(qwen.get("chat_template_kwargs").is_none(), "{qwen}");
    assert!(qwen.get("temperature").is_none(), "{qwen}");
    assert!(qwen.get("top_p").is_none(), "{qwen}");
    assert!(qwen.get("reasoning_effort").is_none(), "{qwen}");
}

// Without a configured fallback the client still gets the 404, never a silent swap.
#[tokio::test]
async fn a_404_without_a_fallback_is_returned_as_is() {
    let opts = json!({"fallback": "off"});
    let e = env(KIMI, Some(opts), json!([KIMI])).await;
    mount_model(
        &e.server,
        KIMI,
        ResponseTemplate::new(404).set_body_string("404 page not found"),
    )
    .await;
    let (status, _, body) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({"model": KIMI, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, 404, "{body}");
}

// A streaming chat request has not written a single byte before the upstream
// opens, so the 404 swap is safe for it too (the protocol shims pre-write their
// events and set `provider_fallback: false` for streaming themselves).
fn chat_stream_ok(model: &str) -> ResponseTemplate {
    let first = json!({"id": "chatcmpl-1", "object": "chat.completion.chunk", "model": model,
                       "choices": [{"index": 0, "delta": {"content": "hello"}, "finish_reason": null}]});
    let last = json!({"id": "chatcmpl-1", "object": "chat.completion.chunk", "model": model,
                      "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]});
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(format!(
            "data: {first}\n\ndata: {last}\n\ndata: [DONE]\n\n"
        ))
}

fn failover_log(e: &Env) -> String {
    std::fs::read_to_string(e.data_path.join("failover.jsonl")).unwrap_or_default()
}

#[tokio::test]
async fn a_streaming_404_reaches_the_configured_fallback() {
    const TARGET: &str = "stepfun-ai/step-5-preview";
    let opts = json!({
        "fallback": "on",
        "per_model": {KIMI: {"fallback_to": [TARGET]}},
    });
    let e = env(KIMI, Some(opts), json!([KIMI])).await;
    mount_model(
        &e.server,
        KIMI,
        ResponseTemplate::new(404).set_body_string("404 page not found"),
    )
    .await;
    mount_model(&e.server, TARGET, chat_stream_ok(TARGET)).await;
    let (status, headers, _) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({
            "model": KIMI, "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        headers
            .get("x-openvidia-failover")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("{KIMI} -> {TARGET}; motivo=not-served")
    );
}

// Protocol shims pre-write their opening event and set `provider_fallback:
// false` for streaming, but before the upstream opens they have not sent any
// model output. A 404 at that point still swaps inside the same request.
#[tokio::test]
async fn a_streaming_messages_404_swaps_before_any_output() {
    const TARGET: &str = "stepfun-ai/step-5-preview";
    let opts = json!({
        "fallback": "on",
        "per_model": {KIMI: {"fallback_to": [TARGET]}},
    });
    let e = env(KIMI, Some(opts), json!([KIMI])).await;
    mount_model(
        &e.server,
        KIMI,
        ResponseTemplate::new(404).set_body_string(ACCOUNT_404_BODY),
    )
    .await;
    mount_model(&e.server, TARGET, chat_stream_ok(TARGET)).await;
    let (status, _, body) = post_text(
        &e.built.router,
        "/v1/messages",
        json!({
            "model": KIMI, "max_tokens": 16, "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("hello"), "{body}");
    assert!(body.contains("message_stop"), "{body}");
    let log = failover_log(&e);
    assert!(log.contains(KIMI) && log.contains(TARGET), "{log}");
    assert!(log.contains("not-served"), "{log}");
}

#[tokio::test]
async fn a_streaming_responses_404_swaps_before_any_output() {
    const TARGET: &str = "stepfun-ai/step-5-preview";
    let opts = json!({
        "fallback": "on",
        "per_model": {KIMI: {"fallback_to": [TARGET]}},
    });
    let e = env(KIMI, Some(opts), json!([KIMI])).await;
    mount_model(
        &e.server,
        KIMI,
        ResponseTemplate::new(404).set_body_string(ACCOUNT_404_BODY),
    )
    .await;
    mount_model(&e.server, TARGET, chat_stream_ok(TARGET)).await;
    let (status, _, body) = post_text(
        &e.built.router,
        "/v1/responses",
        json!({"model": KIMI, "input": "hi", "stream": true}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("hello"), "{body}");
    assert!(body.contains("response.completed"), "{body}");
    let log = failover_log(&e);
    assert!(log.contains(KIMI) && log.contains(TARGET), "{log}");
    assert!(log.contains("not-served"), "{log}");
}

// An account-scoped 404 is not the model's verdict: another key may belong to
// an account that has the function. The phase tries the next key without a
// model swap, scoring the model or cooling the key.
#[tokio::test]
async fn an_account_scoped_404_rotates_to_the_next_key() {
    let e = env_full_keys(
        KIMI,
        None,
        json!([KIMI]),
        None,
        None,
        r#"["nvapi-test-key-1","nvapi-test-key-2"]"#,
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_partial_json(json!({"model": KIMI})))
        .and(header("authorization", "Bearer nvapi-test-key-1"))
        .respond_with(ResponseTemplate::new(404).set_body_string(ACCOUNT_404_BODY))
        .mount(&e.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_partial_json(json!({"model": KIMI})))
        .and(header("authorization", "Bearer nvapi-test-key-2"))
        .respond_with(chat_ok(KIMI))
        .mount(&e.server)
        .await;
    let (status, headers, body) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({"model": KIMI, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(headers.get("x-openvidia-failover").is_none());
    assert_eq!(
        e.server.received_requests().await.unwrap_or_default().len(),
        2
    );
    let token = std::fs::read_to_string(&e.built.token_path).unwrap();
    let (status, health) = get_guarded(&e.built.router, "/ops/health", token.trim()).await;
    assert_eq!(status, 200, "{health}");
    assert!(
        health["logs"]
            .to_string()
            .contains("not served for this account"),
        "{health}"
    );
}

// When every eligible key declines the model for its account, the phase ends
// NotServed and the same request swaps to an equal-or-stronger fallback.
#[tokio::test]
async fn an_account_scoped_404_on_every_key_swaps_models() {
    const TARGET: &str = "stepfun-ai/step-5-preview";
    let opts = json!({
        "fallback": "on",
        "per_model": {KIMI: {"fallback_to": [TARGET]}},
    });
    let e = env_full_keys(
        KIMI,
        Some(opts),
        json!([KIMI]),
        None,
        None,
        r#"["nvapi-test-key-1","nvapi-test-key-2"]"#,
    )
    .await;
    mount_model(
        &e.server,
        KIMI,
        ResponseTemplate::new(404).set_body_string(ACCOUNT_404_BODY),
    )
    .await;
    mount_model(&e.server, TARGET, chat_ok(TARGET)).await;
    let (status, headers, body) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({"model": KIMI, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        headers
            .get("x-openvidia-failover")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("{KIMI} -> {TARGET}; motivo=not-served")
    );
    assert_eq!(
        e.server.received_requests().await.unwrap_or_default().len(),
        3
    );
}

// The not-served swap is bounded multi-hop: each 404 target is excluded from
// the next pick and the chain keeps trying the configured equal-or-stronger
// candidates in order until one answers.
#[tokio::test]
async fn a_404_swap_tries_the_next_candidate_without_repeating() {
    const FIRST: &str = "mistralai/mistral-large-4";
    const SECOND: &str = "moonshotai/kimi-k3.2";
    let opts = json!({
        "fallback": "on",
        "per_model": {KIMI: {"fallback_to": [FIRST, SECOND]}},
    });
    let e = env(KIMI, Some(opts), json!([KIMI])).await;
    mount_model(
        &e.server,
        KIMI,
        ResponseTemplate::new(404).set_body_string(ACCOUNT_404_BODY),
    )
    .await;
    mount_model(
        &e.server,
        FIRST,
        ResponseTemplate::new(404).set_body_string("404 page not found"),
    )
    .await;
    mount_model(&e.server, SECOND, chat_ok(SECOND)).await;
    let (status, headers, body) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({"model": KIMI, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        headers
            .get("x-openvidia-served-model")
            .unwrap()
            .to_str()
            .unwrap(),
        SECOND
    );
    assert_eq!(
        headers
            .get("x-openvidia-failover")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("{KIMI} -> {SECOND}; motivo=not-served")
    );
    let requests = e.server.received_requests().await.unwrap_or_default();
    let models: Vec<String> = requests
        .iter()
        .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
        .filter_map(|v| v["model"].as_str().map(str::to_string))
        .collect();
    assert_eq!(models, vec![KIMI, FIRST, SECOND]);
    let log = failover_log(&e);
    assert!(log.contains(KIMI) && log.contains(SECOND), "{log}");
    assert!(log.contains("not-served"), "{log}");
}

// A model that just answered 404 is skipped by automatic routing for the
// short not-served window instead of being selected again on the next request.
#[tokio::test]
async fn routing_skips_a_model_that_just_answered_404() {
    let routing = json!({"rotte": {"code:medium:short": [
        {"agente": "", "modello": KIMI},
        {"agente": "", "modello": ALIVE}
    ]}});
    let e = env_with_routing(routing).await;
    e.built.state.pool.mark_model_not_served(KIMI);
    mount_model(&e.server, ALIVE, chat_ok(ALIVE)).await;
    let (status, headers, body) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({
            "model": "openvidia",
            "tools": [{"type": "function", "function": {"name": "read_file"}}],
            "messages": [{"role": "user", "content": "Fix this bug"}]
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        headers
            .get("x-openvidia-served-model")
            .unwrap()
            .to_str()
            .unwrap(),
        ALIVE
    );
    let requests = e.server.received_requests().await.unwrap_or_default();
    assert_eq!(requests.len(), 1);
    let payload: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(payload["model"], json!(ALIVE));
}

// Some NIM backends answer 200 and put the rejection in the first SSE event
// (`data: {"error": ...}`). That is a failure, not an opened stream: it is
// classified like the HTTP status it stands for, never mistaken for output.
fn chat_stream_error(message: &str, kind: &str) -> ResponseTemplate {
    let error = json!({"error": {"message": message, "type": kind}});
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(format!("data: {error}\n\n"))
}

#[tokio::test]
async fn an_in_band_sse_error_is_classified_and_logged() {
    let e = env(KIMI, None, json!([])).await;
    mount_model(
        &e.server,
        KIMI,
        chat_stream_error(
            "invalid request: reasoning_effort is not supported",
            "invalid_request_error",
        ),
    )
    .await;
    let (status, headers, body) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({
            "model": KIMI, "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert!(headers.get("x-openvidia-failover").is_none());
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("reasoning_effort"),
        "{body}"
    );
    let token = std::fs::read_to_string(&e.built.token_path).unwrap();
    let (status, health) = get_guarded(&e.built.router, "/ops/health", token.trim()).await;
    assert_eq!(status, 200, "{health}");
    assert!(
        health["logs"].to_string().contains("request rejected by"),
        "{health}"
    );
}

// A model reached by an earlier swap can reject the payload for its own
// reasons (Step timed out, Qwen refused the payload). The original request
// was never rejected, so one more equal-or-stronger candidate is tried,
// excluding both models already attempted.
#[tokio::test]
async fn a_rejection_after_a_swap_tries_the_next_candidate() {
    const FIRST: &str = "mistralai/mistral-large-4-1t-a52b";
    const SECOND: &str = "z-ai/glm-5.3-flash";
    let opts = json!({
        "fallback": "on",
        "per_model": {KIMI: {"fallback_to": [FIRST, SECOND]}},
    });
    let e = env(KIMI, Some(opts), json!([FIRST, SECOND])).await;
    for _ in 0..3 {
        e.built.state.pool.record_model_result(
            KIMI,
            ModelResult {
                status: 410,
                ..ModelResult::default()
            },
        );
    }
    assert!(e.built.state.pool.is_model_circuit_open(KIMI));
    mount_model(
        &e.server,
        FIRST,
        chat_stream_error("invalid request: reasoning_effort", "invalid_request_error"),
    )
    .await;
    mount_model(&e.server, SECOND, chat_stream_ok(SECOND)).await;
    let (status, headers, _) = post(
        &e.built.router,
        "/v1/chat/completions",
        json!({
            "model": KIMI, "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        headers
            .get("x-openvidia-failover")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("{KIMI} -> {SECOND}; motivo=rejection")
    );
    assert_eq!(last_served(&e), SECOND);
}

// An image handed to a text-only model comes back as a 400 that names the
// image, not the request. With `fallback: on` and a proven vision target the
// proxy swaps once instead of returning the refusal.
const VL_TARGET: &str = "qwen/qwen2.5-vl-72b-instruct";

fn image_request() -> Value {
    json!({
        "model": KIMI,
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "describe"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
        ]}]
    })
}

#[tokio::test]
async fn an_image_refusal_swaps_to_a_vision_model() {
    let opts = json!({
        "fallback": "on",
        "per_model": {KIMI: {"fallback_to": [VL_TARGET]}},
    });
    let e = env(KIMI, Some(opts), json!([KIMI])).await;
    mount_model(
        &e.server,
        KIMI,
        ResponseTemplate::new(422).set_body_json(
            json!({"detail": "this model does not support image input"}),
        ),
    )
    .await;
    mount_model(&e.server, VL_TARGET, chat_ok(VL_TARGET)).await;
    let (status, headers, body) = post(&e.built.router, "/v1/chat/completions", image_request())
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        headers
            .get("x-openvidia-failover")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("{KIMI} -> {VL_TARGET}; motivo=vision")
    );
}

// A rejection that is about the request (a context window, bad tools) returns
// as is even for a request that carries an image: only the image refusal swaps.
#[tokio::test]
async fn a_context_refusal_never_swaps_for_an_image_request() {
    let opts = json!({
        "fallback": "on",
        "per_model": {KIMI: {"fallback_to": [VL_TARGET]}},
    });
    let e = env(KIMI, Some(opts), json!([KIMI])).await;
    mount_model(
        &e.server,
        KIMI,
        ResponseTemplate::new(400).set_body_json(
            json!({"detail": "This model's maximum context length is 4096 tokens"}),
        ),
    )
    .await;
    mount_model(&e.server, VL_TARGET, chat_ok(VL_TARGET)).await;
    let (status, headers, body) = post(&e.built.router, "/v1/chat/completions", image_request())
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(
        headers.get("x-openvidia-failover").is_none(),
        "a context refusal must not swap"
    );
}
