# LAN / Tailscale Access, Web UI Redesign & Slow Batch Probing — Change Log & Agent Handoff

> **Consolidated record:** see [FORK-3.1.0-IMPLEMENTATION-RECORD.md](FORK-3.1.0-IMPLEMENTATION-RECORD.md)
> for the complete commit timeline, including the work done by the previous
> model before takeover, all later takeover changes, verification status and
> remaining gaps. This older handoff remains as the detailed LAN/WebUI history.

This document records all modifications made on top of the `3.0.3` baseline (`49242e8`), covering both the initial LAN/WebUI commit (`078620e`) and the subsequent slow batch-probing, 6-hour auto-probe scheduler, and dual-ranking UI update.

---

## Modified Files

### Wave 1 (`078620e`): LAN / Tailscale & Web UI Redesign
| File | Summary |
|---|---|
| `rust/crates/ov-app/src/server.rs` | Added `start_with_bind(port, lan, app)` and unit test `lan_bind_serves_and_shuts_down` |
| `rust/crates/ov-app/src/guard.rs` | Added `Guard::with_lan(bool)` allowing private LAN, Tailscale, and mDNS `Host`/`Origin` headers; added `lan_guard_allows_private_tailscale_and_mdns_only` test |
| `rust/crates/ov-app/src/app.rs` | Added `build_with_lan` and `build_with_catalog_and_lan` without breaking existing `build` / `build_with` / `build_with_catalog` signatures |
| `rust/crates/ov-app/src/main.rs` | Replaced `parse_port` with `parse_options` (`--port`/`-p`, `--lan`, `OPENVIDIA_LAN`), updated `HELP`, `run_once`, `launch`, `foreground`, and added `parse_options_accepts_port_and_lan_flag` test |
| `rust/crates/ov-app/web/index.html` | Added `#viewTabs`, `#langToggle` (`中文`/`EN`), `#tokenModal` login overlay, `#newKeyInput` `<textarea>` for batch import, moved `#cloudScopeToggle` to Connect/CLI tab |
| `rust/crates/ov-app/web/styles.css` | Added styles for `.token-modal`, `.view-tabs`, `.view-tab`, `.models-meta-bar`, `.help-tip`, and `#keyAddForm textarea` |
| `rust/crates/ov-app/web/main.js` | Added `promptControlToken()`, `I18N`/`applyLang()`, `setViewTab()`, `benchByModel`, batch multi-line key import, dynamic `baseOrigin` in `renderUsage()` |

### Wave 2 (staged): Slow Batch Probing, 6h Auto-Probe, Extended Proofs & Dual Rankings
| File | Summary |
|---|---|
| `rust/crates/ov-app/src/forward.rs` | Added `probe_status` and the shared `ProbePacer` to `AppState` |
| `rust/crates/ov-app/src/app.rs` | Initialized `probe_status` and `probe_pacer` |
| `rust/crates/ov-app/src/prober.rs` | Durable queue/status (`probe_job.json`, `auto_probe.json`), paced transport, pool-aware deferral, pause/resume, scheduler, stage progress and timezone refresh |
| `rust/crates/ov-probe/src/net.rs` | Added optional `Transport::stage` hook and invoked it at each probe stage |
| `rust/crates/ov-app/src/webui.rs` | Wired `/api/model-proofs`, `/api/probe/status`, `/api/probe/batch`, `/api/probe/pause`, `/api/probe/auto` and `/api/probe/timezone` |
| `rust/crates/ov-app/src/main.rs` | Spawned `ov_app::prober::spawn_auto_prober(built.state.clone())` in `run_once` |
| `rust/crates/ov-app/web/index.html` | Added `#probeToolbar` (`#selectAllModels`, `#batchCheckBtn`, `#batchAllBtn`, `#autoProbeToggle`, `#autoProbeNext`), `#probeProgressBar`, and `#modelRankings` (`#rankSpeedList`, `#rankCapList`); added `data-i18n` / `data-i18n-title` attributes |
| `rust/crates/ov-app/web/styles.css` | Added styles for `.probe-toolbar`, `.probe-progress`, `.model-chk` (`order: -1`), `.model-explain`, `.rankings-grid`, `.rank-col`, `.rank-list`, `.rank-item` |
| `rust/crates/ov-app/web/main.js` | Batch selection, pause/resume, stage progress, timezone sync, evidence-only capability panel, English/Traditional Chinese controls and labels |

---

## Technical Details & Invariants

### 1. Network Binding & Guard (`server.rs`, `guard.rs`, `main.rs`)
- **Default stays loopback-only**: `lan` defaults to `false`. `server::start` binds `127.0.0.1` and `[::1]`.
- **LAN mode**: Enabled via `--lan` or `OPENVIDIA_LAN=1` (`1`/`true`/`yes`/`on`). Binds `0.0.0.0:port` and best-effort `[::]:port`.
- **Guard (`guard.rs`)**: In LAN mode, `/api/*` and `/ops/*` still require `control_token`, while permitting loopback, RFC 1918 private IPv4, `169.254.0.0/16`, Tailscale CGNAT `100.64.0.0/10`, IPv6 ULA `fc00::/7` / link-local `fe80::/10`, single-label hostnames, `*.local`, and `*.ts.net`.
- `/v1/*` remains unauthenticated per `SECURITY.md`.

### 2. Slow Batch Probing & 6h Scheduler (`prober.rs`)
- **Pacing**: A full model check is several upstream calls (at least 7 and up to 13 for a model that passes), so sleeping only between models cannot bound RPM. `ProbePacer` lives in `AppState` and is injected into `ChatSender` only for the `openvidia prober` caller. Every actual `sender.send` attempt waits for a slot, including Key rotation and 529 retries, so internal retries can no longer bypass the spacing. Manual validation, batch jobs and the optional live-catalog cycle share the gate. It serialises callers and spaces real upstream attempt starts by `PROBE_REQUEST_INTERVAL` (2.5 seconds), permitting at most 24 probe attempts per minute on average, below the per-key `28 RPM` ceiling. `run_batch_job()` still processes one model at a time and sleeps `PROBE_PACE_DELAY` (4 seconds) between models as an extra gap. Each per-attempt network timeout starts after its pacing wait. Probe proof TTFT is measured from the latest real attempt start recorded by `ProbePacer`, so quota waiting and earlier failed rotations are not reported as model latency. Normal client inference traffic remains outside this probe gate and shares the key pool through the normal rotation limits.
- **Durable single worker**: `probe_batch()` and the scheduler only reserve a job synchronously in `ProbeStatus`; one background worker in `spawn_auto_prober()` executes it. The request that reserves the job wins and a concurrent request receives `409`, closing the old check-then-spawn race. Model IDs are de-duplicated. The unfinished models and counters live in `<config_dir>/probe_job.json` (mode 0600, atomic rename), updated after every completed model. An interrupted run resumes on startup and retries the in-flight model; previously completed model evidence is already in the validation/proof stores.
- **Pause / resume**: `POST /api/probe/pause` with `{"paused":true|false}` pauses before the next upstream call and resumes the same durable job. `AppTransport` waits before consuming a pacer slot or starting the per-call timeout. Completed models stay saved; a paused job survives a restart. The dashboard shows a Pause/Resume button and the current stage and call number.
- **Cancel**: `POST /api/probe/cancel` sets `cancel_requested` and clears a paused wait. The in-flight HTTP call may finish naturally, but its result is discarded; pending models are cleared, the durable job file is removed, and already completed model evidence stays. The dashboard exposes Cancel job with a cancelling state. A single Check tools can be cancelled the same way; when its current call returns, the report is discarded, no evidence is written, and the handler answers 409 cancelled. Only batch/scheduled work is persisted or resumable.
- **Pool-aware deferral**: before each model and each upstream call, the prober checks `NativePool::count_live()` and `is_pool_throttled()`. If every key is cooling or at its RPM ceiling, the job displays `waiting_pool` and retries without touching evidence. If no valid key exists, the job pauses and persists its remainder. A pool failure discovered inside `forward` marks the transport report as deferred; `probe_one` then records neither validation nor proof, so account throttling or key exhaustion is never saved as a model failure.
- **6h Schedule**: `spawn_auto_prober()` wakes every second (so manual durable jobs are picked up promptly) and triggers an all-model slow round-robin when `auto_enabled` is true and wall-clock time reaches `00:00`, `06:00`, `12:00`, or `18:00` local time (`next_slot_epoch_s` using `tz_offset_secs` persisted in `<config_dir>/auto_probe.json`). A due slot is skipped when another probe job is still running or no key is configured. After a scheduled attempt finishes, `next_run_epoch_s` is moved to the next boundary strictly after completion, so a long run that crosses one or more slots does not immediately start another run. The timer also uses `MissedTickBehavior::Skip`.
- **Timezone refresh**: the browser also sends its IANA name (`tz_name`) and offset when enabling auto mode and in the timezone refresh endpoint. The scheduler keeps using the stored numeric offset because the Rust binary has no timezone database dependency; an open dashboard notices an offset change (for example DST) and updates/reschedules it. The persisted schedule still depends on the last synced offset while no dashboard is open.
- **Evidence write serialisation**: `live_cycle()`, a single check and the durable batch worker all use `AppState::probe_lock` for their whole evidence update. The proof store's load-insert-save sequence can no longer interleave with another probe writer in this process.
- **Clippy lints**: `ov-app/Cargo.toml` denies `unwrap_used`, `expect_used`, and `panic` in non-test code. All new Rust code avoids them.

### 3. Web Dashboard & Test VM Invariants (`web/main.js`, `dashboard.test.cjs`)
- `dashboard.test.cjs` executes `main.js.split('/* ── Init ─')[0]` inside `node:vm` with mocked `document` (no `document.body`) and `localStorage.getItem()` returning `null`.
- **Language default**: `lang` must default to `'en'` when `localStorage` has no `openvidia-lang` entry so existing assertions on English text pass.
- **Row child order**: `dashboard.test.cjs` expects `modelList.children[0].children[0]` to be `.browser-info`. Therefore `.model-chk` is appended *after* `.browser-acts` and positioned visually on the left via CSS `order: -1`.
- **Capability evidence, not a score**: the old composite formula (tools × 100 + bench × 50 + log(context) × 3 + vision − penalty) has been removed. The second panel is called "Measured Capability Evidence / 實測能力證據", lists models alphabetically, shows recorded facts and explicit missing/stale labels, and never turns missing evidence into zero-valued quality. The speed panel uses completed live traffic only (circuit state, then TTFT, then throughput); the tiny synthetic probe no longer supplies model tok/s.
- **Honest throughput metric**: traffic throughput is provider-reported `completion_tokens` from completed requests divided by full request wall time. It is labelled E2E because it includes queueing, prefill, reasoning and inter-chunk gaps; it is not decode-only tok/s. Failed attempts and SSE chunk counts are excluded. The synthetic proof uses the same end-to-end definition for compatibility but is not displayed as model speed.
- **Capability is separate from transient slowness**: fresh validation/proof evidence stays in Tested tools through one or two soft traffic failures. The model is shown as degraded while `circuit_open` is false. Only repeated failures that open the circuit (or a failed/expired/incomplete validation) remove it; when the circuit recovers, the still-fresh capability evidence returns without requiring an immediate recheck. Midstream errors remain recorded in live health and still count toward the circuit breaker.
- **Stage progress and localization**: `ov_probe::net::Transport` gained an optional `stage(&'static str)` hook. `AppTransport` reports reply, stream, tools, context, output and vision stages plus the call number within the current stage; `probe_model` invokes the hook without changing mock transports. New probe controls, progress states, evidence labels and validation labels have English and Traditional Chinese text.
- **Top-level state**: `proofsByModel`, `selectedModels`, and `lastProbeStatus` are declared at the top of `main.js` before `applyLang(lang)` runs.

### 4. Super VL native reasoning and forced zero-argument tools
- **Hosted defaults preserved**: `nvidia/nemotron-3.5-super-vl-120b-a12b` is no longer covered by the generic `nvidia/*` thinking-off default. With no explicit setting, OpenVidia sends neither `chat_template_kwargs` nor generic effort temperatures, leaving NVIDIA's documented high reasoning and text sampling defaults (`temperature=1.0`, `top_p=0.95`) in force.
- **Native levels only**: explicit client or dashboard levels are normalized to the hosted `reasoning_effort` enum: `none→none`, `minimal/low→low`, and `medium/high/xhigh/max→high`. An explicit per-model thinking-off choice maps to `reasoning_effort: none`. The generic `effort_payloads` (which change temperature) and conflicting `enable_thinking` flag are not applied to this exact model.
- **Responses adapter**: `/v1/responses` now passes reasoning effort for Super VL as native `reasoning_effort` instead of translating it to `chat_template_kwargs.enable_thinking`, then the model options layer normalizes it.
- **All native reasoning models in Responses**: the same direct `reasoning_effort` path now applies to Kimi K3.1, GLM-5.3 Flash, Inkling, MiniMax M3.1, Step 5 Preview and Super VL. This stops Responses from adding a generic `enable_thinking` flag that model options either ignores or combines with a conflicting native control.
- **No-argument forced tool safety**: NVIDIA's NIM/vLLM guide documents invented arguments when a zero-argument tool is forced with `required` or a named function. For this exact model, `normalize_payload` changes such forced requests to `tool_choice:"auto"`. Named/required tools that declare arguments and other models are unchanged.
- **Content-free loop diagnostics**: traffic samples may now include `finish_reason`, `reasoning_tokens` and `tool_call_count`. `/ops/traffic` aggregates `reasoning_tokens`, `tool_call_responses`, `tool_calls` and `length_finishes` in both full and recent windows. This separates repeated long output from many short tool turns without storing prompts or responses. Snapshot reliability now excludes `client_disconnected` from the denominator, matching routing order.
- **Repetition signal in health UI**: each sample transiently estimates exact repeated normalized 24-character shingle fractions for visible content and reasoning content. Only the ratios are persisted/returned; source text never leaves request memory. `/ops/traffic` exposes maximum ratios and `high_repetition_responses` (ratio ≥0.35), and the health panel shows a non-fatal `repeat ×N` warning plus raw counters. This is a model-degeneration heuristic, not an automatic failure or circuit input.
- **TTFT accuracy**: streaming observations no longer stop the clock at the first SSE data frame. Role-only frames, empty content/reasoning strings and empty tool arrays are ignored; the first non-empty content, reasoning, refusal or tool/function-call delta records TTFT. Direct Chat, Responses, Anthropic and Cloud Code streaming paths all use this same hook. Non-streaming responses leave TTFT unset instead of misreporting total latency as first-token latency.
- **Effective payload preview**: authenticated `POST /api/payload-preview` accepts a direct chat/completions JSON object, or a wrapper `{ "protocol":"responses"|"anthropic"|"chat_completions", "model":"provider/model", "payload": {...} }`. Wrapper form runs the corresponding pure protocol adapter first (using cached vision proof only for image handling), then model options and provider normalization. It returns `original` (post-adapter, pre-policy) versus `effective` values for model, reasoning_effort, chat_template_kwargs, sampling, tool_choice and limits. It sends no upstream request and echoes no messages/tools, only their counts.
- **Preview in Connect/CLI tab**: the same endpoint is available from an expandable "Inspect effective request fields / 檢視實際送出的請求欄位" panel. An empty editor seeds an editable Super VL sample with a zero-argument forced tool; results render as read-only JSON.
- **Deployment identity**: `/api/status` now includes `build.version`, `build.fork` (`okiedokie404/openvidia_lan`) and a fixed `build.features` capability list. `openvidia-rs --version` prints the same fork id next to the upstream-compatible semantic version, so a deployed Jetson binary can be distinguished without changing release/package version checks.
- **Opt-in session pinning**: `x-openvidia-session` keeps an automatic alias on the first chosen model for a two-hour sliding TTL. Pins are per session + requested alias + agent, bounded to 1,024 entries, and evicted when the pinned model's circuit opens. Explicit model ids and explicit route headers are unchanged.
- **Latency is soft, hard faults still count**: a first-byte timeout (`too_slow`/504) increments `slow_streak` and the rolling failure window but no longer increments `consecutive_failures`. One slow reply is visible as degraded; three hard failures still open the circuit immediately, while repeated slow outcomes can open it through the 50% rate rule (currently five consecutive slow samples with no successes). Any success resets both streaks.
- **Compaction tool-pair audit**: the existing `safe_cut` / `orphan_free` / `assemble` guards already keep assistant tool calls and their following tool results on the same side of a split, including parallel results. Tests now pin that behaviour explicitly. The summarizer prompt also asks to preserve completed and pending tool calls with their results.
- **CJK-aware token estimates**: the pure compaction estimator now weights ASCII at about four characters per token but every non-ASCII scalar at one token, rounding estimates up. Chinese context is no longer divided by four and compaction triggers before the provider window overflows. This is still a tokenizer-free conservative estimate, not an exact model count.

---

## Verification Status

- **Executed & Passed**:
  - `node --check rust/crates/ov-app/web/main.js`.
  - `node --test rust/crates/ov-app/web/dashboard.test.cjs` — **50/50 passed**, including stage/pause/cancel progress, evidence-only capability rendering, live-only speed metrics, soft degradation and the payload-preview UI.
- **Pending (Rust toolchain not installed on the Windows edit host)**. The Rust tests for pacing, scheduler slots, paused-job persistence, pool deferral and atomic batch reservation were added but not executed here:
  - Run on a machine with Rust 1.89+ (e.g. the target Linux host):
    ```bash
    cd rust
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets --locked --offline -- -D warnings
    cargo test --workspace --locked --offline
    ```
