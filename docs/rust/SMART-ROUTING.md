# Smart routing and traffic measurements

OpenVidia has two selection modes, chosen from the dashboard and stored in
`~/.config/openvidia/selection_mode`:

- **Auto** (default): aliases are classified and routed through
  `instradamento.json`.
- **Fixed**: every client alias uses the single dashboard active model
  (`active_model`).

The dashboard's **Fallback** toggle is visible in both modes and writes the
global `fallback` default in `model_options.json` (the click applies
immediately): `off` is strict (a failing or hanging model returns its error
honestly, 503/504), `on` swaps to an equal or stronger model from favorites or
fresh passing checks. A per-model `fallback` entry still overrides the global
value for that model. Image-carrying requests only land on a model with a
fresh vision proof.

Within Auto mode, OpenVidia chooses a model in three steps, in this order:

1. An explicit `provider/model` in the request is never changed.
2. `x-openvidia-route: <kind>:<level>:<duration>` selects a route. The canonical
   keys are English (`code:medium:short`); the historical Italian names
   (`codice:medio:breve`) remain accepted as aliases.
3. Client aliases (`openvidia`, `claude-*`, `gpt-*`, empty model) are classified
   locally from their text or attached images and use the matching route.

Step 3 runs on `/v1/chat/completions`, `/v1/messages`, `/v1/responses` and the
Cloud Code adapter. It makes no model call and no network request: the same
payload always gets the same key. Fixed mode ignores routes and session pins for
aliases, but explicit `provider/model` requests and the manual
`x-openvidia-route` header keep their meaning.

### Session pinning

An automatic-alias client can send `x-openvidia-session: <id>` (1–128 characters,
letters/digits or `- _ . :`). OpenVidia also reads `x-session-affinity`,
`x-session-id`, `session_id` or `session-id` in that order, then a valid string
`prompt_cache_key` in the JSON body. The first request for that id + requested
alias + `x-openvidia-agent` chooses normally and stores the served model in
memory for two hours. Subsequent requests with the same session reuse that
model, so a multi-turn coding session does not hop between models as its text
grows or traffic ranking changes. Pins refresh on use, are capped at 1,024
entries, and are discarded immediately if that model's circuit opens or it is
marked not served. Explicit `provider/model` requests and `x-openvidia-route`
are never pinned. A client that sends no session identity keeps the original
per-request behaviour.

### Team-aware routing

`x-openvidia-team: 1` opts automatic aliases into team routing. Instead of every
new session taking the route's first usable model, OpenVidia counts active
leases across all models and reserves the least-used usable candidate from the
matched route; equal counts use a rotating tie-break. Selection and reservation
happen under one lock, so concurrent starts see each other's lease. The session
then stays on that model for the same sliding two-hour TTL. All active pins,
including ordinary session pins, count toward a model's leases. This metric is
session leases, not live RPM or in-flight requests.

Only candidates already listed for the request's route are considered; the
feature never imports models from another route. If the pinned model becomes
unavailable the lease is removed and the next request rebalances. Fixed mode
ignores team routing, explicit `provider/model` and `x-openvidia-route` stay
exact, and a route with one usable candidate cannot spread. In team mode,
OpenVidia consumes and removes the body's `prompt_cache_key` before forwarding,
because it is session transport rather than an NVIDIA payload field; ordinary
clients without the team header keep their own field. The exact DSH pi-ai
profile and `instradamento.json` setup are in [DSH-TEAM-ROUTING.md](DSH-TEAM-ROUTING.md).
Active lease counts are exposed as `team` in protected `GET /api/status` and
summarized beside the Auto status in the dashboard. Pins are in memory and do
not survive a proxy restart.

## Route file

`~/.config/openvidia/instradamento.json` is re-read on every routing decision,
so edits apply without restarting the service. OpenVidia never writes it. A
missing file means no routes; other read failures keep the last parsed copy.
Route keys use the canonical English names; legacy Italian keys are normalized
at parse time and merged in file order with their English equivalents.

```json
{"rotte": {
  "classification:easy:short": [
    {"agente": "", "modello": "nvidia/nemotron-3.5-lightning-30b-a3b"},
    {"agente": "", "modello": "qwen/qwen4-35b-a3b"}
  ],
  "extraction:easy:short": [
    {"agente": "", "modello": "nvidia/nemotron-3.5-lightning-30b-a3b"},
    {"agente": "", "modello": "qwen/qwen4-35b-a3b"}
  ],
  "quick:easy:short": [
    {"agente": "", "modello": "nvidia/nemotron-3.5-lightning-30b-a3b"},
    {"agente": "", "modello": "qwen/qwen4-35b-a3b"}
  ],
  "code:easy:short": [
    {"agente": "", "modello": "poolside/laguna-xs-2.1"},
    {"agente": "", "modello": "thinkingmachines/inkling-2-mini"},
    {"agente": "", "modello": "thinkingmachines/inkling-2-small"},
    {"agente": "", "modello": "z-ai/glm-5.3-flash"},
    {"agente": "", "modello": "qwen/qwen4-35b-a3b"}
  ],
  "code:medium:short": [
    {"agente": "", "modello": "z-ai/glm-5.3-flash"},
    {"agente": "", "modello": "qwen/qwen4-35b-a3b"},
    {"agente": "", "modello": "nvidia/nemotron-3.5-super-vl-120b-a12b"}
  ],
  "code:hard:short": [
    {"agente": "", "modello": "z-ai/glm-5.3-flash"},
    {"agente": "", "modello": "qwen/qwen4-35b-a3b"},
    {"agente": "", "modello": "nvidia/nemotron-3.5-super-vl-120b-a12b"}
  ],
  "code:hard:long": [
    {"agente": "", "modello": "z-ai/glm-5.3-flash"},
    {"agente": "", "modello": "qwen/qwen4-35b-a3b"},
    {"agente": "", "modello": "nvidia/nemotron-3.5-super-vl-120b-a12b"}
  ],
  "reasoning:medium:any": [
    {"agente": "", "modello": "z-ai/glm-5.3-flash"},
    {"agente": "", "modello": "qwen/qwen4-35b-a3b"}
  ],
  "reasoning:hard:short": [
    {"agente": "", "modello": "nvidia/nemotron-3.5-super-vl-120b-a12b"},
    {"agente": "", "modello": "qwen/qwen4-35b-a3b"}
  ],
  "reasoning:hard:long": [
    {"agente": "", "modello": "nvidia/nemotron-3.5-super-vl-120b-a12b"},
    {"agente": "", "modello": "qwen/qwen4-35b-a3b"}
  ],
  "vision:easy:short": [
    {"agente": "", "modello": "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning"},
    {"agente": "", "modello": "nvidia/nemotron-3.5-super-vl-120b-a12b"}
  ],
  "vision:hard": [
    {"agente": "", "modello": "nvidia/nemotron-3.5-super-vl-120b-a12b"},
    {"agente": "", "modello": "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning"}
  ]
}}
```

An entry with an empty `agente` matches every agent; `x-openvidia-agent` filters
the entries when it is present. The list order is the preference order; traffic
never reorders it. A route key may use `any` as its duration
(`reasoning:medium:any`), and a two-part key (`vision:hard`) matches every
duration. A request carrying image content (`image_url`, `image`,
`input_image`, attachments) only routes to, and only falls back to, a model
with a fresh vision proof (`model-proof.json` `vision: true`): an image must
never land on a text-only model. When every listed model is unavailable (an
open circuit or a 404 within the last 120 seconds), selection tries each
entry's equal-or-stronger fallback (from favorites or fresh passing checks) and
otherwise returns 503 with `Retry-After`; it never silently picks a weaker
model.

The classifier recognizes these canonical families from keywords in `messages`,
`input`, `instructions` and `system`, including Chinese development terms:

| Family | Typical signal |
|---|---|
| `classification` | classifica, sentiment, label, category, 分類 |
| `extraction` | estrai, extract, solo JSON, structured fields, 提取 |
| `code` | code, funzione, Python, Rust, SQL, stack trace, 程式碼, `tools` present |
| `reasoning` | analizza, architettura, sicurezza, analyze, performance, 架構, 安全 |
| `quick` | rispondi solo, sì o no, traduci, short answer, 翻譯 |
| `vision` | `image_url`, `image`, `input_image`, or attachments with images |

A request is `hard` when it mentions analysis/architecture/security or when it
is long (12,000+ characters or more than 12 messages). `max_tokens` is a client
cap, not a difficulty signal. A request carrying `tools` is classified as
`code` (images still take the `vision` route) so agents use the everyday coding
route. A code request without `tools` shorter than 1,500 characters is
`code:easy:short`; agent requests with `tools` and longer code tasks are
`code:medium:short`. Requests that match no family keep the active model.

## Failover inside one request

A request can swap its model before any byte reaches the client. The triggers,
in the order they can fire:

| Trigger | When | Target |
|---|---|---|
| `circuit` | the requested model's circuit is already open | equal-or-stronger fallback |
| `queue` | the upstream queue deadline (503 with queue evidence) | equal-or-stronger fallback |
| `timeout` | the read deadline expired with no first byte | equal-or-stronger fallback |
| `not-served` | the provider answers 404 for the model (plain or account-scoped; an account-scoped 404 tries the other keys first) | equal-or-stronger fallback, up to 4 hops excluding every model already tried |
| `vision` | a text-only model refuses the image (400/422 naming it) | vision-proof fallback |
| `rejection` | a model reached by an earlier swap refuses the payload (400/422) | next equal-or-stronger fallback, excluding both models tried |

A rejection that arrives after HTTP 200 in the first SSE event
(`data: {"error": ...}` or `event: error`) is classified like the HTTP status
it stands for (400/404/429/502) instead of being treated as output, so it is
logged, scored, and can trigger the same swap logic. An error frame after
output started is logged as `stream error from <model>: <detail>` and marks
the traffic sample `upstream_error`. A deterministic rejection on the model
the client originally reached never swaps (the request itself is suspect); one
that comes from a swap target gets the single `rejection` hop. When a swap
changes model, a native `reasoning_effort` injected for the previous model is
dropped before the target's options are applied, because generic-template
targets may refuse the field.

The circuit, queue, timeout and vision swaps fire once per request; the
`rejection` swap fires once, and the `not-served` swap is bounded multi-hop
(`MAX_SWAP_HOPS = 4`), each hop excluding every model already tried and keeping
the originally requested model as the class floor. A swapped-to model that
answers a 400-class rejection is one more dead candidate: the chain hops to
the next one within the same budget, logging the real outcome per hop
(`rejected the swapped payload (HTTP 400)`, never a misleading `not served`
for a model that answered). A 400 from the originally requested model is
still returned as-is. A swap also resets the payload to its pre-apply
snapshot, so the previous model's injected options (`chat_template_kwargs`,
per-model `extra_payload`, effort payloads) never reach a target that may
reject them. All of them honor
`X-OpenVidia-Strict-Model: 1`, `fallback: "off"` and explicit `fallback_to`
lists, and are logged to `failover.jsonl`. Per-model `fallback` entries still
beat the global default; the dashboard toggle writes the global default and
clears leftover per-model `fallback` overrides from older builds (their
`fallback_to` lists and effort settings are kept). A request that carries an
image never lands on a text-only model: the target must carry a fresh vision
proof. Because no text model can serve such a request at all, when no
equal-or-stronger model has a vision proof the proxy swaps to the
best-ranked vision-proven model instead of failing — the class floor applies
only inside the vision-proven set. When a swap is skipped, the dashboard log
names the reason (`fallback off`, no vision proof, no stronger class, no usable
key pool) and, for a 404 dead end, every candidate with the reason it was
skipped (`unavailable`, `no vision proof`, `<class> < <floor>`, or the explicit
list). Swap candidates come, in order, from explicit `fallback_to` lists, the
dashboard presets, the routing table (`instradamento.json` — the list the user
maintains of models that actually work), the preferred model and fresh
validations; no model id is hardcoded as a default fallback target. A
`not-served` (404) swap may downgrade to the best-ranked usable candidate as a
last resort — a model that does not exist for the account has no meaningful
quality class — and is logged as `not served (404) → downgrade to <model>`;
every other swap reason keeps the honest floor. Because a read timeout means nothing reached the client, the
`timeout` swap replays nothing; it exists so a model that hangs (or times out
on a large image's prefill) does not burn its full read deadline on every
request while the circuit needs three failures to open. A 404 never opens the
model circuit: the model is kept out of routing, session pins, active-model
repair and swap targets for 120 seconds (`NOT_SERVED_TTL`), and a successful
answer clears that exclusion immediately. An account-scoped 404
(`Function '<id>': Not found for account '<hash>'`) is not the model's verdict:
the rotation phase skips that key for the rest of the phase without cooling it
or scoring the model, tries the remaining eligible keys, and ends `NotServed`
for the swap only when every eligible key declined. The `not-served` swap
covers streaming chat and streaming `/v1/messages` and `/v1/responses`
requests: a protocol shim may already have written its opening event, but no
upstream model output has reached the client before the swap. A request that
carries image content swaps only to a model with a fresh vision proof; with
none available the request fails honestly instead of handing the image to a
text-only model. That same guard applies when a text-only model answers the
image with a 400/422 that names the image (`vision` reason); a rejection about
the request itself, such as a context window, still returns as is.

## Traffic store

Every completed client request appends one JSON line to
`<data_dir>/traffic.jsonl` (rotated at 1 MB into `traffic.previous.jsonl` and
six older generations, `traffic.1.jsonl`..`traffic.6.jsonl`, about 8 MB of raw
history). A line
contains the requested and served model, provider, TTFT, total duration,
`completion_tokens`, outcome and HTTP status. Optional content-free diagnostics
record the provider `finish_reason`, `reasoning_tokens` when reported, and the
number of assistant `tool_call_count` slots. No prompt, response text or tool
arguments are stored. `requested_model` is what the
client sent (an alias such as `openvidia` or `claude-sonnet-4-5`, or an explicit
id); `served_model` is the model that actually answered. It never contains
prompts, response text, headers, keys or the control token.

Outcomes:

| Outcome | Meaning |
|---|---|
| `complete` | response ended with `[DONE]` or a readable JSON body |
| `incomplete` | stream ended without `[DONE]` |
| `http_error` | the proxy answered with an error status |
| `upstream_error` | the upstream stream broke |
| `invalid_response` | an SSE frame or JSON body could not be parsed |
| `client_disconnected` | the body was dropped before it finished |

`GET /ops/traffic` (control token required) returns per-model sample counts,
success and error counts, TTFT p50 and p95, total p50, summed completion tokens
and tokens per second. Rows also expose summed `reasoning_tokens`,
`tool_call_responses`, `tool_calls` and `length_finishes` so a degenerate long
completion can be distinguished from many short tool turns without retaining
content. Each sample may also carry `visible_repeat_ratio` / `reasoning_repeat_ratio`:
the fraction of repeated normalized 24-character shingles sampled every six
characters. Text is held only transiently in request memory (first 32 KiB per
channel) to compute that number; it is never appended to traffic.jsonl or
returned by an API. Rows expose the maximum ratios and counts of responses at
or above 0.35 (a warning heuristic, not a hard failure). Reliability excludes `client_disconnected` samples from both numerator
and denominator because a client closing its own connection is not a model
failure. Each row also carries a `recent` object for the last 20
samples, the same window routing uses, so a client that shows the tab reflects a
policy change quickly instead of waiting for 256 samples to roll over. The
in-memory window holds the last 256 samples per model; the API does not re-read
the raw files for it.

The same response carries a `history` object with calendar-window aggregates
from the daily rollup `<data_dir>/traffic-daily.jsonl`: per UTC day and served
model, one content-free row of requests, complete and `client_disconnected`
counts, summed wall time, completion and reasoning tokens, tool calls and a TTFT
histogram (buckets at 0.25/0.5/1/2/4/8/16/32/64 s). `history.today` and
`history.week` (the last seven UTC days including today) expose the same shape
as the raw-window rows, with `tokens_per_s` on the same end-to-end basis and
TTFT percentiles at bucket resolution. The rollup is folded from raw samples as
they arrive, rewritten at the latest every 200 records and at the first record
of a new UTC day, and keeps 30 days. A restart never double counts: a raw sample
at or before a row's `until_ts` is already inside the rollup and is skipped, so
at most the records since the last rewrite are missing after a crash. This is
the week-scale measured-speed benchmark; it feeds the dashboard only and does
not reorder routes.

`GET /ops/bench` (control token required) returns the daily quality bench from
the Team plugin cache: `~/.cache/teamswarm/banco.json` (or
`~/.cache/squadra/banco.json` when it exists) and
`~/.cache/modelli-migliori-oggi.json`. Only entries for models OpenVidia serves
(the `openvidia/` prefix) are included: the teamswarm cache also holds other
providers, and their scores must not appear as OpenVidia models. Each model
appears once, with the `openvidia/` prefix removed so it matches the traffic
rows, plus `quality`, `quality_source`, `quality_when`, `seconds` and
`ranking_score`. The `bench` and `ranking` objects carry `updated_epoch_s`,
`fresh` (24 hours) and an `error` only for a file that exists but cannot be
parsed: a missing file is normal and leaves the live traffic as the only
evidence.

TTFT is measured from the proxy receiving the request to the first substantive
streaming output: non-empty content, reasoning_content/reasoning, refusal, or a
tool call/function_call delta. Role-only chunks, empty strings and empty tool
arrays do not count. For non-streaming responses it is not recorded. Chat streams ask the
upstream for the final `stream_options.include_usage` chunk when the client has
not chosen, so completion tokens and E2E tokens/s cover streaming traffic too.
Throughput uses provider-reported completion tokens on completed requests
divided by full request wall time; it includes queueing, prefill, reasoning and
inter-chunk gaps and is not decode-only tok/s.

## Thinking and effort per model

The two controls are resolved for the model actually served:

1. an explicit `per_model` entry;
2. the shipped policy: Kimi K3.1 native `max`, GLM-5.3 Flash native `low`,
   Inkling native `none`; Super VL keeps its hosted high-reasoning default and
   maps explicit levels to native `none/low/high`; the other `nvidia/*` and
   `poolside/*` models use thinking off;
3. the global value, which applies only to models without a policy.

GLM-5.3 no longer reads `enable_thinking`; its template only has
`reasoning_effort` levels, so the proxy sends the level and never the toggle. A
client value in the request always wins. The dashboard shows the resolved value
for the active model, so an alias routed to Nemotron shows `off` without writing
it into the file. The probe behind the policy is in
[`../measurements/2026-12-11-thinking-effort.md`](../measurements/2026-12-11-thinking-effort.md).

## Limits

- Classification is a deterministic keyword heuristic, not a benchmark.
- Until model proofs are wired into route selection, `has_proof` means "circuit
  closed". List only valid NVIDIA model ids in the route file.
- Traffic measurements are used for dashboards and health, not route ordering;
  check measured speed and reliability in the dashboard before curating a route.
- A route file with invalid JSON is treated as having no routes until corrected.
