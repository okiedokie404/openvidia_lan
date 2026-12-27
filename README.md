# OpenVidia

![Rust](https://img.shields.io/badge/Rust-1.89%2B-orange?logo=rust&logoColor=white)
![License: MIT](https://img.shields.io/badge/License-MIT-yellow)
![Stars](https://img.shields.io/github/stars/okiedokie404/openvidia_lan?style=social)
![Last Commit](https://img.shields.io/github/last-commit/okiedokie404/openvidia_lan)
![Fork version](https://img.shields.io/badge/version-3.2.0%20fork-blue)

**Multi-key proxy for NVIDIA NIM with bounded failover and a browser dashboard.**

<p align="center">
  <img src="rust/crates/ov-app/web/assets/dashboard.webp" alt="OpenVidia dashboard with pooled keys, model logos and the live activity log" width="800">
</p>

Pool multiple free-tier NVIDIA API keys behind one local endpoint. The proxy
rotates keys, tracks cooldowns and RPM, applies per-model timeouts, resolves
thinking and effort for the model that actually serves the request, routes client
aliases by content, normalizes provider payloads and serves its own dashboard. It
works with OpenCode, Codex CLI, Claude Code, the Antigravity desktop app and any
OpenAI-compatible client.

> **Fork notice — `okiedokie404/openvidia_lan`, version 3.2.0**
>
> This checkout is a feature fork of upstream OpenVidia 3.0.3. It adds the LAN/Tailscale access mode, redesigned English/Traditional Chinese dashboard, durable paced and resumable model probes, Super VL/native reasoning corrections, forced zero-argument tool protection, slow-vs-hard model health, session pinning, content-free loop diagnostics, CJK-aware compaction estimates and effective payload preview. DSH Team workers can share the `openvidia` alias while OpenVidia gives each Agent Session a stable lease and spreads concurrent sessions across the usable models in its route. The failover layer is hardened for real-world model death: account-scoped 404s no longer stop key rotation, swap candidates come from the routing table the user maintains, and a 404 may downgrade to the best usable model as a last resort. The release commands below that point at `autcir/openvidia` download upstream artifacts; until this fork publishes its own artifacts, build and install from this checkout (on Linux see the [LAN quickstart](docs/rust/LINUX-QUICKSTART-LAN.md)).
>
> **Fork documentation**
>
> - [Consolidated 3.2.0 implementation and handoff record](docs/rust/FORK-3.2.0-IMPLEMENTATION-RECORD.md) — the 3.2.0 failover hardening, reasoning-effort strip and diagnostics since 3.1.0, with verification status and open items.
> - [Consolidated 3.1.0 implementation and handoff record](docs/rust/FORK-3.1.0-IMPLEMENTATION-RECORD.md) — complete timeline, all previous-model and takeover changes, API/state contracts, verification and remaining gaps.
> - [Original LAN/WebUI handoff](docs/rust/LAN-AND-WEBUI-CHANGES.md) — detailed previous-model history, later expanded with takeover corrections.
> - [Linux LAN installation and service guide](docs/rust/LINUX-QUICKSTART-LAN.md)
> - [Smart routing, traffic diagnostics, session pinning and reasoning policy](docs/rust/SMART-ROUTING.md)
> - [DSH Team model routing setup](docs/rust/DSH-TEAM-ROUTING.md) — per-Agent Session leases, multi-model spread, exact DSH profile fields and verification
> - [Changelog](CHANGELOG.md)

`main` is the Rust implementation. There is no Python runtime and no PyO3 in
the workspace. The last Python tree is archived on the `python` branch and the
`python-final` tag.

The public page of the project is [openvidia.studiocentos.com](https://openvidia.studiocentos.com);
the static site lives in `site/`, and the Pages workflow publishes it to the
`pages` branch on every change under `site/`.

---

## Quick Start

### One command (Linux x86_64)

```bash
curl -fsSL https://raw.githubusercontent.com/autcir/openvidia/main/scripts/get.sh | sh
openvidia-rs setup
```

[`scripts/get.sh`](scripts/get.sh) downloads the tarball of the latest release (or `OPENVIDIA_VERSION`), checks it
against the release's `.sha256` file, unpacks it in a temporary folder and runs the `install.sh` inside it. Nothing
is installed when the checksum differs. It never uses root. Add `| sh -s -- --service` to also enable and restart
the systemd user service. `sh scripts/get.test.sh` tests it against a fake release.

### Release tarball

```bash
# latest published release
V=$(curl -s https://api.github.com/repos/autcir/openvidia/releases/latest \
  | sed -n 's/.*"tag_name": *"v\([^"]*\)".*/\1/p')
BASE=https://github.com/autcir/openvidia/releases/download/v$V
curl -LO $BASE/openvidia-rs-$V-x86_64-unknown-linux-gnu.tar.gz
curl -LO $BASE/openvidia-rs-$V-x86_64-unknown-linux-gnu.tar.gz.sha256
sha256sum -c openvidia-rs-$V-x86_64-unknown-linux-gnu.tar.gz.sha256
tar xzf openvidia-rs-$V-x86_64-unknown-linux-gnu.tar.gz
cd openvidia-rs-$V-x86_64-unknown-linux-gnu
./install.sh --service
openvidia-rs setup
```

The installer writes `~/.local/bin/openvidia-rs` and the systemd user unit. It
never uses root. The tarball also carries `logo.png`.

### Windows

Windows gets the same proxy in a zip.

```bash
V=$(curl -s https://api.github.com/repos/autcir/openvidia/releases/latest \
  | sed -n 's/.*"tag_name": *"v\([^"]*\)".*/\1/p')
curl -LO https://github.com/autcir/openvidia/releases/download/v$V/openvidia-rs-$V-x86_64-pc-windows-gnu.zip
```

Extract the zip and run
`powershell -ExecutionPolicy Bypass -File .\install.ps1` inside the extracted
folder. The script copies the binary under your user profile and adds it to your
PATH; it needs no administrator rights. Then `openvidia-rs setup` and
`openvidia-rs`, as on Linux, with no service manager. Keys and configuration
live in `%APPDATA%\openvidia`. The full guide ships inside the zip as
`README-WINDOWS.md`.

The Windows package is produced from Linux with MinGW-w64 by
`packaging/windows/package.sh`, which takes the exe built with
`cargo build --release --target x86_64-pc-windows-gnu`. The release workflow
builds the zip for every tag, so the tarball and the zip sit on the same
release.

### From source

```bash
git clone https://github.com/okiedokie404/openvidia_lan.git
cd openvidia_lan
./install.sh              # build the release binary and install it for this user
./install.sh --service    # also enable and restart the user service
```

`./install.sh` builds `rust/Cargo.toml`, so Rust 1.89 or newer is required.
Python and Node are not required to run the proxy. Node is used only by the
dashboard behavior tests.

---

## Plugins

[`plugins/`](plugins/) holds plugins for tools that use OpenVidia. The first one is **Team for Antigravity**: swarm workers on the models that are alive, plus a side panel with Bench, Providers and Brain tabs. The Bench tab reads OpenVidia's live traffic, so it lists the models the proxy actually serves with reliability, p95 TTFT and tokens per second, next to a daily quality score measured on real coding tasks. The dashboard shows the same quality in its Daily bench cell, and a nightly systemd timer keeps it fresh. See [plugins/README.md](plugins/README.md).

## Commands

| Command | Description |
|---------|-------------|
| `openvidia-rs [--port N]` | Start the proxy if needed and open the dashboard in the browser |
| `openvidia-rs foreground [--port N]` | Run the server in the foreground |
| `openvidia-rs serve [--port N]` | Alias of `foreground` |
| `openvidia-rs setup` | Configure OpenCode and Jcode, with backups |
| `openvidia-rs run <cli> [args]` | Run a client against the proxy for one process: `opencode`, `codex`, `claude`, `antigravity` or `jcode` |
| `openvidia-rs --version` | Print the installed version |

The dashboard URL carries a one-time token in the query string. The page moves
it into `sessionStorage` and removes it from the visible URL. The token is never
printed.

`update` is not part of the Rust binary. Replace the tarball and restart the
user service. See [rollback](#rollback).

---

## Client setup

`openvidia-rs setup` configures OpenCode and Jcode, backing up each file it
changes. A second run with no user changes writes nothing.

OpenCode manual configuration:

```json
{
  "provider": {
    "openvidia": {
      "npm": "@ai-sdk/openai-compatible",
      "options": { "apiKey": "ignored", "baseURL": "http://localhost:1919/v1" },
      "models": { "openvidia": { "name": "OpenVidia", "tools": true } }
    }
  },
  "model": "openvidia/openvidia"
}
```

Codex CLI:

```bash
openvidia-rs run codex
codex --model openvidia
```

The child process gets `OPENVIDIA_API_KEY`, `OPENAI_BASE_URL` and
`OPENAI_API_KEY`. No configuration file is edited.

Codex starts in a read-only sandbox, so an answer that has to write a file needs
`--sandbox workspace-write`. It also needs a provider block in
`~/.codex/config.toml` before it starts at all; `openvidia-rs run codex` prints
the exact block. Measured on 13 December: without the flag the answer arrives and
the file never appears.

Claude Code:

```bash
export ANTHROPIC_BASE_URL=http://localhost:1919
export ANTHROPIC_API_KEY=ignored
claude --model openvidia
```

In `-p` (print) mode Claude Code cannot write files unless the call allows it:
pass `--permission-mode acceptEdits`. Measured on 13 December, same shape as Codex.

Antigravity desktop:

```bash
openvidia-rs run antigravity
```

The app starts with `CLOUD_CODE_URL` pointing at the proxy. Sign-in, plan and
plugins still come from Google; every generation is answered by your models:
NVIDIA models through the key rotation, and Claude (`claude-*`) through an
Anthropic API key kept in the file `anthropic_key` of the config directory.
Sub-agents that ask for a Google model are answered by `openvidia` or by the
model named in `OPENVIDIA_CLOUDCODE_FALLBACK`. Options, limits and the
diagnostic dump are in [docs/antigravity/USO.md](docs/antigravity/USO.md).

OpenCode can also use the live catalog directly. Select a model in the
dashboard or use `openvidia/openvidia` to follow the active selection.

---

## How it works

```text
Client -> localhost:1919/v1 -> OpenVidia -> NVIDIA NIM
                              |-- chat/completions: OpenCode, OpenAI clients
                              |-- responses: Codex adapter
                              |-- messages: Claude Code adapter
                              `-- models: live API catalog plus Build metadata
```

Requests pass through endpoint selection, key rotation, model profiles and, for
chat, the optional provider fallback. A request is never replayed after output
has reached the client.

### Routing

A request that names a `provider/model` is never rewritten. The aliases
`openvidia`, `claude-*`, `gpt-*` and an empty model are classified locally into
route keys (`code:medium:short`, `vision:hard`, …) and served from
`~/.config/openvidia/instradamento.json`, re-read on every decision. The listed
order is the preference order; traffic measurements feed the dashboards and the
health views but never reorder a route. When every listed model is unavailable
the proxy falls back to an equal-or-stronger model and answers `503` with
`Retry-After` when none qualifies — never a weaker model in silence.
`x-openvidia-route` selects a route for one request and `x-openvidia-agent`
filters it by agent. With `x-openvidia-team: 1`, each DSH Agent Session is
pinned to its own lease and concurrent sessions are spread over the currently
usable candidates of the matched route; a worker keeps its model for later
turns, explicit `provider/model` requests stay exact, and an unavailable model
releases its lease for the next turn to rebalance. See the
[DSH Team setup](docs/rust/DSH-TEAM-ROUTING.md). Details and the route file format are in
[docs/rust/SMART-ROUTING.md](docs/rust/SMART-ROUTING.md).

### Rotation and timeouts

- The catch-all route uses a 90 second first-attempt probe, then the model
  profile timeout.
- Responses and Messages use the model profile from the first attempt.
- Kimi K3.1 uses 180 seconds, MiniMax and z-ai use 60 seconds, NVIDIA models use
  45 seconds and the default is 60 seconds.
- Gateway failures spend the bounded attempt budget. Worker exhaustion has its
  own retry bound.
- A queue deadline from NVIDIA returns `503` with `Retry-After: 15`.
- A successful stream sends keepalive comments while the model has not produced
  its first byte, where the client protocol supports them.

Profiles live in `rust/crates/ov-app/src/model_profiles.rs`. Rotation behavior
lives in `rust/crates/ov-rotation/src/engine.rs`.

### Thinking and effort

The thinking and effort choice follows the model the proxy actually serves, not
a single switch for every model. An explicit per-model entry wins, then the
shipped model policy, then the global value for models without a policy:

| Model | Default |
|-------|---------|
| `moonshotai/kimi-k3.1-pro` | native `reasoning_effort: max` |
| `z-ai/glm-5.3-flash` | native `reasoning_effort: low` |
| `thinkingmachines/inkling-2-small` | native `reasoning_effort: none` (thinking off) |
| `nvidia/nemotron-3.5-super-vl-120b-a12b` | keep hosted default (reasoning high, temperature 1.0 / top_p 0.95); map explicit levels to native `reasoning_effort: none/low/high` |
| `nvidia/*`, `poolside/*` | thinking off (fast first token) |
| everything else | the model default |

Inkling ignores the chat-template toggle, so the proxy turns its reasoning off
through the native level instead. MiniMax M3.1 and Step 5 Preview also read
`reasoning_effort` directly, but they already run fast on the default and only
change when a per-model or global effort asks for it.

The dashboard buttons write the per-model entry for the active model; `auto`
removes it and restores the policy. A global value set there still applies to
models without a policy. Aliases routed to another model get that model's
settings, so `openvidia` on a Nemotron does not inherit Kimi's effort.

### Fallback

Fallback is off by default. Turn it on in the dashboard or with any
`"fallback"` value other than `"off"` in `model_options.json` (`"auto"` is
the usual choice). A per-model entry under `per_model.<model>.fallback` wins
over the global one, and `X-OpenVidia-Strict-Model: 1` disables swaps for one
request.

A swap happens inside the failing request, only while no model output has
reached the client, once per failure reason:

| Reason | Trigger |
|--------|---------|
| `circuit` | The model's circuit breaker is open (three consecutive failures). |
| `queue` | NVIDIA returned a queue deadline (`503` with `Retry-After`). |
| `timeout` | The read timeout expired before the first byte. |
| `vision` | The model refused the image input of a request that carries images. |
| `rejection` | A deterministic per-request rejection, e.g. an unsupported forced tool call. |
| `not-served` | The provider answers 404 for the model on every eligible key. |

Swap candidates come, in order, from the explicit `fallback_to` list for the
requested model, the dashboard presets, the routing table
(`instradamento.json` — the list the user maintains of models that actually
work), the preferred model and fresh passing validations. No model id is
hardcoded as a default fallback target.

The quality floor: a swap never lands on a weaker model than the one the
client asked for, and a model with no quality class is never swapped
implicitly. The one exception is the `not-served` reason: a model that does
not exist for the account has no meaningful quality class, so as a last
resort that swap may downgrade to the best-ranked usable candidate and is
logged as `downgrade to`. When no allowed target exists the proxy answers
`503` — never a weaker model in silence.

An image request must never land on a text-only model: every swap target
needs a fresh vision proof. When no equal-or-stronger model has one, the
vision path ends on the best-ranked vision-proven model instead of failing,
because no text model can serve the request at all; the floor applies only
inside the vision-proven set.

The `not-served` swap is bounded multi-hop (at most four hops): each hop
excludes every model already tried and keeps the originally requested model
as the floor, and the log names the real outcome of the previous hop — a
400 on a swap target reads `rejected the swapped payload (HTTP 400)`, not
`not served (404)`. The swap also resets the payload to its pre-apply
snapshot, so the previous model's injected options (`chat_template_kwargs`,
`extra_payload` sampling, effort payloads) never reach a target that may
reject them. A 404 never opens the model circuit; the model is excluded from
routing, session pins, active-model repair and swap targets for 120 seconds,
and a real answer clears the exclusion immediately.

Swaps are announced in `X-OpenVidia-Served-Model` and `X-OpenVidia-Failover`
headers, in the reply's `model` field and in `failover.jsonl`. A swap dead
end is diagnosed in the log: every candidate is named with the reason it was
skipped (`unavailable`, `no vision proof`, `<class> < <floor>`).

### Compaction

When a history exceeds the estimated budget, OpenVidia reuses a cached summary,
summarizes only the oldest new slice, or trims the history. The client waits at
most `inline_deadline` seconds. A summary that misses the deadline continues in
the background and is used on the next turn.

Configuration is optional in `~/.config/openvidia/compaction.json`. The most
important field is `model_budgets`, because NVIDIA does not advertise the
context window on `/v1/models`. The proxy can learn a real limit from an
overflow rejection and stores it in `model_limits.json`.

---

## Fork map

What this fork (`okiedokie404/openvidia_lan`) adds over upstream OpenVidia
3.0.3. It reads the same configuration files and schemas as upstream — an
upstream or Python installation can be taken over without re-entering keys.

```text
openvidia_lan (3.2.0 fork)
│
├── Access beyond localhost
│   ├── LAN / Tailscale: the proxy binds beyond loopback and serves other
│   │   hosts on your private network; quickstart in docs/rust/LINUX-QUICKSTART-LAN.md
│   ├── Load guard: OPENVIDIA_MAX_IN_FLIGHT caps concurrency (429 otherwise),
│   │   tightened automatically while the host load average is high
│   └── systemd user service; ./install.sh --service
│
├── Smart routing (instradamento.json)
│   ├── route key kind:difficulty:duration ← local classification of the
│   │   openvidia / claude-* / gpt-* / empty aliases
│   ├── listed order = preference order; never auto-reordered by traffic
│   ├── session pinning: a conversation sticks to the model that served it
│   ├── DSH Team: one stable lease per Agent Session; concurrent workers spread over route candidates
│   ├── x-openvidia-route and x-openvidia-agent select/filter for one request
│   └── every listed model dead → equal-or-stronger repair, 503 otherwise
│
├── Failover: swaps inside one request (hardened 26 Dec 2026)
│   ├── reasons: circuit · queue · timeout · image refusal · rejection · 404
│   ├── candidates: fallback_to → presets → routing table → preferred → validated
│   ├── floor: never weaker than requested — except the 404 swap, which may
│   │   downgrade to the best usable model as a last resort
│   ├── vision: image requests only land on models with a fresh vision proof
│   ├── 404: skips the key's account, not the key; model excluded 120 s;
│   │   bounded multi-hop (≤4), a 400 on a swap target hops on
│   ├── 3.2.0: qwen4-35b strips reasoning_effort; rejections name the payload’s top-level fields
│   └── every swap announced in headers, reply model field and failover.jsonl
│
├── Dashboard (English / Traditional Chinese)
│   ├── Tested tools: fresh local evidence of streaming + forced tool call +
│   │   tool-result round trip — evidence, not a quality ranking
│   ├── durable probes: batch model checks, paced by RPM, resumable across
│   │   restarts, optional daily auto-schedule with timezone
│   ├── payload preview: the effective request fields before they are sent
│   ├── model health: reliability, p95 TTFT, tokens/s, slow-vs-hard degradation
│   └── loop/repetition diagnostics, CLI setup snippets, proxy lifecycle
│
├── Model policy
│   ├── per-model thinking/effort, including native reasoning_effort for
│   │   Super VL and GLM (an alias keeps the policy of the model that serves it)
│   ├── forced zero-argument tool protection: malformed tool_choice never
│   │   breaks a model that cannot express it
│   └── per-model read timeouts (Kimi 180 s, NVIDIA 45 s, default 60 s)
│
├── Protocol
│   ├── CJK-aware compaction estimates; cached summaries, oldest-slice only,
│   │   background finish past the client deadline
│   ├── learned context limits (model_limits.json) from overflow rejections
│   └── a 200 SSE whose first event is an error is treated as the failure it is
│
└── Ops and identity
    ├── daily coding bench with nightly timer; Team for Antigravity plugin
    │   (plugins/, swarm workers + Bench/Providers/Brain side panel)
    ├── fork identity in `openvidia-rs --version` and /api/status
    └── docs: SMART-ROUTING, LINUX-QUICKSTART-LAN, FORK-3.2.0-IMPLEMENTATION-RECORD, FORK-3.1.0-IMPLEMENTATION-RECORD
```

---

## Dashboard

`openvidia-rs` opens the dashboard in the system browser. There is no native
window or tray in this build.

| Section | Contents |
|---------|----------|
| Status | Proxy state, port, active model, thinking and effort for the active model, fallback, start/stop/restart |
| Stats | Requests, success, rotations, cooldowns, RPM |
| Models | Tested tools, Recent, Favorites, All, search and checks, model logos, Antigravity list scope, p95 TTFT and tokens/s from live traffic |
| Keys | Per-key health, cooldown, RPM, add and remove |
| Model health | Per-model reliability, p95 TTFT and tokens/s from live traffic, plus today and 7-day speed history |
| Activity | Live SSE log stream |
| Daily bench | Quality score from the daily coding bench, marked stale after 24 hours |
| CLI Setup | Copy-paste snippets for the supported clients; the `openvidia` alias is the default, with a toggle to pin the snippets to the active model |

The default **Tested tools** view requires fresh local evidence of streaming,
a forced tool call and a tool-result round trip. It is evidence, not a quality
ranking. A model can be listed by NVIDIA and still return 404 or time out.

---

## Configuration

The configuration directory is `~/.config/openvidia/` on Linux. Existing Python
installations use the same files and schemas.

| File | Purpose |
|------|---------|
| `keys.json` | API keys |
| `presets.json` | Starred models |
| `active_model` | Active model |
| `model_options.json` | Thinking/effort policy and fallback |
| `compaction.json` | Compaction tuning |
| `timeouts.json` | Global timeout overrides |
| `model_limits.json` | Learned context windows |
| `model-validation.json` | Expiring tool-check evidence |
| `build-catalog.json` | NVIDIA Build metadata cache |
| `endpoints.json` | Additional NVIDIA endpoints |
| `providers.json` | Optional fallback providers |
| `cloudcode_model` | Model the `openvidia` alias uses inside Antigravity |
| `control_token` | Token the dashboard and `/api/*` use, generated on first start |
| `cli_targets.json` | Per-client command lines used by `openvidia-rs run` |

Measurements live in the data directory, not the configuration one:
`~/.local/share/openvidia/traffic.jsonl` (plus `traffic.previous.jsonl`,
`traffic.1..6.jsonl` and the daily rollup `traffic-daily.jsonl`) and
`failover.jsonl` on Linux,
`%LOCALAPPDATA%\openvidia` on Windows and `~/Library/Application Support/openvidia`
on macOS. No prompt, response text, header or key is written there.

Keys are stored in cleartext in the configuration directory. File permissions
reduce accidental exposure; they do not protect against malicious code running
as the same user.

### Environment

These variables are read at start and win over the configuration files. The
configuration and data directories follow `XDG_CONFIG_HOME` and `XDG_DATA_HOME`
when they are set.

| Variable | Default | Purpose |
|----------|---------|---------|
| `OPENVIDIA_PORT` | `1919` | Port to listen on. `--port` wins over it. |
| `OPENVIDIA_API_KEY` | unset | Key for one process. `openvidia-rs run` sets it for the child it starts and writes nothing. |
| `OPENVIDIA_MAX_IN_FLIGHT` | off | A positive integer caps concurrent forwarded requests; when the cap is reached the proxy answers `429` with `Retry-After: 5`. |
| `OPENVIDIA_LOAD_THRESHOLD` | 16 | While the host one-minute load average is above this value, the effective cap is tightened (never loosened) to `OPENVIDIA_LOAD_MAX_IN_FLIGHT`. Set to 0 to disable the load cap. |
| `OPENVIDIA_LOAD_MAX_IN_FLIGHT` | 3 | Concurrent forwarded requests allowed above the load threshold. The default implements the 18 December 2026 capacity rule: at most 3 OpenVidia agents when soliso load is above 16. |
| `OPENVIDIA_UPSTREAM_ENDPOINTS` | from `endpoints.json` | Comma-separated upstream endpoints, and it wins over the file. |
| `OPENVIDIA_OUTBOUND_PROXY` | `HTTPS_PROXY`, then `HTTP_PROXY` | Proxy used for upstream calls. |
| `OPENVIDIA_HTTP2` | on | `0`, `false`, `no` or `off` disables HTTP/2 to the upstream. |
| `OPENVIDIA_LOG_FORMAT` | text | `json` writes the log lines as JSON. |
| `OPENVIDIA_LIVE_CATALOG` | off | `1` starts the live catalog cycle, which spends upstream requests; it never starts by itself, and a fully saturated key pool skips the cycle and logs it. |
| `OPENVIDIA_LIVE_CATALOG_INTERVAL_HOURS` | `24` | Hours between live catalog cycles. |
| `OPENVIDIA_LIVE_CATALOG_MAX_MODELS` | every model | How many models one live cycle probes. |
| `OPENVIDIA_CLOUDCODE_UPSTREAM` | `https://daily-cloudcode-pa.googleapis.com` | Upstream for the Antigravity Cloud Code adapter. |
| `OPENVIDIA_CLOUDCODE_GOOGLE_MODELS` | off | `1` sends Google model names to Google; ours answer a `429` that follows. |
| `OPENVIDIA_CLOUDCODE_FALLBACK` | `openvidia` | Alias that answers Google model names for the adapter. |
| `OPENVIDIA_CLOUDCODE_DUMP` | off | Directory where the adapter saves request bodies and error messages for diagnosis. Headers and tokens are never written. |
| `OPENVIDIA_ANTHROPIC_BASE` | `https://api.anthropic.com` | Base used when the adapter answers with a Claude model and an Anthropic key. |


---

## API

| Method | Path | Description |
|--------|------|-------------|
| `*` | `/v1/{path}` | Forward to NVIDIA NIM |
| `POST` | `/v1/responses` | OpenAI Responses adapter |
| `POST` | `/v1/messages` | Anthropic Messages adapter |
| `POST` | `/v1internal:{method}` | Antigravity Cloud Code adapter: our models answer, everything else goes to Google with the account token the app sent |
| `GET` | `/v1/models` | Live API catalog plus Build metadata |
| `GET` | `/health` | Health and key count |
| `GET` | `/ready` | Whether the proxy can serve requests |
| `GET` | `/api/status` | Dashboard state, token protected |
| `GET` | `/api/stats` | Counters, token protected |
| `GET` | `/api/keys` | Masked keys, token protected |
| `GET` | `/api/keys/stats` | Live per-key counters, cooldowns and RPM, token protected |
| `POST` | `/api/keys/add` | Add a key, token protected |
| `POST` | `/api/keys/remove` | Remove a key, token protected |
| `POST` | `/api/keys/reveal` | Show one stored key, token protected |
| `GET/POST` | `/api/model` | Get or set the active model |
| `GET/POST` | `/api/presets` | Get or save starred models |
| `GET/POST` | `/api/thinking` | Reasoning mode |
| `GET/POST` | `/api/reasoning-effort` | Reasoning effort |
| `GET/POST` | `/api/fallback` | Fallback policy |
| `GET/POST` | `/api/cloudcode-scope` | Antigravity list scope (favorites only) |
| `POST` | `/api/start`, `/api/stop`, `/api/restart` | Proxy lifecycle, token protected |
| `GET` | `/api/model-health` | Learned per-model health |
| `GET` | `/api/logos` | Model family logo index |
| `GET` | `/logos/{file}` | Bundled model family logo |
| `GET` | `/logos/catalog.json` | Logo catalog for sidecars |
| `POST` | `/api/test-model`, `/api/validate-model` | Bounded tool and availability probes, token protected |
| `GET` | `/api/logs/stream` | Live SSE activity stream, token protected |
| `GET` | `/ops/health` | Pool, endpoints and recent logs |
| `GET` | `/ops/keys` | Per-key counters and cooldowns |
| `GET` | `/ops/traffic` | Per-model samples, reliability, TTFT p50/p95, total p50 and tokens/s |
| `GET` | `/ops/bench` | Daily quality bench merged with the live model list |

`/v1/*` is deliberately unauthenticated, as in the Python version. Any local
process that can reach the port can consume the configured quota. `/api/*` and
`/ops/*` require the control token.

---

## Rollback

The last Python-capable tree is archived at tag `python-final` and branch
`python`, both at commit `e36ec6d`. The Python package reads and writes the same
configuration files.

1. Stop the Rust unit:

   ```bash
   systemctl --user disable --now openvidia-rs.service
   ss -ltnp 'sport = :1919'
   ```

2. Install or start the Python front end from the archive, or use the Python
   environment already installed on the machine.

3. Check `/health`, then send one real request through your client.

Never run both services at the same time. Detailed file formats and restore
steps are in `docs/rust/ROLLBACK.md`.

---

## Development

Use English for code, comments, documentation, commits and pull requests.

```bash
cd rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --workspace --locked --offline
node --test crates/ov-app/web/dashboard.test.cjs
```

From the repository root: the plugin, version and skills checks.

```bash
node --test plugins/team/sidecars/team_board/test/
node scripts/check-versions.mjs
node scripts/check-skills.mjs
```

`timeouts.json` overrides the client defaults for `connect`, `read`, `write`
and `pool`. A positive finite number replaces only its own key; an invalid or
malformed file leaves the defaults in place. The per-model read profile still
wins for the first and later attempts on its route.

One process per configuration directory is enforced by `proxy.lock`.

Build the release tarball and checksum:

```bash
packaging/rust/package.sh <version>
packaging/windows/package.sh <version>
```

Tests isolate user configuration and mock upstream traffic. Live provider
checks need real keys and spend quota; they are separate from the offline
suite. Do not infer model quality, tool support or availability from catalog
metadata alone.

### Workspace

| Crate | Responsibility |
|-------|----------------|
| `ov-app` | HTTP server, dashboard, CLI, adapters and app state |
| `ov-config-core` | Config paths, keys, token, atomic writes |
| `ov-http` | Upstream client, endpoint breaker, relay and provider fallback |
| `ov-rotation` | Key rotation, failure taxonomy and RPM ladders |
| `ov-protocol` | SSE, compaction, Responses and Messages translation |
| `ov-probe` | Validation probes and live catalog cycle |

---

## Security

The proxy binds loopback only. See [SECURITY.md](SECURITY.md) before exposing
it through a proxy, tunnel or shared host. Report vulnerabilities privately,
not in a public issue.

## License

MIT.
