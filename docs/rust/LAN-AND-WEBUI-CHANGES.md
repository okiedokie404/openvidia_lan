# LAN / Tailscale Access, Web UI Redesign & Slow Batch Probing — Change Log & Agent Handoff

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
| `rust/crates/ov-app/src/forward.rs` | Added `probe_status: Mutex<crate::prober::ProbeStatus>` to `AppState` |
| `rust/crates/ov-app/src/app.rs` | Initialized `probe_status: Mutex::new(crate::prober::ProbeStatus::load(dir))` |
| `rust/crates/ov-app/src/prober.rs` | Added `ProbeStatus`, `AutoProbeConfig` (`auto_probe.json`), `PROBE_PACE_DELAY` (4s), `next_slot_epoch_s()`, shared `probe_one()`, `run_batch_job()`, `model_proofs_get`, `probe_status_get`, `probe_batch`, `probe_auto_set`, `spawn_auto_prober()`, and `next_slot_aligns_to_six_hour_local_boundaries` test |
| `rust/crates/ov-app/src/webui.rs` | Wired `/api/model-proofs`, `/api/probe/status`, `/api/probe/batch`, and `/api/probe/auto` |
| `rust/crates/ov-app/src/main.rs` | Spawned `ov_app::prober::spawn_auto_prober(built.state.clone())` in `run_once` |
| `rust/crates/ov-app/web/index.html` | Added `#probeToolbar` (`#selectAllModels`, `#batchCheckBtn`, `#batchAllBtn`, `#autoProbeToggle`, `#autoProbeNext`), `#probeProgressBar`, and `#modelRankings` (`#rankSpeedList`, `#rankCapList`); added `data-i18n` / `data-i18n-title` attributes |
| `rust/crates/ov-app/web/styles.css` | Added styles for `.probe-toolbar`, `.probe-progress`, `.model-chk` (`order: -1`), `.model-explain`, `.rankings-grid`, `.rank-col`, `.rank-list`, `.rank-item` |
| `rust/crates/ov-app/web/main.js` | Removed `▶` quick test button from model rows; added multi-select checkboxes, `pollProofs()`, `pollProbeStatus()`, `renderProbeStatus()`, `explainModel()`, `renderRankings()`, and extended `I18N` + `data-i18n-title` support |

---

## Technical Details & Invariants

### 1. Network Binding & Guard (`server.rs`, `guard.rs`, `main.rs`)
- **Default stays loopback-only**: `lan` defaults to `false`. `server::start` binds `127.0.0.1` and `[::1]`.
- **LAN mode**: Enabled via `--lan` or `OPENVIDIA_LAN=1` (`1`/`true`/`yes`/`on`). Binds `0.0.0.0:port` and best-effort `[::]:port`.
- **Guard (`guard.rs`)**: In LAN mode, `/api/*` and `/ops/*` still require `control_token`, while permitting loopback, RFC 1918 private IPv4, `169.254.0.0/16`, Tailscale CGNAT `100.64.0.0/10`, IPv6 ULA `fc00::/7` / link-local `fe80::/10`, single-label hostnames, `*.local`, and `*.ts.net`.
- `/v1/*` remains unauthenticated per `SECURITY.md`.

### 2. Slow Batch Probing & 6h Scheduler (`prober.rs`)
- **Pacing**: `run_batch_job()` processes one model at a time and sleeps `PROBE_PACE_DELAY` (4 seconds) between models so batch and scheduled runs respect the `28 RPM` ceiling (`ov_rotation::ladder::MAX_RPM`).
- **6h Schedule**: `spawn_auto_prober()` wakes every 30s and triggers an all-model slow round-robin when `auto_enabled` is true and wall-clock time reaches `00:00`, `06:00`, `12:00`, or `18:00` local time (`next_slot_epoch_s` using `tz_offset_secs` persisted in `<config_dir>/auto_probe.json`).
- **Clippy lints**: `ov-app/Cargo.toml` denies `unwrap_used`, `expect_used`, and `panic` in non-test code. All new Rust code avoids them.

### 3. Web Dashboard & Test VM Invariants (`web/main.js`, `dashboard.test.cjs`)
- `dashboard.test.cjs` executes `main.js.split('/* ── Init ─')[0]` inside `node:vm` with mocked `document` (no `document.body`) and `localStorage.getItem()` returning `null`.
- **Language default**: `lang` must default to `'en'` when `localStorage` has no `openvidia-lang` entry so existing assertions on English text pass.
- **Row child order**: `dashboard.test.cjs` expects `modelList.children[0].children[0]` to be `.browser-info`. Therefore `.model-chk` is appended *after* `.browser-acts` and positioned visually on the left via CSS `order: -1`.
- **Top-level state**: `proofsByModel`, `selectedModels`, and `lastProbeStatus` are declared at the top of `main.js` before `applyLang(lang)` runs.

---

## Verification Status

- **Executed & Passed**:
  - `node --test rust/crates/ov-app/web/dashboard.test.cjs` — **45/45 passed**.
- **Pending (Rust toolchain not installed on the Windows edit host)**:
  - Run on a machine with Rust 1.89+ (e.g. the target Linux host):
    ```bash
    cd rust
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets --locked --offline -- -D warnings
    cargo test --workspace --locked --offline
    ```
