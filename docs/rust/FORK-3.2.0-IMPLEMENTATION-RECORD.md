# OpenVidia LAN Fork 3.2.0 — Implementation and Handoff Record

Status date: 2026-12-26

Repository: `okiedokie404/openvidia_lan`

Baseline: upstream OpenVidia `3.0.3`, fork `3.1.0` at commit `c0ee530`.

This record covers the changes between `3.1.0` and `3.2.0`: the failover-hardening
wave that closed the account-scoped 404 incident (`0079ce0` … `aaf820f`) and this
session's reasoning-effort fix and rejection diagnostics (`fb77e59` … `c6ecaa5`).
The older [FORK-3.1.0-IMPLEMENTATION-RECORD.md](FORK-3.1.0-IMPLEMENTATION-RECORD.md)
remains the detailed record of the fork's foundation; where a statement here is
later corrected by the CHANGELOG, the current state wins.

---

## 1. Commit timeline

| Commit | Scope |
|---|---|
| `e5ec5ae`, `78f52a6`, `9f3a2ca`, `a695108`, `8ed42ef`, `e91321b`, `0079ce0` | Auto mode, UI, fallback toggle fix, read-timeout / image-refusal / streaming 404 swaps, daily stats panel, vision floor fix |
| `b74560b`, `cd79b4f`, `d7731d9`, `38a10de` | Display names in Daily stats, global fallback toggle clears stale per-model overrides, gitignore cleanup, vision probe fix |
| `163b511`, `8b3f46b`, `4963832` | Deterministic rejections logged, 404 dead end logged, in-band SSE error detection |
| `5a28c89`, `8240f9e`, `4055aef`, `aaf820f`, `14a23d6` | Account-scoped 404 rotation skip, bounded multi-hop 404 swap, 404 swap candidates from the routing table, named dead ends, README fork map |
| `df9b579`, `b7d93d3`, `6691863` | 400 on a swap target hops to the next candidate; swap resets the payload to the pre-apply snapshot; hoist the snapshot out of the JSON branch scope |
| `fb77e59`, `29efadc`, `c6ecaa5` | Payload field names logged on rejection (build fix); `reasoning_effort` dropped for qwen4-35b-a3b |

Everything is pushed on `main`. The `3.2.0` release itself (version metadata,
CHANGELOG section, docs and this record) is part of this record and is applied
on this commit.

---

## 2. Failover hardening (`0079ce0` … `aaf820f`)

Theme: the failover layer (`swap.rs`) answering the 26 December measured incident,
where `nvidia/nemotron-3-ultra-550b-a55b` answered an account-scoped 404 on every
key and requests died without a swap.

- **Account-scoped 404 rotation** — `Function '<id>': Not found for account '<hash>'`
  is the key's account declining, not the model's verdict. The rotation phase skips
  that key for the rest of the phase without marking the key faulty or scoring the
  model; a real answer clears the exclusion immediately.
- **Bounded multi-hop 404 swap** — `MAX_SWAP_HOPS = 4`, every hop excludes every
  model already tried, keeps the requested model as the class floor, and runs for
  streaming `/v1/messages` and `/v1/responses` before any upstream output reaches
  the client.
- **Routing table as swap source** — `instradamento.json` candidates are deduplicated
  in file order and appended after presets; the 404 downgrade may land on the
  best-ranked usable model as a last resort and is logged as `downgrade to`.
- **Named dead ends** — when a swap ends, the log names every candidate and why it
  was skipped (`unavailable`, `no vision proof`, `<class> < <floor>`), or that the
  swap target itself is not served, so an unexplained `invalid request` is
  attributable from the log alone.
- **Vision-proof guard** — every swap reason refuses a target without a fresh vision
  proof when the request carries image content; when no equal-or-stronger model has
  one, the vision path ends on the best-ranked vision-proven model instead of
  failing.
- **Fallback toggle** — the toggle is visible in both selection modes and applies
  immediately; setting the global `fallback` clears stale per-model `off` overrides
  and logs how many were dropped.
- **Vision probe fix** — the probe sends the plain image payload first, retries once
  with the template arguments, uses a real 32x32 image and records the refusal body
  (`vision_detail`), instead of refusing its own payload.
- **Daily stats** — content-free 30-day rollup (`traffic-daily.jsonl`), today and
  7-day windows in the dashboard panel and `GET /ops/traffic`.

## 3. 3.2.0 runtime fixes

### 3.1 Swap payload reset (`df9b579`, `b7d93d3`, `6691863`)

A swap reused the payload after the handler had applied the first model's options,
so the first model's `extra_payload` (`chat_template_kwargs`, `temperature`) rode
into a target that rejects those fields with a 400. The swap now resets the payload
to its pre-apply snapshot (`options_base`), keeps only the message list (compaction)
and `stream_options` (usage injection), and lets the target's own options apply fresh.
Client-set fields survive because `apply` only fills missing keys. A 400 on a swap
target hops to the next candidate instead of ending the chain.

### 3.2 Payload field names in the rejection log (`fb77e59`, `29efadc`)

A rejection now logs the top-level field names of the payload that reached the model
(never values), so a bare `Invalid request` 400 can be attributed to the offending
field. Direct calls and swap targets both log it.

### 3.3 Reasoning effort for qwen4-35b-a3b (`c6ecaa5`)

Measured live (26 Dec): `qwen/qwen4-35b-a3b` rejects OpenAI's `reasoning_effort`
with a bare `Invalid request` 400 — the same payload without the field answers.
OpenCode 2.6.7 sends that field for any model it declares reasoning-capable, so
every direct call to qwen4-35b failed even before rotation ran.
`normalize_payload` now removes the field for the functions on the measured reject
list (exactly this model, by exact-name match). Models without rejection evidence
keep the client's field. The strip runs on the final attempt, so direct calls and
swap targets both survive.

---

## 4. Known limits and standing gaps

- **No local Rust toolchain on the repo host.** `cargo fmt/clippy/test` and the
  dashboard test suite are not run locally for these commits; verification runs
  in CI (CircleCI) or on the build host
  (`git pull && ./install.sh --service`). The diagnostics in this record were
  validated by live curls against the running proxy, not by a full test run.
- **qwen4 thinking is not yet controllable.** `chat_template_kwargs.enable_thinking`
  is stripped for qwen4-35b-a3b because its profile marks `supports_thinking = false`
  (it is not in the profile table). The model thinks by default (measured:
  `reasoning_content` in the response). To make the dashboard thinking toggle
  actually work for qwen4, an empirical test is needed first (does qwen4 accept
  `chat_template_kwargs`?), then the profile gains `supports_thinking = true`.
- **Rejected models get no automatic reasoning-effort support.** The strip list is
  a measured-evidence list and grows by real 400s, one at a time; nothing else
  guarantees a model accepts or rejects `reasoning_effort`.
- **`instradamento.json` is user-maintained and intentionally absent from the repo.**
  Missing file → no routing, proxy behaves as before. Not a defect.
- Frozen test counts were removed from docs; run the workspace suite on the build
  host for the current count.

---

## 5. Verification record for 3.2.0

| Check | Result |
|---|---|
| `node scripts/check-versions.mjs` | passed (3.2.0 in `rust/Cargo.toml`, `site/package.json`, site page fallback) |
| Version copies | rust/Cargo.toml, site/package.json, site/package-lock.json, site/app/page.tsx, README badge/notice — all 3.2.0 |
| Live qwen4-35b-a3b probe | direct call with the stripped field answered; the field alone 400s — confirmed 26 Dec |
| Rust fmt/clippy/tests | pending — CI or build host |
