# Auto routing and alias-first CLI setup — implementation record

Status date: 2026-12-25.

Scope: the auto-routing request classification, the alias-first client
snippets with their dashboard toggle, and the documentation sync. The code is
committed and verified on the live machine: proxy routing in `e5ec5ae`
("add auto mode", including the Rust tests `tests/dashboard_route_replay.rs`
and `tests/model_choice_and_swap.rs`), dashboard toggle and setup fix in
`78f52a6` ("Optimize UI design"). At record time only the doc sync
(`README.md`, `CHANGELOG.md`, `site/app/page.tsx`, this file) was still
uncommitted. This file is the detailed locator for those changes: it names
every file and function touched, the decision behind each choice, and where to
edit when the behaviour needs adjusting. The behavioural contract lives in
[SMART-ROUTING.md](SMART-ROUTING.md); this file explains how it got there.

---

## 1. Decision log

| Decision | Choice | Rationale |
|---|---|---|
| Route ordering | File order is the preference order; traffic **never** reorders it (rejected the reliability/TTFT reordering variant) | The user curates priority explicitly (e.g. GLM stays the app-development primary even when another model has a lower TTFT). Traffic data only excludes unhealthy models. |
| Fallback | Equal-or-stronger only (`small < fast < strong` classes); never a weaker model in silence; `503` + `Retry-After` when nothing qualifies | A silently weaker model breaks agent expectations worse than an honest 503. |
| Fixed mode | Served by `active_model` alone; no classification, no route file, no pin override; the background active-model repair never rewrites it | Fixed mode is an explicit user choice. |
| Agent calls | Any request carrying `tools` is classified `code`, even when the text contains extract/classify keywords | Agent calls need the everyday coding route regardless of prose. |
| CLI snippets | The `openvidia` alias is the default; the previous per-model snippets remain behind a toggle | Model choice stays centralized in OpenVidia; clients that cannot use the alias can still copy a pinned model id. |

## 2. Proxy: classification and route choice

All in `rust/crates/ov-app/src/route.rs`:

- `automatic_key` (line 99) — pure local classification, no network. Priority:
  vision (any image content, `request_has_image` line 91) → `tools` present ⇒
  `code` → extraction keywords → classification keywords → coding keywords →
  difficulty keywords ⇒ `reasoning` → quick keywords. No family matched ⇒
  `None` (request keeps the active model).
- Difficulty: hard when a difficulty keyword matches or the request is long
  (`LONG_REQUEST = 12_000` chars or > 12 messages, line 111). Code difficulty is
  `easy` only without `tools` and under `EASY_CODE_LIMIT = 1_500` chars,
  otherwise `medium` (line 321). Duration is `long`/`short` from the same
  length test. `max_tokens` never decides difficulty.
- `choose` (line 399) — the entry point per request: manual
  `x-openvidia-route` header wins; fixed mode short-circuits to the active
  model for aliases; session pins (2 h TTL, max 1024, lines 20–21) serve
  repeat `session + alias + agent` triples; then hot-reloads
  `~/.config/openvidia/instradamento.json` (`ROUTING_FILE`, declared in
  `app.rs` line 22) on every decision and selects.
- Route selection is `routing.rs` `parse` (line 66) and `Routing::select`
  (line 184): filter by `agente`, keep models with closed circuits in file
  order, then equal-or-stronger fallback, then `Selection::Unavailable` (503,
  `Retry-After: 15`).

**To change routing behaviour**: keywords live in `automatic_key`'s arrays;
thresholds in the two `const`s at the top of `route.rs`; retry in
`Rules.retry_after_s` (line 476); the candidate lists in the user's
`instradamento.json` (hot reloaded, no restart).

## 3. Active-model repair (auto mode only)

`rust/crates/ov-app/src/activemodel.rs`: `repair_once` (line 47) returns early
in fixed mode (line 50). In auto mode, a retired or circuit-open
`active_model` is replaced from presets then fresh passing validations and
written back to the `active_model` file. The watch loop runs every 60 s
(`WATCH_INTERVAL`, line 19).

## 4. Dashboard: alias-first CLI snippets with a toggle

- `rust/crates/ov-app/web/index.html` line 271 — the `cli-mode-row` segmented
  toggle (`data-cli-mode="alias"` first, `"model"` second) above the CLI tabs,
  with `data-i18n-title="cli_mode_tip"` explaining both modes.
- `rust/crates/ov-app/web/main.js` — `cliMode` (line 1323, restored from
  `localStorage` key `openvidia-cli-mode`), `renderCliMode` (line 1327),
  `setCliMode` (line 1333, persists and re-renders), button wiring (line 1341),
  and `renderUsage` now picks `const m = cliMode === 'model' && activeModel ?
  activeModel : 'openvidia'`. Init calls `renderCliMode()` next to
  `renderCliTabs()`.
- i18n keys `cli_mode_label`, `cli_mode_alias`, `cli_mode_model`,
  `cli_mode_tip` in both dictionaries (en at line 199, zh at line 271).
- `rust/crates/ov-app/web/styles.css` — `.cli-mode-row`, `.cli-mode-label`,
  `.cli-mode-btn.active` (mirrors the `.cli-tab.active` accent); touch targets
  are covered by the existing `.btn` rule.

**To change**: the localStorage key is in `setCliMode`; the alias fallback in
`renderUsage`; new snippet modes mean a new `data-cli-mode` button plus a case
in the `m` expression.

## 5. `openvidia-rs setup` output

`rust/crates/ov-app/src/setup.rs`: the run hints now print
`openvidia-rs run {name}` (line 371) instead of the retired `openvidia` name.
The written client configs were already alias-based and were not changed:
opencode gets `model`/`small_model` = `openvidia/openvidia`, Jcode gets
`default_model` = `openvidia`.

## 6. Client side (user machine, not the repo)

`~/.config/opencode/OPENCODE.json` (backed up to `OPENCODE.json.bak`) now
declares two models under the `openvidia` provider: the previous explicit
`z-ai/glm-5.3-flash` (kept as default) and the `openvidia` alias entry for the
auto-routing strategy. Switching is `/model` in opencode or editing `model`.

## 7. Tests

`rust/crates/ov-app/web/dashboard.test.cjs`:

- The test harness `classList.toggle` now honours the standard `force` argument
  (line 20); it previously ignored it, which broke any
  `toggle(cls, boolean)` usage.
- "CLI setup snippets always target the openvidia alias, not the active model"
  (line 730) — extended with static assertions that both `data-cli-mode`
  buttons ship, alias first.
- "CLI snippets toggle between the openvidia alias and the active model"
  (line 750) — default mode, `renderCliMode` highlighting, `setCliMode('model')`
  pinning snippets to the active model id, and switching back.

Run with `node --test rust/crates/ov-app/web/dashboard.test.cjs` (56 tests).
The proxy side shipped with its own Rust coverage in `e5ec5ae`
(`tests/dashboard_route_replay.rs`, `tests/model_choice_and_swap.rs`) and the
combination was verified on the live machine with real client traffic.

## 8. Documentation sync

- `README.md` — the Routing section was rewritten: it still described the
  rejected TTFT/reliability reordering and stale model examples; it now states
  hot-reloaded file-order preference, equal-or-stronger fallback and the 503
  contract. The dashboard table's CLI Setup row mentions the alias default and
  the toggle.
- `CHANGELOG.md` — under `[Unreleased]`: Added (snippet model toggle), Changed
  (snippets default to the alias, matching setup output), Fixed (run hints use
  the installed binary name).
- `site/app/page.tsx` line 43 — the contents-rail description of the CLI setup
  section matches the README row. No browser check asserts this string.
- Deliberately untouched: historical records (`CHANGELOG.md` released entries,
  `rust/research/setup-run-inventory.md`, `docs/collaudo-*`) stay as snapshots.

## 9. Addendum: image requests stuck on 504 (same day)

Report: an image-description request kept returning 504 and never switched
models. Diagnosis from code (the dev machine holds no proxy data dir):

- `nvidia/*` profiles carry a 45 s read deadline; a large image's prefill or a
  hung model hits it, the engine classifies the timeout (504, class None) and
  the rotation phase stopped on the first key. In-request swap only covered
  circuit-open, queue deadline and 404 - never the read timeout.
- The 504 is deliberately not an endpoint-breaker failure; it registered one
  `too_slow` tick per request, so entry failover needed three requests and the
  fallback option enabled (off by default).

Fix (in `forward.rs`, `swap.rs`, `route.rs`):

1. New in-request trigger: a read timeout with no first byte swaps the model
   once (reason `timeout`). Nothing reached the client, so nothing replays.
2. Vision guard: `pick_fallback_vision` filters presets and passing validations
   by `model-proof.json` `vision == true` when the request carries image
   content; wired into all swap sites and the routing fallback, so an image can
   never land on a text-only model. With no proven VL target the request fails
   honestly instead.
3. Tests: `vision_fallback_needs_a_vision_proof` (swap.rs). Docs: SMART-ROUTING
   "Failover inside one request", CHANGELOG Fixed.

## 10. Addendum: fallback scope and the daily stats panel (same day)

Two follow-ups after live testing still showed image requests stuck on 504:

- The fallback toggle lived only inside the fixed-model panel, so auto mode
  had no way to enable swaps; and the panel wrote the per-model scope of the
  active model, which routing rarely serves. `web/index.html` moves the
  `fallback-row` into the status cell in both modes; `web/main.js`
  `setFallback` posts `{fallback, global: true}` immediately (no Apply
  step); `webui.rs` `fallback_get`/`fallback_set` accept the `global`
  flag and write the global `model_options.json` default, which `swap.rs`
  `fallback_allowed` already honours for every model without its own
  per-model entry. The fixed panel no longer duplicates the strategy; the i18n
  keys `fixed_failure_*` were replaced by the neutral `fallback_*` set
  plus `fallback_on_toast` / `fallback_off_toast`. Commit `9f3a2ca`.

- The traffic history rows moved from the model health panel into the daily
  panel, renamed Daily stats (`sec_bench`). `renderBench(data, history)`
  renders `trafficStatRow` per model with today/7-day requests, end-to-end
  tok/s, TTFT tooltips and a reliability badge, ordered by 7-day volume, then
  bench quality rows for models without traffic; `pollBench` fetches
  `/ops/bench` and `/ops/traffic` in parallel. `renderHealth(list)`
  dropped the duplicated history block. The history test was rewritten against
  `pollBench` in `dashboard.test.cjs` (57 tests). Commit `8ed42ef`.

Operational note: after these commits the serving machine must run
`./install.sh --service`; the vision swap also needs a fresh (6 h)
`model-proof.json` entry with `vision: true` from a Check tools run on a
VL model.
## 11. Addendum: the vision swap was blocked by the class floor (2026-12-26)

Live image traffic still ended in repeated `upstream 504: model produced no
first byte`. The timeout swap fired only when `swap::fallback_allowed` was on
AND `pick_fallback_vision` returned a target; the target search reused
`get_fallback_model`, whose `let floor = rank(requested)?` returns `None` for
an unclassified model and whose `rank(m) >= floor` excludes a proven VL model
of a lower class. An image routed to a frontier model (for example any
`z-ai/glm-*`) could therefore never swap to a `*-super*` VL target even with
the toggle on: the equal-or-stronger rule, meant for text, guaranteed the 504.

Fix (`swap.rs`, `forward.rs`):

1. `pick_fallback_vision` no longer delegates to `get_fallback_model` for
   image requests. Order: explicit `fallback_to` as-is, equal-or-stronger
   within the vision-proven set (an unknown class drops the floor), then the
   best-ranked proven VL model - no text model can serve an image, so an
   empty vision set is still the only honest failure.
2. The timeout swap block in `forward.rs` logs why it skipped a swap
   (fallback off / no vision proof / no stronger class / no usable key pool),
   so the next occurrence is diagnosable from the dashboard log alone.
3. Test `vision_fallback_drops_the_class_floor_before_failing` (swap.rs).

Runtime checklist for the serving machine: rebuild and restart
(`./install.sh --service`), confirm `GET /api/fallback?global=1` (with the
control token) reports `fallback: "on"`, and keep a fresh Check tools run on
the VL model so `model-proof.json` carries `vision: true` within 6 h.

## 12. Addendum: a leftover per-model fallback vetoed the global toggle (2026-12-26)

After the fallback fix the dashboard log still read `read timeout without a
swap: fallback off` even though the user had clicked the global toggle on.
`fallback_allowed` gives `per_model.<requested>.fallback` precedence over the
global value, and the pre-e91321b fixed-model panel wrote per-model
`fallback` values that no current UI can clear: the toggle now writes
`global: true` only. A single stale `off` for the requested model therefore
disabled every swap site for it, while the dashboard showed the global
switch as on.

Fix:

1. `model_options::clear_per_model_fallback` removes every per-model
   `fallback` entry (keeping `fallback_to` and `reasoning_effort`, dropping
   entries left empty); `webui::fallback_set` runs it on every global write
   and logs `cleared N per-model fallback overrides`.
2. Test `clearing_the_global_fallback_drops_per_model_overrides_only`
   (model_options.rs).
3. SMART-ROUTING notes that per-model `fallback` still wins and that the
   global toggle clears leftovers.

Immediate relief on an unrebuilt machine: `POST /api/fallback` with
`{"fallback":"on","model":"<requested>"}` writes a per-model `on` that
outranks the stale `off`.
## 13. Addendum: the vision probe mislabeled VL models (2026-12-26)

Batch validation showed every other probe passing while `vision` came back
false for models known to accept images. Three probe defects, none of the
model's:

1. The payload carried `chat_template_kwargs` (`enable_thinking`) alongside
   the image; several VL chat templates reject that combination, so the
   refusal was about the payload, not the image.
2. The test image was a 1x1 pixel PNG; some vision processors refuse images
   that small.
3. A 400/415/422 body was discarded, so the dashboard could only say
   "vision: no" with no evidence of why.

Fix (ov-probe/src/net.rs, proof.rs; ov-app/src/prober.rs):

1. The check sends the plain image payload first and retries once with the
   template arguments before concluding `vision: false`.
2. The probe image is a real 32x32 PNG.
3. `Proof.vision_detail` stores the truncated refusal body; `probe_one` logs
   `vision check refused: <model>: <detail>` so the dashboard log carries the
   provider's own reason.

Test `vision_retries_without_template_arguments` covers the retry path.
## 14. Addendum: two non-image swap observations (2026-12-26)

1. `nvidia/nemotron-3-ultra-550b-a55b` returned 404 and the agent stopped.
   By design: the ultra model is the top quality class, no equal-or-stronger
   candidate exists, and downgrades are never automatic. To allow a
   downgrade for one model, set an explicit `fallback_to` list for it
   (explicit targets are honored as-is, without the class filter).
2. `stepfun-ai/step-5-preview` read-timeout-swapped to `qwen/qwen4-35b-a3b`
   (the `⇄` line), then qwen rejected the payload with a 4xx which was
   relayed as "invalid request". A deterministic rejection is not a swap
   trigger: it is presumed to be about the request, and model-shopping on
   400 would burn keys. But the refusal body was never logged, so the
   failure was undiagnosable from the dashboard.

Fix: forward.rs now logs `request rejected by <model>: <detail>` (body
truncated to 200 chars) whenever a deterministic rejection reaches the
client. Next occurrence shows which parameter the swapped-to model
refused.
## 15. Addendum: the silent 404 dead end (2026-12-26)

Retest of the non-image swap: `stepfun-ai/step-5-preview` read-timeout-
swapped to `qwen/qwen4-35b-a3b` (`⇄` line present), then the agent saw
"invalid request" and the dashboard log went silent. Reading forward.rs:
a NotServed (404) outcome from the swapped-to model takes the 404-swap
path; when no candidate is found it falls through to the final error and
the 404 reaches the client with no log line at all. OpenCode renders a
4xx as "invalid request".

Most likely chain on this deployment: stepfun (configured fallback
target) hangs past 90 s, qwen4-35b is in the candidate pool but not
served, the 404-swap finds no equal-or-stronger candidate, 404 to the
agent.

Fix: the terminal NotServed failure is now logged after the provider
fallback attempt (`not served (404) without a swap: <why>`, or `swap
target <model> not served (404) as well; no further hop` when the
post-swap model itself 404s). The candidate pool itself is the real
issue: models in presets/fallback lists must be re-probed; a 404 model
sitting in the pool wastes a hop on every chain.
## 16. Addendum: Qwen4 works; the "invalid request" was in-band (2026-12-26)

The 404 hypothesis was wrong: Qwen4 works when selected directly. The log
gave the real clue: after the timeout swap to qwen the dashboard showed only
the `catch-all: qwen/...` start line and no `key[n] HTTP 4xx` line. The
rotation engine logs an HTTP failure for every non-200 attempt, so the attempt
returned HTTP 200 and its first SSE event was read. The agent showed "invalid
request" because that first event was an in-band error payload
(`data: {"error": ...}`), which the proxy forwarded as a successful 200 stream,
logged nothing, counted as healthy, and OpenCode rendered as its own error.

Three fixes:

1. ov-app/src/upstream.rs: ChatStream checks every frame before any batch is
   handed to the caller; an error payload (`error` key non-null, or
   `event: error`) becomes StreamError::Provider(payload). ChatSender turns it
   into SendResult::Failure with a status derived from the payload
   (invalid_request -> 400, not_found -> 404, rate_limit -> 429, server_error
   -> 502, default 400), so the rotation taxonomy, logging and swap logic see
   it as the failure it is. In-band errors after output started are logged in
   proxy.rs as `stream error from <model>: <detail>` and fail the traffic
   sample.
2. forward.rs switch_model: the first model's options were applied by the
   handler and survived the swap. For a native-effort model (Step, GLM,
   MiniMax, Kimi, Inkling, Super VL) `apply_with` writes `reasoning_effort`;
   a generic-template target may refuse that field. The field is dropped when
   swapping to a target that does not declare native effort support, then the
   target's own options are applied. This is the most likely cause of Qwen4
   refusing the payload after Step timed out: the direct Qwen4 request never
   carried the field.
3. forward.rs deterministic branch: a deterministic rejection from a model
   reached by a swap gets one more equal-or-stronger candidate (excluding the
   original and current model, reason `rejection`, logged
   `⇄ <model> rejected the request → failover to <target>`), because the
   original request was never rejected. A rejection of the original model
   still never swaps.

Tests: upstream unit test for in-band payload/status/detail; integration tests
`an_in_band_sse_error_is_classified_and_logged` and
`a_rejection_after_a_swap_tries_the_next_candidate`. Not yet built locally
(no Rust toolchain on this machine); rebuild on the service host with
`./install.sh --service`.

Expected on the service machine when Qwen4 rejects after a Step timeout:
`key[0] HTTP 400: invalid request: ...`, `request rejected by
qwen/qwen4-35b-a3b: ...`, then either Qwen4 accepts after the reasoning_effort
cleanup or the next candidate answers with reason `rejection` in
`x-openvidia-failover`.

## 17. Addendum: account-scoped 404 and bounded 404 swap (2026-12-26)

The remaining live 404 was:

```
upstream 404: Function '8c5526a6-7ce6-4d65-b5d6-62c72144cf15': Not found for account 'SV2rVST_9wevV3XrdYAj-OE6H7XgFgiWVfbQPcGKavM'
```

The function id is `nvidia/nemotron-3-ultra-550b-a55b`. This is an
account-scoped NVIDIA NIM 404: the function is not enabled for that key's
account, so another key may serve it, and the model circuit must not treat it
as a model fault. Previous behaviour had four gaps:

1. `taxonomy::classify(404)` mapped every 404 to `NotServed`, and
   `engine::rotation_phase` stopped the phase immediately on a deterministic
   status. An account-scoped 404 therefore stopped on the first key, never
   tried the other keys, and reached the swap path as if the model itself were
   gone.
2. The 404 swap was gated on `req.provider_fallback`, which the streaming
   `/v1/messages`, `/v1/responses` and Cloud Code shims set to `false`. A
   streaming 404 never swapped even though no upstream output had reached the
   client.
3. The 404 swap did only one hop and used the current target as the next
   class floor, so a second not-served target either ended the request or
   lost the original model's level. Repeating a previously failed target was
   possible.
4. A 404 never opens the model circuit and was not remembered anywhere else,
   so route selection, session pins, active-model repair and `swap.rs`
   `PREFERRED` could select the same dead model again on the next request.

Fixes:

- `ov-rotation/src/taxonomy.rs`: added `is_account_not_found` (case-insensitive
  `not found for account`). `classify(404)` stays `NotServed` so 404s still
  never open a circuit or cool a key.
- `ov-rotation/src/engine.rs`: `rotation_phase` records account-scoped 404 keys
  in a phase-local skip set, logs `not served for this account; trying the next
  key`, and continues to the next eligible key without `mark_key_failed` or
  `record_model_result`. When every eligible key declines, the outcome remains
  `status = 404` / `class = NotServed` for the swap; subsequent passes skip the
  same keys.
- `ov-app/src/pool.rs`: added a 120-second `not_served` exclusion (cleared by
  any successful model result) and `is_model_unavailable = circuit open ||
  not served`. A 404 still never trips the circuit; route selection, session
  pins and every swap target picker use the broader unavailable check.
- `ov-app/src/forward.rs`: the `not-served` swap no longer checks
  `req.provider_fallback` (the later external-provider fallback keeps its own
  gate), runs up to `MAX_SWAP_HOPS = 4` hops inside the same request, excludes
  every model already tried and keeps the original `swap.requested` as the
  class floor. Every not-served model is marked in the pool. A deterministic
  rejection from a swapped-to target is logged and returned as before.
- `ov-app/src/route.rs`: `has_proof` uses the broader unavailable check so a
  recently not-served model is skipped in favour of the next proven route
  entry or equal-or-stronger fallback.
- `ov-app/src/activemodel.rs`: automatic-mode active-model repair treats a
  not-served model as unavailable. Fixed mode still never rewrites the active
  model behind the dashboard.

Tests added/updated:

- `taxonomy` unit test for account-scoped 404 recognition and non-scoring.
- `ov-rotation` engine tests: account-scoped 404 rotates to the next key
  without scoring or cooling; every key declining ends `NotServed`.
- `ov-app` pool test: not-served exclusion expires and is cleared by a
  successful answer without opening the circuit.
- Integration tests: streaming `/v1/messages` and `/v1/responses` 404 swap;
  account-scoped 404 rotates across keys; account-scoped 404 on every key
  swaps models; multi-hop 404 swap tries each configured target once and ends
  on the first healthy one; automatic routing skips a model just marked not
  served. The rejection-after-swap test now pins `fallback_to` explicitly so
  defaults cannot route it elsewhere.

Not built locally (no Rust toolchain on this machine). Rebuild on the service
host with `./install.sh --service`, then verify an account-scoped 404 log line
contains `not served for this account; trying the next key` and, when all keys
decline, `⇄ ... not served (404) → failover to ...` followed by
`x-openvidia-failover` with `motivo=not-served`.