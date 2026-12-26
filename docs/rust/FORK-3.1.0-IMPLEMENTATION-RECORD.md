# OpenVidia LAN Fork 3.1.0 — Consolidated Implementation Record

Status date: 2026-12-24

Repository: `okiedokie404/openvidia_lan`

Baseline: upstream OpenVidia `3.0.3` at commit `49242e8`.

This is the consolidated handoff record for the fork. It covers both the LAN/WebUI and initial probing work done by the previous model before this assistant took over, and the verification, correction and feature work done during this takeover.

The older [LAN-AND-WEBUI-CHANGES.md](LAN-AND-WEBUI-CHANGES.md) remains the detailed technical handoff for the original LAN/WebUI waves. This file is the authoritative end-to-end timeline and current-state inventory. Where an earlier statement was later corrected, the current behaviour recorded here wins.

---

## 1. Commit timeline and working-tree state

| Commit | Author/date | Scope |
|---|---|---|
| `49242e8` | upstream | Stable upstream `3.0.3` baseline |
| `078620e` | fork owner, 2026-12-24 14:07 +08:00 | Previous model: LAN/Tailscale access and WebUI redesign |
| `70c7359` | fork owner, 2026-12-24 14:59 +08:00 | Previous model: slow batch probes, six-hour scheduler, proofs and rankings |
| `527b2f9`, `6f675be` | fork owner, 2026-12-24 | Previous model: probe fixes |
| `cddd9e3` | fork owner, 2026-12-24 22:27 +08:00 | Previous model: WebUI error fixes |
| `b372b16` | fork owner, 2026-12-24 23:30 +08:00 | Large consolidation containing takeover edits up to that point |
| `24ab995` | fork owner, 2026-12-24 23:36 +08:00 | Compile fixes from first Jetson build: `json!` import and `Send` guard scope |
| `74d6ae4` | fork owner, 2026-12-24 23:59 +08:00 | More takeover work: preview, cancellation/selection refinements, diagnostics and tests |

At the time of this record, `HEAD` is `74d6ae4`. These post-`74d6ae4` changes are still uncommitted:

- fork version bump to `3.1.0` in Cargo/site metadata and `CHANGELOG.md`;
- attempt-level probe pacing in `ChatSender` plus proof TTFT correction;
- substantive-delta streaming TTFT in Chat, Responses, Anthropic and Cloud Code;
- matching handoff/routing documentation updates;
- this consolidated document.

---

## 2. Work present before this assistant took over

### 2.1 LAN / Tailscale access (`078620e`)

- Added `--lan` and `OPENVIDIA_LAN=1` (`1/true/yes/on`) in `ov-app/src/main.rs`.
- Default remains loopback-only. LAN mode binds `0.0.0.0:port` and best-effort `[::]:port` through `server::start_with_bind`.
- Added `build_with_lan` / `build_with_catalog_and_lan` and `Guard::with_lan(bool)`.
- LAN guard permits loopback, RFC1918 private IPv4, link-local, Tailscale CGNAT `100.64.0.0/10`, IPv6 ULA/link-local, single-label names, `.local` and `.ts.net` hosts/origins. `/api/*` and `/ops/*` still require the control token; `/v1/*` remains intentionally unauthenticated.
- This security boundary was later explicitly excluded by the user and was not redesigned during takeover.

### 2.2 First WebUI redesign (`078620e`)

- Added Models, Keys, Health & Logs, Connect / CLI view tabs.
- Added EN/Traditional Chinese toggle, token-entry modal using `sessionStorage`, batch multi-line key import, dynamic origin CLI examples and styles.
- Added original handoff `docs/rust/LAN-AND-WEBUI-CHANGES.md` and Chinese quickstart `docs/rust/LINUX-QUICKSTART-LAN.md`.

### 2.3 Initial batch probing and six-hour scheduler (`70c7359` and fixes)

- Added batch endpoint, six-hour automatic all-model probe scheduler, status/progress polling, extended proof retrieval, model rankings, auto toggle and English/Chinese strings.
- Added `ProbeStatus`, `AutoProbeConfig`, proof endpoints and scheduler spawn hooks.
- Initial pacing only slept four seconds between models; it did not bound the several calls inside one model. Corrected during takeover.
- Initial rankings had an arbitrary composite capability score. Removed during takeover.
- `527b2f9`, `6f675be` and `cddd9e3` were previous-model Rust/JS fixes before takeover.

---

## 3. Takeover work — final current behaviour

### 3.1 Probe scheduling, persistence and pacing

Files: `prober.rs`, `forward.rs`, `upstream.rs`, `app.rs`, `webui.rs`, `ov-probe/src/net.rs`.

- **Actual attempt pacing**: `ProbePacer` lives in `AppState` and is passed to `ChatSender` only for caller `openvidia prober`. Every real `sender.send` waits for a slot, including Key rotation and 529 retry. Spacing is 2.5s (`PROBE_REQUEST_INTERVAL`), about 24 probe attempts/minute average, below per-key 28 RPM. Normal client inference is outside this probe gate.
- **Proof TTFT under pacing**: `ProbePacer` records latest real attempt start; proof TTFT is measured from that point, excluding quota wait and earlier failed rotations. Each per-attempt network timeout starts after its pacing wait.
- **Traffic TTFT accuracy**: `Observation::on_stream_json` ignores role-only frames, empty strings and empty tool arrays. First non-empty content, reasoning_content/reasoning, refusal, tool_calls or function_call starts TTFT. Direct Chat, Responses, Anthropic and Cloud Code all use this hook. Non-streaming TTFT stays unset.
- **Atomic reservation / dedup**: `probe_batch` sets `running=true` before network awaits; concurrent batch gets 409. Model IDs are deduplicated. Scheduler reserves the same way.
- **Durable single worker**: source, totals, counters and remaining model IDs are atomically stored in `<config_dir>/probe_job.json` after each model. Restart resumes and retries the in-flight model; completed evidence is already saved.
- **Pause / resume**: `POST /api/probe/pause` accepts `{"paused":bool}`. Pausing stops before the next call; same job resumes; completed evidence stays; paused job survives restart.
- **Cancel**: `POST /api/probe/cancel` sets `cancel_requested` and clears paused wait. In-flight HTTP may finish but its report is discarded. Pending models are cleared, durable file removed, completed evidence stays. Single Check tools is also cancellable and returns 409 cancelled without writing evidence. Only batch/scheduled work is persisted/resumable.
- **Pool-aware deferral**: prober checks live/valid keys and account throttling. Cooling/throttled pool yields `waiting_pool` without evidence. No usable key pauses the job. `Failure.deferred` marks whole-pool/account failures inside `forward`; `probe_one` then records neither validation nor proof.
- **Scheduler**: worker ticks each second; due slots are 00:00/06:00/12:00/18:00 local. Busy/no-key slots skip. Completion moves next run to next boundary strictly after completion. `MissedTickBehavior::Skip` is used.
- **Timezone refresh**: browser sends numeric offset and IANA name on enable and via `POST /api/probe/timezone` when an open dashboard observes an offset change. Rust has no timezone database; without a dashboard it depends on last synced numeric offset.
- **Evidence serialization**: single checks, durable worker and `live_cycle` hold `probe_lock` across their evidence update.
- **Progress hook**: `ov_probe::net::Transport::stage` is optional. AppTransport reports reply/stream/tools/context/output/vision plus current call counter. Mock transports remain compatible.
- **Send-safety**: Rust mutex guards are scoped in inner blocks before awaits so spawned worker futures remain `Send`.

### 3.2 Model reasoning, sampling and tool-choice policy

Files: `model_options.rs`, `model_profiles.rs`, `ov-protocol/src/responses.rs`, `README.md`, `SMART-ROUTING.md`.

- **Super VL exception**: `nvidia/nemotron-3.5-super-vl-120b-a12b` no longer inherits generic `nvidia/*` thinking-off. Policy is `thinking=on, effort=auto`; with no explicit override OpenVidia sends neither conflicting template flag nor generic effort temperatures, leaving NVIDIA hosted high-reasoning and text sampling defaults (`temperature=1.0`, `top_p=0.95`) in force.
- **Native levels**: client/dashboard levels map to Super VL enum: none→none, minimal/low→low, medium/high/xhigh/max→high. Per-model thinking-off sends native `reasoning_effort:none`. Client values win.
- **All native models in Responses**: Kimi K3.1, GLM-5.3 Flash, Inkling, MiniMax M3.1, Step 5 Preview and Super VL preserve native `reasoning_effort` instead of first adding generic `enable_thinking`.
- **Client normalization with policy auto**: client native values normalize for all native models too: Step max→high, minimal→low; MiniMax none→low; xhigh→xhigh.
- **Forced zero-argument tool guard**: for Super VL, zero-argument tools forced by `required` or named function become `tool_choice:"auto"` per NVIDIA NIM/vLLM known issue. Tools declaring properties and other models are unchanged.
- **Responses adapter**: raw `reasoning.effort` goes native for models above and later normalizes through model_options; Responses no longer injects conflicting template toggle.
- **Compaction prompt**: summary prompt now explicitly preserves completed and pending tool calls/results.

### 3.3 Health, circuit and latency handling

Files: `pool.rs`, `forward.rs`, `traffic.rs`, `main.js`, tests.

- `slow_streak` is exposed by model health. First-byte timeout (`too_slow`/504) increments rolling failure window and slow streak, not hard `consecutive_failures`.
- Three hard failures still open circuit immediately. Repeated slow outcomes can still trip 50% rate rule (currently five slow samples with no successes). Success resets both streaks.
- UI shows few soft failures as degraded; fresh capability evidence stays in Tested tools until circuit opens. Midstream errors remain real upstream health failures and count toward breaker.
- Traffic reliability excludes `client_disconnected` from numerator/denominator, matching routing order.
- Throughput is provider-reported completion tokens from completed requests divided by full request wall time. Labelled E2E: includes queueing, prefill, reasoning and gaps; not decode-only tok/s. Failed attempts and SSE chunk counts excluded.
- UI speed ranking uses live traffic only; synthetic probes do not supply model tok/s. Proof keeps compatible end-to-end usage speed but UI never uses it as model speed.

### 3.4 Routing and session stickiness

Files: `route.rs`, `forward.rs`, `app.rs`, `SMART-ROUTING.md`.

- Added opt-in `x-openvidia-session` (1–128 chars: ASCII alphanumerics or `- _ . :`).
- Automatic aliases (`openvidia`, `claude-*`, `gpt-*`, empty) pin first chosen model under session + requested alias + agent for two-hour sliding TTL.
- Pins are in-memory, capped 1,024, refreshed on use, evicted if pinned model circuit opens. Explicit model and `x-openvidia-route` never pinned.
- Clients without header retain per-request routing. DSH currently does not send it; automatic fingerprinting and virtual `openvidia-coding` profiles were design discussions only, not implemented.

### 3.5 Traffic diagnostics and repetition signalling

Files: `traffic.rs`, `main.js`, `SMART-ROUTING.md`.

- Optional sample fields: `finish_reason`, `reasoning_tokens`, `tool_call_count`, `visible_repeat_ratio`, `reasoning_repeat_ratio`.
- `/ops/traffic` full/recent aggregates: reasoning tokens, tool-call responses, tool calls, length finishes, max visible/reasoning repeat ratio, high repetition responses (ratio >= 0.35).
- Repetition heuristic: exact repeated normalized 24-character shingles sampled every six characters after lowercasing/dropping whitespace. Text is transient in request memory only, first 32 KiB per visible/reasoning channel; never written to traffic.jsonl/API.
- Health UI shows non-fatal `repeat ×N` warning and tooltip counters.
- Known heuristic limits: uncalibrated threshold, misses loops only after first 32 KiB, paraphrased loops may score low. It is not a failure/circuit input.

### 3.6 Compaction and protocol

Files: `ov-protocol/src/compaction.rs`, `ov-app/src/compact.rs`, `ov-protocol/src/responses.rs`.

- Token estimate: ASCII about four chars/token; every non-ASCII scalar conservatively one token; rounds up. Prevents 4× CJK undercount. Still tokenizer-free heuristic.
- Audited existing `safe_cut` / `orphan_free` / `trim` / `assemble` pairing. Added explicit parallel tool-result boundary test.
- Summarizer prompt preserves completed/pending tool calls/results.
- Responses native reasoning and Super VL no-argument tool protection described above.

### 3.7 Effective payload preview

Files: `webui.rs`, `web/main.js`, `web/index.html`, `web/styles.css`, docs.

- Authenticated `POST /api/payload-preview`.
- Direct form: chat/completions-shaped JSON with explicit provider/model.
- Wrapper form: `{"protocol":"responses"|"anthropic"|"messages"|"chat_completions"|"chat","model":"provider/model","payload":{...}}`.
- Wrapper runs pure adapter (cached vision proof for image handling), then model_options and provider normalization.
- Returns original/post-adapter and effective values for model, reasoning_effort, chat_template_kwargs, temperature, top_p, tool_choice, parallel_tool_calls, token limits, stream, stop, seed, penalties; plus policy, changed flag, message/tool counts.
- No upstream request; messages/tool schemas counted only, never echoed. Does not run compaction, alias routing/fallback or live calls.
- Dashboard Connect/CLI has expandable inspect panel; empty editor seeds editable Super VL sample with zero-argument forced tool.

### 3.8 WebUI/assets added or corrected

- Probe selection checkboxes, selected/all batch actions.
- Progress shows stage, call number, source/model, pass/fail, pause/cancel state.
- Pause/Resume and Cancel controls; single check exposes Cancel only.
- Evidence-only capability panel replaced arbitrary composite ranking.
- Live-traffic-only speed panel labelled E2E.
- Repetition/loop diagnostics in Health & Logs.
- Payload preview panel with EN/Traditional Chinese strings/styles.
- Health UI shows slow_streak degraded separately from hard failure count.
- Frontend tests grew to 50, including preview UI and soft-degradation.

### 3.9 Version, deployment identity and documentation

- Working tree bumps Cargo workspace/local lock crates to `3.1.0`; site package/lock/page fallback match.
- `CHANGELOG.md` has fork `[3.1.0] - 2026-12-24` entry.
- `/api/status.build` carries version, fork id `okiedokie404/openvidia_lan` and fixed feature list.
- `openvidia-rs --version` prints version and fork id.
- Linux LAN quickstart clones `https://github.com/okiedokie404/openvidia_lan.git`, uses `openvidia_lan` directories including update command.
- Root README has a prominent fork/version notice and documentation index; its source-build clone command, site download/source snippets and site navigation links point to the fork repository. Upstream release-download warnings remain until fork artifacts are published.
- README policy table, SMART-ROUTING and old handoff updated.

---

## 4. Runtime contracts added/changed

### 4.1 HTTP endpoints

| Endpoint | Purpose |
|---|---|
| `POST /api/probe/batch` | Atomically reserve/deduplicate durable manual batch |
| `GET /api/probe/status` | Progress, pause/cancel, stage/call, schedule |
| `POST /api/probe/pause` | Pause/resume durable job |
| `POST /api/probe/cancel` | Cancel durable or single check |
| `POST /api/probe/auto` | Enable/disable schedule; offset and tz name |
| `POST /api/probe/timezone` | Refresh offset/name from dashboard |
| `GET /api/model-proofs` | Fresh extended proof sidecar |
| `POST /api/payload-preview` | Read-only effective request field preview |
| `GET /api/status` | Adds build version/fork/features |
| `GET /api/model-health` | Adds slow_streak; updated health semantics |
| `GET /ops/traffic` | Adds diagnostics and corrected reliability |

### 4.2 Local state files

| File | Change |
|---|---|
| `<config_dir>/probe_job.json` | New atomic durable batch remainder/counters |
| `<config_dir>/auto_probe.json` | Existing auto setting plus optional tz_name |
| Existing validation/proof stores | Serialized under probe_lock; TTL unchanged |
| Existing traffic store | Optional diagnostics; old rows deserialize via defaults |

### 4.3 Headers / aliases

- New request header: `x-openvidia-session`.
- Existing `x-openvidia-route`, `x-openvidia-agent` unchanged.
- Existing served-model/provider/failover response headers unchanged.
- Virtual auto profiles such as `openvidia-coding` were proposed only, not implemented.

---

## 5. Verification record

Executed locally on Windows edit host:

- `git diff --check` — passed.
- `node --check rust/crates/ov-app/web/main.js` — passed.
- `node --test rust/crates/ov-app/web/dashboard.test.cjs` — **50/50 passed**.
- `node scripts/check-versions.mjs` — passed for `3.1.0`.
- `node --test scripts/check-versions.test.mjs` — **5/5 passed**.

Rust:

- First Jetson build during takeover exposed two errors: missing `json!` import in `model_profiles.rs` and a `MutexGuard` retained in scope across an await in `prober.rs`. Both fixed.
- Rust tests added for pacing/persistence/pool deferral/cancel, Super VL/native Responses mapping, no-argument tool guard, slow/hard health, traffic diagnostics/TTFT, CJK estimate, routing pin, preview and tool pairing.
- Final successful `cargo build` after all later edits and `cargo fmt --check`, Clippy, full workspace tests are not confirmed here (no Rust toolchain on edit host).
- No live NVIDIA API A/B was run for Super VL reasoning levels after policy correction.

---

## 6. Known gaps / intentionally deferred

1. No task-quality routing; routing does not learn task success.
2. DSH has no loop/no-progress/turn-limit guard and sends no session header.
3. Virtual profiles for OpenCode/Codex/Claude/DSH were designed only, not implemented.
4. Full seven-stage probes remain expensive though RPM is paced; graded cheap auto checks versus costly manual proofs deferred.
5. Exact tokenizer accounting absent; CJK estimate conservative only.
6. Repetition detector uncalibrated, first 32 KiB only, non-fatal.
7. No cross-request session/run correlation in traffic.
8. Normal inference remains outside probe pacer.
9. Background DST depends on last offset synced by open dashboard.
10. No fork release artifacts/tarballs/checksums/tag yet.
11. Post-`74d6ae4` 3.1.0 changes and this record are uncommitted.

---

## 7. File index for this fork's changes

Rust/core:

- `rust/crates/ov-app/src/{app,cloudcode_shim,compact,forward,guard,main,model_options,model_profiles,pool,prober,proxy,route,server,shims,traffic,upstream,webui}.rs`
- `rust/crates/ov-probe/src/net.rs`
- `rust/crates/ov-protocol/src/{compaction,responses}.rs`

Web:

- `rust/crates/ov-app/web/{index.html,main.js,styles.css,dashboard.test.cjs}`

Version/site:

- `rust/Cargo.toml`, `rust/Cargo.lock`
- `site/package.json`, `site/package-lock.json`, `site/app/page.tsx`
- `CHANGELOG.md`

Documentation:

- `README.md`
- `docs/rust/LINUX-QUICKSTART-LAN.md`
- `docs/rust/LAN-AND-WEBUI-CHANGES.md` (original previous-model handoff, later expanded)
- `docs/rust/SMART-ROUTING.md`
- `docs/rust/FORK-3.1.0-IMPLEMENTATION-RECORD.md` (this consolidated record)

---

## 8. Post-3.1.0 failover hardening — 2026-12-26

Commits `0079ce0` through `aaf820f`. Theme: the failover layer
(`swap.rs`) answered the 26 December measured incident, where
`nvidia/nemotron-3-ultra-550b-a55b` answered an account-scoped 404 on every
key and requests died without a swap. Full narrative per change in
`CHANGELOG.md` under `[Unreleased]`.

### 8.1 Account-scoped 404 rotation skip (`5a28c89`, `8240f9e`)

- `Function '<id>': Not found for account '<hash>'` is the key's account
  declining, not the model's verdict: the rotation phase skips that key for
  the rest of the phase without marking the key faulty or scoring the model,
  tries the remaining keys and ends `NotServed` only when every eligible key
  declined.
- A 404 never opens the model circuit; the model is excluded from route
  selection, session pins, active-model repair and swap targets for 120 s
  (`NOT_SERVED_TTL`); a real answer clears the exclusion immediately.

### 8.2 Bounded multi-hop 404 swap (`5a28c89`, `8240f9e`)

- The `not-served` swap is bounded multi-hop inside one request
  (`MAX_SWAP_HOPS = 4`): each hop excludes every model already tried and keeps
  the originally requested model as the class floor, instead of resetting it
  to an intermediate target.
- Runs for streaming `/v1/messages` and `/v1/responses` before any upstream
  model output reaches the client; the earlier `provider_fallback: false`
  gate left the 404 unswapped there.

### 8.3 Named dead ends and diagnostics (`163b511`, `8b3f46b`, `4055aef`)

- A 404 dead end is no longer silent: the log names the swap target not
  served either, or every candidate with the reason it was skipped
  (`unavailable`, `no vision proof`, `<class> < <floor>`, or the explicit
  `fallback_to` list). Deterministic rejections that reach the client are
  logged too.
- The temporary hardcoded `fallback_to` chain for nemotron-ultra added with
  `4055aef` was the stopgap for this incident and was removed again with
  `aaf820f`.

### 8.4 Vision-proof guard on every swap (`0079ce0`, `cd79b4f`)

- All swap reasons (circuit, queue, timeout, 404, rejection) refuse a target
  without a fresh vision proof when the request carries image content; an
  image request must never land on a text-only model sharing its class.
- Because no text model can serve such a request at all, when no
  equal-or-stronger model has a proof the vision path ends on the
  best-ranked vision-proven model instead of failing; the class floor applies
  only inside the vision-proven set. Text swaps keep the honest floor.
- The global fallback toggle clears stale per-model `off` overrides again
  (`cd79b4f`): one leftover `off` vetoed every swap.

### 8.4 Routing-table candidates and last-resort downgrade (`aaf820f`)

- Swap candidates come, in order, from explicit `fallback_to` lists, the
  dashboard presets, the routing table (`instradamento.json` — the list the
  user maintains of models that actually work), the preferred model and
  fresh validations. No model id is hardcoded as a default fallback target
  anymore.
- A `not-served` (404) swap may downgrade to the best-ranked usable candidate
  as a last resort — a model that does not exist for the account has no
  meaningful quality class. `pick_fallback*` take an `allow_downgrade` flag;
  only the 404 path passes `true`. The swap is logged as
  `not served (404) → downgrade to <model>` (`is_weaker` decides the verb);
  every other swap reason keeps the honest floor and answers `503`.
- The routing layer's equal-or-stronger repair keeps `allow_downgrade:
  false`: an automatic route choice must not become weaker in silence.

### 8.5 The qwen4 400 on a swap target (`aaf820f` follow-up, 26 Dec)

- Measured live after `aaf820f`: the nemotron-ultra downgrade landed on
  `qwen/qwen4-35b-a3b`, which answered `400 Invalid request`, and the chain
  ended there — the client held an unexplained 400 and the log showed the
  swap line followed by nothing.
- Display fix first: the next hop logged `qwen4 not served (404)` even
  though qwen4 had answered 400 — the verb was inherited from the chain's
  opening 404. Each hop now logs its own outcome: `not served (404)` or
  `rejected the swapped payload (HTTP 400)`, before the chosen target.
- Root cause: the swap reused the payload after the handler had applied the
  first model's options. nemotron-ultra's shipped `extra_payload`
  (`chat_template_kwargs {"enable_thinking": false}`, `temperature: 1.0`,
  `top_p: 0.95`) rode along into qwen4, which rejects such fields with
  `400 Invalid request`. `switch_model` now resets the payload to its
  pre-apply snapshot (`Request.options_base`, captured by the chat handler
  before `model_options::apply`), keeps the message list (compaction) and
  `stream_options` (usage injection), and lets the target's own options
  apply fresh. Client-set fields survive: `apply` only fills missing keys,
  so the snapshot carries them exactly. Paths without a snapshot (protocol
  shims, compaction continuations) keep the narrow `reasoning_effort` drop.
- Within the same `MAX_SWAP_HOPS` budget the chain treats the rejection as
  one more dead candidate and hops on; the final rejection log names how
  many hops were spent (`request rejected by <model> after N swap hop(s): ...`).
- A 400 from the originally requested model is still returned as-is: before
  any swap, a deterministic rejection is about the request, and the vision
  refusal swap covers the one model-caused case.

### 8.6 Tests

- Unit (`swap.rs`): routing entries are swap candidates with presets keeping
  priority; downgrade only with `allow_downgrade`; the best-ranked wins, not
  the first; unknown-class requests still never swap implicitly.
- Integration (`model_choice_and_swap.rs`): a 404 on nemotron-ultra
  downgrades through the routing table to a working model and answers 200
  with `motivo=not-served`, recorded in `failover.jsonl`; a 400 on the first
  swap target hops to the next candidate and still answers 200; the swapped
  payload reaches the target without the previous model's applied options
  (`chat_template_kwargs`, `temperature`, `top_p`, `reasoning_effort`).
- Rust checks were not executed on the Windows edit host (no toolchain);
  verification happens on the build host or in CI.
