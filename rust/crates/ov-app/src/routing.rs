//! Reader and selector for `instradamento.json` (decision 0065 of er0s).
//!
//! ```json
//! {"creato": "...", "fonti": ["..."],
//!  "rotte": {"code:medium:short": [{"agente": "x", "modello": "a/b", "punti": 7.5, "secondi": 12}]}}
//! ```
//!
//! A route key is `<kind>:<easy|medium|hard>:<short|long>`; the historical
//! Italian names are accepted as aliases. `punti` and `secondi` are numbers or
//! absent, never null. The list order in the file is the preference order;
//! OpenVidia reads the file and never writes it.

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub agente: String,
    pub modello: String,
    pub punti: Option<f64>,
    pub secondi: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Routing {
    pub creato: Option<String>,
    pub fonti: Vec<String>,
    /// Route key and its entries, in file order.
    pub rotte: Vec<(String, Vec<Entry>)>,
}

pub fn route_key(tipo: &str, difficolta: &str, durata: &str) -> String {
    canonical_key(&format!("{tipo}:{difficolta}:{durata}"))
}

/// Canonical English route key. The historical Italian names (`codice:medio:breve`)
/// remain accepted as aliases in the route file, manual headers and old configs.
pub fn canonical_key(key: &str) -> String {
    key.split(':')
        .map(|part| {
            let trimmed = part.trim();
            match trimmed.to_ascii_lowercase().as_str() {
                "classificazione" | "classification" => "classification",
                "estrazione" | "extraction" => "extraction",
                "codice" | "code" => "code",
                "ragionamento" | "reasoning" => "reasoning",
                "veloce" | "quick" => "quick",
                "visione" | "vision" => "vision",
                "facile" | "easy" => "easy",
                "medio" | "medium" => "medium",
                "difficile" | "hard" => "hard",
                "breve" | "short" => "short",
                "lunga" | "long" => "long",
                _ => trimmed,
            }
        })
        .collect::<Vec<_>>()
        .join(":")
}

fn number(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
}

/// A missing, unreadable or wrongly shaped file means "no routing": the proxy
/// behaves as before. Entries without `modello` are dropped.
pub fn parse(text: &str) -> Routing {
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(text) else {
        return Routing::default();
    };
    let Some(Value::Object(rotte)) = root.get("rotte") else {
        return Routing::default();
    };
    let mut canonical_routes: Vec<(String, Vec<Entry>)> = Vec::new();
    for (key, list) in rotte {
        let Some(items) = list.as_array() else {
            continue;
        };
        let entries: Vec<Entry> = items
            .iter()
            .filter_map(|e| {
                Some(Entry {
                    agente: e
                        .get("agente")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    modello: e.get("modello")?.as_str()?.to_string(),
                    punti: number(e.get("punti")),
                    secondi: number(e.get("secondi")),
                })
            })
            .collect();
        if entries.is_empty() {
            continue;
        }
        let canonical = canonical_key(key);
        // An English key and its legacy Italian alias may coexist; merge them in
        // file order instead of silently dropping one.
        if let Some(index) = canonical_routes
            .iter()
            .position(|(k, _)| k.as_str() == canonical.as_str())
        {
            canonical_routes[index].1.extend(entries);
        } else {
            canonical_routes.push((canonical, entries));
        }
    }
    Routing {
        creato: root
            .get("creato")
            .and_then(Value::as_str)
            .map(str::to_string),
        fonti: root
            .get("fonti")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        rotte: canonical_routes,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Selection {
    /// A model of the route that has a valid proof.
    Model(String),
    /// No route model has proof; an equal-or-stronger model was found by the fallback rule.
    Fallback(String),
    /// No proof and no equal-or-stronger model: answer 503 with `Retry-After`. Never a weaker model.
    Unavailable { retry_after_s: u64 },
    /// No route matches this request: use the normal path.
    NoRoute,
}

pub struct Rules<'a> {
    pub has_proof: &'a dyn Fn(&str) -> bool,
    /// May only reorder the proven models; it can never admit one without proof.
    pub order: &'a dyn Fn(Vec<String>) -> Vec<String>,
    pub equal_or_stronger: &'a dyn Fn(&str) -> Option<String>,
    pub retry_after_s: u64,
}

impl Routing {
    /// Exact canonical lookup. Legacy Italian keys in the file were normalised at parse time.
    pub fn entries(&self, key: &str) -> Option<&[Entry]> {
        let key = canonical_key(key);
        self.rotte
            .iter()
            .find(|(k, _)| k.as_str() == key.as_str())
            .map(|(_, e)| e.as_slice())
    }

    /// Proven models for a route, in preference order, after agent filtering.
    /// Used by team-aware routing to spread concurrent agent sessions across
    /// the models the user already listed for that route. Duplicate model
    /// entries are ignored. This never admits a model outside the route.
    pub fn proven_models(
        &self,
        key: &str,
        agente: Option<&str>,
        rules: &Rules<'_>,
    ) -> Vec<String> {
        let Some(entries) = self.resolved_entries(key) else {
            return Vec::new();
        };
        let mut candidates = Vec::new();
        for entry in entries {
            if let Some(agent) = agente
                && !entry.agente.is_empty()
                && entry.agente != agent
            {
                continue;
            }
            if (rules.has_proof)(&entry.modello) && !candidates.contains(&entry.modello) {
                candidates.push(entry.modello.clone());
            }
        }
        // `order` may reorder proven candidates but can never admit a model
        // outside the route or duplicate one.
        let mut ordered = Vec::new();
        for model in (rules.order)(candidates.clone()) {
            if candidates.contains(&model) && !ordered.contains(&model) {
                ordered.push(model);
            }
        }
        ordered
    }

    /// Resolve a route key with the documented shorthand: `kind:level:any`
    /// matches every duration, and `kind:level` matches every duration too
    /// (for example `vision:hard`). Exact keys always win.
    fn resolved_entries(&self, key: &str) -> Option<&[Entry]> {
        if let Some(entries) = self.entries(key) {
            return Some(entries);
        }
        let key = canonical_key(key);
        let parts: Vec<&str> = key.split(':').collect();
        if parts.len() == 3 {
            let any = format!("{}:{}:any", parts[0], parts[1]);
            if let Some(entries) = self.entries(&any) {
                return Some(entries);
            }
            let shorthand = format!("{}:{}", parts[0], parts[1]);
            if let Some(entries) = self.entries(&shorthand) {
                return Some(entries);
            }
        } else if parts.len() == 2 {
            let any = format!("{}:{}:any", parts[0], parts[1]);
            if let Some(entries) = self.entries(&any) {
                return Some(entries);
            }
        }
        None
    }

    /// `agente` filters entries when given (an entry with an empty agent matches any).
    pub fn select(&self, key: &str, agente: Option<&str>, rules: &Rules<'_>) -> Selection {
        let Some(entries) = self.resolved_entries(key) else {
            return Selection::NoRoute;
        };
        let usable: Vec<&Entry> = entries
            .iter()
            .filter(|e| {
                agente.is_none() || e.agente.is_empty() || Some(e.agente.as_str()) == agente
            })
            .collect();
        let proven: Vec<String> = usable
            .iter()
            .filter(|e| (rules.has_proof)(&e.modello))
            .map(|e| e.modello.clone())
            .collect();
        if let Some(first) = (rules.order)(proven.clone())
            .into_iter()
            .find(|m| proven.contains(m))
        {
            return Selection::Model(first);
        }
        for entry in &usable {
            if let Some(m) = (rules.equal_or_stronger)(&entry.modello) {
                return Selection::Fallback(m);
            }
        }
        Selection::Unavailable {
            retry_after_s: rules.retry_after_s,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"{"creato": "2026-12-06", "fonti": ["banco"], "rotte": {
        "codice:medio:breve": [
            {"agente": "opencode", "modello": "thinkingmachines/inkling-2-small", "punti": 8.5, "secondi": 20},
            {"agente": "", "modello": "z-ai/glm-5.3-flash"}],
        "veloce:facile:breve": [{"agente": "codex", "modello": "nvidia/nemotron-3.5-super-vl-120b-a12b", "secondi": 1.5}],
        "vuota:facile:breve": [],
        "storta:facile:breve": [{"agente": "x"}]
    }}"#;

    fn pick(
        r: &Routing,
        key: &str,
        agente: Option<&str>,
        proof: &[&str],
        stronger: Option<&str>,
    ) -> Selection {
        let proof: Vec<String> = proof.iter().map(|s| s.to_string()).collect();
        let stronger = stronger.map(str::to_string);
        r.select(
            key,
            agente,
            &Rules {
                has_proof: &|m| proof.iter().any(|p| p == m),
                order: &|v| v,
                equal_or_stronger: &|_| stronger.clone(),
                retry_after_s: 15,
            },
        )
    }

    #[test]
    fn parses_the_real_shape_and_drops_bad_entries() {
        let r = parse(FILE);
        assert_eq!(r.creato.as_deref(), Some("2026-12-06"));
        assert_eq!(r.fonti, ["banco"]);
        assert_eq!(r.rotte.len(), 2);
        let e = &r.entries("codice:medio:breve").unwrap_or_default()[0];
        assert_eq!((e.punti, e.secondi), (Some(8.5), Some(20.0)));
        let e = &r.entries("codice:medio:breve").unwrap_or_default()[1];
        assert_eq!((e.punti, e.secondi), (None, None));
        assert_eq!(parse("{broken"), Routing::default());
        assert_eq!(parse("[]"), Routing::default());
        assert_eq!(parse(r#"{"rotte": 3}"#), Routing::default());
    }

    #[test]
    fn route_key_normalizes_to_canonical_english() {
        assert_eq!(route_key("codice", "medio", "breve"), "code:medium:short");
        assert_eq!(route_key("code", "hard", "long"), "code:hard:long");
    }

    #[test]
    fn legacy_and_english_keys_merge_in_file_order() {
        let r = parse(
            r#"{"rotte": {
                "codice:medio:breve": [{"modello": "a/first"}],
                "code:medium:short": [{"modello": "b/second"}]
            }}"#,
        );
        let entries = r.entries("code:medium:short").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].modello, "a/first");
        assert_eq!(entries[1].modello, "b/second");
    }

    #[test]
    fn code_goes_to_inkling_and_fast_to_nemotron() {
        let r = parse(FILE);
        let all = [
            "thinkingmachines/inkling-2-small",
            "z-ai/glm-5.3-flash",
            "nvidia/nemotron-3.5-super-vl-120b-a12b",
        ];
        assert_eq!(
            pick(&r, "codice:medio:breve", None, &all, None),
            Selection::Model("thinkingmachines/inkling-2-small".into())
        );
        assert_eq!(
            pick(&r, "veloce:facile:breve", None, &all, None),
            Selection::Model("nvidia/nemotron-3.5-super-vl-120b-a12b".into())
        );
        assert_eq!(
            pick(&r, "altro:facile:lunga", None, &all, None),
            Selection::NoRoute
        );
    }

    #[test]
    fn expired_first_choice_moves_on_then_falls_back_then_503() {
        let r = parse(FILE);
        let k = "codice:medio:breve";
        assert_eq!(
            pick(&r, k, None, &["z-ai/glm-5.3-flash"], None),
            Selection::Model("z-ai/glm-5.3-flash".into())
        );
        assert_eq!(
            pick(&r, k, None, &[], Some("big/peer")),
            Selection::Fallback("big/peer".into())
        );
        assert_eq!(
            pick(&r, k, None, &[], None),
            Selection::Unavailable { retry_after_s: 15 }
        );
    }

    #[test]
    fn agent_filters_entries_but_empty_agent_matches_all() {
        let r = parse(FILE);
        let k = "codice:medio:breve";
        let all = ["thinkingmachines/inkling-2-small", "z-ai/glm-5.3-flash"];
        assert_eq!(
            pick(&r, k, Some("codex"), &all, None),
            Selection::Model("z-ai/glm-5.3-flash".into())
        );
        assert_eq!(
            pick(&r, k, Some("opencode"), &all, None),
            Selection::Model("thinkingmachines/inkling-2-small".into())
        );
    }

    #[test]
    fn ordering_can_never_admit_an_unproven_model() {
        let r = parse(FILE);
        let sel = r.select(
            "codice:medio:breve",
            None,
            &Rules {
                has_proof: &|m| m == "z-ai/glm-5.3-flash",
                order: &|_| vec!["thinkingmachines/inkling-2-small".into()],
                equal_or_stronger: &|_| None,
                retry_after_s: 15,
            },
        );
        assert_eq!(sel, Selection::Unavailable { retry_after_s: 15 });
    }

    #[test]
    fn file_order_is_the_preference_order_without_traffic_reordering() {
        let r = parse(
            r#"{"rotte": {"code:medium:short": [
                {"modello": "z-ai/glm-5.3-flash"},
                {"modello": "qwen/qwen4-35b-a3b"}
            ]}}"#,
        );
        let all = ["z-ai/glm-5.3-flash", "qwen/qwen4-35b-a3b"];
        assert_eq!(
            pick(&r, "code:medium:short", None, &all, None),
            Selection::Model("z-ai/glm-5.3-flash".into())
        );
    }

    #[test]
    fn shorthand_and_any_duration_route_keys_resolve() {
        let r = parse(
            r#"{"rotte": {
                "reasoning:medium:any": [{"modello": "z-ai/glm-5.3-flash"}],
                "vision:hard": [{"modello": "nvidia/nemotron-3.5-super-vl-120b-a12b"}]
            }}"#,
        );
        assert_eq!(
            pick(
                &r,
                "reasoning:medium:short",
                None,
                &["z-ai/glm-5.3-flash"],
                None,
            ),
            Selection::Model("z-ai/glm-5.3-flash".into())
        );
        assert_eq!(
            pick(
                &r,
                "vision:hard:long",
                None,
                &["nvidia/nemotron-3.5-super-vl-120b-a12b"],
                None,
            ),
            Selection::Model("nvidia/nemotron-3.5-super-vl-120b-a12b".into())
        );
    }

    #[test]
    fn proven_models_keeps_route_order_and_applies_agent_and_proof_filters() {
        let r = parse(FILE);
        let both = [
            "thinkingmachines/inkling-2-small",
            "z-ai/glm-5.3-flash",
        ];
        let proven = r.proven_models(
            "code:medium:short",
            None,
            &Rules {
                has_proof: &|m| both.contains(&m),
                order: &|models| models.into_iter().rev().collect(),
                equal_or_stronger: &|_| None,
                retry_after_s: 15,
            },
        );
        assert_eq!(proven, ["z-ai/glm-5.3-flash", "thinkingmachines/inkling-2-small"]);
        let opencode = r.proven_models(
            "code:medium:short",
            Some("opencode"),
            &Rules {
                has_proof: &|m| both.contains(&m),
                order: &|models| models,
                equal_or_stronger: &|_| None,
                retry_after_s: 15,
            },
        );
        assert_eq!(opencode, ["thinkingmachines/inkling-2-small"]);
    }

    #[test]
    fn proven_models_deduplicates_and_rejects_unlisted_reordering_entries() {
        let r = parse(
            r#"{"rotte": {"code:medium:short": [
                {"modello": "vendor/a"},
                {"modello": "vendor/b"},
                {"modello": "vendor/a"},
                {"modello": "vendor/offline"}
            ]}}"#,
        );
        let models = r.proven_models(
            "code:medium:short",
            None,
            &Rules {
                has_proof: &|m| m != "vendor/offline",
                order: &|_| {
                    vec![
                        "vendor/b".into(),
                        "vendor/unlisted".into(),
                        "vendor/b".into(),
                        "vendor/a".into(),
                    ]
                },
                equal_or_stronger: &|_| None,
                retry_after_s: 15,
            },
        );
        assert_eq!(models, ["vendor/b", "vendor/a"]);
    }
}
