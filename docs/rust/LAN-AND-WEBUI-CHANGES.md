# LAN / Tailscale Access & Web UI Redesign — Change Log & Agent Handoff

This document records all modifications made on top of the `3.0.3` baseline (`49242e8`) so subsequent agents can safely extend, refactor, or verify the changes.

## Modified Files

| File | Summary |
|---|---|
| `rust/crates/ov-app/src/server.rs` | Added `start_with_bind(port, lan, app)` and unit test `lan_bind_serves_and_shuts_down` |
| `rust/crates/ov-app/src/guard.rs` | Added `Guard::with_lan(bool)` allowing private LAN, Tailscale, and mDNS `Host`/`Origin` headers; added `lan_guard_allows_private_tailscale_and_mdns_only` test |
| `rust/crates/ov-app/src/app.rs` | Added `build_with_lan` and internal `build_with_catalog_and_lan` without breaking existing `build` / `build_with` / `build_with_catalog` signatures |
| `rust/crates/ov-app/src/main.rs` | Replaced `parse_port` with `parse_options` (`--port`/`-p`, `--lan`, `OPENVIDIA_LAN`), updated `HELP`, `run_once`, `launch`, `foreground`, and added `parse_options_accepts_port_and_lan_flag` test |
| `rust/crates/ov-app/web/index.html` | Added `#viewTabs` navigation, `#langToggle` (`中文`/`EN`), `#tokenModal` login overlay, `#newKeyInput` `<textarea>` for batch import, moved `#cloudScopeToggle` to Connect/CLI tab, moved `#refreshModelsBtn` and `?` tooltip into Models header |
| `rust/crates/ov-app/web/styles.css` | Added styles for `.token-modal`, `.view-tabs`, `.view-tab`, `.models-meta-bar`, `.help-tip`, and `#keyAddForm textarea` |
| `rust/crates/ov-app/web/main.js` | Added `promptControlToken()`, `I18N`/`applyLang()`, `setViewTab()`, `benchByModel` + inline health/bench badges in `renderModelList()`, batch multi-line key import, dynamic `baseOrigin` in `renderUsage()`, and `e.stopPropagation()` on `#refreshModelsBtn` |

---

## Technical Details & Invariants

### 1. Network Binding (`server.rs`, `main.rs`, `app.rs`)
- **Default stays loopback-only**: `lan` defaults to `false`. `server::start` still binds `127.0.0.1` and `[::1]`.
- **LAN mode**: Enabled via CLI `--lan` or `OPENVIDIA_LAN=1` (also `true`, `yes`, `on` case-insensitively via `env_flag`).
  - `server::start_with_bind(port, true, app)` binds `0.0.0.0:port` (`Ipv4Addr::UNSPECIFIED`) and best-effort `[::]:port` (`Ipv6Addr::UNSPECIFIED`).
- **Signature compatibility**: `app::build`, `app::build_with`, and `app::build_with_catalog` remain unchanged so existing integration tests in `rust/crates/ov-app/tests/` require no edits.

### 2. Control-Plane Guard (`guard.rs`)
- When `Guard::with_lan(true)` is active, `/api/*` and `/ops/*` **still require `control_token`** (`x-openvidia-token` header or `?token=` query).
- Permitted `Host` and `Origin` values in LAN mode (`Guard::is_lan_addr`):
  - Loopback (`localhost`, `127.0.0.1`, `::1`, `[::1]`)
  - Private IPv4 (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16`)
  - Tailscale CGNAT IPv4 (`100.64.0.0/10`)
  - IPv6 ULA (`fc00::/7`, including Tailscale IPv6) and link-local (`fe80::/10`)
  - Single-label hostnames, `*.local` (mDNS), and `*.ts.net` (Tailscale MagicDNS)
- Port rules:
  - `http://` origins must match `self.port` (or `80` when `self.port == 80`).
  - `https://` origins (e.g. `tailscale serve`) allow default `443` or `self.port`.
- **Intentionally unchanged**: `/v1/*` inference endpoints remain unauthenticated per `SECURITY.md`.

### 3. Web Dashboard (`web/index.html`, `web/styles.css`, `web/main.js`)
- **Test VM constraint (`dashboard.test.cjs`)**:
  - `dashboard.test.cjs` runs `main.js.split('/* ── Init ─')[0]` inside a `node:vm` context with mocked `document` (no `document.body`) and `localStorage.getItem()` returning `null`.
  - Default language **must remain `'en'`** when `localStorage` has no `openvidia-lang` key so existing assertions on English strings continue to pass.
  - All existing DOM element IDs (`#modelList`, `#keysList`, `#healthList`, `#logArea`, `#benchList`, `#cliTabs`, `#cliSetup`, `#cloudScopeToggle`, `#newKeyInput`, etc.) are preserved.
- **Token Login Modal (`#tokenModal`)**:
  - Triggered on HTTP `401` in `api()` via `promptControlToken()`.
  - Saves token to `sessionStorage('openvidia-token')` and reloads the page.
  - `EventSource('/api/logs/stream?token=...')` is guarded by `if (controlToken)` to avoid unauthenticated reconnect loops.
- **Batch Key Import**:
  - `#newKeyInput` splits on `/[\r\n,]+/` and posts each key sequentially to `POST /api/keys/add`.
  - Submits on `Ctrl+Enter` / `Cmd+Enter` (plain `Enter` inserts a newline).
- **Dynamic Client URL**:
  - `renderUsage()` uses `location.origin` (fallback `http://localhost:1919`) so remote browsers see copyable LAN/Tailscale URLs.

---

## Verification Status

- **Executed & Passed**:
  - `node --test rust/crates/ov-app/web/dashboard.test.cjs` — **45/45 passed**.
- **Pending (Rust toolchain not installed on the Windows edit host)**:
  - Run on a machine with Rust 1.89+:
    ```bash
    cd rust
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets --locked --offline -- -D warnings
    cargo test --workspace --locked --offline
    ```
