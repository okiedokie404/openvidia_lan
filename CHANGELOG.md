# Changelog

All notable changes to OpenVidia will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **DSH Team-aware routing.** `x-openvidia-team: 1` makes automatic aliases give
  each DSH Agent Session its own two-hour sliding model lease. New concurrent
  sessions are assigned atomically to the least-leased usable candidate of
  their matched `instradamento.json` route, with a rotating tie-break, so a
  Lead and its subagents no longer all start on the route's first model. A
  session keeps its model across turns; an open circuit or `not-served` model
  loses its lease and the next turn rebalances. Explicit `provider/model`
  requests, `x-openvidia-route` and Fixed mode stay exact. OpenVidia reads DSH
  pi-ai's per-Session `prompt_cache_key`, removes that transport field before
  forwarding to NVIDIA in team mode, reports active leases in
  `GET /api/status.team`, and shows the count beside Auto routing in the
  dashboard. Setup and limits are documented in
  [docs/rust/DSH-TEAM-ROUTING.md](docs/rust/DSH-TEAM-ROUTING.md).

### Fixed

- The Auto-routing status now always shows the DSH team binding count when the
  upgraded backend is present, including zero, so an upgraded page can be
  distinguished from a stale browser bundle or a configuration that is not
  creating bindings. The English label reads `team sessions` and the
  Traditional Chinese label is `團隊綁定` instead of the misleading `團隊租約`.
  Embedded dashboard assets are served with `Cache-Control: no-store` so a
  browser cannot keep an old `main.js` after the binary is upgraded.

## [3.2.0] - 2026-12-26

Fork release based on OpenVidia LAN 3.1.0.

### Fixed

- `qwen/qwen4-35b-a3b` rejects OpenAI's `reasoning_effort` with a bare
  `Invalid request` 400; OpenCode 2.6.7 sends that field for any model it
  declares reasoning-capable, so every direct call to qwen4-35b failed even
  before rotation ran. `normalize_payload` now removes the field for the
  functions on the measured reject list (exactly this model, measured
  26 Dec: the field alone 400s, the same payload without it answers). Models
  without rejection evidence keep it. The strip runs on the final attempt, so
  direct calls and swap targets both survive.

- `nvidia/nemotron-3-ultra-550b-a55b` had no `fallback_to` in the shipped
  defaults, and no preset or validated model of its `frontier` class may be
  swapped to implicitly, so an account-scoped 404 on every key ended the
  request without a swap. The routing table (`instradamento.json`) is now a
  swap-candidate source after the presets — it is the list the user maintains
  of models that actually work — and a `not-served` (404) swap may downgrade
  to the best-ranked usable candidate as a last resort, because a model that
  does not exist for the account has no meaningful quality class. The swap is
  logged as `not served (404) → downgrade to <model>`; every other swap
  reason keeps the honest floor. No model id is hardcoded as a default
  fallback target anymore. When a 404 still ends without a swap, the log now
  names every candidate and why it was skipped (`unavailable`, `no vision
  proof`, `<class> < <floor>`, or the explicit list), so the dead end is
  diagnosable from the log alone.

- A swapped-to model that answers a 400-class rejection no longer ends the
  404 swap chain with an unexplained `Invalid request` to the client
  (measured live: the nemotron-ultra downgrade landed on qwen4-35b, which
  answered `400 Invalid request`). Within the same bounded hop budget the
  chain treats that candidate as dead, logs one line per hop naming the real
  outcome (`not served (404)` or `rejected the swapped payload (HTTP 400)`)
  and the chosen target, and hops on; the final rejection names how many
  hops were spent. A 400 from the originally requested model is still
  returned as-is.
- Root cause of that 400 found and fixed: the swap reused the payload after
  the handler had applied the first model's options, so nemotron-ultra's
  shipped `extra_payload` (`chat_template_kwargs`, `temperature: 1.0`,
  `top_p: 0.95`) rode along into a model that rejects those fields. A swap
  now resets the payload to its pre-apply snapshot, keeps only the message
  list (compaction) and `stream_options` (usage injection), and lets the
  target's own options apply fresh. Client-set fields survive: `apply` only
  ever fills missing keys, so the snapshot carries them exactly.

- An account-scoped NVIDIA NIM 404 (`Function '<id>': Not found for
  account '<hash>'`) stopped key rotation on the first key, failed the request
  and marked the model as not served even though another key's account may
  serve the same function. The rotation phase now skips an account-scoped 404
  key for the rest of that phase without marking the key faulty or scoring the
  model, tries the remaining keys, and ends `NotServed` only when every eligible
  key declined. A 404 never opens the model circuit; the model is excluded from
  route selection, session pins, active-model repair and swap targets for 120
  seconds while a real answer clears the exclusion immediately.

- The 404 (`not-served`) swap is now bounded multi-hop inside the same request:
  each hop excludes every model already tried and keeps the originally requested
  model as the class floor instead of resetting it to an intermediate target. It
  also runs for streaming `/v1/messages` and `/v1/responses` requests before any
  upstream model output reaches the client, where the earlier
  `provider_fallback: false` gate left the 404 unswapped.

- A rejection that NVIDIA NIM delivered in-band after HTTP 200 was mistaken
  for a successful stream: the proxy returned 200, logged nothing, counted the
  attempt as healthy and the agent only showed "invalid request". An SSE error
  frame (`data: {"error": ...}` or `event: error`) before any batch reached the
  caller is now classified like the HTTP status it stands for (400/404/429/
  502), logged (`request rejected by <model>: <detail>`) and treated as an
  upstream failure. A later error frame is logged as `stream error from
  <model>: <detail>` and marks the traffic sample as `upstream_error`.

- A rejection from a model reached through a swap now gets one more
  equal-or-stronger candidate (excluding both models already tried, reason
  `rejection`), because the original request was never rejected. The native
  `reasoning_effort` injected by the first model's options (Step, GLM, ...) is
  dropped when the swap target uses the generic template, so a field the
  first model understands cannot make the target refuse the payload.

- A 404 dead end after a model swap was silent: when the swapped-to model is
  not served either, or no equal-or-stronger candidate exists, the 404
  reached the agent as "invalid request" with nothing in the dashboard log
  between the swap line and the end. The terminal failure is now logged
  (`not served (404) without a swap: <why>` / `swap target <model> not
  served (404) as well; no further hop`).

- A 400/422 rejection that reached the agent after a model swap was invisible
  in the dashboard log, so "invalid request" could not be attributed to a
  field the swapped-to model disliked. The rejection body is now logged
  (`request rejected by <model>: <detail>`), alongside the swap line.

- The vision check mislabeled vision-capable models. The probe payload sent
  `chat_template_kwargs` together with the image (several VL chat templates
  reject that combination) over a 1x1 pixel image (some processors refuse
  too-small images), and the provider's refusal was discarded, so a model that
  actually accepts images read as text-only. The check now sends the plain
  image payload first, retries once with the template arguments, uses a real
  32x32 image, and records the refusal body: `vision_detail` in
  `model-proof.json`, logged as `vision check refused: <model>: <detail>`.

- An image request whose only vision-proven candidates are of a lower class no
  longer fails with a guaranteed 504. The equal-or-stronger floor now applies
  only inside the vision-proven set: no text model can serve an image, so when
  no stronger VL model exists the proxy swaps to the best-ranked proven one,
  and an unknown class of the requested model drops the floor instead of
  disabling the swap. When a swap is skipped, the dashboard log names the
  reason (fallback off, no vision proof, no stronger class, no usable key
  pool).

- A leftover per-model `fallback` entry silently vetoed the global toggle:
  `fallback_allowed` gives per-model settings precedence, and the old UI had
  written per-model `fallback` values that no interface could clear. Setting
  the global toggle now removes every per-model `fallback` override (keeping
  `fallback_to` and effort settings) and logs how many were dropped.

- The fallback toggle was only visible inside the fixed-model panel, so auto  mode had no way to enable swaps at all: image and timeout swaps stayed off
  and requests stuck with a failing or hanging model until 504. The toggle now
  sits in the status cell in both selection modes and applies immediately,
  writing the global `fallback` default (per-model entries still win); the
  fixed panel no longer duplicates the strategy.

- An image request no longer sticks to a model that answers with timeouts. A
  read timeout (no first byte before the deadline) now swaps the request once to
  an equal-or-stronger fallback, the same way a queue deadline already did —
  nothing reached the client, so nothing is replayed. All swap triggers
  (circuit, queue, timeout, 404) now refuse a target without a fresh vision
  proof when the request carries image content, so a hanging vision model
  degrades to an honest 503/504 instead of silently handing the image to a
  text-only model.

- Two more swap gaps closed in the same pass: the 404 swap now also covers a
  streaming chat request (nothing is written before the upstream opens; only
  the protocol shims pre-write events, and they disable replay for streaming
  themselves), and a text-only model that answers an image with a 400/422
  naming the image gets one vision-guarded swap instead of returning the
  refusal — a rejection about the request itself (a context window, bad tools)
  still returns as is.

### Added

- A rejection now names its payload shape: next to the `request rejected by <model>: <detail>` line, the dashboard log records the top-level field names of the payload that reached the model (never values), so a bare `Invalid request` 400 can be attributed to the offending field instead of guessing. Direct calls and swap targets both log it.

- Week-scale measured-speed history. Every completed request is folded into a
  content-free daily rollup (`traffic-daily.jsonl`, 30 days) of per-model
  requests, reliability, wall time, completion and reasoning tokens and a TTFT
  histogram; the raw log keeps about 8 MB in seven rotated generations. The
  dashboard Daily stats panel and `GET /ops/traffic` gain `history.today` and
  `history.week` windows with end-to-end tokens/s as the benchmark. The rollup
  feeds the dashboard only and does not reorder routes.

- The dashboard CLI Setup panel has a snippet model toggle: the `openvidia`
  alias (default, model choice stays centralized in OpenVidia) or the active
  model (the previous per-model snippets, pinned for clients that cannot use
  the alias). The choice is remembered in `localStorage` and localized in
  English and Chinese.

- `scripts/get.sh`: one command installs the released Linux x86_64 build (`curl -fsSL <raw URL> | sh`, add `| sh -s -- --service` for the user service). It downloads the latest release, checks the `.sha256` file, unpacks the tarball and runs its `install.sh`; nothing is installed when the checksum differs. `scripts/get.test.sh` tests it against a fake release and runs in the Shellcheck job. The README and the site show the command.

### Changed

- The daily panel is renamed **Daily stats** (每日統計) and leads with the
  traffic history from the 30-day rollup: today and 7-day requests, end-to-end
  tok/s, TTFT percentiles in the tooltip and a reliability badge, ordered by
  7-day volume. Nightly Team bench quality rows follow for models without
  traffic. The Model health panel keeps per-request counters without the
  duplicated history lines.

- The CLI Setup snippets default to the `openvidia` alias instead of the active
  model, matching what `openvidia-rs setup` writes into opencode and Jcode.

- On the site, a jump to a section no longer counts the header offset twice: it landed exactly on the 20% line the contents rail uses, so the rail could mark the previous section.

- Pull request checks moved from the self-hosted GitHub workflow to CircleCI (`.circleci/config.yml`): Rust formatting, Clippy,
  tests and unused dependencies, the dashboard and plugin tests, the Windows package, the site build with its browser checks
  and Shellcheck. `.github/workflows/ci.yml` is removed. The site publish and the release stay on GitHub workflows.

### Added

- `scripts/check-versions.mjs` compares the version in `rust/Cargo.toml` with
  `site/package.json` and the page fallback, and the Site build job runs it, so
  the published install snippet cannot drift from the binary again.
- The Site build job runs `npm run check`, the browser checks in
  `site/README.md`, on the export it just built.

### Fixed

- `openvidia-rs setup` prints its run hints with the installed binary name
  (`openvidia-rs run <cli>`), not the retired `openvidia` name.

- The shipped systemd unit no longer sets `OPENVIDIA_HTTP2=0`. That line came
  from the Python front end and contradicted the documented default; the Rust
  client negotiates HTTP/2 with ALPN and falls back to HTTP/1.1 when the
  upstream or a proxy refuses, so nothing needs to disable it.

### Changed

- The public page names the Windows zip next to the Linux tarball, with the
  download name, `install.ps1` and the `%APPDATA%\openvidia` configuration
  directory.
- The README documents every environment variable the binary reads, the files
  in the configuration and data directories, and the Antigravity adapter row in
  the API table.
- The `wayfinder` tracker for the Python graph engine moved from `docs/` to
  `docs/archive/python/`, and the finished Rust improvement loop moved to
  `docs/archive/rust/loop/`: both describe work that is not in `main`.

## [3.1.0] - 2026-12-24

Fork release based on upstream OpenVidia 3.0.3 (okiedokie404/openvidia_lan).

### Added

- LAN/Tailscale listener mode, remote-token dashboard flow, English/Traditional Chinese controls and the updated model dashboard.
- Durable, deduplicated batch probe jobs with pause, resume, restart recovery and cancel; single checks can also be cancelled without recording evidence.
- Stage/call progress, shared 2.5-second probe-call pacing, pool-aware deferral, evidence-only capability panel and live-traffic-only E2E throughput.
- Opt-in session model pinning with x-openvidia-session, content-free traffic diagnostics (finish reason, reasoning tokens, tool calls, repetition ratios), /api/payload-preview and build identity in /api/status.

### Changed

- Super VL and the other native-effort models keep native reasoning_effort in Responses; Super VL preserves the hosted reasoning/sampling defaults and no longer inherits the generic nvidia thinking-off policy.
- Slow first bytes are tracked as a soft latency streak instead of hard consecutive failures; repeated slow outcomes can still trip the rate circuit.
- Traffic reliability excludes client disconnects, and E2E tokens/s uses completed requests with provider-reported usage.

### Fixed

- Forced zero-argument tool calls for Super VL are changed to tool_choice:auto per the NVIDIA NIM known-issue guidance.
- Compaction token estimates no longer undercount CJK by a factor of four, and parallel tool-result boundaries remain paired.
- Linux LAN quickstart clones the fork instead of upstream, and version metadata identifies this fork as 3.1.0.

## [3.0.3] - 2026-12-14

### Added
- `GET /ops/bench` returns the daily quality bench (real coding tasks) merged
  per served model with the daily ranking, plus the age of each file. The
  dashboard has a **Daily bench** cell that marks a result older than 24 hours as
  stale, next to the existing live traffic health.
- `plugins/team/bin/bench-daily.mjs` and the `openvidia-bench` systemd units run
  the Team bench every morning on the models the proxy actually served, so the
  Team Bench tab and the dashboard show a fresh quality score instead of a
  months-old file.
- Traffic measurements on completed client requests, saved in
  `<data_dir>/traffic.jsonl` with the requested and served model, TTFT, total
  duration, completion tokens, outcome and status. `GET /ops/traffic` reports
  per-model samples, reliability, TTFT p50/p95, total p50 and tokens/s; the
  dashboard model-health panel shows p95 TTFT and tokens/s from the same store.
  No prompts, response text, headers or keys are recorded.
- Chat streams request the final `stream_options.include_usage` chunk when the
  client has not chosen, so completion tokens and tokens/s are measured on real
  streaming traffic. An explicit client value is never overwritten.
- Claude Code and Codex plugin marketplace at the repo root
  (`.claude-plugin/marketplace.json`): `openvidia-team` for the Team plugin and the new
  `openvidia-usage` skill plugin, which teaches any coding agent the endpoint, model
  choice per job, provider spread and what to do on a 429 or a quota end.
- `scripts/check-skills.mjs` checks the Agent Skills frontmatter of every `SKILL.md` under
  `plugins/` and every source in the marketplace index, with tests in
  `scripts/check-skills.test.mjs`. `plugins/NVIDIA-SKILLS.md` explains how to use NVIDIA's
  official skills next to OpenVidia.
- `plugins/` folder. First plugin: Team for Antigravity (swarm rules, skill, four
  agents and a side panel with Bench, Providers and Brain tabs added to the native
  swarm panel at runtime). Install with `plugins/install-antigravity.sh`.
- Antigravity desktop support. `openvidia-rs run antigravity` starts the app
  against the proxy (`CLOUD_CODE_URL`). The `/v1internal` Cloud Code adapter
  answers generation with NVIDIA models and with Claude (Anthropic API key in
  `anthropic_key`); everything else (sign-in, plan, plugins, model list) comes
  from Google and our models are merged in. Sub-agents asking for Google models
  are answered by `OPENVIDIA_CLOUDCODE_FALLBACK` (default `openvidia`).
- `cloudcode_model` file in the config directory: model used for the
  `openvidia` alias inside Antigravity.
- `OPENVIDIA_CLOUDCODE_DUMP` saves request bodies and error messages for
  diagnosis (headers and tokens are never written).
- The public site is a product page: one route, verified in a real browser,
  with the live dashboard screenshots and the install, routing, rotation,
  fallback, dashboard, API and rollback sections. The Pages workflow publishes
  the export to the `pages` branch.
- The release workflow builds the Windows zip with MinGW-w64 and attaches it
  next to the Linux tarball, with provenance attestations for both files, so a
  tag produces a complete release without a manual upload.
- The Pages workflow reads the binary version from `rust/Cargo.toml` at build
  time, so the install snippet on the public site cannot drift from the release.
- `scripts/check-skills.mjs` reads the marketplace sources and fails when a
  plugin ships a root manifest and the Claude Code manifest disagrees or is
  missing, naming the fields that differ.

### Changed
- Team Bench: a Quality column from the daily bench or ranking, one row per
  served model (`openvidia/` prefix removed to meet live traffic), and the cache
  is read from `~/.cache/teamswarm` when `~/.cache/squadra` does not exist.
  Models from other providers in the shared cache are not shown.
- `/ops/traffic` rows now carry a `recent` window with the last 20 samples. The
  Team Bench tab prefers it once the routing minimum is met, and no longer
  reports a missing bench cache as an error, so a model change shows up within a
  few requests instead of waiting for the 256-sample history to roll over.
- Inkling 2 Small now turns reasoning off through its native
  `reasoning_effort: none`; the chat-template toggle does nothing on this model.
  Median total time on a two-sentence question fell from 15.6 s to 3.4 s and the
  generated tokens from 273 to 90, with a complete answer. MiniMax M3.1 and Step
  5 Preview already answered in about 2 s at the median and are unchanged by
  default; an explicit effort now reaches them in the levels they document.
- GLM-5.3 Flash now sends its native `reasoning_effort: low` by default. Its
  template ignores `enable_thinking` and otherwise falls back to maximum
  reasoning, which inflated long answers; the first byte remains bound by
  NVIDIA's upstream queue. A client value still wins.
- Thinking and reasoning effort now follow the model the proxy actually serves: an
  explicit per-model entry wins, then the shipped policy (Kimi native `max`,
  `nvidia/*` and `poolside/*` thinking off), then the global value for models
  without a policy. An alias routed elsewhere gets that model's settings, and the
  dashboard shows the resolved value for the active model.
- Team for Antigravity: the Bench tab now merges OpenVidia's live traffic
  (`/ops/traffic`: samples, reliability, p95 TTFT, tokens/s) over the cached
  bench files, so it shows the models the proxy actually serves and how fast.
- Client aliases (`openvidia`, `claude-*`, `gpt-*`, empty model) are routed by the
  request content: classification, extraction and short answers go to Nemotron
  Lightning or Super VL, ordinary code to Inkling, hard work to Step 5 with Kimi
  K3.1 as the second choice. An explicit `provider/model` and `x-openvidia-route`
  are never rewritten. Thinking stays off for ordinary routed traffic, and
  compaction uses Lightning.
- Within a route, models with a fresh proof and at least five recent samples are
  ordered by reliability, then median TTFT, so faster equivalent models win
  automatically. The route file lists the candidates; traffic can reorder them,
  never add a model outside the route.
- Kimi K3.1 Pro now defaults to its native `reasoning_effort: max`. Explicit `low`,
  `high` and `max` request values are preserved, including through the Responses
  adapter; `none`/`minimal` map to `low`, `medium` to `high`, and `xhigh` to `max`.
  The dashboard offers `max`, with `auto` restoring the model default. On other
  models `max` currently uses the same generic thinking payload as `high`.
- Claude in the Antigravity adapter now uses Anthropic's native `POST /v1/messages`
  instead of the OpenAI-compatibility endpoint, which has no prompt caching. Requests
  carry `cache_control` on the last system block, the last tool and the last block of
  the last user message (skipped for prompts under about 1500 characters), so each step
  of an agent reads the growing context from cache. Cache creation and read tokens are
  counted in the prompt usage and logged once per request. `OPENVIDIA_ANTHROPIC_BASE`
  overrides the API base for tests.
- The dashboard drops emoji glyphs, endless pulses and the background grid.
- Team ships one manifest instead of two that had drifted:
  `plugins/team/plugin.json` and `plugins/team/.claude-plugin/plugin.json`
  carry the same bytes, because Antigravity reads the root file and Claude Code
  reads the dot-directory one.

### Fixed
- A request body that is not a JSON object is refused locally with 400 instead of
  being forwarded without a `model`: the provider used to answer an opaque
  `400` under an empty model name, and the log said nothing about the cause.
- Every failed upstream attempt now logs the provider's own sentence next to the
  status, on one line and cut at 160 characters. On 13 December 34,000
  rejections were logged as a bare `HTTP 400`, so the cause could not be found
  afterwards.
- An empty `tools: []` list is dropped before forwarding, with `tool_choice` and
  `parallel_tool_calls`, because NVIDIA NIM refuses it with "tools array cannot
  be empty; omit the field entirely". An empty list means what an absent field
  means; the client no longer gets a 400 for it.
- A `404` from the provider now reaches the configured fallback. On 13 December
  `moonshotai/kimi-k3.1-pro` answered `404 page not found` to 15,994 requests in
  one hour while `stepfun-ai/step-5-preview`, its `fallback_to` target, was
  healthy, and the failover log recorded a single swap. A 404 says the provider
  does not serve the model, not that the request is wrong, so the phase tags it
  `NotServed` and `forward` swaps once and tries again. Without a configured
  fallback the client still receives the 404, never a silent swap.
- `traffic.jsonl` no longer loses a sample under concurrency. `TrafficStore`
  wrote `serde_json::to_writer` and the newline as two separate calls after
  releasing the lock, and two concurrent requests could interleave them: line
  1013 of the live file is a corrupt record, dropped on the next restart. The
  line is now built in memory and written with one `write_all`, inside a lock
  that also covers the rotation.
- Client disconnects no longer lower a model's reliability in route ordering.
  `nvidia/nemotron-3.5-super-vl-120b-a12b` had 0 HTTP errors and 66 dropped
  clients, and was demoted to 0.68 reliability. A client closing its connection
  says nothing about the model, so `ClientDisconnected` leaves both terms of the
  ratio, and a model left without usable samples counts as unmeasured.
- The 90 s probe deadline no longer cuts a model that already answered. Every
  first catch-all attempt of a known model was limited to 90 s while its profile
  allowed 180 s (kimi: `no first byte in 180s` 20 times, glm at 90 s 33 times).
  A model with a clean recent record now uses its profile timeout; one failure
  puts the short deadline back.
- The Daily bench cell and `GET /ops/bench`, like the Team Bench tab, list only
  the models OpenVidia serves. The shared teamswarm cache also holds models from
  other providers, and their scores appeared as if OpenVidia had benchmarked
  them. Each row also shows a short date and a `stale` badge after 24 hours.
- Tool schemas sent to providers that validate JSON Schema: upper-case types
  become lower-case and string limits become numbers.
- Models advertised to Antigravity carry a context window above the app's
  summarisation floor, so the agent no longer stops before calling the model.
- Every rejection line and traffic row names the client (`opencode`, `codex`,
  `claude`, `antigravity`, or the raw user agent), so a fault can be traced to
  the program that caused it.

## [3.0.2] - 2026-12-12

### Added
- Model logos: `GET /api/logos` and `GET /logos/<file>` serve the bundled model
  family logos, the dashboard draws them for every served model with the
  official name, the live ID, the Build date and the use cases, and the Team
  board sidecar draws the same pictures in its Providers tab.
- Antigravity list scope: `GET`/`POST /api/cloudcode-scope` plus a dashboard
  checkbox **Antigravity list: favorites only**. The choice is saved in
  `cloudcode_scope.json` and limits the Antigravity model list to the favorites
  it already had.
- A Windows package: `packaging/windows/` ships `install.ps1` (user install, no
  administrator rights), `README-WINDOWS.md`, `package.sh`, and the release
  attaches `openvidia-rs-3.0.2-x86_64-pc-windows-gnu.zip` with its checksum next
  to the Linux tarball.

### Fixed
- The Team board reads the logo catalog from the proxy instead of bundling its
  own copy, so a new family logo reaches the board without a plugin update.
- Two unused-variable warnings in the Windows-only branches (`exec_child` argv,
  `atomic_write` mode) so `x86_64-pc-windows-gnu` builds clean.

## [3.0.1] - 2026-12-09

### Added
- `OPENVIDIA_MAX_IN_FLIGHT` sets an optional cap on concurrent forwarded
  requests (off by default). When full the proxy answers `429` with
  `Retry-After: 5`; the slot is released when the reply ends or the client
  disconnects.
- `OPENVIDIA_LIVE_CATALOG_INTERVAL_HOURS` and
  `OPENVIDIA_LIVE_CATALOG_MAX_MODELS` tune the opt-in live-catalog cycle. A
  fully cooling or throttled key pool skips the cycle and logs it.
- One process per configuration directory is enforced by an exclusive
  `proxy.lock`; a second `foreground` exits with a clear error.

## [3.0.0] - 2026-12-09

The first Rust-only release. It replaces the Python `2.x` line, which remains
installable as the documented rollback for one release.

### Changed
- Dashboard metrics are measured instead of placeholder values: `/api/status` reports endpoint breaker health, `/api/stats` reports real rotations and the active key, and `/api/keys/stats` names the last served model per key.
- `main` is now Rust only. The Python package, its tests, packaging, CI jobs and release path were removed; the last Python tree is archived on branch `python` and tag `python-final` (`e36ec6d`). The dashboard bundle and catalog fixtures now live under `rust/crates/ov-app`.
- Fallback never moves a request to a weaker model. Models have a quality class (`small` < `fast` < `strong` < `frontier`, overridable with `model_classes`); the automatic target must be of the same class or higher, or come from an ordered per-model `fallback_to` list (default `moonshotai/kimi-k3.1-pro` -> `z-ai/glm-5.3-flash`). With no allowed target the proxy answers `503` with `Retry-After` and a clear message, on circuit-open, queue-deadline and failed rotation, for chat completions, Responses and Messages.
- A gateway `503` no longer puts the key on cooldown, and a queue deadline (`queue max_wait_ms limit reached`) no longer counts against the model circuit. Equally loaded keys are ranked by their record on the requested model, and summaries wait after an upstream timeout (changes made on 4 December and first committed here).
- `X-OpenVidia-Strict-Model: 1` is now honoured on every fallback path, including the Responses circuit check.

### Added
- Visible failover: `X-OpenVidia-Served-Model` and `X-OpenVidia-Failover: <from> -> <to>; motivo=<queue|circuit|rotation>` headers, the real model in the `model` field of Responses events, one line per swap in `failover.jsonl`, and a 24-hour failover count per model in the dashboard.

## [2.3.0] - 2026-11-20

### Fixed
- Prevent upstream hangs during tool loops on `mistralai/mistral-large-4-1t-a52b` by automatically omitting conflicting `tool_choice` on tool-result turns.
- Prevent agent socket drops during long Time-To-First-Token reasoning phases (e.g. `moonshotai/kimi-k3.1-pro`) via periodic SSE `: keepalive\n\n` comments and extended read timeouts.
- Treat HTTP 529 (*Service temporarily overloaded*) as transient cluster saturation: retry with brief backoff without penalizing keys with 30s cooldowns or opening circuit breakers.
- Eliminate HTTP 503 agent interruptions through multi-tier fallback: automatically route around circuit-open or failing models to user Starred presets or verified healthy models (e.g. `nvidia/nemotron-3-ultra-550b-a55b`).
- Prevent dashboard availability checks from crashing on null/reasoning-only responses; use the configured proxy path and a bounded deadline.
- Keep metadata probes from clearing inference cooldowns, including failures arriving during a probe.
- Reject malformed validation responses and prevent fallback models from receiving another model’s validation evidence.
- Preserve log occurrence times when replaying activity history, and distinguish metadata reachability from inference availability.
- Bound background compaction jobs, cancel owned jobs on shutdown, and consume late Python 3.14 task failures.
- Toggle dashboard visibility from the tray icon, add an explicit Hide action, and restore minimized windows correctly.
- Keep the catalog and healthy models reachable after a model-specific 504; retry configured endpoints when all are temporarily blacklisted.
- Authenticate dashboard setting changes and report rejected writes without false success.
- Replace hardcoded model recommendations with observed responses from the live catalog; expose stale selections and refresh failures.
- Reuse the managed proxy from the desktop and keep it running when the dashboard closes.
- Restart the serving process after bounded draining without racing the supervisor.
- Preserve incremental SSE and tool messages during explicitly configured Chat Completions provider failover.
- Bound gateway retry attempts and honor upstream Retry-After in adaptive rate limiting.
- Write configuration on platforms without Unix fchmod.

### Added
- Dynamic Model Profiles (`model_profiles.py`) with hierarchical matching for NVIDIA model families (`mistralai/*`, `moonshotai/*`, `minimaxai/*`, `nvidia/*`), per-model timeouts, and automatic payload normalization.
- Opt-in streaming/tool-result model validator with sanitized identity evidence, plus dated API and real OpenCode integration reports.
- Default Tested tools filter with expiring local streaming/tool evidence, authenticated Check tools action, and separately attested OpenCode badges.
- Recent model picker using official Build modification dates and exact inference API intersections; preserve the complete catalog under All.
- Headless base installation and optional desktop dependencies.
- Verified isolated release installation, atomic activation, rollback, and opt-in daily update checks.
- Independent health/readiness routes, isolated real-process lifecycle tests, and a resumeless duration-audited soak monitor.
- Daily live model tuning checks, dashboard behavior tests, Python 3.12/3.14 CI, and an explicit portable compatibility workflow.

## [2.2.0] - 2026-10-24

### Fixed
- **Desktop window on Linux desktops other than KDE** (Hyprland/Omarchy,
  GNOME, Sway): pywebview picked GTK while the tray is Qt, so no tray
  appeared, closing the window hid it for good, and on Omarchy GTK died with
  `Error 71 (Protocol error) dispatching to Wayland display`. The window now
  runs on the Qt backend on Linux
- **Arch package**: `python-uvicorn` does not exist on Arch (`uvicorn`), so
  pacman could not resolve the package; `python-h2` and `python-qtpy` added,
  `webkit2gtk` (AUR-only) and `gobject-introspection` dropped
- Deploy workflow pointed at `~/apps/openvidia`, which does not exist on the
  hub; it now updates `~/.local/share/openvidia`
- The Shellcheck CI job named a script that no longer exists and passed only
  because shellcheck was missing on the runner
- **Compaction summaries on a retired model.** `summary_model` defaulted to
  `meta/llama-3.1-8b-instruct`, which NVIDIA no longer serves: every
  compaction spent its attempts on 404s and fell back to trimming. The
  default is now empty (the user's selected model), a 404 stops key rotation
  at once, and a summary model that 404s is retried once on the user's model
- HTTP/2 to the upstream can be turned off with `OPENVIDIA_HTTP2=0` (#10)

### Added
- Upstream health badge, per-model health status and auto-refreshing model
  catalog in the dashboard
- `Model catalog` workflow: weekly, fails when a model id the code ships is
  no longer in `GET /v1/models`
- Issue forms for bugs, model presets and feature requests
- Release workflow publishes the wheel and sdist to PyPI through Trusted
  Publishing (`pipx install openvidia`)

### Changed
- Linux installs no longer pull PyGObject and pycairo (unused with Qt;
  PyGObject builds from source and broke pip installs without headers)
- The repository is English-only: remaining Italian comments, docs and two
  prompt strings sent to models translated
- CI runs on the `soliso-autcir-openvidia` runner; release actions are
  pinned to commit SHAs and the OIDC token that can publish to PyPI exists
  only in the PyPI job
- Per-model presets follow the October 2026 catalog: `deepseek-v4-pro` and
  `glm-5.2` (retired) removed, `deepseek-ai/deepseek-v4.1-flash` added with
  the sampling values from its model card
- Dashboard "Popular" filter lists the current free-tier chat models
- Repository URLs point to `autcir/openvidia`

## [2.1.0] - 2026-08-01

### Added
- **Thinking toggle** — `auto` / `on` / `off` next to the active model. A
  hybrid reasoning model emits nothing while it thinks, which is the
  difference between a 2s and a 160s first token. Per-model, stored
  server-side so every CLI picks it up. The flag's *name* lives in
  `model_options.json`, not in code: a future model that wants
  `reasoning_effort` instead needs a config edit, not a release
- **Context windows are learned, not configured** — the proxy asks the
  provider once, caches the answer in `model_limits.json`, and also harvests
  it from any real overflow error. A model added by the provider tomorrow
  runs at full context with no configuration
- **Per-model health from live traffic** (`/api/model-health`) — success
  rate, median time to first token, gateway timeouts and 429s, measured from
  requests that were happening anyway. When a model degrades the Activity log
  names the cause and says it is the provider struggling, not your keys
- `model_budgets` guidance in the README: NVIDIA NIM does not advertise a
  context window, but an oversized request answers with the exact number
- `inline_deadline` — an upper bound on how long a client waits for
  compaction, independent of upstream latency
- `summary_model` — summarization runs on a separate, fast model so it never
  competes for keys with the stream the agent is saturating
- `compact_ratio` — compact below the trigger instead of onto it
- Regression tests for the rolling cache, the latency budget, and concurrent
  compaction of the same conversation (81 tests total)
- Declared dev dependencies, so a fresh clone runs `uv run pytest` directly
- Unit tests for proxy rotation, cooldown management, and compaction
- GitHub issue templates for bugs, features, enhancements, and questions
- CONTRIBUTING.md guide for new contributors
- SECURITY.md with vulnerability disclosure process
- Error logging improvements for better debugging
- **Graph Engine** — `openvidia.graph_engine`: a `Hub` with mailboxes, `run_agent`
  with `max_iterations` / `budget_tokens` / `timeout_s` caps, spawn-and-kill
  subagent tools with a depth bound, and `generate_and_verify` generator-verifier
  loops with explicit rubrics (`APPROVED` / `REJECTED`). 10 regression tests in
  `tests/test_graph_engine.py`
- **Per-key × per-model scoring** — `KeyModelHealth` learns a composite score
  (success rate + median time to first token) from live traffic; candidate
  selection now prefers the best key for the requested model
- **Adaptive RPM ceiling** — each key's sliding window learns the real ceiling
  from `Retry-After` headers on 429s and never spends the full 28 RPM budget
  against a tighter upstream limit
- **Multi-endpoint NVIDIA routing** — extra upstream endpoints via
  `endpoints.json` or `OPENVIDIA_UPSTREAM_ENDPOINTS`; 60s blacklist on ≥500
  errors, automatic recovery on success
- **Multi-node sync via Redis (opt-in)** — cooldowns, invalid keys, pool
  throttling and model circuit breakers shared across instances over pub/sub
  (`redis_config.json` / `OPENVIDIA_REDIS_URL`, extra `openvidia[redis]`)
- **Embedding cache** — in-memory cache for `/v1/embeddings` (TTL 300s, SHA-256
  keyed by model + input); hit/miss counters on `/ops/health`
- **Free-tier provider fallback** — when every NVIDIA key is exhausted, the
  catch-all fails over to OpenAI-compatible providers declared in
  `providers.json` (unresolved keys skip the provider silently)
- **Ops endpoints** — `/ops/keys` and `/ops/health`, protected by the
  control-plane token, exposing pool, models, endpoints, embedding cache and
  Redis state
- Jcode as a first-class CLI target (`openvidia setup` configures it)
- **Smart key rotation** — rotation ordered by in-flight cost, per-key RPM and
  consecutive failures, so concurrent traffic spreads across the pool instead
  of piling onto key[0]
- **Network-error circuit breaker** — three consecutive network errors stop
  rotation (503) instead of burning every key; 504 timeouts cool the key for
  30s without consuming the attempt budget

### Changed
- Compaction serves a cached summary plus every later message verbatim while
  it fits the budget, so the steady state costs zero upstream calls
- The verbatim tail is sized to fill the budget; `keep_recent` is now only a
  floor for the trim fallback
- A summarize slower than the deadline continues detached and lands in the
  cache for the next turn instead of blocking the request
- Concurrent requests on one conversation share a single summarize
- Version bumped from 2.0.0 to 1.0.0 (first stable release)
- Test suite uses pytest with async support
- Key selection is model-aware: candidates are ordered by a per-key × per-model
  score learned from live traffic (see Added)
- The test suite ships 297 regression tests (proxy, shims, compaction, graph
  engine, delivery features)

### Removed
- **The pinned default model.** `DEFAULT_MODEL = "deepseek-ai/deepseek-v4-pro"`
  was the last hardcoded model name in the codebase — a liability the day the
  provider retires it, and a silent override of what you selected. The model
  is now resolved live: active selection → first starred preset → an error
  saying none is selected
- **Preset-based model fallback.** A request for a model that failed on every
  key was silently retried on the next starred model, so output could come
  from a model you did not choose without the response saying so. The selected
  model is now the only model a request runs on; when it fails you get a 503
  naming it. ★ Starred presets remain a quick-switch shortlist.

### Fixed
- **Closing the desktop window killed the proxy.** The window's `closed` event
  stopped the proxy even with a tray icon present, so every dashboard control
  went dead at once — Start, Stop and the model switch all POST to an API that
  was no longer answering. With a tray, the window is a view onto a background
  service: closing it hides the view
- **The Codex and Claude Code paths never joined the key load balancer.** Only
  the catch-all claimed a key before sending, so concurrent requests through
  the shims scored the whole pool at zero, tie-broke on index, and piled onto
  key[0] — a 26-key pool with 713 RPM of headroom producing 429s while 25 keys
  idled
- **502/503/504 no longer cool a key down.** A gateway timeout is the provider
  giving up on a slow model; every key hits the same wall, and charging it to
  the key that carried the request empties the pool one timeout at a time
- **The installer reported failure on a successful install.** It slept 3
  seconds and probed once, while startup pre-warms every key and takes tens of
  seconds. It now polls until healthy, gives up if the launcher dies, and
  exits non-zero with the command to see the error. It also no longer `pkill`s
  by pattern — the app frees its own port
- **A slow model took the whole key pool down with it.** The 30s upstream read
  timeout is the wait for the *first byte*, and a reasoning model emits nothing
  while it thinks (measured: `z-ai/glm-5.2` at 117-162s to first token, at any
  prompt size, while `deepseek-v4-flash` answered in 2.1s on the same keys in
  the same minute). Every request to such a model timed out on every key, and
  each timeout put a healthy key on cooldown. Timeouts now default to 240s,
  live in `timeouts.json`, and a read timeout no longer blames the key
- SSE keepalive comments during the wait, so a thinking model is
  distinguishable from a dead connection
- **Compaction re-summarized the whole history every turn.** The rolling cache
  could never hit: the conversation key included the message count (new key
  each turn) and the stored fingerprint was compared against a longer prefix
  than it covered. Summaries blew the timeout and every request silently fell
  back to trimming
- **Restarts failed silently.** `SIGTERM` alone does not stop uvicorn while a
  client holds an SSE stream open; the launcher waited 3s and started anyway,
  leaving the previous build answering every request on the port. It now
  escalates to `SIGKILL`, verifies the port is free, and refuses to start
  otherwise
- The desktop launcher waits for the proxy to answer instead of `sleep(3)`,
  and reports the exit code when the server dies during startup
- Tray "Quit" now actually stops a proxy with active streams
- `_trim()` is O(n) instead of O(n²) on its safety loops
- `.gitignore` was wrapped in Markdown fences; build artifacts (`dist/`,
  `*.egg-info/`) are no longer tracked
- Cooldown key handling in candidate selection
- Token estimation edge cases in compaction

---

## [1.0.0] - 2025-01-XX

### Added
- **Multi-key proxy** with intelligent rotation across NVIDIA NIM API keys
- **Adaptive rate limiting** with per-key RPM tracking (28 RPM safe limit)
- **Automatic cooldown management** based on HTTP status codes:
  - 401/403: 1 hour (invalid keys)
  - 429: 3 minutes with jittered backoff (rate-limited)
  - 400/404: 2 minutes (bad requests)
  - 5xx: 30 seconds (server errors)
- **Auto-compaction** for conversation history to prevent context overflow
- **Health check system** with background probing of cooldown-expired keys
- **Weighted load balancing** - prefers least-loaded keys (in-flight + RPM)
- **Desktop dashboard** with real-time stats and key management
- **Web UI** accessible at `http://localhost:3940`
- **OpenAI-compatible API** shim for seamless integration with:
  - VS Code Copilot / Codex
  - Claude Code (via Anthropic Messages shim)
  - Any OpenAI SDK client
- **Cross-platform installation** script for Linux, macOS, and Windows
- **PyPI package** - installable via `pip install openvidia`
- **Configuration management** with JSON-based settings
- **SSE logging** for real-time dashboard updates
- **Key persistence** with atomic writes

### Changed
- httpx timeout configuration for bounded rotation attempts (max 5 attempts)
- Pool saturation detection (<20% live keys skips rotation)
- Adaptive RPM ceiling halving on 429 responses
- Graceful RPM rehabilitation (+4 RPM per successful window)

### Technical Details
- **Python 3.12+** required
- **FastAPI** for async HTTP server
- **httpx with HTTP/2** for connection reuse
- **Threading + asyncio locks** for thread-safe state management
- **Sliding window** RPM tracking (60-second window)
- **SHA-256 fingerprints** for conversation cache identity

### Architecture
```
openvidia/
├── proxy_app.py      # Main proxy logic, catch-all route, streaming
├── proxy_state.py    # Thread-safe shared state, cooldowns, RPM tracking
├── compaction.py     # Auto-summarization for long conversations
├── config.py         # Configuration management
├── key_factory.py    # Key validation and management
├── account_manager.py # Account/key provisioning helpers
├── server_manager.py # Server lifecycle management
├── webui.py          # Dashboard Web UI
├── responses_shim.py # OpenAI Responses API → chat/completions
└── anthropic_shim.py # Anthropic Messages API compatibility
```

---

## [0.x.x] - Pre-release

Initial development versions with core proxy functionality.
