//! Automatic model swap, without PyO3. Port of `openvidia/failover.py`.
//!
//! The honest-fallback rule is kept to the letter: a swap goes only to a model of the same
//! class or a higher one, or to the user's explicit `fallback_to` list; a model of unknown
//! class is never swapped implicitly; `X-OpenVidia-Strict-Model: 1` and `fallback: "off"`
//! forbid swaps. One exception, by decision on 26 Dec: a `not-served` (404) swap may
//! downgrade as a last resort, because a model that does not exist for the account has no
//! meaningful quality class — the caller logs the downgrade. Candidate sources, in order:
//! explicit `fallback_to`, dashboard presets, the routing table (`instradamento.json`,
//! the user's maintained list of models that actually work), the preferred model, fresh
//! validations. No model id is hardcoded as a default target. The decision logic is pure
//! (it takes closures), so it is testable without a pool.

use std::io::Write;
use std::path::Path;

use ov_probe::driver::ProofStore;
use ov_probe::validation::{ValidationStore, is_valid_model_id};
use serde_json::{Value, json};

use crate::model_options;

/// Quality classes, weakest first. Order is the whole policy (`failover.py` `CLASS_RANK`).
const CLASSES: [&str; 4] = ["small", "fast", "strong", "frontier"];

/// `_NAME_RULES` (`failover.py:20-45`), first match wins.
const NAME_RULES: [(&str, &str); 19] = [
    ("*-small*", "small"),
    ("*-mini*", "small"),
    ("*-nano*", "small"),
    ("*-tiny*", "small"),
    ("*-xs-*", "small"),
    ("*-xs", "small"),
    ("*-flash*", "fast"),
    ("*-lite*", "fast"),
    ("*-fast*", "fast"),
    ("moonshotai/kimi-*", "frontier"),
    ("z-ai/glm-*", "frontier"),
    ("nvidia/nemotron-*-ultra*", "frontier"),
    ("mistralai/mistral-large*", "frontier"),
    ("deepseek-ai/deepseek-v*", "frontier"),
    ("minimaxai/minimax-m*", "frontier"),
    ("nvidia/nemotron-*-super*", "strong"),
    ("stepfun-ai/*", "strong"),
    ("openai/gpt-oss-*", "strong"),
    ("qwen/*", "strong"),
];

/// Seconds a client waits after a queue deadline (`failover.py:56`).
pub const QUEUE_RETRY_AFTER_S: u64 = 15;
const PREFERRED: &str = "nvidia/nemotron-3-ultra-550b-a55b";
const LOG_NAME: &str = "failover.jsonl";
const LOG_MAX_BYTES: u64 = 1_000_000;

/// One model swap: what the client asked for and what answers instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failover {
    pub requested: String,
    pub served: String,
    /// `queue`, `circuit`, `timeout`, `rotation`, `not-served`, `vision` or
    /// `rejection` (the swapped-to model refused the payload; one more hop).
    pub reason: &'static str,
}

impl Failover {
    /// `Failover.headers` (`failover.py:68-72`).
    pub fn headers(&self) -> Vec<(&'static str, String)> {
        vec![
            ("x-openvidia-served-model", self.served.clone()),
            (
                "x-openvidia-failover",
                format!(
                    "{} -> {}; motivo={}",
                    self.requested, self.served, self.reason
                ),
            ),
        ]
    }
}

/// `served_headers` (`failover.py:75-79`).
pub fn served_headers(model: &str, swap: Option<&Failover>) -> Vec<(&'static str, String)> {
    match swap {
        Some(s) => s.headers(),
        None if model.is_empty() => Vec::new(),
        None => vec![("x-openvidia-served-model", model.to_string())],
    }
}

/// `fnmatch.fnmatchcase` for `*` and `?`.
fn glob(name: &[u8], pat: &[u8]) -> bool {
    let (mut n, mut p) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while n < name.len() {
        if p < pat.len() && (pat[p] == b'?' || pat[p] == name[n]) {
            n += 1;
            p += 1;
        } else if p < pat.len() && pat[p] == b'*' {
            star = Some(p);
            mark = n;
            p += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            n = mark;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}

/// `_SMALL_PARAMS = -(\d|[12]\d|3[0-2])b(?:-|$)`: a 1-32 B parameter count in the name.
fn small_params(name: &str) -> bool {
    let b = name.as_bytes();
    for i in 0..b.len() {
        if b[i] != b'-' {
            continue;
        }
        let rest = &b[i + 1..];
        let digits = rest.iter().take_while(|c| c.is_ascii_digit()).count();
        if !(1..=2).contains(&digits) {
            continue;
        }
        let value: u32 = std::str::from_utf8(&rest[..digits])
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(99);
        if value <= 32
            && rest.get(digits) == Some(&b'b')
            && matches!(rest.get(digits + 1), None | Some(b'-'))
        {
            return true;
        }
    }
    false
}

/// `model_class` (`failover.py:95-107`).
pub fn model_class(model: &str, opts: &Value) -> Option<&'static str> {
    if let Some(c) = opts
        .get("model_classes")
        .and_then(|m| m.get(model))
        .and_then(Value::as_str)
        && let Some(found) = CLASSES.iter().find(|k| **k == c)
    {
        return Some(found);
    }
    let name = model.to_lowercase();
    for (pattern, class) in NAME_RULES {
        if glob(name.as_bytes(), pattern.as_bytes()) {
            return Some(class);
        }
    }
    small_params(&name).then_some("small")
}

fn rank(model: &str, opts: &Value) -> Option<usize> {
    let c = model_class(model, opts)?;
    CLASSES.iter().position(|k| *k == c)
}

/// `explicit_targets` (`failover.py:115-122`): the ordered `fallback_to` list, or `None` if unset.
pub fn explicit_targets(opts: &Value, model: &str) -> Option<Vec<String>> {
    let raw = opts
        .get("per_model")
        .and_then(|m| m.get(model))
        .and_then(|m| m.get("fallback_to"))?;
    match raw {
        Value::Null => None,
        Value::Array(items) => Some(
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|m| is_valid_model_id(m))
                .map(str::to_string)
                .collect(),
        ),
        _ => Some(Vec::new()),
    }
}

/// `config.load_saved_presets` (`config.py:430-443`).
pub fn load_presets(dir: &Path) -> Vec<String> {
    let Some(Value::Array(items)) = std::fs::read_to_string(dir.join("presets.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(Value::as_str)
        .filter(|m| is_valid_model_id(m))
        .map(str::to_string)
        .collect()
}

/// The models assigned in `instradamento.json`, deduplicated in file order:
/// the routing table is the list the user maintains of models that actually
/// work, so its entries are swap candidates too (still subject to the class
/// floor and the caller's unavailability filter).
pub fn load_routing_models(dir: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(dir.join(crate::app::ROUTING_FILE)) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for (_, entries) in &crate::routing::parse(&text).rotte {
        for e in entries {
            if is_valid_model_id(&e.modello) && !out.contains(&e.modello) {
                out.push(e.modello.clone());
            }
        }
    }
    out
}

/// Presets plus routing-table entries, deduplicated: presets keep their
/// priority, the routing table follows in file order.
fn assigned_models(dir: &Path) -> Vec<String> {
    let mut out = load_presets(dir);
    for m in load_routing_models(dir) {
        if !out.contains(&m) {
            out.push(m);
        }
    }
    out
}

/// `get_fallback_model` (`failover.py:130-165`). `circuit_open` says whether a model's
/// circuit is open; `passed` lists the models with fresh passing evidence. With
/// `allow_downgrade` (the `not-served` 404 swap), a last resort picks the best-ranked
/// usable candidate when no equal-or-stronger model exists.
pub fn get_fallback_model(
    opts: &Value,
    presets: &[String],
    passed: &[String],
    circuit_open: &dyn Fn(&str) -> bool,
    requested: &str,
    allow_downgrade: bool,
) -> Option<String> {
    let usable = |m: &str| m != requested && !circuit_open(m);
    if let Some(explicit) = explicit_targets(opts, requested) {
        return explicit.into_iter().find(|m| usable(m));
    }
    let floor = rank(requested, opts)?;
    let allowed = |m: &str| usable(m) && rank(m, opts).is_some_and(|r| r >= floor);
    if let Some(m) = presets.iter().find(|m| allowed(m)) {
        return Some(m.clone());
    }
    if passed.iter().any(|m| m == PREFERRED) && allowed(PREFERRED) {
        return Some(PREFERRED.to_string());
    }
    if let Some(m) = passed.iter().find(|m| allowed(m)) {
        return Some(m.clone());
    }
    if !allow_downgrade {
        return None;
    }
    // Last resort: the requested model is not served at all, so the class
    // floor has nothing to protect. The best-ranked usable candidate wins.
    let best = |list: &[String]| -> Option<String> {
        let mut picked: Option<(&String, usize)> = None;
        for m in list {
            if !usable(m) {
                continue;
            }
            let r = rank(m, opts).unwrap_or(0);
            if picked.map_or(true, |(_, br)| r > br) {
                picked = Some((m, r));
            }
        }
        picked.map(|(m, _)| m.clone())
    };
    best(presets).or_else(|| best(passed))
}

/// Same as [`get_fallback_model`], reading presets, the routing table, options
/// and validations from `dir`.
pub fn pick_fallback(
    dir: &Path,
    circuit_open: &dyn Fn(&str) -> bool,
    requested: &str,
    allow_downgrade: bool,
) -> Option<String> {
    let opts = model_options::load(dir);
    let passed = ValidationStore::new(dir).passed();
    get_fallback_model(
        &opts,
        &assigned_models(dir),
        &passed,
        circuit_open,
        requested,
        allow_downgrade,
    )
}

/// [`pick_fallback`] with a vision guard: when `vision_required` (the request
/// carries image content), the target must carry a fresh vision proof. An image
/// request must never land on a text-only model just because it shares the
/// quality class. The user's explicit `fallback_to` list is still honored as-is.
/// The vision path always ends on the best-ranked proven VL model (no text
/// model can serve the request at all), so `allow_downgrade` matters only for
/// the text path.
pub fn pick_fallback_vision(
    dir: &Path,
    circuit_open: &dyn Fn(&str) -> bool,
    requested: &str,
    vision_required: bool,
    allow_downgrade: bool,
) -> Option<String> {
    if !vision_required {
        return pick_fallback(dir, circuit_open, requested, allow_downgrade);
    }
    let opts = model_options::load(dir);
    let proofs = ProofStore::new(dir).load(ov_probe::clock::now() as u64);
    let sees = |m: &str| proofs.get(m).is_some_and(|p| p.vision == Some(true));
    let passed: Vec<String> = ValidationStore::new(dir)
        .passed()
        .into_iter()
        .filter(|m| sees(m))
        .collect();
    let assigned: Vec<String> = assigned_models(dir)
        .into_iter()
        .filter(|m| sees(m))
        .collect();
    let usable = |m: &str| m != requested && !circuit_open(m);
    if let Some(explicit) = explicit_targets(&opts, requested) {
        if let Some(m) = explicit.into_iter().find(|m| usable(m)) {
            return Some(m);
        }
    }
    // Equal or stronger first, but only within the vision-proven set. An image
    // cannot be served by any text model, so an unknown class of the requested
    // model drops the floor instead of disabling the swap.
    let floor = rank(requested, &opts);
    let stronger = |m: &str| {
        usable(m) && floor.map_or(true, |f| rank(m, &opts).is_some_and(|r| r >= f))
    };
    if let Some(m) = assigned.iter().find(|m| stronger(m)) {
        return Some(m.clone());
    }
    if let Some(m) = passed.iter().find(|m| stronger(m)) {
        return Some(m.clone());
    }
    // No equal-or-stronger vision model: the best-ranked proven VL model still
    // beats an honest 504, because no text model can serve the request at all.
    let best = |list: &[String]| -> Option<String> {
        let mut picked: Option<(&String, usize)> = None;
        for m in list {
            if !usable(m) {
                continue;
            }
            let r = rank(m, &opts).unwrap_or(0);
            if picked.map_or(true, |(_, br)| r > br) {
                picked = Some((m, r));
            }
        }
        picked.map(|(m, _)| m.clone())
    };
    best(&assigned).or_else(|| best(&passed))
}

/// Whether `model` is strictly weaker than `requested` by class rank; unknown
/// classes are never weaker.
pub fn is_weaker(model: &str, requested: &str, opts: &Value) -> bool {
    match (rank(model, opts), rank(requested, opts)) {
        (Some(a), Some(b)) => a < b,
        _ => false,
    }
}

/// Why no swap target qualified: every considered candidate, named with its
/// class and the reason it was skipped (`unavailable`, `no vision proof`,
/// `<class> < floor`). With an explicit `fallback_to` list, that list is the
/// only source by policy, so only its entries are reported. A candidate the
/// picker would have chosen appearing here means the caller's closure differs
/// from the picker's, which is a bug worth naming.
pub fn fallback_dead_end(
    dir: &Path,
    unavailable: &dyn Fn(&str) -> bool,
    requested: &str,
    vision_required: bool,
) -> String {
    let opts = model_options::load(dir);
    let proofs = if vision_required {
        Some(ProofStore::new(dir).load(ov_probe::clock::now() as u64))
    } else {
        None
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(list) = explicit_targets(&opts, requested) {
        for m in list {
            let reason = if m == requested {
                "requested"
            } else if unavailable(&m) {
                "unavailable"
            } else {
                "eligible"
            };
            parts.push(format!("{m} ({reason})"));
        }
        return parts.join(", ");
    }
    let floor = rank(requested, &opts);
    let mut order = assigned_models(dir);
    for m in ValidationStore::new(dir).passed() {
        if !order.contains(&m) {
            order.push(m);
        }
    }
    for m in order {
        if m == requested {
            continue;
        }
        let class = model_class(&m, &opts);
        let reason = if unavailable(&m) {
            "unavailable".to_string()
        } else if proofs
            .as_ref()
            .is_some_and(|p| p.get(&m).and_then(|x| x.vision) != Some(true))
        {
            "no vision proof".to_string()
        } else if let Some(f) = floor
            && rank(&m, &opts).map_or(true, |r| r < f)
        {
            format!("{} < {}", class.unwrap_or("unknown"), CLASSES[f])
        } else {
            "eligible".to_string()
        };
        parts.push(format!("{m} ({reason})"));
    }
    parts.join(", ")
}

/// `fallback_allowed` (`failover.py:168-177`): whether the user's settings permit a swap.
pub fn fallback_allowed(opts: &Value, requested: &str, strict_header: Option<&str>) -> bool {
    if strict_header == Some("1") {
        return false;
    }
    let per = opts.get("per_model").and_then(|m| m.get(requested));
    let value = per
        .and_then(|p| p.get("fallback"))
        .or_else(|| opts.get("fallback"))
        .and_then(Value::as_str)
        .unwrap_or("off");
    value != "off"
}

pub fn queue_message(model: &str, retry_after: u64) -> String {
    format!("{model} is queued on NVIDIA (queue deadline reached); retry in {retry_after} seconds")
}

/// `record_failover` (`failover.py:204-220`): one line per served swap. Never fails a request.
pub fn record(data_dir: &Path, swap: &Failover) {
    let row = json!({
        "ts": ov_probe::clock::iso_utc(ov_probe::clock::now().floor()),
        "requested": swap.requested,
        "served": swap.served,
        "reason": swap.reason,
    });
    let path = data_dir.join(LOG_NAME);
    let _ = std::fs::create_dir_all(data_dir);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_MAX_BYTES) {
        let _ = std::fs::rename(&path, data_dir.join(format!("{LOG_NAME}.1")));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{row}");
    }
}

/// `recent_counts` (`failover.py:223-241`): swaps per requested model in the
/// last `hours` hours. A missing log is zero, never an error.
pub fn recent_counts(data_dir: &Path, hours: f64) -> std::collections::HashMap<String, i64> {
    let cutoff = ov_probe::clock::now() - hours * 3600.0;
    let mut counts = std::collections::HashMap::new();
    let Ok(text) = std::fs::read_to_string(data_dir.join(LOG_NAME)) else {
        return counts;
    };
    for line in text.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let (Some(ts), Some(model)) = (
            row.get("ts").and_then(Value::as_str),
            row.get("requested").and_then(Value::as_str),
        ) else {
            continue;
        };
        let Some(when) = ov_probe::clock::parse_iso(ts) else {
            continue;
        };
        if when >= cutoff {
            *counts.entry(model.to_string()).or_insert(0) += 1;
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none_open(_: &str) -> bool {
        false
    }

    fn opts() -> Value {
        model_options::defaults()
    }

    // failover.py:95-107 — class by name rule, by size, and by user override.
    #[test]
    fn classes_by_name_size_and_override() {
        let o = opts();
        assert_eq!(model_class("z-ai/glm-5.3-flash", &o), Some("fast"));
        assert_eq!(
            model_class("moonshotai/kimi-k3.1-pro", &o),
            Some("frontier")
        );
        assert_eq!(
            model_class("thinkingmachines/inkling-2-small", &o),
            Some("small")
        );
        assert_eq!(model_class("google/gemma-3-12b-it", &o), Some("small"));
        assert_eq!(model_class("vendor/unknown-model", &o), None);
        assert_eq!(model_class("vendor/model-8b-instruct", &o), Some("small"));
        assert_eq!(model_class("vendor/model-70b", &o), None);
        let o = json!({"model_classes": {"vendor/x": "strong"}});
        assert_eq!(model_class("vendor/x", &o), Some("strong"));
    }

    // failover.py:168-177 — the shipped default is "off"; strict header always forbids.
    #[test]
    fn fallback_allowed_follows_settings() {
        let mut o = opts();
        assert!(!fallback_allowed(&o, "a/b", None));
        o["fallback"] = json!("auto");
        assert!(fallback_allowed(&o, "a/b", None));
        assert!(!fallback_allowed(&o, "a/b", Some("1")));
        o["per_model"] = json!({"a/b": {"fallback": "off"}});
        assert!(!fallback_allowed(&o, "a/b", None));
    }

    // failover.py:130-165 — an explicit list is the only source, in order, skipping open circuits.
    #[test]
    fn explicit_list_is_used_in_order() {
        let o = json!({"per_model": {"a/dead": {"fallback_to": ["b/open", "c/ok", "d/ok"]}}});
        let open = |m: &str| m == "b/open";
        assert_eq!(
            get_fallback_model(&o, &[], &[], &open, "a/dead", false),
            Some("c/ok".into())
        );
        let none = json!({"per_model": {"a/dead": {"fallback_to": []}}});
        assert_eq!(
            get_fallback_model(&none, &[], &[], &none_open, "a/dead", false),
            None
        );
    }

    // 26 Dec, the measured case: `nvidia/nemotron-3-ultra-550b-a55b` answered an
    // account-scoped 404 on every key and the swap died with "no preset or
    // passing model of an equal or stronger class". The routing table is the
    // user's maintained list of models that actually work, so its entries are
    // swap candidates too; no model id is hardcoded as a default target.
    #[test]
    fn routing_entries_are_swap_candidates() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("instradamento.json"),
            r#"{"rotte": {"code:easy:any": [
                {"modello": "nvidia/nemotron-3.5-super-vl-120b-a12b"},
                {"modello": "mistralai/mistral-large-4"}
            ]}}"#,
        )
        .unwrap();
        // mistral-large is frontier like the requested ultra; super-vl is one class down.
        assert_eq!(
            pick_fallback(dir.path(), &none_open, "nvidia/nemotron-3-ultra-550b-a55b", false),
            Some("mistralai/mistral-large-4".into())
        );
        // Presets keep their priority over the routing table.
        std::fs::write(dir.path().join("presets.json"), r#"["z-ai/glm-5.3-flash"]"#).unwrap();
        assert_eq!(
            pick_fallback(dir.path(), &none_open, "deepseek-ai/deepseek-v4-flash", false),
            Some("z-ai/glm-5.3-flash".into())
        );
    }

    // A `not-served` (404) swap may downgrade as a last resort: a model that
    // does not exist for the account has no meaningful quality class, so the
    // best-ranked usable candidate beats a guaranteed 404. Every other reason
    // keeps the honest floor.
    #[test]
    fn not_served_swap_downgrades_as_a_last_resort() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("presets.json"),
            r#"["nvidia/nemotron-3.5-super-vl-120b-a12b"]"#,
        )
        .unwrap();
        assert_eq!(
            pick_fallback(dir.path(), &none_open, "nvidia/nemotron-3-ultra-550b-a55b", false),
            None
        );
        assert_eq!(
            pick_fallback(dir.path(), &none_open, "nvidia/nemotron-3-ultra-550b-a55b", true),
            Some("nvidia/nemotron-3.5-super-vl-120b-a12b".into())
        );
        // The best-ranked wins, not the first: omni (small) loses to super-vl.
        std::fs::write(
            dir.path().join("presets.json"),
            r#"["nvidia/nemotron-3-nano-omni-30b-a3b-reasoning",
                "nvidia/nemotron-3.5-super-vl-120b-a12b"]"#,
        )
        .unwrap();
        assert_eq!(
            pick_fallback(dir.path(), &none_open, "nvidia/nemotron-3-ultra-550b-a55b", true),
            Some("nvidia/nemotron-3.5-super-vl-120b-a12b".into())
        );
    }

    // The dead-end log names every candidate and why it was skipped, so a 404
    // without a swap is diagnosable from the log alone.
    #[test]
    fn dead_end_names_candidates_and_reasons() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("presets.json"),
            r#"["vendor/model-8b-instruct"]"#,
        )
        .unwrap();
        let s = fallback_dead_end(dir.path(), &none_open, "deepseek-ai/deepseek-v4-flash", false);
        assert_eq!(s, "vendor/model-8b-instruct (small < fast)");
        let down = |m: &str| m == "vendor/model-8b-instruct";
        let s = fallback_dead_end(dir.path(), &down, "deepseek-ai/deepseek-v4-flash", false);
        assert_eq!(s, "vendor/model-8b-instruct (unavailable)");
    }

    // With an explicit `fallback_to` list the presets are not candidates by
    // policy, and an unavailable explicit target is named as such.
    #[test]
    fn dead_end_reports_the_explicit_list() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("presets.json"), r#"["z-ai/glm-5.3-flash"]"#).unwrap();
        std::fs::write(
            dir.path().join("model_options.json"),
            r#"{"fallback": "on", "per_model": {"moonshotai/kimi-k3.1-pro":
               {"fallback_to": ["stepfun-ai/step-5-preview"]}}}"#,
        )
        .unwrap();
        let stepfun_down = |m: &str| m == "stepfun-ai/step-5-preview";
        let s = fallback_dead_end(dir.path(), &stepfun_down, "moonshotai/kimi-k3.1-pro", false);
        assert_eq!(s, "stepfun-ai/step-5-preview (unavailable)");
    }

    // failover.py:130-165 — never a weaker class, never an unknown one.
    #[test]
    fn honest_fallback_never_weaker() {
        let o = opts();
        let presets = vec![
            "z-ai/glm-5.3-flash".to_string(), // fast < frontier
            "mistralai/mistral-large-4".to_string(),
        ];
        assert_eq!(
            get_fallback_model(
                &o,
                &presets,
                &[],
                &none_open,
                "deepseek-ai/deepseek-v4-flash",
                false
            ),
            // deepseek-v4-flash matches "*-flash*" first => fast; glm-5.3-flash is fast too.
            Some("z-ai/glm-5.3-flash".into())
        );
        assert_eq!(
            get_fallback_model(&o, &presets, &[], &none_open, "moonshotai/kimi-k3.2", false),
            Some("mistralai/mistral-large-4".into())
        );
        // unknown class for the requested model: no implicit swap.
        assert_eq!(
            get_fallback_model(&o, &presets, &[], &none_open, "vendor/unknown-model", false),
            None
        );
    }

    // A vision request must never fall back to a text-only model: without the
    // guard the class rule alone would hand the image to gpt-oss.
    #[test]
    fn vision_fallback_needs_a_vision_proof() {
        let dir = tempfile::tempdir().unwrap();
        let now = ov_probe::clock::now();
        let row = || {
            json!({
                "status": "passed",
                "tested_at": ov_probe::clock::iso_utc(now),
                "expires_at": ov_probe::clock::iso_utc(now + 3600.0),
                "stream": true, "tool_call": true, "tool_result": true, "opencode": true,
            })
        };
        std::fs::write(
            dir.path().join("model-validation.json"),
            json!({"schema_version": 1, "models": {
                "openai/gpt-oss-120b": row(),
                "qwen/qwen2.5-vl-72b": row(),
            }})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("model-proof.json"),
            json!({"models": {
                "openai/gpt-oss-120b": {"checked_at": now as u64, "vision": false},
                "qwen/qwen2.5-vl-72b": {"checked_at": now as u64, "vision": true},
            }})
            .to_string(),
        )
        .unwrap();
        // Class rules alone would pick gpt-oss (both are "strong").
        assert_eq!(
            pick_fallback_vision(
                dir.path(),
                &none_open,
                "nvidia/nemotron-3.5-super-vl-120b-a12b",
                false,
                false
            ),
            Some("openai/gpt-oss-120b".into())
        );
        assert_eq!(
            pick_fallback_vision(
                dir.path(),
                &none_open,
                "nvidia/nemotron-3.5-super-vl-120b-a12b",
                true,
                false
            ),
            Some("qwen/qwen2.5-vl-72b".into())
        );
        // No vision proof at all: no target for an image request.
        std::fs::remove_file(dir.path().join("model-proof.json")).unwrap();
        assert_eq!(
            pick_fallback_vision(
                dir.path(),
                &none_open,
                "nvidia/nemotron-3.5-super-vl-120b-a12b",
                true,
                false
            ),
            None
        );
    }

    // An image request with no equal-or-stronger vision model still swaps to
    // the best proven VL target: no text model can serve it, so the class
    // floor must not turn a servable request into a guaranteed 504. The same
    // applies when the requested model has no class at all.
    #[test]
    fn vision_fallback_drops_the_class_floor_before_failing() {
        let dir = tempfile::tempdir().unwrap();
        let now = ov_probe::clock::now();
        let row = || {
            json!({
                "status": "passed",
                "tested_at": ov_probe::clock::iso_utc(now),
                "expires_at": ov_probe::clock::iso_utc(now + 3600.0),
                "stream": true, "tool_call": true, "tool_result": true, "opencode": true,
            })
        };
        std::fs::write(
            dir.path().join("model-validation.json"),
            json!({"schema_version": 1, "models": {
                "openai/gpt-oss-120b": row(),
                "qwen/qwen2.5-vl-72b": row(),
            }})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("model-proof.json"),
            json!({"models": {
                "openai/gpt-oss-120b": {"checked_at": now as u64, "vision": false},
                "qwen/qwen2.5-vl-72b": {"checked_at": now as u64, "vision": true},
            }})
            .to_string(),
        )
        .unwrap();
        // glm is frontier and the only proven VL model is strong: still swap.
        assert_eq!(
            pick_fallback_vision(dir.path(), &none_open, "z-ai/glm-5.3-flash", true, false),
            Some("qwen/qwen2.5-vl-72b".into())
        );
        // Unknown class for the requested model does not disable the swap.
        assert_eq!(
            pick_fallback_vision(dir.path(), &none_open, "vendor/unknown-model", true, false),
            Some("qwen/qwen2.5-vl-72b".into())
        );
    }

    // failover.py:158-165 — the preferred model wins among passed validations.
    #[test]
    fn preferred_validated_model_wins() {
        let o = opts();
        let passed = vec![
            "stepfun-ai/step-5-preview".to_string(),
            PREFERRED.to_string(),
        ];
        assert_eq!(
            get_fallback_model(&o, &[], &passed, &none_open, "qwen/qwen4", false),
            Some(PREFERRED.into())
        );
    }

    // failover.py:75-79 — served headers name the swap.
    #[test]
    fn headers_name_the_swap() {
        let s = Failover {
            requested: "a/x".into(),
            served: "b/y".into(),
            reason: "circuit",
        };
        let h = served_headers("b/y", Some(&s));
        assert_eq!(h[1].1, "a/x -> b/y; motivo=circuit");
        assert_eq!(served_headers("m/n", None).len(), 1);
        assert!(served_headers("", None).is_empty());
    }

    // failover.py:204-220 — a swap is appended to failover.jsonl.
    #[test]
    fn swap_is_logged() {
        let d = tempfile::tempdir().unwrap();
        let s = Failover {
            requested: "a/x".into(),
            served: "b/y".into(),
            reason: "queue",
        };
        record(d.path(), &s);
        let text = std::fs::read_to_string(d.path().join(LOG_NAME)).unwrap();
        let row: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(row["requested"], json!("a/x"));
        assert_eq!(row["reason"], json!("queue"));
    }
}
