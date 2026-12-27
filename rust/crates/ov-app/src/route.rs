//! Request-time use of `instradamento.json`.
//!
//! `x-openvidia-route: <tipo>:<facile|medio|difficile>:<breve|lunga>` takes
//! precedence. Without that header, client aliases (`openvidia`, `claude-*` and
//! `gpt-*`) are classified locally from their text. An explicit provider/model
//! never goes through automatic classification. `x-openvidia-agent` filters entries.

use std::collections::HashMap;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::http::HeaderMap;

use crate::forward::{AppState, Failure};
use crate::routing::{Rules, Routing, Selection, route_key};
use serde_json::{Value, json};

pub const ROUTE_HEADER: &str = "x-openvidia-route";
pub const AGENT_HEADER: &str = "x-openvidia-agent";
pub const SESSION_HEADER: &str = "x-openvidia-session";
/// Opt-in team mode for automatic aliases. DSH's pi-ai provider profile can
/// send this as a static header. Explicit provider/model requests stay exact.
pub const TEAM_HEADER: &str = "x-openvidia-team";
/// Session identifiers sent by pi-ai/OpenAI-compatible clients when session
/// affinity is enabled. Explicit x-openvidia-session still has priority.
const SESSION_HEADERS: [&str; 5] = [
    SESSION_HEADER,
    "x-session-affinity",
    "x-session-id",
    "session_id",
    "session-id",
];
static TEAM_CURSOR: AtomicU64 = AtomicU64::new(0);
const PIN_TTL: Duration = Duration::from_secs(2 * 3600);
const MAX_PINS: usize = 1024;
const TEXT_LIMIT: usize = 65_536;
const LONG_REQUEST: usize = 12_000;
const EASY_CODE_LIMIT: usize = 1_500;

fn contains_any(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| text.contains(needle))
}

fn append_text(value: &Value, text: &mut String) {
    if text.len() >= TEXT_LIMIT {
        return;
    }
    match value {
        Value::String(s) => {
            let remaining = TEXT_LIMIT.saturating_sub(text.len());
            for ch in s.chars().take(remaining) {
                text.push(ch);
            }
            text.push(' ');
        }
        Value::Array(items) => {
            for item in items {
                append_text(item, text);
            }
        }
        Value::Object(map) => {
            for value in map.values() {
                append_text(value, text);
            }
        }
        _ => {}
    }
}

fn request_text(body: &Value) -> String {
    let mut text = String::new();
    for field in ["messages", "input", "instructions", "system"] {
        if let Some(value) = body.get(field) {
            append_text(value, &mut text);
        }
    }
    text
}

fn has_image_content(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(has_image_content),
        Value::Object(map) => {
            if let Some(kind) = map.get("type").and_then(Value::as_str) {
                let kind = kind.to_ascii_lowercase();
                if matches!(
                    kind.as_str(),
                    "image_url" | "image" | "input_image" | "image_base64"
                ) {
                    return true;
                }
            }
            if map.contains_key("image_url")
                || map.contains_key("image")
                || map.contains_key("input_image")
            {
                return true;
            }
            map.values().any(has_image_content)
        }
        _ => false,
    }
}

pub(crate) fn request_has_image(body: &Value) -> bool {
    ["messages", "input", "attachments"]
        .iter()
        .any(|field| body.get(*field).is_some_and(has_image_content))
}

/// Classify aliases without a model call or any network access. Unknown prose keeps
/// the active model; only the declared task families produce a route key.
pub fn automatic_key(body: &Value) -> Option<String> {
    let text = request_text(body).to_lowercase();
    let vision = request_has_image(body);
    if text.trim().is_empty() && !vision {
        return None;
    }
    let message_count = body
        .get("messages")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    // `max_tokens` is a client cap (Claude Code always sends a large one), not evidence
    // of a hard task: it never decides the difficulty here.
    let long = text.len() >= LONG_REQUEST || message_count > 12;
    let difficult = long
        || contains_any(
            &text,
            &[
                "analizza",
                "analisi approfondita",
                "architettura",
                "dimostra",
                "sicurezza",
                "progetta",
                "ottimizza",
                "matematica",
                "deep reasoning",
                "prove ",
                "complex",
                "security audit",
                "architecture",
                "analyze",
                "analyse",
                "analysis",
                "performance",
                "optimize",
                "optimise",
                "security",
                "audit",
                "threat model",
                "proof",
                "架构",
                "架構",
                "安全",
                "效能",
                "性能",
                "重构",
                "重構",
                "分析",
                "证明",
                "證明",
                "优化",
                "優化",
                "深入",
                "疑难",
                "疑難",
                "复杂",
                "複雜",
                "设计",
                "設計",
                "审计",
                "審計",
                "推理",
            ],
        );
    let duration = if long { "long" } else { "short" };

    let extraction = contains_any(
        &text,
        &[
            "estrai",
            "estrarre",
            "extract",
            "campi strutturati",
            "named entities",
            "named entity",
            "in formato json",
            "solo json",
            "structured fields",
            "parse json",
            "提取",
            "抽取",
            "結構化",
            "结构化",
            "欄位",
            "字段",
            "只回傳 json",
            "只返回 json",
        ],
    );
    let classification = contains_any(
        &text,
        &[
            "classifica",
            "classificare",
            "classify",
            "classification",
            "categoria",
            "category",
            "categorize",
            "etichetta",
            "sentiment",
            "label",
            "分類",
            "分类",
            "標籤",
            "标签",
            "情緒",
            "情绪",
            "意圖",
            "意图",
            "歸類",
            "归类",
            "判斷類型",
            "判断类型",
        ],
    );
    let coding = body.get("tools").is_some()
        || contains_any(
            &text,
            &[
                "```",
                "codice",
                "code",
                "funzione",
                "function",
                "python",
                "rust",
                "typescript",
                "javascript",
                "debug",
                "traceback",
                "stack trace",
                "refactor",
                "compilatore",
                "compiler",
                "sql",
                "implement",
                "implementation",
                "patch",
                "bug",
                "unit test",
                "compile",
                "程式碼",
                "代码",
                "代碼",
                "函式",
                "函数",
                "除錯",
                "除错",
                "報錯",
                "报错",
                "重構",
                "重构",
                "單元測試",
                "单元测试",
                "編輯",
                "编辑",
                "資料庫",
                "数据库",
                "演算法",
                "算法",
                "前端",
                "後端",
                "后端",
            ],
        );
    let quick = contains_any(
        &text,
        &[
            "rispondi solo",
            "risposta solo",
            "solo una parola",
            "una parola",
            "sì o no",
            "si o no",
            "yes or no",
            "risposta breve",
            "reply only",
            "reply with only",
            "short answer",
            "one sentence",
            "traduci",
            "translate",
            "翻譯",
            "翻译",
            "簡答",
            "简答",
            "簡短",
            "简短",
            "只回覆",
            "只回复",
            "只回答",
            "一句話",
            "一句话",
            "是或否",
        ],
    );
    let has_tools = body.get("tools").is_some();
    let kind = if vision {
        "vision"
    } else if has_tools {
        // An agent call carries tools: it belongs on the everyday coding route even
        // when its prompt also contains words like "extract" or "classify".
        "code"
    } else if extraction {
        "extraction"
    } else if classification {
        "classification"
    } else if coding {
        "code"
    } else if difficult {
        "reasoning"
    } else if quick {
        "quick"
    } else {
        return None;
    };
    let difficulty = if difficult {
        "hard"
    } else if kind == "code" {
        // A short, plain code question is lightweight; an agent call with tools
        // (or a longer code task) is the everyday workhorse route.
        if !has_tools && text.len() < EASY_CODE_LIMIT {
            "easy"
        } else {
            "medium"
        }
    } else {
        "easy"
    };
    Some(route_key(kind, difficulty, duration))
}

fn automatic_alias(model: &str) -> bool {
    model.is_empty()
        || model == "openvidia"
        || model.starts_with("claude-")
        || model.starts_with("gpt-")
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn session_id<'a>(headers: &'a HeaderMap, body: Option<&'a Value>) -> Option<&'a str> {
    SESSION_HEADERS
        .iter()
        .find_map(|name| {
            headers
                .get(*name)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|id| valid_session_id(id))
        })
        .or_else(|| {
            // DSH pi-ai with compat.promptCacheKeyMode=enabled sends each
            // Agent Session id here. OpenVidia consumes it for team leases and
            // removes it before the NVIDIA upstream request.
            body.and_then(|v| v.get("prompt_cache_key"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| valid_session_id(id))
        })
}

fn team_requested(headers: &HeaderMap) -> bool {
    headers
        .get(TEAM_HEADER)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "" | "0" | "off" | "false" | "no"
            )
        })
}

fn session_key(session: &str, requested: &str, agent: Option<&str>, team: bool) -> String {
    format!(
        "{}\0{session}\0{requested}\0{}",
        if team { "team" } else { "session" },
        agent.unwrap_or_default()
    )
}

fn pinned_model(st: &AppState, key: &str) -> Option<String> {
    let now = Instant::now();
    let mut pins = st.route_pins.lock().unwrap_or_else(PoisonError::into_inner);
    pins.retain(|_, (_, used)| {
        now.checked_duration_since(*used)
            .is_some_and(|age| age < PIN_TTL)
    });
    let Some((model, _)) = pins.get(key).cloned() else {
        return None;
    };
    if st.pool.is_model_unavailable(&model) {
        pins.remove(key);
        return None;
    }
    if let Some((_, used)) = pins.get_mut(key) {
        *used = now;
    }
    Some(model)
}

fn pin_model(st: &AppState, key: &str, model: &str) {
    let now = Instant::now();
    let mut pins = st.route_pins.lock().unwrap_or_else(PoisonError::into_inner);
    prune_pins(&mut pins);
    store_pin(&mut pins, key, model, now);
}

fn store_pin(
    pins: &mut HashMap<String, (String, Instant)>,
    key: &str,
    model: &str,
    now: Instant,
) {
    if !pins.contains_key(key)
        && pins.len() >= MAX_PINS
        && let Some(oldest) = pins
            .iter()
            .min_by_key(|(_, (_, used))| *used)
            .map(|(key, _)| key.clone())
    {
        pins.remove(&oldest);
    }
    pins.insert(key.to_string(), (model.to_string(), now));
}

fn prune_pins(pins: &mut HashMap<String, (String, Instant)>) {
    let now = Instant::now();
    pins.retain(|_, (_, used)| {
        now.checked_duration_since(*used)
            .is_some_and(|age| age < PIN_TTL)
    });
}

/// Pick the least-leased proven candidate and record its lease while holding
/// the same lock. The reservation is therefore visible to the next concurrent
/// subagent before it chooses, even when many sessions start together.
fn reserve_team_model(st: &AppState, pin_key: &str, models: &[String]) -> Option<String> {
    if models.is_empty() {
        return None;
    }
    let now = Instant::now();
    let mut pins = st.route_pins.lock().unwrap_or_else(PoisonError::into_inner);
    pins.retain(|_, (_, used)| {
        now.checked_duration_since(*used)
            .is_some_and(|age| age < PIN_TTL)
    });
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for (model, _) in pins.values() {
        *counts.entry(model.as_str()).or_default() += 1;
    }
    // All active leases count, including ordinary pinned sessions: both kinds
    // of conversation share the same upstream models and rate limits.
    let start =
        usize::try_from(TEAM_CURSOR.fetch_add(1, Ordering::Relaxed) % models.len() as u64)
            .unwrap_or(0);
    let model = models
        .iter()
        .enumerate()
        .min_by_key(|(index, model)| {
            let leases = counts.get(model.as_str()).copied().unwrap_or(0);
            let distance = (*index + models.len() - start) % models.len();
            (leases, distance)
        })
        .map(|(_, model)| model.clone())?;
    store_pin(&mut pins, pin_key, &model, now);
    Some(model)
}

/// Remove transport-only session affinity fields after OpenVidia has consumed
/// them. DSH's pi-ai adapter puts its per-Agent Session id in
/// `prompt_cache_key`; NVIDIA NIM does not need that OpenVidia routing field.
/// Only team-mode requests are touched, so ordinary OpenAI clients that send
/// their own prompt cache key keep it.
pub fn strip_session_transport(headers: &HeaderMap, payload: &mut Value) -> bool {
    if !team_requested(headers) {
        return false;
    }
    payload
        .as_object_mut()
        .is_some_and(|object| object.remove("prompt_cache_key").is_some())
}

/// Diagnostics exposed by /api/status: active automatic-route leases and how
/// many belong to team-aware requests.
pub fn team_status(st: &AppState) -> Value {
    let now = Instant::now();
    let mut pins = st.route_pins.lock().unwrap_or_else(PoisonError::into_inner);
    // Report usable leases only. A dead model keeps its pin until the session
    // next asks for it (pinned_model then releases it), but it must not look
    // like an active assignment in diagnostics.
    pins.retain(|_, (model, used)| {
        now.checked_duration_since(*used)
            .is_some_and(|age| age < PIN_TTL)
            && !st.pool.is_model_unavailable(model)
    });
    let mut all: HashMap<String, usize> = HashMap::new();
    let mut team: HashMap<String, usize> = HashMap::new();
    let mut team_total = 0usize;
    for (key, (model, _)) in pins.iter() {
        *all.entry(model.clone()).or_default() += 1;
        if key.starts_with("team\0") {
            team_total += 1;
            *team.entry(model.clone()).or_default() += 1;
        }
    }
    json!({
        "pins_total": pins.len(),
        "team_pins": team_total,
        "team_by_model": team,
        "all_by_model": all,
        "pin_ttl_seconds": PIN_TTL.as_secs(),
        "max_pins": MAX_PINS,
    })
}

/// `Ok(Some(model))` when a route picks a model, `Ok(None)` to keep the request as is,
/// `Err` (503 with `Retry-After`) when the route has no usable model and no
/// equal-or-stronger one: never a weaker model in silence.
pub fn choose(
    st: &AppState,
    headers: &HeaderMap,
    body: Option<&Value>,
) -> Result<Option<String>, Failure> {
    let explicit = headers
        .get(ROUTE_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let requested = body
        .and_then(|body| body.get("model"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let team_mode = team_requested(headers);
    // Fixed mode: the dashboard's active model serves every alias. No route
    // classification, route file or session pin may override it. An explicit
    // `provider/model` and the manual `x-openvidia-route` header stay untouched.
    if explicit.is_none()
        && automatic_alias(requested)
        && st.selection_mode() == crate::config::SelectionMode::Fixed
    {
        let model = st.default_model();
        return Ok((!model.is_empty()).then_some(model));
    }
    let agent = headers.get(AGENT_HEADER).and_then(|v| v.to_str().ok());
    let pin_key = if explicit.is_none() && automatic_alias(requested) {
        session_id(headers, body).map(|session| session_key(session, requested, agent, team_mode))
    } else {
        None
    };
    if let Some(key) = &pin_key
        && let Some(model) = pinned_model(st, key)
    {
        return Ok(Some(model));
    }
    let automatic = if explicit.is_none() && automatic_alias(requested) {
        body.and_then(automatic_key)
    } else {
        None
    };
    let Some(key) = explicit.or(automatic) else {
        if let Some(pin_key) = &pin_key {
            let model = st.default_model();
            if !model.is_empty() && !st.pool.is_model_unavailable(&model) {
                pin_model(st, pin_key, &model);
                return Ok(Some(model));
            }
        }
        return Ok(None);
    };
    // Read the route file on each routing decision so edits apply without a
    // restart. A transient read failure keeps the last parsed copy.
    let path = st.config_dir.join(crate::app::ROUTING_FILE);
    let routing = match std::fs::read_to_string(&path) {
        Ok(text) => {
            let parsed = crate::routing::parse(&text);
            *st.routing.lock().unwrap_or_else(PoisonError::into_inner) = parsed.clone();
            parsed
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let empty = Routing::default();
            *st.routing.lock().unwrap_or_else(PoisonError::into_inner) = empty.clone();
            empty
        }
        Err(_) => st.routing.lock().unwrap_or_else(PoisonError::into_inner).clone(),
    };
    let pool = st.pool.clone();
    let config_dir = st.config_dir.clone();
    // An image request must only fall back to a model with a vision proof.
    let vision = body.is_some_and(request_has_image);
    let equal_or_stronger = |requested: &str| {
        crate::swap::pick_fallback_vision(
            &config_dir,
            &|m| pool.is_model_unavailable(m),
            requested,
            vision,
            false,
        )
    };
    let rules = Rules {
        // Proof of capability is not stored yet: a model counts as usable while its
        // circuit is closed and it has not just answered 404 (`not_served` is not a
        // circuit strike, only a short routing exclusion so a dead model is not
        // selected over and over).
        has_proof: &|m| !st.pool.is_model_unavailable(m),
        // The route file order is the preference order (for example GLM stays the
        // primary app-development model even when another model has a lower TTFT).
        order: &|models| models,
        equal_or_stronger: &equal_or_stronger,
        retry_after_s: 15,
    };
    let team_pick = if team_mode {
        pin_key.as_deref().and_then(|pin_key| {
            let models = routing.proven_models(&key, agent, &rules);
            reserve_team_model(st, pin_key, &models)
        })
    } else {
        None
    };
    let team_reserved = team_pick.is_some();
    let selected = match team_pick {
        Some(model) => Ok(Some(model)),
        None => match routing.select(&key, agent, &rules) {
            Selection::Model(m) | Selection::Fallback(m) => Ok(Some(m)),
            Selection::NoRoute => Ok(None),
            Selection::Unavailable { retry_after_s } => Err(Failure {
                status: 503,
                body: json!({"error": format!("no model with a valid proof for route {key}; retry in {retry_after_s} seconds")}),
                retry_after: Some(retry_after_s),
                deferred: true,
            }),
        },
    };
    // Team picks are reserved together with their choice. Other routes keep
    // the existing pin-after-selection behaviour.
    if !team_reserved
        && let Ok(Some(model)) = &selected
        && let Some(pin_key) = &pin_key
    {
        pin_model(st, pin_key, model);
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_declared_task_families() {
        let classification = json!({"messages": [{"role": "user", "content": "Classifica il sentiment e rispondi solo con l'etichetta."}]});
        assert_eq!(
            automatic_key(&classification).as_deref(),
            Some("classification:easy:short")
        );
        let extraction = json!({"input": "Estrai i campi in formato JSON."});
        assert_eq!(
            automatic_key(&extraction).as_deref(),
            Some("extraction:easy:short")
        );
        let code = json!({"input": "Scrivi una funzione Python."});
        assert_eq!(automatic_key(&code).as_deref(), Some("code:easy:short"));
        let tool_code = json!({
            "messages": [{"content": "Fix this bug"}],
            "tools": [{"type": "function", "function": {"name": "read_file"}}]
        });
        assert_eq!(
            automatic_key(&tool_code).as_deref(),
            Some("code:medium:short")
        );
        let tool_extract = json!({
            "messages": [{"content": "Extract the fields into JSON"}],
            "tools": [{"type": "function", "function": {"name": "read_file"}}]
        });
        assert_eq!(
            automatic_key(&tool_extract).as_deref(),
            Some("code:medium:short")
        );
        let hard = json!({"messages": [{"content": "Analizza e dimostra la sicurezza di questa architettura."}]});
        assert_eq!(
            automatic_key(&hard).as_deref(),
            Some("reasoning:hard:short")
        );
        let quick = json!({"messages": [{"content": "Traduci questa frase."}]});
        assert_eq!(automatic_key(&quick).as_deref(), Some("quick:easy:short"));
        let chinese = json!({"messages": [{"content": "請幫我重構這段程式碼並修正單元測試"}]});
        assert_eq!(automatic_key(&chinese).as_deref(), Some("code:hard:short"));
        let vision = json!({"messages": [{"role": "user", "content": [
            {"type": "text", "text": "What is wrong with this screenshot?"},
            {"type": "image_url", "image_url": {"url": "https://example.invalid/a.png"}}
        ]}]});
        assert_eq!(automatic_key(&vision).as_deref(), Some("vision:easy:short"));
        assert_eq!(
            automatic_key(&json!({"messages": [{"content": "Ciao"}]})),
            None
        );
    }

    #[test]
    fn old_italian_route_keys_still_resolve_to_the_canonical_english_ones() {
        assert_eq!(
            crate::routing::canonical_key("codice:medio:breve"),
            "code:medium:short"
        );
        assert_eq!(
            crate::routing::canonical_key("ragionamento:difficile:lunga"),
            "reasoning:hard:long"
        );
        assert_eq!(
            crate::routing::canonical_key("classificazione:facile:breve"),
            "classification:easy:short"
        );
    }

    #[test]
    fn explicit_models_are_not_automatic_aliases() {
        assert!(automatic_alias("openvidia"));
        assert!(automatic_alias("claude-sonnet-4-5"));
        assert!(automatic_alias("gpt-5"));
        assert!(!automatic_alias("vendor/model"));
    }

    #[test]
    fn session_header_is_bounded_and_pins_until_the_model_circuit_opens() {
        let mut headers = HeaderMap::new();
        headers.insert(SESSION_HEADER, "agent-42.session:a".parse().unwrap());
        assert_eq!(session_id(&headers, None), Some("agent-42.session:a"));
        headers.insert(SESSION_HEADER, "contains spaces".parse().unwrap());
        assert_eq!(session_id(&headers, None), None);

        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keys.json"), r#"["nvapi-test-key-1"]"#).unwrap();
        let built =
            crate::app::build_with(dir.path(), 1919, false, data.path().to_path_buf()).unwrap();
        let key = session_key("agent-42", "openvidia", Some("codex"), false);
        pin_model(&built.state, &key, "vendor/pinned");
        assert_eq!(
            pinned_model(&built.state, &key).as_deref(),
            Some("vendor/pinned")
        );
        // A different session is independent.
        assert_eq!(
            pinned_model(
                &built.state,
                &session_key("agent-43", "openvidia", Some("codex"), false)
            ),
            None
        );
        use ov_rotation::engine::{KeyPool, ModelResult};
        for _ in 0..3 {
            built.state.pool.record_model_result(
                "vendor/pinned",
                ModelResult {
                    status: 500,
                    ..ModelResult::default()
                },
            );
        }
        assert_eq!(pinned_model(&built.state, &key), None);
    }

    #[test]
    fn dsh_session_affinity_headers_feed_balanced_team_leases() {
        let mut headers = HeaderMap::new();
        headers.insert("x-session-affinity", "dsh-session-42".parse().unwrap());
        headers.insert("x-session-id", "fallback-id".parse().unwrap());
        headers.insert(TEAM_HEADER, "dsh".parse().unwrap());
        assert_eq!(session_id(&headers, None), Some("dsh-session-42"));
        assert!(team_requested(&headers));
        headers.insert(TEAM_HEADER, "0".parse().unwrap());
        assert!(!team_requested(&headers));
        let empty = HeaderMap::new();
        let body = json!({"prompt_cache_key": "dsh-body-session-7"});
        assert_eq!(
            session_id(&empty, Some(&body)),
            Some("dsh-body-session-7")
        );
        assert_eq!(session_id(&empty, Some(&json!({"prompt_cache_key": "bad id"}))), None);

        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keys.json"), r#"["nvapi-test-key-1"]"#).unwrap();
        let built =
            crate::app::build_with(dir.path(), 1919, false, data.path().to_path_buf()).unwrap();
        let models = vec![
            "vendor/a".to_string(),
            "vendor/b".to_string(),
            "vendor/c".to_string(),
        ];
        for n in 0..6 {
            let key = session_key(&format!("dsh-session-{n}"), "openvidia", None, true);
            assert!(reserve_team_model(&built.state, &key, &models).is_some());
        }
        let status = team_status(&built.state);
        assert_eq!(status["team_pins"], 6);
        for model in &models {
            assert_eq!(status["team_by_model"][model.as_str()], 2, "{status}");
        }
    }

    #[test]
    fn team_reservations_are_atomic_and_counted_before_concurrent_starts_finish() {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keys.json"), r#"["nvapi-test-key-1"]"#).unwrap();
        let built =
            crate::app::build_with(dir.path(), 1919, false, data.path().to_path_buf()).unwrap();
        let models = std::sync::Arc::new(vec![
            "vendor/a".to_string(),
            "vendor/b".to_string(),
            "vendor/c".to_string(),
            "vendor/d".to_string(),
        ]);
        let state = built.state.clone();
        let handles: Vec<_> = (0..8)
            .map(|n| {
                let state = state.clone();
                let models = models.clone();
                std::thread::spawn(move || {
                    let key = session_key(&format!("parallel-{n}"), "openvidia", None, true);
                    reserve_team_model(&state, &key, &models).unwrap()
                })
            })
            .collect();
        let mut picks = Vec::new();
        for handle in handles {
            picks.push(handle.join().unwrap());
        }
        let status = team_status(&state);
        assert_eq!(status["team_pins"], 8);
        for model in models.iter() {
            assert_eq!(status["team_by_model"][model.as_str()], 2, "{status}");
        }
        assert_eq!(picks.len(), 8);
    }

    #[test]
    fn team_transport_field_is_stripped_before_upstream_forwarding() {
        let mut headers = HeaderMap::new();
        headers.insert(TEAM_HEADER, "dsh".parse().unwrap());
        let mut payload = json!({
            "model": "openvidia",
            "prompt_cache_key": "session-42",
            "messages": [{"role": "user", "content": "hello"}]
        });
        assert!(strip_session_transport(&headers, &mut payload));
        assert!(payload.get("prompt_cache_key").is_none());
        assert_eq!(payload["model"], "openvidia");
        assert!(!strip_session_transport(&headers, &mut payload));

        let mut plain = json!({"prompt_cache_key": "caller-owned-cache-key"});
        assert!(!strip_session_transport(&HeaderMap::new(), &mut plain));
        assert_eq!(plain["prompt_cache_key"], "caller-owned-cache-key");
        headers.insert(TEAM_HEADER, "off".parse().unwrap());
        assert!(!strip_session_transport(&headers, &mut plain));
        assert_eq!(plain["prompt_cache_key"], "caller-owned-cache-key");
    }
}
