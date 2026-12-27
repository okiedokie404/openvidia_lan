let theme = localStorage.getItem('openvidia-theme') || 'dark'
let keys = []
let activeModel = ''
let selectionMode = 'auto'
let teamStatus = null
let fixedPanelOpen = false
let allModels = []
let presets = []
let proofsByModel = new Map()
let selectedModels = new Set()
let lastProbeStatus = null
let _logEntries = 0
let modelFilter = 'tested'
let keyFilter = 'active'
let _lastKeyStats = null

// Catalog and health come from the proxy. Never bake model ids into this UI.
let catalogLoaded = false
let catalogRefreshedAt = null
let catalogError = ''
let catalogFetchPending = false
let catalogMetadata = {}

const $ = id => document.getElementById(id)

/* ── Control-plane token ─────────────────────────
   The proxy hands it over in the URL on open. It goes into sessionStorage and
   out of the address bar immediately: leaving it there would put a live
   credential into the window title, the history, and any screenshot. */
const TOKEN_HEADER = 'X-OpenVidia-Token'

function readToken() {
  const fromUrl = new URLSearchParams(location.search).get('token')
  if (fromUrl) {
    sessionStorage.setItem('openvidia-token', fromUrl)
    history.replaceState(null, '', location.pathname)
    return fromUrl
  }
  return sessionStorage.getItem('openvidia-token') || ''
}

let controlToken = readToken()

function promptControlToken() {
  const modal = $('tokenModal')
  if (!modal || !modal.hasAttribute('hidden')) return
  modal.removeAttribute('hidden')
  const input = $('tokenInput')
  if (input) input.focus()
}

const tokenForm = $('tokenForm')
if (tokenForm) {
  tokenForm.addEventListener('submit', e => {
    e.preventDefault()
    const val = ($('tokenInput')?.value || '').trim()
    if (!val) return
    sessionStorage.setItem('openvidia-token', val)
    controlToken = val
    $('tokenModal')?.setAttribute('hidden', '')
    location.reload()
  })
}

/* ── API helper ──────────────────────────────── */
function serverMessage(data, fallback) {
  const value = data?.detail || data?.error
  if (typeof value === 'string') return value.slice(0, 240)
  if (value && typeof value.message === 'string') return value.message.slice(0, 240)
  return fallback
}

async function api(method, path, body) {
  const opts = { method, headers: {} }
  if (controlToken) opts.headers[TOKEN_HEADER] = controlToken
  if (body) { opts.headers['Content-Type'] = 'application/json'; opts.body = JSON.stringify(body) }
  const r = await fetch(path, opts)
  if (r.status === 401) {
    promptControlToken()
    throw new Error('This dashboard has no control token. Enter the token from ~/.config/openvidia/control_token or reopen with ?token=.')
  }
  let data
  try { data = await r.json() } catch (_) { throw new Error(`HTTP ${r.status}: server returned an invalid response. Try again or check the service.`) }
  if (!r.ok) throw new Error(serverMessage(data, `HTTP ${r.status}: request failed`))
  if (data && data.ok === false) throw new Error(serverMessage(data, 'Request rejected'))
  return data
}

/* ── Toast ──────────────────────────────────── */
let _toastTimer = null
let _toastLast = 0
function ensureToastContainer() {
  const container = $('toast-container')
  if (container && !container.getAttribute('role')) {
    container.setAttribute('role', 'status')
    container.setAttribute('aria-live', 'polite')
  }
}
function toast(msg, level = 'info') {
  const icons = { ok: '✓', error: '✕', warn: '⚠', info: 'ℹ' }
  const current = $('toast-container').querySelector('.toast')
  if (current) {
    current.classList.add('toast-out')
    setTimeout(() => current.remove(), 260)
  }
  const el = document.createElement('div')
  el.className = 'toast'
  // msg carries server text verbatim, including upstream error bodies, so
  // it is set as text, never parsed as markup.
  const ic = document.createElement('span')
  ic.className = `toast-icon ${level}`; ic.textContent = icons[level] || icons.info
  const tx = document.createElement('span'); tx.textContent = msg
  el.appendChild(ic); el.appendChild(tx)
  $('toast-container').appendChild(el)
  ensureToastContainer()
  clearTimeout(_toastTimer)
  _toastTimer = setTimeout(() => {
    el.classList.add('toast-out'); setTimeout(() => el.remove(), 260)
  }, 6000)
  el.addEventListener('mouseenter', () => clearTimeout(_toastTimer))
  el.addEventListener('mouseleave', () => { _toastTimer = setTimeout(() => { el.classList.add('toast-out'); setTimeout(() => el.remove(), 260) }, 6000) })
}

/* ── Theme ──────────────────────────────────── */
function applyTheme(t) {
  theme = t
  document.documentElement.setAttribute('data-theme', t)
  $('themeLabel').textContent = t === 'dark' ? 'Dark' : 'Light'
  $('themeToggle').setAttribute('aria-label', t === 'dark' ? 'Switch to light theme' : 'Switch to dark theme')
  localStorage.setItem('openvidia-theme', t)
}
$('themeToggle').addEventListener('click', () => applyTheme(theme === 'dark' ? 'light' : 'dark'))
applyTheme(theme)

/* ── Language (EN / 中文) ────────────────────── */
let lang = localStorage.getItem('openvidia-lang') || 'en'
const I18N = {
  en: {
    tab_models: 'Models', tab_keys: 'Keys', tab_monitor: 'Health & Logs', tab_setup: 'Connect / CLI',
    sec_models: 'Models', sec_keys: 'Keys', sec_health: 'Model health', sec_activity: 'Activity',
    sec_bench: 'Daily stats', sec_cli: 'CLI Setup', refresh_catalog: 'Refresh catalog',
    add_key: '+ Add Key', add_confirm: 'Add', cancel: 'Cancel', clear: 'Clear',
    antigravity_scope: 'Antigravity list: favorites only',
    search_placeholder: 'Search models…',
    catalog_info: 'Tested tools requires fresh streaming and tool-result checks.',
    models_help: 'Choose a model here, then select openvidia/openvidia in your client. Check tools verifies streaming, tool calls, context, output, vision, and speed.',
    select_all: 'Select all', check_selected: 'Check selected', check_all: 'Check all (slow)',
    pause_job: 'Pause', resume_job: 'Resume', pause_probe_tip: 'Pause before the next upstream call; completed models stay saved.',
    cancel_job: 'Cancel job', cancelling_job: 'Cancelling…', cancel_probe_tip: 'Stop the job before its next upstream call; completed models stay saved.',
    preview_title: 'Inspect effective request fields',
    preview_help: 'Paste a chat/completions JSON payload, or {protocol:"responses"|"anthropic",model:"provider/model",payload:{...}} to preview that adapter first. Nothing is sent upstream; messages are never echoed.',
    preview_run: 'Preview effective payload',
    checking: 'Checking…', tools_passed: 'Tools passed', tool_check_failed: 'Tool check failed',
    probe_fetching: 'Fetching the model catalog', probe_waiting_pool: 'Waiting for usable keys',
    probe_starting: 'Preparing the next model', probe_queued: 'Queued to resume', probe_finished: 'Finishing the job',
    probe_reply: 'Basic reply check', probe_stream: 'Streaming check', probe_tools: 'Tool call and result round trip',
    probe_context: 'Context window check', probe_output: 'Maximum output check', probe_vision: 'Vision check',
    probe_pacing: 'Cooldown between models', probe_generic: 'Running model checks',
    probe_paused: 'Paused', probe_call: 'call', probe_wait_hint: 'The job will continue when usable keys return.',
    job_paused_toast: 'Probe job paused', job_resumed_toast: 'Probe job resumed', job_cancelled_toast: 'Probe job cancelled',
    auto_probe: 'Auto-check every 6h (00/06/12/18)',
    auto_probe_tip: 'Runs a slow one-by-one check across all catalog models at 00:00, 06:00, 12:00, and 18:00 local time. Probe calls are spaced at least 2.5 seconds apart, below the 28 RPM limit.',
    rank_speed_title: 'Live Traffic Performance',
    rank_speed_desc: 'Live traffic only: circuit state, TTFT, then end-to-end tok/s (provider completion tokens ÷ full request time).',
    rank_cap_title: 'Measured Capability Evidence',
    rank_cap_desc: 'Side-by-side facts only. No composite score; missing or stale evidence is labelled.',
    evidence_tools: 'Tools', evidence_bench: 'Bench', evidence_context: 'Context', evidence_vision: 'Vision',
    evidence_stability: 'Stability', evidence_not_measured: 'not measured', evidence_stale: 'stale',
    evidence_yes: 'yes', evidence_no: 'no', evidence_stable: 'stable', evidence_unstable: 'unstable',
    evidence_no_live: 'no live data', evidence_facts: 'recorded facts',
    check_tools: 'Check tools',
    check_tools_tip: 'Run streaming, tool-call, context, output, vision, and speed checks; uses provider quota.',
    rank_empty_speed: 'No completed live traffic with timing data yet. Synthetic tool checks do not rank model speed.',
    rank_empty_cap: 'No models loaded yet.',
    quality_unmeasured: 'quality not measured',
    tools_not_tested: 'Tools not tested', tools_failed: 'Latest tool check failed', tools_incomplete: 'Tool check incomplete',
    tools_expired: 'Tool check expired', tools_circuit_open: 'Circuit open · temporarily excluded',
    evidence_degraded: 'degraded', explain_degraded: 'Recent traffic was slow or interrupted — temporarily degraded; fresh tool evidence is kept until the circuit opens.',
    explain_down: 'Circuit open or failing recently — switch to another model for now.',
    explain_tool_failed: 'Latest tool check failed — avoid for tool-calling agents.',
    explain_fast: 'Fast first token and steady speed — great for interactive coding & chat.',
    explain_slow: 'Slow first token (thinking or queue) — better for deep reasoning tasks.',
    explain_steady: 'Verified tools & streaming — steady everyday performance.',
    selection_label: 'Model selection',
    mode_auto: 'Auto', mode_fixed: 'Fixed model',
    mode_auto_tip: 'Classify each alias request and follow the instradamento.json route order',
    mode_fixed_tip: 'Use one fixed model for every client alias',
    selection_status_auto: 'Auto routing (default model: {model})',
    selection_status_fixed: 'Fixed: {model}',
    selection_team_leases: ' · {count} team sessions',
    fixed_model_label: 'Fixed model',
    fixed_apply: 'Apply', fixed_cancel: 'Cancel',
    fixed_no_model: 'Choose a fixed model first',
    mode_auto_toast: 'Model selection: auto routing',
    mode_fixed_toast: 'Model selection: fixed',
    cli_mode_label: 'Snippet model',
    cli_mode_alias: 'openvidia alias',
    cli_mode_model: 'Active model',
    cli_mode_tip: 'Alias (recommended): every client uses openvidia and OpenVidia picks the model per request. Active model: pin these snippets to the currently selected model for direct copy-paste.',
    fallback_label: 'Fallback',
    fallback_off: 'off (strict)',
    fallback_off_tip: 'Never swap: a failing or hanging model returns its error honestly (503/504)',
    fallback_on: 'on (equal or stronger)',
    fallback_on_tip: 'On a circuit, queue, timeout, 404 or image refusal, swap to an equal-or-stronger model; image requests land only on a model with a vision proof',
    fallback_on_toast: 'Fallback on: the proxy swaps on failure (global)',
    fallback_off_toast: 'Fallback off: failures return honestly (global)',
  },
  zh: {
    tab_models: '模型選擇', tab_keys: 'Key 池管理', tab_monitor: '健康與日誌', tab_setup: '連線設定',
    sec_models: '模型清單', sec_keys: 'API Keys', sec_health: '模型健康度', sec_activity: '即時活動日誌',
    sec_bench: '每日統計', sec_cli: '客戶端連線設定', refresh_catalog: '重新整理目錄',
    add_key: '+ 新增 Key', add_confirm: '匯入', cancel: '取消', clear: '清除',
    antigravity_scope: 'Antigravity 清單：僅顯示最愛',
    search_placeholder: '搜尋模型…',
    catalog_info: '「已測工具」需要近期通過串流與工具呼叫完整驗證。',
    models_help: '在此選擇模型後，於客戶端選用 openvidia/openvidia。檢查工具會實測串流、工具呼叫、上下文上限、最大輸出、讀圖與速度。',
    select_all: '全選目前清單', check_selected: '批次測試已選', check_all: '全模型慢速輪詢',
    pause_job: '暫停', resume_job: '繼續', pause_probe_tip: '在下一次上游呼叫前暫停；已完成的模型會保留。',
    cancel_job: '取消工作', cancelling_job: '正在取消…', cancel_probe_tip: '在下一次上游呼叫前停止工作；已完成模型的證據會保留。',
    preview_title: '檢視實際送出的請求欄位',
    preview_help: '貼上 chat/completions JSON，或 {protocol:"responses"|"anthropic",model:"provider/model",payload:{...}} 先預覽 adapter 轉換。不送出上游請求，也不回顯訊息內容。',
    preview_run: '預覽有效 payload',
    checking: '檢查中…', tools_passed: '工具檢查通過', tool_check_failed: '工具檢查失敗',
    probe_fetching: '正在取得模型目錄', probe_waiting_pool: '正在等待可用的 Key',
    probe_starting: '準備下一個模型', probe_queued: '已排隊，等待繼續', probe_finished: '正在結束工作',
    probe_reply: '基本回覆檢查', probe_stream: '串流檢查', probe_tools: '工具呼叫與結果往返',
    probe_context: '上下文長度檢查', probe_output: '最大輸出檢查', probe_vision: '視覺能力檢查',
    probe_pacing: '模型之間冷卻', probe_generic: '正在執行模型檢查',
    probe_paused: '已暫停', probe_call: '次請求', probe_wait_hint: '可用 Key 恢復後會自動繼續。',
    job_paused_toast: '批次檢查已暫停', job_resumed_toast: '批次檢查已繼續', job_cancelled_toast: '批次檢查已取消',
    auto_probe: '每 6 小時自動檢測 (00/06/12/18)',
    auto_probe_tip: '於當地時間 00:00、06:00、12:00、18:00 逐一慢速輪詢所有模型。每次探針請求至少間隔 2.5 秒，維持在 28 RPM 上限以下。',
    rank_speed_title: '即時流量表現',
    rank_speed_desc: '只用真實流量：先看電路狀態，再看 TTFT，最後看端到端 tok/s（供應商回報的 completion tokens ÷ 完整請求時間）。',
    rank_cap_title: '實測能力證據',
    rank_cap_desc: '並列呈現實測事實，不計算綜合分數；缺漏或過期資料會明確標示。',
    evidence_tools: '工具', evidence_bench: '品質基準', evidence_context: '上下文', evidence_vision: '視覺',
    evidence_stability: '穩定度', evidence_not_measured: '未測', evidence_stale: '已過期',
    evidence_yes: '有', evidence_no: '無', evidence_stable: '穩定', evidence_unstable: '不穩',
    evidence_no_live: '尚無即時資料', evidence_facts: '項已記錄事實',
    check_tools: '檢查工具',
    check_tools_tip: '實測串流、工具呼叫、上下文、最大輸出、讀圖與速度（會消耗少許 API 額度）。',
    rank_empty_speed: '尚無完成且含計時資料的真實流量；人工工具探針不拿來排模型速度。',
    rank_empty_cap: '尚未載入模型清單。',
    quality_unmeasured: '未測品質',
    tools_not_tested: '工具尚未檢查', tools_failed: '最新工具檢查失敗', tools_incomplete: '工具檢查不完整',
    tools_expired: '工具檢查已過期', tools_circuit_open: '電路開啟 · 暫時排除',
    evidence_degraded: '降級', explain_degraded: '近期流量偏慢或中斷，目前暫時降級；工具證據仍保留，直到電路開啟才排除。',
    explain_down: '目前熔斷中或連續失敗，建議暫時改用其他模型。',
    explain_tool_failed: '最新工具驗證未通過，不建議用於需要 Tool Calling 的 Coding Agent。',
    explain_fast: '首字快且生成流暢，適合日常寫程式與即時對話。',
    explain_slow: '首字等待較久（深度思考或排隊中），適合複雜推理任務。',
    explain_steady: '已通過工具與串流驗證，表現穩定。',
    selection_label: '模型選擇',
    mode_auto: '自動', mode_fixed: '固定模型',
    mode_auto_tip: '依請求內容分類並照 instradamento.json 的 route 順序選模型',
    mode_fixed_tip: '所有客戶端 alias 都使用同一個固定模型',
    selection_status_auto: '自動路由（預設模型：{model}）',
    selection_status_fixed: '固定模型：{model}',
    selection_team_leases: ' · 團隊綁定 {count}',
    fixed_model_label: '固定模型',
    fixed_apply: '套用', fixed_cancel: '取消',
    fixed_no_model: '請先選擇固定模型',
    mode_auto_toast: '模型選擇：自動路由',
    mode_fixed_toast: '模型選擇：固定',
    cli_mode_label: '範例模型',
    cli_mode_alias: 'openvidia 別名',
    cli_mode_model: '目前模型',
    cli_mode_tip: '別名（建議）：所有 client 都用 openvidia，由 OpenVidia 依請求選模型；目前模型：把範例釘在當前選的模型上，方便直接複製貼上。',
    fallback_label: '後備切換',
    fallback_off: '關閉（嚴格）',
    fallback_off_tip: '不自動更換：模型故障或卡住時如實回傳錯誤（503/504）',
    fallback_on: '開啟（同級或更強）',
    fallback_on_tip: '熔斷、排隊、逾時、404 或圖片被拒時，換成同級或更強的模型；帶圖請求只會落到有視覺證明的模型',
    fallback_on_toast: '後備開啟：故障時自動換模型（全域）',
    fallback_off_toast: '後備關閉：故障如實回傳（全域）',
  },
}

function t(key) {
  return (I18N[lang] && I18N[lang][key]) || I18N.en[key] || key
}

function applyLang(l) {
  lang = l === 'zh' ? 'zh' : 'en'
  const dict = I18N[lang]
  document.documentElement.setAttribute('lang', lang === 'zh' ? 'zh-Hant' : 'en')
  document.querySelectorAll('[data-i18n]').forEach(el => {
    const k = el.getAttribute('data-i18n')
    if (k && dict[k]) el.textContent = dict[k]
  })
  document.querySelectorAll('[data-i18n-title]').forEach(el => {
    const k = el.getAttribute('data-i18n-title')
    if (k && dict[k]) el.title = dict[k]
  })
  const search = $('modelSearch')
  if (search) search.placeholder = dict.search_placeholder
  const btn = $('langToggle')
  if (btn) btn.textContent = lang === 'zh' ? 'EN' : '中文'
  localStorage.setItem('openvidia-lang', lang)
  if (typeof allModels !== 'undefined' && allModels.length) {
    renderModelList()
    renderRankings()
  }
  if (typeof renderSelectionMode === 'function') renderSelectionMode()
  if (typeof renderProbeStatus === 'function' && lastProbeStatus) renderProbeStatus(lastProbeStatus)
}
const langBtn = $('langToggle')
if (langBtn) langBtn.addEventListener('click', () => applyLang(lang === 'zh' ? 'en' : 'zh'))
applyLang(lang)

/* ── View tabs ───────────────────────────────── */
function setViewTab(tab) {
  const bento = document.querySelectorAll('.bento')[0]
  if (bento) bento.setAttribute('data-active-view', tab)
  document.querySelectorAll('[data-view-tab]').forEach(btn => {
    const active = btn.getAttribute('data-view-tab') === tab
    btn.classList.toggle('active', active)
    btn.setAttribute('aria-selected', String(active))
  })
  sessionStorage.setItem('openvidia-view-tab', tab)
}
document.querySelectorAll('[data-view-tab]').forEach(btn => {
  btn.addEventListener('click', () => setViewTab(btn.getAttribute('data-view-tab')))
})
setViewTab(sessionStorage.getItem('openvidia-view-tab') || 'models')

/* ── Bento Dropdowns ────────────────────────── */
document.querySelectorAll('[data-toggle]').forEach(hd => {
  const panel = hd.closest('[data-dropdown]')
  const body = panel.querySelector('[data-body]')
  const open = () => panel.classList.contains('open')
  hd.setAttribute('role', 'button')
  hd.setAttribute('tabindex', '0')
  hd.setAttribute('aria-expanded', String(open()))
  if (body) body.toggleAttribute('inert', !open())
  const toggle = () => {
    const now = panel.classList.toggle('open')
    hd.setAttribute('aria-expanded', String(now))
    if (body) body.toggleAttribute('inert', !now)
  }
  hd.addEventListener('click', toggle)
  hd.addEventListener('keydown', e => {
    if (e.key === 'Enter') toggle()
    if (e.key === ' ') { e.preventDefault(); toggle() }
  })
})

/* ── Running State ──────────────────────────── */
function renderUpstream(up) {
  const badge = $('hUpstream')
  const dot = $('upDot')
  const txt = $('upText')
  if (!badge) return
  const st = (up && up.status) || 'unknown'
  const ms = up && up.latency_ms
  badge.className = `header-stat upstream-badge up-${st}`
  if (st === 'ok') {
    txt.textContent = ms != null ? `${Math.round(ms)}ms` : 'ok'
    badge.title = 'NVIDIA model metadata is reachable; inference availability must be checked separately'
  } else if (st === 'slow') {
    txt.textContent = ms != null ? `slow ${Math.round(ms)}ms` : 'slow'
    badge.title = `NVIDIA metadata is slow (${(up && up.detail) || 'high latency'}); this does not establish inference or key health`
  } else if (st === 'degraded') {
    txt.textContent = `${(up && up.healthy) || 0}/${(up && up.total) || 0} up`
    badge.title = 'Some NVIDIA endpoints are blacklisted after failures; the proxy is still serving through the others'
  } else if (st === 'down') {
    txt.textContent = 'down'
    badge.title = 'Every NVIDIA endpoint is blacklisted after failures; requests wait for the breaker to half-open'
  } else {
    txt.textContent = '…'
    badge.title = 'NVIDIA metadata reachability has not been measured yet'
  }
}

async function updateRunningState() {
  try {
    const st = await api('GET', '/api/status')
    const running = st.running
    $('statusText').textContent = running ? 'Running' : 'Stopped'
    $('statusDot').querySelector('.pulse-dot').className = `pulse-dot ${running ? 'running' : ''}`
    if (st.port) $('portDisplay').textContent = String(st.port)
    $('stopBtn').style.display = running ? '' : 'none'
    $('startBtn').style.display = running ? 'none' : ''
    $('hKeyCount').textContent = `${st.keys || 0} keys`
    renderUpstream(st.upstream)
    teamStatus = st.team || null
    renderSelectionMode()
  } catch (_) {
    $('statusText').textContent = 'Offline'
    $('statusDot').querySelector('.pulse-dot').className = 'pulse-dot'
  }
}

let _statsErrorToastAt = 0
$('stopBtn').addEventListener('click', async () => { try { await api('POST', '/api/stop'); toast('Proxy stopped', 'warn') } catch (e) { toast(e && e.message ? e.message : 'Request failed', 'error') } await updateRunningState() })
$('startBtn').addEventListener('click', async () => { try { await api('POST', '/api/start'); toast('Proxy started', 'ok') } catch (e) { toast(e && e.message ? e.message : 'Request failed', 'error') } await updateRunningState() })

$('restartBtn').addEventListener('click', async () => {
  $('restartBtn').textContent = '⟳…'
  try { await api('POST', '/api/restart'); toast('Restarting…', 'info') } catch (e) { toast(e && e.message ? e.message : 'Request failed', 'error') }
  $('restartBtn').textContent = '⟳'
})

/* ── Stats polling ───────────────────────────── */
$('portDisplay').textContent = '1919'
setInterval(async () => {
  try {
    const s = await api('GET', '/api/stats')
    $('statReqs').textContent = s.requests
    $('statOk').textContent = s.success
    $('statRots').textContent = s.rotations
    const cd = s.cooldowns || 0
    $('statCooldowns').textContent = cd
    $('cdMini').classList.toggle('warn', cd > 0)
    $('hRpm').textContent = `${s.total_rpm || 0} RPM`
    await updateRunningState()
  } catch (e) {
    const now = Date.now()
    if (now - _statsErrorToastAt >= 30000) {
      _statsErrorToastAt = now
      toast(e && e.message ? e.message : 'Request failed', 'error')
    }
  }
}, 2000)

/* ── Starred models (= presets = quick-pick shortlist) ────── */
async function loadPresets() {
  try { const r = await api('GET', '/api/presets'); presets = r.presets || [] } catch (_) { presets = [] }
  renderFilters(); renderModelList()
}
async function savePresets(next) {
  try {
    await api('POST', '/api/presets', { presets: next })
    presets = next
    renderFilters(); renderModelList()
    return true
  } catch (e) { toast(`Could not save favorites: ${e.message}`, 'error'); return false }
}

// Antigravity answers with the catalog or the favorites only (cloudcode_scope.json).
async function loadCloudScope() {
  try {
    const r = await api('GET', '/api/cloudcode-scope')
    $('cloudScopeToggle').checked = r.only_favorites === true
  } catch (_) { $('cloudScopeToggle').checked = false }
}
$('cloudScopeToggle').addEventListener('change', async e => {
  const only = e.target.checked === true
  try {
    await api('POST', '/api/cloudcode-scope', { only_favorites: only })
    toast(only ? 'Antigravity will list your favorites only' : 'Antigravity will list the full catalog', 'ok')
  } catch (err) {
    e.target.checked = !only
    toast(`Could not change the Antigravity list: ${err && err.message ? err.message : 'request failed'}`, 'error')
  }
})

function shortLabel(id) {
  return id.split('/').pop()
}

async function setModel(id) {
  if (catalogLoaded && id && !allModels.some(m => m.id === id)) {
    toast('This model is absent from the current catalog. Refresh or choose another model.', 'error')
    return
  }
  try {
    const result = await api('POST', '/api/model', { model: id })
    activeModel = result.model ?? id
    renderCatalogStatus()
    renderSelectionMode()
    renderModelList(); renderUsage()
    await Promise.all([loadThinking(), loadEffort(), loadFallback()])
    toast(`Model: ${activeModel || 'none'}`, 'ok')
  } catch (e) { toast(`Model change failed: ${e.message}`, 'error') }
}

async function loadModel() {
  try { const r = await api('GET', '/api/model'); activeModel = r.model || ''; renderCatalogStatus() } catch (e) { toast(e && e.message ? e.message : 'Request failed', 'error') }
  loadThinking()
  loadEffort()
  loadFallback()
  loadSelectionMode()
}

document.querySelectorAll('.think-btn').forEach(b => {
  b.addEventListener('click', () => setThinking(b.dataset.think))
})

/* ── Reasoning toggle ─────────────────────────
   A hybrid reasoning model withholds every byte until it finishes thinking.
   The switch is per active model and stored server-side, so all four CLIs
   pick it up without touching their own configs. */
let thinkingMode = 'auto'

function renderThinking() {
  document.querySelectorAll('.think-btn').forEach(b => {
    b.classList.toggle('active', b.dataset.think === thinkingMode)
  })
}

async function loadThinking() {
  try {
    const r = await api('GET', '/api/thinking')
    thinkingMode = r.mode || 'auto'
    renderThinking()
  } catch (e) { toast(e && e.message ? e.message : 'Request failed', 'error') }
}

async function setThinking(mode) {
  try {
    const result = await api('POST', '/api/thinking', { mode })
    thinkingMode = result.mode ?? mode
    renderThinking()
    toast(`Thinking: ${thinkingMode}${activeModel ? ' (' + activeModel + ')' : ''}`, 'ok')
  } catch (e) { toast(`Thinking change failed: ${e.message}`, 'error') }
}

/* ── Reasoning effort ──────────────────────────
   Finer granularity than thinking on/off.
   Kimi K3.1 uses native low/high/max; medium maps to high. */
let reasoningEffort = 'auto'

document.querySelectorAll('.effort-btn').forEach(b => {
  b.addEventListener('click', () => setEffort(b.dataset.effort))
})

function renderEffort() {
  document.querySelectorAll('.effort-btn').forEach(b => {
    b.classList.toggle('active', b.dataset.effort === reasoningEffort)
  })
}

async function loadEffort() {
  try {
    const r = await api('GET', '/api/reasoning-effort')
    reasoningEffort = r.effort || 'auto'
    renderEffort()
  } catch (e) { toast(e && e.message ? e.message : 'Request failed', 'error') }
}

async function setEffort(effort) {
  try {
    const result = await api('POST', '/api/reasoning-effort', { effort })
    reasoningEffort = result.effort ?? effort
    renderEffort()
    toast(`Effort: ${reasoningEffort}${activeModel ? ' (' + activeModel + ')' : ''}`, 'ok')
  } catch (e) { toast(`Effort change failed: ${e.message}`, 'error') }
}

/* ── Selection mode (auto routes vs fixed model) ──
   Auto follows instradamento.json route order and the equal-or-stronger
   fallback chain. Fixed pins one model for every alias; the fallback toggle
   above (its own row, both modes) writes the global /api/fallback default. */
function renderSelectionMode() {
  document.querySelectorAll('.mode-btn').forEach(b => {
    const active = b.dataset.mode === selectionMode
    b.classList.toggle('active', active)
    b.classList.toggle('pending', fixedPanelOpen && selectionMode !== 'fixed' && b.dataset.mode === 'fixed')
  })
  const panel = $('fixedPanel')
  if (panel) panel.classList.toggle('hidden', !fixedPanelOpen)
  const status = $('selectionStatus')
  if (status) {
    const model = activeModel || 'none'
    let text = selectionMode === 'fixed'
      ? t('selection_status_fixed').replace('{model}', model)
      : t('selection_status_auto').replace('{model}', model)
    if (selectionMode === 'auto' && teamStatus && Number.isFinite(teamStatus.team_pins)) {
      text += t('selection_team_leases').replace('{count}', String(teamStatus.team_pins))
      const distribution = Object.entries(teamStatus.team_by_model || {})
        .map(([name, count]) => `${name}: ${count}`).join(' · ')
      if (distribution) status.setAttribute('title', distribution)
      else if (status.removeAttribute) status.removeAttribute('title')
    } else if (status.removeAttribute) {
      status.removeAttribute('title')
    }
    status.textContent = text
  }
}

async function loadSelectionMode() {
  try {
    const r = await api('GET', '/api/selection-mode')
    selectionMode = r.mode === 'fixed' ? 'fixed' : 'auto'
  } catch (e) { toast(e && e.message ? e.message : 'Request failed', 'error') }
  fixedPanelOpen = selectionMode === 'fixed'
  renderSelectionMode()
  if (fixedPanelOpen) renderFixedModelOptions()
}

document.querySelectorAll('.mode-btn').forEach(b => {
  b.addEventListener('click', () => selectMode(b.dataset.mode))
})

async function selectMode(mode) {
  if (mode === 'fixed') {
    openFixedPanel()
    return
  }
  if (mode !== 'auto') return
  try {
    const r = await api('POST', '/api/selection-mode', { mode: 'auto' })
    selectionMode = r.mode === 'fixed' ? 'fixed' : 'auto'
    fixedPanelOpen = false
    renderSelectionMode()
    toast(t('mode_auto_toast'), 'ok')
  } catch (e) { toast(`Selection mode change failed: ${e.message}`, 'error') }
}

function renderFixedModelOptions() {
  const sel = $('fixedModelSelect')
  if (!sel) return
  const previous = sel.value
  const ids = allModels
    .filter(m => m.id && m.id !== 'openvidia' && !m.unavailable)
    .map(m => m.id)
  if (activeModel && !ids.includes(activeModel)) ids.unshift(activeModel)
  if (!ids.length && activeModel) ids.push(activeModel)
  sel.innerHTML = ''
  for (const id of ids) {
    const opt = document.createElement('option')
    opt.value = id
    opt.textContent = id
    sel.appendChild(opt)
  }
  if (previous && ids.includes(previous)) sel.value = previous
  else if (activeModel && ids.includes(activeModel)) sel.value = activeModel
  else if (ids.length) sel.value = ids[0]
}

function openFixedPanel() {
  fixedPanelOpen = true
  const sel = $('fixedModelSelect')
  if (sel) sel.value = activeModel || ''
  renderFixedModelOptions()
  renderFallback()
  renderSelectionMode()
  if (sel && sel.focus) sel.focus()
}

function closeFixedPanel() {
  fixedPanelOpen = false
  renderSelectionMode()
}

async function applyFixedSelection() {
  const sel = $('fixedModelSelect')
  const model = (sel && sel.value) || activeModel
  if (!model) { toast(t('fixed_no_model'), 'error'); return }
  try {
    if (model !== activeModel) {
      const result = await api('POST', '/api/model', { model })
      activeModel = result.model ?? model
    }
    const r = await api('POST', '/api/selection-mode', { mode: 'fixed' })
    selectionMode = r.mode === 'auto' ? 'auto' : 'fixed'
    fixedPanelOpen = false
    renderSelectionMode()
    renderCatalogStatus()
    renderModelList(); renderUsage()
    await Promise.all([loadThinking(), loadEffort(), loadFallback()])
    toast(`${t('mode_fixed_toast')}: ${activeModel}`, 'ok')
  } catch (e) { toast(`Fixed model change failed: ${e.message}`, 'error') }
}

const applyFixedBtn = $('applyFixedBtn')
if (applyFixedBtn) applyFixedBtn.addEventListener('click', applyFixedSelection)
const cancelFixedBtn = $('cancelFixedBtn')
if (cancelFixedBtn) cancelFixedBtn.addEventListener('click', closeFixedPanel)

/* ── Fallback toggle ───────────────────────────
   Visible in both modes. Writes the global default (`global: true`): routing
   sends requests to many models, so a per-model setting would cover one model
   only. The click applies immediately; the legacy `auto` value read by old
   configs is normalised to `on` by the server. */
let fallbackMode = 'off'

document.querySelectorAll('.fallback-btn').forEach(b => {
  b.addEventListener('click', () => setFallback(b.dataset.fallback))
})

function renderFallback() {
  document.querySelectorAll('.fallback-btn').forEach(b => {
    b.classList.toggle('active', b.dataset.fallback === fallbackMode)
  })
}

async function loadFallback() {
  try {
    const r = await api('GET', '/api/fallback?global=1')
    fallbackMode = r.fallback === 'on' || r.fallback === 'auto' ? 'on' : 'off'
    renderFallback()
  } catch (e) { toast(e && e.message ? e.message : 'Request failed', 'error') }
}

async function setFallback(mode) {
  const value = mode === 'on' ? 'on' : 'off'
  try {
    const r = await api('POST', '/api/fallback', { fallback: value, global: true })
    fallbackMode = r.fallback === 'on' || r.fallback === 'auto' ? 'on' : 'off'
    renderFallback()
    toast(t(fallbackMode === 'on' ? 'fallback_on_toast' : 'fallback_off_toast'), 'ok')
  } catch (e) { toast(`Fallback change failed: ${e.message}`, 'error') }
}

/* ── Models browser ──────────────────────────── */
const FILTERS = ['tested', 'recent', 'starred', 'all']

// Logo of the model family, or a colored monogram when no logo is bundled yet.
function modelMark(m) {
  const fam = String(m.id || '').split('/')[0] || m.owned_by || ''
  if (typeof m.logo === 'string' && /^\/logos\/[\w.-]+$/.test(m.logo)) {
    const wrap = document.createElement('span')
    wrap.className = 'model-logo'
    const img = document.createElement('img')
    img.src = m.logo
    img.alt = ''
    img.width = 20
    img.height = 20
    img.loading = 'lazy'
    img.decoding = 'async'
    wrap.appendChild(img)
    wrap.title = fam
    return wrap
  }
  if (!fam) return null
  const mark = document.createElement('span')
  mark.className = 'model-mark'
  mark.textContent = fam.slice(0, 1).toUpperCase()
  mark.title = fam
  let hash = 0
  for (const ch of fam) hash = (hash * 31 + ch.charCodeAt(0)) % 360
  mark.style.background = `hsl(${hash} 62% 42%)`
  return mark
}

function healthDegradedCount(h) {
  if (!h) return 0
  return (Number(h.consecutive_failures) || 0) + (Number(h.slow_streak) || 0)
}

function validationState(model) {
  const evidence = model.validation
  if (!evidence || typeof evidence !== 'object') return { eligible: false, kind: '', label: t('tools_not_tested'), detail: 'Use Check tools for streaming and a tool-result round trip.' }
  const tested = Date.parse(evidence.tested_at)
  const expires = Date.parse(evidence.expires_at)
  const now = Date.now()
  const fresh = Number.isFinite(tested) && Number.isFinite(expires) && tested <= now && expires > now && expires > tested
  const checksPassed = evidence.stream === true && evidence.tool_call === true && evidence.tool_result === true
  // Capability evidence is separate from transient traffic health. A single
  // slow/cut-off stream is a warning, not proof that tools stopped working.
  // Only an open circuit removes a fresh capability proof from Tested tools.
  const unhealthy = Boolean(model.health?.circuit_open)
  const degraded = !unhealthy && healthDegradedCount(model.health) > 0
  const recorded = Number.isFinite(tested) ? `Checked ${new Date(tested).toLocaleString()}` : 'Check time unavailable'
  const reason = typeof evidence.reason === 'string' ? evidence.reason.replaceAll('_', ' ') : ''
  if (evidence.status === 'failed') return { eligible: false, kind: 'failed', label: t('tools_failed'), detail: `${recorded}${reason ? ': ' + reason : ''}. Run Check tools again.` }
  if (evidence.status !== 'passed' || !checksPassed) return { eligible: false, kind: 'warn', label: t('tools_incomplete'), detail: `${recorded}. Streaming, tool call and tool result must all pass.` }
  if (!fresh) return { eligible: false, kind: 'warn', label: t('tools_expired'), detail: `${recorded}. Run Check tools to refresh the evidence.` }
  if (unhealthy) return { eligible: false, kind: 'failed', label: t('tools_circuit_open'), detail: `${recorded}; the model circuit is open after repeated failures. Capability evidence remains saved and Tested tools returns when the circuit recovers.` }
  return { eligible: true, degraded, kind: 'passed', label: t('tools_passed'), detail: `${recorded}; valid until ${new Date(expires).toLocaleString()}. Streaming, tool call and tool result passed; this is not a coding-quality benchmark.${degraded ? ' Recent traffic is degraded; capability evidence remains valid until the circuit opens.' : ''}`, opencode: evidence.opencode === true }
}
function getFilteredModels() {
  let list
  if (modelFilter === 'tested') {
    list = allModels.filter(m => m.id !== 'openvidia' && validationState(m).eligible)
      .sort((a, b) => Date.parse(b.validation.tested_at) - Date.parse(a.validation.tested_at) || a.id.localeCompare(b.id))
  } else if (modelFilter === 'recent') {
    // Official update dates measure recency, never relative model strength.
    list = allModels.filter(m => m.id !== 'openvidia' && m.catalog?.endpoint_kind === 'free_chat' && Number.isFinite(Date.parse(m.catalog.updated_at)))
      .sort((a, b) => Date.parse(b.catalog.updated_at) - Date.parse(a.catalog.updated_at) || a.id.localeCompare(b.id))
  } else if (modelFilter === 'starred') {
    // in the order they were starred
    list = presets.map(id => allModels.find(m => m.id === id) || { id, owned_by: '', unavailable: catalogLoaded })
  } else {
    list = [...allModels]
  }
  const q = ($('modelSearch').value || '').toLowerCase()
  if (q) list = list.filter(m => [m.id, m.catalog?.display_name || '', ...(Array.isArray(m.catalog?.use_cases) ? m.catalog.use_cases : [])].some(value => String(value).toLowerCase().includes(q)))
  // Keep Recent strictly ordered by official date; the header shows the active model.
  if (activeModel && modelFilter !== 'recent') {
    const i = list.findIndex(m => m.id === activeModel)
    if (i > 0) { const [a] = list.splice(i, 1); list.unshift(a) }
  }
  return list
}

function renderFilters() {
  const c = $('modelFilters'); c.innerHTML = ''
  FILTERS.forEach(f => {
    const b = document.createElement('button')
    b.className = `browser-filter ${f === modelFilter ? 'active' : ''}`
    if (f === 'tested') { b.textContent = 'Tested tools'; b.title = 'Fresh successful streaming, tool-call and tool-result checks; not a model-strength ranking' }
    else if (f === 'recent') { b.textContent = 'Recent'; b.title = 'Recent free chat API models from NVIDIA Build, ordered by official update date; recency is not a quality ranking' }
    else if (f === 'starred') b.innerHTML = `★ Favorites <span class="filter-count">${presets.length}</span>`
    else b.textContent = 'All'
    b.onclick = () => { modelFilter = f; renderFilters(); renderModelList(); renderCatalogStatus() }
    c.appendChild(b)
  })
}

function renderCatalogStatus() {
  const absent = catalogLoaded && activeModel && !allModels.some(m => m.id === activeModel)
  $('activeModelDisplay').textContent = (activeModel || 'none') + (absent ? ' : unavailable in catalog' : '')
  renderSelectionMode()
  const status = $('catalogStatus')
  status.className = `catalog-status${catalogError || absent ? ' warn' : ''}`
  const freshness = catalogRefreshedAt ? `Catalog refreshed ${catalogRefreshedAt.toLocaleTimeString()}` : 'Catalog not loaded'
  status.textContent = catalogError
    ? `${freshness}: refresh failed; showing the last successful catalog. ${catalogError}`
    : `${freshness}${absent ? ' : choose another active model; it is no longer listed.' : ''}`
  const count = allModels.filter(m => m.id !== 'openvidia' && m.catalog?.endpoint_kind === 'free_chat' && Number.isFinite(Date.parse(m.catalog.updated_at))).length
  const officialTime = Date.parse(catalogMetadata.refreshed_at)
  $('catalogInfo').textContent = modelFilter === 'tested'
    ? `${allModels.filter(m => m.id !== 'openvidia' && validationState(m).eligible).length} models have fresh tool checks. OpenCode has a separate client-test badge. Use Check tools in Recent or All. No quality ranking.`
    : count
    ? `Recent: ${count} free chat API models from NVIDIA Build’s latest page. Ordered by update date, not benchmark strength.${Number.isFinite(officialTime) ? ' Metadata checked ' + new Date(officialTime).toLocaleString() + '.' : ''}${catalogMetadata.stale ? ' Metadata is stale; showing the last successful refresh.' : ''} All contains the full API catalog.`
    : 'Recent metadata is unavailable. Open All for the complete API catalog; previews without API access are not selectable.'
  $('catalogInfo').className = `catalog-status${catalogMetadata.stale || !count ? ' warn' : ''}`
}

async function fetchModels() {
  if (catalogFetchPending) return
  catalogFetchPending = true
  const controller = new AbortController()
  const deadline = setTimeout(() => controller.abort(), 15000)
  try {
    const r = await fetch('/v1/models', { signal: controller.signal })
    if (!r.ok) throw new Error(`HTTP ${r.status}`)
    const d = await r.json()
    const models = d.data || d.models
    if (!Array.isArray(models) || models.some(m => !m || typeof m.id !== 'string')) throw new Error('Invalid model catalog')
    allModels = models.map(m => ({ ...m, owned_by: m.owned_by || '', health: m.health || null, failovers_24h: m.failovers_24h || 0 }))
    catalogMetadata = d.catalog && typeof d.catalog === 'object' ? d.catalog : {}
    catalogLoaded = true
    catalogRefreshedAt = new Date()
    catalogError = ''
    await loadModel()
    renderFilters(); renderModelList(); renderUsage()
  } catch (e) {
    catalogError = e.name === 'AbortError' ? 'Request timed out' : e.message
    if (!catalogLoaded) $('modelList').textContent = 'Catalog unavailable. Retrying automatically.'
  } finally {
    clearTimeout(deadline)
    catalogFetchPending = false
  }
  renderCatalogStatus()
}
$('refreshModelsBtn').addEventListener('click', e => { e.stopPropagation(); fetchModels() })
// Refresh the catalog every 60s: NVIDIA removes/renames models without notice,
// and the list has to follow along without a page reload.
setInterval(fetchModels, 60000)

async function testModel(id, btn) {
  btn.className = 'browser-test testing'; btn.textContent = '…'
  const r = document.createElement('div'); r.className = 'test-result'
  btn.parentElement.parentElement.after(r)
  try {
    const res = await api('POST', '/api/test-model', { model: id })
    if (res.ok) { r.className = 'test-result ok'; r.textContent = `✓ ${String(res.response || '').slice(0, 80)}`; btn.className = 'browser-test done'; btn.textContent = '✓' }
    else { r.className = 'test-result fail'; r.textContent = `✗ ${serverMessage(res, 'Availability check failed')}`.slice(0, 120); btn.className = 'browser-test fail'; btn.textContent = '✗' }
  } catch (e) { r.className = 'test-result fail'; r.textContent = `✗ ${e.message.slice(0, 80)}`; btn.className = 'browser-test fail'; btn.textContent = '✗' }
  setTimeout(() => r.remove(), 8000)
  setTimeout(() => { btn.className = 'browser-test'; btn.textContent = '▶' }, 5000)
}

async function validateModel(id, button) {
  button.disabled = true
  button.textContent = t('checking')
  try {
    const result = await api('POST', '/api/validate-model', { model: id })
    if (!result.validation || typeof result.validation !== 'object') throw new Error('Server did not return tool-check evidence')
    const model = allModels.find(m => m.id === id)
    if (model && result.validation) model.validation = result.validation
    const state = validationState(model || { validation: result.validation })
    toast(state.eligible ? `${t('tools_passed')}: ${id}` : `${state.label}: ${id}`, state.eligible ? 'ok' : 'warn')
    renderModelList(); renderCatalogStatus()
  } catch (e) { toast(`${t('tool_check_failed')}: ${e.message}`, 'error') }
  finally {
    button.disabled = false
    button.textContent = t('check_tools')
    await fetchModels()
  }
}

function explainModel(m, proof, bench) {
  const h = m.health
  if (h && h.circuit_open) return t('explain_down')
  if (m.validation && m.validation.status === 'failed') return t('explain_tool_failed')
  if (h && healthDegradedCount(h) > 0) return t('explain_degraded')
  // Prefer real traffic. A synthetic proof may provide a rough first-reply
  // hint when there is no traffic yet, but never supplies model tok/s.
  const ttftS = h && Number.isFinite(h.p95_ttft_s) ? h.p95_ttft_s
    : (h && Number.isFinite(h.median_ttft) ? h.median_ttft
      : (proof && Number.isFinite(proof.ttft_ms) ? proof.ttft_ms / 1000 : null))
  const tps = h && Number.isFinite(h.tokens_per_s) ? h.tokens_per_s : null
  if (ttftS !== null && ttftS > 8) return t('explain_slow')
  if (ttftS !== null && ttftS <= 2.5 && (tps === null || tps >= 30)) return t('explain_fast')
  if ((proof && proof.tools === true) || (bench && Number.isFinite(bench.quality))) return t('explain_steady')
  return ''
}

function formatTokens(n) {
  if (!Number.isFinite(n) || n <= 0) return ''
  return n >= 1000 ? `${Math.round(n / 1000)}k` : String(n)
}

function renderModelList() {
  const f = getFilteredModels()
  $('modelCount').textContent = `${f.length} / ${allModels.length}`
  if (!f.length) {
    const hint = modelFilter === 'tested'
      ? 'No fresh passing tool checks. Open Recent or All and click Check tools. An availability response alone does not qualify.'
      : modelFilter === 'recent'
      ? 'No recent API models with official metadata. Open All to browse the complete catalog.'
      : modelFilter === 'starred'
      ? 'No starred models: tap ☆ on any model in All'
      : 'No models found'
    $('modelList').innerHTML = `<div class="browser-empty">${hint}</div>`
    renderRankings()
    return
  }
  $('modelList').innerHTML = ''
  f.forEach(m => {
    const item = document.createElement('div')
    item.className = `browser-item ${m.id === activeModel ? 'active' : ''}${m.unavailable ? ' unavailable' : ''}`
    item.setAttribute('role', 'button')
    if (m.unavailable) {
      item.setAttribute('tabindex', '-1')
      item.setAttribute('aria-disabled', 'true')
    } else {
      item.setAttribute('tabindex', '0')
    }
    item.addEventListener('keydown', e => {
      if (m.unavailable) return
      if (e.key === 'Enter') setModel(m.id)
      if (e.key === ' ') { e.preventDefault(); setModel(m.id) }
    })
    // m.id / m.owned_by / m.health come straight from the upstream /v1/models
    // response (enriched by the proxy with ModelHealth). Remote data never
    // becomes markup.
    const info = document.createElement('div'); info.className = 'browser-info'
    const logo = modelMark(m)
    if (logo) info.appendChild(logo)
    const officialName = typeof m.catalog?.display_name === 'string' ? m.catalog.display_name : ''
    const nm = document.createElement('span'); nm.className = 'browser-name'; nm.textContent = officialName || m.id
    info.appendChild(nm)
    if (officialName && officialName !== m.id) {
      const id = document.createElement('span'); id.className = 'browser-id'; id.textContent = m.id
      info.appendChild(id)
    }
    const updated = Date.parse(m.catalog?.updated_at)
    if (Number.isFinite(updated)) {
      const date = document.createElement('span'); date.className = 'browser-date'
      date.textContent = `Updated ${new Date(updated).toISOString().slice(0, 10)}`
      date.title = 'Official NVIDIA Build update date; not a benchmark or release-date guarantee'
      info.appendChild(date)
    }
    if (Array.isArray(m.catalog?.use_cases) && m.catalog.use_cases.length) {
      const tags = document.createElement('span'); tags.className = 'browser-use-cases'
      tags.textContent = m.catalog.use_cases.slice(0, 3).join(' · ')
      tags.title = m.catalog.use_cases.join(' · ')
      info.appendChild(tags)
    }
    // The vendor sits in the metadata line, third column of .browser-info,
    // before the validation badges: the row keeps one meta line.
    if (m.owned_by) {
      const ow = document.createElement('span'); ow.className = 'browser-owner'; ow.textContent = m.owned_by
      info.appendChild(ow)
    }
    const benchRow = benchByModel.get(m.id)
    const proof = proofsByModel.get(m.id)
    const note = explainModel(m, proof, benchRow)
    if (note) {
      const ex = document.createElement('span')
      ex.className = 'model-explain'
      ex.textContent = note
      info.appendChild(ex)
    }
    const evidence = validationState(m)
    const result = document.createElement('span'); result.className = `validation-badge ${evidence.kind}`
    const checkedAt = Date.parse(m.validation?.tested_at)
    const expiresAt = Date.parse(m.validation?.expires_at)
    result.textContent = evidence.label + (Number.isFinite(checkedAt) ? ` · checked ${new Date(checkedAt).toLocaleTimeString()}` : '')
    if (evidence.eligible && Number.isFinite(expiresAt)) result.textContent += ` · expires ${new Date(expiresAt).toLocaleTimeString()}`
    result.title = evidence.detail
    info.appendChild(result)
    if (evidence.opencode) {
      const client = document.createElement('span'); client.className = 'validation-badge passed'
      client.textContent = 'OpenCode client passed'; client.title = evidence.detail
      info.appendChild(client)
    }
    const h = m.health
    if (h && (h.requests > 0 || h.circuit_open)) {
      const hb = document.createElement('span')
      if (h.circuit_open) {
        hb.className = 'health-badge health-bad'
        hb.textContent = 'circuit open'
      } else {
        hb.className = 'health-badge'
        const ttft = Number.isFinite(h.p95_ttft_s) ? `${h.p95_ttft_s}s p95` : (Number.isFinite(h.median_ttft) ? `${h.median_ttft}s TTFT` : '')
        const tps = Number.isFinite(h.tokens_per_s) ? `${h.tokens_per_s.toFixed(1)} tok/s E2E` : ''
        hb.textContent = [ttft, tps].filter(Boolean).join(' · ') || `${h.requests} req`
      }
      info.appendChild(hb)
    }
    if (proof) {
      const bits = []
      if (Number.isFinite(proof.ttft_ms)) bits.push(`probe TTFT ${(proof.ttft_ms / 1000).toFixed(2)}s`)
      if (Number.isFinite(proof.context_tokens)) bits.push(`ctx ${formatTokens(proof.context_tokens)}`)
      if (Number.isFinite(proof.max_output_tokens)) bits.push(`out ${formatTokens(proof.max_output_tokens)}`)
      if (proof.vision === true) bits.push('Vision')
      if (bits.length) {
        const pb = document.createElement('span')
        pb.className = 'health-badge'
        pb.textContent = bits.join(' · ')
        info.appendChild(pb)
      }
    }
    if (benchRow && Number.isFinite(benchRow.quality)) {
      const bb = document.createElement('span')
      bb.className = 'health-badge'
      bb.textContent = `bench ${benchRow.quality.toFixed(2)}`
      info.appendChild(bb)
    }
    item.appendChild(info)
    if (m.unavailable) {
      const badge = document.createElement('span'); badge.className = 'health-badge health-bad'; badge.textContent = 'not listed'; item.appendChild(badge)
      item.title = 'Absent from the current catalog. Remove this favorite or wait for a refresh.'
    }
    // Health badge: open circuit (model down) or high failure rate
    // (model degraded) → the problem is NVIDIA, not the keys.
    if (m.health) {
      const h = m.health
      let cls = '', label = ''
      if (h.circuit_open) { cls = 'health-bad'; label = 'down' }
      else if (healthDegradedCount(h) > 0) { cls = 'health-slow'; label = lang === 'zh' ? `降級 ×${healthDegradedCount(h)}` : `degraded ×${healthDegradedCount(h)}` }
      else if (h.median_ttft > 5 && h.requests >= 4) { cls = 'health-slow'; label = `slow ${Math.round(h.median_ttft)}s` }
      if (cls) {
        const hb = document.createElement('span')
        hb.className = `health-badge ${cls}`; hb.textContent = label
        hb.title = `${h.requests} req · ${Math.round(h.failure_rate * 100)}% fail · median ttft ${Math.round(h.median_ttft)}s: upstream NVIDIA, not your keys`
        item.appendChild(hb)
      }
    }
    // Requests meant for this model that another model answered in the last 24h.
    if (m.failovers_24h > 0) {
      const fb = document.createElement('span')
      fb.className = 'health-badge health-slow'; fb.textContent = `${m.failovers_24h} failover${m.failovers_24h === 1 ? '' : 's'} 24h`
      fb.title = 'Requests for this model answered by another model (queue, open circuit or failed rotation). See failover.jsonl.'
      item.appendChild(fb)
    }
    const acts = document.createElement('div'); acts.className = 'browser-acts'
    const validate = document.createElement('button'); validate.className = 'browser-validate'; validate.textContent = t('check_tools')
    validate.title = t('check_tools_tip')
    validate.disabled = Boolean(m.unavailable)
    validate.onclick = e => { e.stopPropagation(); validateModel(m.id, validate) }
    acts.appendChild(validate)
    const starred = presets.includes(m.id)
    const star = document.createElement('button')
    star.className = `browser-star ${starred ? 'on' : ''}`
    star.textContent = starred ? '★' : '☆'
    star.title = starred ? 'Unstar: remove from shortlist' : 'Star: add to shortlist'
    star.onclick = async e => {
      e.stopPropagation()
      const next = starred ? presets.filter(x => x !== m.id) : [...presets, m.id]
      if (await savePresets(next)) toast(`${starred ? 'Unstarred' : 'Starred'} ${shortLabel(m.id)}`, 'ok')
    }
    acts.appendChild(star)
    item.appendChild(acts)
    if (!m.unavailable) {
      const chk = document.createElement('input')
      chk.type = 'checkbox'
      chk.className = 'model-chk'
      chk.checked = selectedModels.has(m.id)
      chk.setAttribute('aria-label', `Select ${m.id}`)
      chk.onclick = e => {
        e.stopPropagation()
        if (chk.checked) selectedModels.add(m.id)
        else selectedModels.delete(m.id)
      }
      item.appendChild(chk)
    }
    if (!m.unavailable) item.onclick = () => setModel(m.id)
    $('modelList').appendChild(item)
  })
  renderRankings()
}
$('modelSearch').addEventListener('input', renderModelList)

/* ── Key management: CRUD + filters ──────────── */
function copyToClipboard(t) { navigator.clipboard.writeText(t).then(() => toast('Key copied', 'ok')).catch(() => {}) }

/* Keys live server-side. The page only ever holds masked strings, so copying
   asks for the one key it needs, when the user asks for it. */
async function copyKey(i) {
  try {
    const d = await api('POST', '/api/keys/reveal', { index: i })
    if (d.ok) copyToClipboard(d.key); else toast(d.error || 'Reveal failed', 'error')
  } catch (e) { toast(`Reveal failed: ${e.message}`, 'error') }
}

async function removeKey(i) {
  try {
    const d = await api('POST', '/api/keys/remove', { index: i })
    if (!d.ok) return toast(d.error || 'Remove failed', 'error')
    keys = d.keys || []
    toast('Key removed', 'warn')
    renderKeys(await api('GET', '/api/keys/stats').catch(() => null))
  } catch (e) { toast(`Remove failed: ${e.message}`, 'error') }
}
function timeAgo(ts) { if (!ts) return ''; const s = Math.floor(Date.now() / 1000 - ts); if (s < 60) return `${s}s`; if (s < 3600) return `${Math.floor(s / 60)}m`; return `${Math.floor(s / 3600)}h` }

function keyStatus(k, i, stats) {
  const s = stats ? stats[String(i)] : null
  if (s && s.cooldown > 0) return 'cooldown'
  if (s && s.success > 0) return 'fresh'
  return 'idle'
}

function updateFilterCounts(stats) {
  if (!stats) return
  const sm = stats.key_stats || {}
  let active = 0, cooldown = 0, fresh = 0, idle = 0
  keys.forEach((k, i) => {
    const st = keyStatus(k, i, sm)
    if (st === 'cooldown') cooldown++
    else if (st === 'fresh') fresh++
    else idle++
    if (i === stats.active_index) active++
  })
  $('fAll').textContent = keys.length
  $('fActive').textContent = active
  $('fCooldown').textContent = cooldown
  $('fFresh').textContent = fresh
  $('fIdle').textContent = idle
}

function renderKeys(data) {
  _lastKeyStats = data
  const list = $('keysList')
  list.innerHTML = ''
  $('keyCount').textContent = String(keys.length)
  const ai = data ? data.active_index : -1
  const sm = data ? data.key_stats || {} : {}
  updateFilterCounts(data)
  let shown = 0
  keys.forEach((k, i) => {
    const s = sm[String(i)]
    const status = keyStatus(k, i, sm)
    if (keyFilter !== 'all' && keyFilter !== status && !(keyFilter === 'active' && i === ai)) return
    shown++
    const isCd = s && s.cooldown > 0
    const row = document.createElement('div')
    row.className = `key-row ${i === ai ? 'active' : ''}`
    const dot = document.createElement('span')
    dot.className = `key-dot key-${status}`
    row.appendChild(dot)
    const val = document.createElement('button')
    val.className = 'key-val'; val.textContent = k; val.title = 'Click to copy'
    val.setAttribute('aria-label', 'Copy key')
    val.onclick = () => copyKey(i)
    row.appendChild(val)
    const acts = document.createElement('div'); acts.className = 'key-acts'
    if (i === ai) { const b = document.createElement('span'); b.className = `key-badge ${isCd ? 'cd' : ''}`; b.textContent = isCd ? '⏳' : 'active'; acts.appendChild(b) }
    const info = document.createElement('span'); info.className = 'key-info'
    if (isCd) { info.textContent = `⏳ ${Math.ceil(s.cooldown)}s`; info.title = s.cooldown_reason || '' }
    else if (s && s.requests > 0) { info.textContent = `${s.success}✓${s.failed > 0 ? ' ' + s.failed + '✗' : ''} ${timeAgo(s.last_used)}`; info.title = s.last_error || '' }
    else { info.textContent = 'idle' }
    acts.appendChild(info)
    const cp = document.createElement('button'); cp.className = 'key-act'; cp.innerHTML = '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>'; cp.setAttribute('aria-label', 'Copy key'); cp.title = 'Copy'; cp.onclick = () => copyKey(i)
    acts.appendChild(cp)
    const del = document.createElement('button'); del.className = 'key-act danger'; del.innerHTML = '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><polyline points="3 6 5 6 21 6"/><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6m3 0V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/></svg>'; del.setAttribute('aria-label', 'Delete key'); del.title = 'Remove'; del.onclick = () => { if (confirm('Delete this key?')) removeKey(i) }
    acts.appendChild(del)
    row.appendChild(acts)
    list.appendChild(row)
  })
  const empty = $('keysEmpty')
  if (shown === 0) {
    empty.classList.remove('hidden')
    // Zero keys at all keeps the original text; the filter text only appears when keys exist.
    const filtered = keys.length > 0
    empty.querySelector('.empty-ttl').textContent = filtered ? 'No keys match this filter' : 'No keys loaded'
    empty.querySelector('.empty-desc').textContent = filtered ? 'Choose another filter above' : 'Add keys with the button above'
  } else {
    empty.classList.add('hidden')
  }
}

async function pollKeyStats() {
  try {
    const data = await api('GET', '/api/keys/stats')
    renderKeys(data)
  } catch (e) {
    const now = Date.now()
    if (now - _statsErrorToastAt >= 30000) {
      _statsErrorToastAt = now
      toast(e && e.message ? e.message : 'Request failed', 'error')
    }
  }
}


/* ── Key filter buttons ──────────────────────── */
document.querySelectorAll('.key-filter').forEach(btn => {
  btn.addEventListener('click', () => {
    keyFilter = btn.dataset.filter
    document.querySelectorAll('.key-filter').forEach(b => b.classList.toggle('active', b === btn))
    renderKeys(_lastKeyStats)
  })
})

/* ── Add key form (single or batch multi-line) ── */
$('addKeyBtn').addEventListener('click', () => { $('keyAddForm').classList.remove('hidden'); $('newKeyInput').value = ''; $('newKeyInput').focus() })
$('cancelAddKeyBtn').addEventListener('click', () => $('keyAddForm').classList.add('hidden'))
$('confirmAddKeyBtn').addEventListener('click', async () => {
  const entries = $('newKeyInput').value.split(/[\r\n,]+/).map(s => s.trim()).filter(Boolean)
  if (!entries.length) return toast('Enter a key', 'warn')
  let added = 0
  let lastError = ''
  try {
    for (const v of entries) {
      try {
        const d = await api('POST', '/api/keys/add', { key: v })
        if (d.ok) {
          keys = d.keys || []
          added++
        } else {
          lastError = d.error || 'Add failed'
        }
      } catch (err) {
        lastError = err.message
      }
    }
    if (added > 0) {
      $('keyAddForm').classList.add('hidden')
      const failed = entries.length - added
      toast(
        entries.length === 1 ? 'Key added' : (failed ? `Added ${added} key(s), ${failed} failed` : `Added ${added} key(s)`),
        failed ? 'warn' : 'ok'
      )
      renderKeys(await api('GET', '/api/keys/stats').catch(() => null))
    } else {
      toast(`Add failed: ${lastError || 'invalid key'}`, 'error')
    }
  } catch (e) { toast(`Add failed: ${e.message}`, 'error') }
})
$('newKeyInput').addEventListener('keydown', e => {
  if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) $('confirmAddKeyBtn').click()
})

/* ── Log ────────────────────────────────────── */
$('clearLogBtn').addEventListener('click', () => { $('logArea').innerHTML = '<div class="log-empty">Cleared</div>'; _logEntries = 0; $('logCount').textContent = '0' })

function appendLog(level, msg, timestamp) {
  const occurred = typeof timestamp === 'number' && Number.isFinite(timestamp) ? new Date(timestamp * 1000) : null
  const knownTime = occurred && Number.isFinite(occurred.getTime())
  const t = knownTime ? occurred.toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit', second: '2-digit' }) : 'unknown'
  const el = document.createElement('div')
  el.className = `log-entry ${level}`
  const time = document.createElement('span'); time.className = 'log-time'; time.textContent = t; time.title = knownTime ? occurred.toISOString() : 'Event timestamp unavailable'
  const text = document.createElement('span'); text.className = 'log-msg'; text.textContent = msg
  el.appendChild(time); el.appendChild(text)
  const e = $('logArea').querySelector('.log-empty')
  if (e) e.remove()
  $('logArea').appendChild(el)
  while ($('logArea').children.length > 500) $('logArea').removeChild($('logArea').children[0])
  $('logArea').scrollTop = $('logArea').scrollHeight
  _logEntries = $('logArea').children.length; $('logCount').textContent = _logEntries
  $('logDot').className = 'log-dot active'
  clearTimeout($('logDot')._timer)
  $('logDot')._timer = setTimeout(() => { $('logDot').className = 'log-dot' }, 2000)
}

// EventSource cannot set request headers, which is the reason the middleware
// accepts ?token= as well as the header.
if (controlToken) {
  new EventSource(`/api/logs/stream?token=${encodeURIComponent(controlToken)}`).onmessage = e => {
    try {
      const { msg, timestamp } = JSON.parse(e.data)
      if (typeof msg !== 'string') return
      let level = 'info'
      if (/cooldown|429|rate.limit|⏳/.test(msg)) level = 'cooldown'
      else if (/error|Error|✗|failed/.test(msg)) level = 'error'
      else if (/OK|✔|✓|revived/.test(msg)) level = 'ok'
      appendLog(level, msg, timestamp)
    } catch (_) {
      // malformed log frame: skip silently
    }
  }
}

/* ── CLI Setup tab (opencode / Codex / Claude Code / Grok / Jcode) ──────── */
let currentCli = 'opencode'
const CLI_TABS = [
  { id: 'opencode', label: 'opencode' },
  { id: 'codex',    label: 'Codex' },
  { id: 'claude',   label: 'Claude' },
  { id: 'grok',     label: 'Grok' },
  { id: 'jcode',    label: 'Jcode' },
]

function renderCliTabs() {
  const c = $('cliTabs')
  if (!c) return
  c.innerHTML = ''
  CLI_TABS.forEach(t => {
    const b = document.createElement('button')
    b.className = `cli-tab ${t.id === currentCli ? 'active' : ''}`
    b.innerHTML = t.label
    b.onclick = () => { currentCli = t.id; renderCliTabs(); renderUsage() }
    c.appendChild(b)
  })
}

/* ── CLI snippet model mode ───────────────────
   The openvidia alias is the default: model choice, session pinning and the
   auto/fixed switch stay centralized in OpenVidia. "Active model" reproduces
   the previous per-model snippets, pinned to the current model for clients
   that cannot use the alias. The choice is remembered in localStorage. */
let cliMode = (() => {
  try { return localStorage.getItem('openvidia-cli-mode') === 'model' ? 'model' : 'alias' } catch (e) { return 'alias' }
})()

function renderCliMode() {
  document.querySelectorAll('.cli-mode-btn').forEach(b => {
    b.classList.toggle('active', b.dataset.cliMode === cliMode)
  })
}

function setCliMode(mode) {
  cliMode = mode === 'model' ? 'model' : 'alias'
  try { localStorage.setItem('openvidia-cli-mode', cliMode) } catch (e) { /* storage unavailable: keep the in-memory choice */ }
  renderCliMode()
  renderUsage()
}

document.querySelectorAll('.cli-mode-btn').forEach(b => {
  b.addEventListener('click', () => setCliMode(b.dataset.cliMode))
})

function renderUsage() {
  // Alias mode keeps model selection centralized; active-model mode pins the
  // snippets to the current model (the previous behaviour) for copy-paste.
  const m = cliMode === 'model' && activeModel ? activeModel : 'openvidia'
  const baseOrigin = (typeof location !== 'undefined' && location.origin && location.origin !== 'null') ? location.origin : 'http://localhost:1919'
  const examples = {
    opencode: {
      title: 'opencode',
      steps: [
        { label: 'Auto-setup (opencode is the one CLI OpenVidia configures)', code: `openvidia-rs setup` },
        { label: 'Manual: ~/.config/opencode/opencode.json', code: `{
  "provider": {
    "openvidia": {
      "npm": "@ai-sdk/openai-compatible",
      "options": { "apiKey": "ignored", "baseURL": "${baseOrigin}/v1" },
      "models": { "${m}": { "name": "OpenVidia", "tools": true } }
    }
  },
  "model": "openvidia/${m}",
  "compaction": { "auto": true, "prune": true, "reserved": 8000 }
}` },
        { label: 'Run', code: `opencode` },
      ],
    },
    codex: {
      title: 'Codex CLI',
      steps: [
        { label: 'Run against the proxy (nothing is written)', code: `openvidia-rs run codex` },
        { label: 'If Codex needs its own provider block: ~/.codex/config.toml', code: `model = "${m}"
model_provider = "openvidia"

[model_providers.openvidia]
name = "OpenVidia"
base_url = "${baseOrigin}/v1"
env_key = "OPENVIDIA_API_KEY"
wire_api = "responses"

[model_providers.openvidia.models.${m}]
name = "OpenVidia (NVIDIA NIM via proxy)"
context_window = 128000
supports_tool_use = true
supports_parallel_tool_use = true
cost_input_tokens = 0
cost_output_tokens = 0` },
        { label: 'Env', code: `export OPENVIDIA_API_KEY=ignored` },
        { label: 'Run', code: `codex --model ${m}` },
      ],
    },
    claude: {
      title: 'Claude Code',
      steps: [
        { label: 'Run against the proxy (nothing is written)', code: `openvidia-rs run claude` },
        { label: 'With arguments', code: `openvidia-rs run claude -p "explain this file"` },
        { label: 'Equivalent by hand: one shell, no config edits', code: `ANTHROPIC_BASE_URL=${baseOrigin} \\
  ANTHROPIC_API_KEY=ignored \\
  claude --model ${m}` },
      ],
    },
    grok: {
      title: 'Grok (xAI)',
      steps: [
        { label: 'Run against the proxy (nothing is written)', code: `openvidia-rs run grok` },
        { label: 'If Grok needs its own provider block: ~/.grok/config.toml', code: `[models]
default = "${m}"

[model.${m}]
api_key = "ignored"
base_url = "${baseOrigin}/v1"
api_backend = "chat_completions"
context_window = 128000` },
        { label: 'Run', code: `grok -m ${m} "explain this codebase"` },
      ],
    },
    jcode: {
      title: 'Jcode',
      steps: [
        { label: 'Auto-setup (configures ~/.jcode/config.toml)', code: `openvidia-rs setup` },
        { label: 'Manual: ~/.jcode/config.toml', code: `[provider]
default_provider = "openvidia"
default_model = "${m}"

[providers.openvidia]
type = "openai-compatible"
base_url = "${baseOrigin}/v1"
auth = "none"
default_model = "${m}"
requires_api_key = false
model_catalog = true
stream_idle_timeout_secs = 300

[[providers.openvidia.models]]
id = "${m}"
context_window = 202752` },
        { label: 'Run', code: `jcode` },
        { label: 'Switch model inside Jcode', code: `/model openvidia` },
      ],
    },
  }

  const ex = examples[currentCli]
  if (!ex) return
  const container = $('usageCode') || $('cliSetup')
  if (!container) return
  // Client configs always point at the openvidia alias, so model selection and
  // failover stay centralized in OpenVidia regardless of activeModel. The block
  // is assembled from nodes and text rather than HTML for safe rendering.
  container.innerHTML = ''
  const wrap = document.createElement('div'); wrap.className = 'cli-setup-content'
  const h = document.createElement('h4'); h.textContent = ex.title
  wrap.appendChild(h)
  ex.steps.forEach((s, i) => {
    const step = document.createElement('div'); step.className = 'cli-step'
    const lab = document.createElement('div'); lab.className = 'cli-step-label'
    lab.textContent = `${i + 1}. ${s.label}`
    const pre = document.createElement('pre'); pre.className = 'cli-step-code'
    const code = document.createElement('code'); code.textContent = s.code
    pre.appendChild(code)
    step.appendChild(lab); step.appendChild(pre)
    wrap.appendChild(step)
  })
  container.appendChild(wrap)
}

/* ── Model health ───────────────────────────── */
function renderHealth(list) {
  const box = $('healthList')
  if (!box) return
  box.innerHTML = ''
  const models = allModels
    .filter(m => m.health && (m.health.requests > 0 || m.health.circuit_open))
    .sort((a, b) => Number(b.health.circuit_open) - Number(a.health.circuit_open) || String(a.id).localeCompare(String(b.id)))
  $('healthCount').textContent = String(models.length)
  $('healthStatus').className = 'catalog-status'
  if (!models.length) {
    $('healthStatus').textContent = 'No model traffic yet. Health appears after a real request.'
    box.innerHTML = '<div class="browser-empty">No model traffic yet.</div>'
    return
  }
  $('healthStatus').textContent = `${models.length} model(s) with traffic.`
  for (const m of models) {
    const h = m.health
    const item = document.createElement('div'); item.className = 'browser-item'
    const info = document.createElement('div'); info.className = 'browser-info'
    const nm = document.createElement('span'); nm.className = 'browser-name'; nm.textContent = m.id
    info.appendChild(nm)
    const detail = document.createElement('span'); detail.className = 'browser-date'
    const ttft = Number.isFinite(h.median_ttft) ? ` · median TTFT ${h.median_ttft}s` : ''
    const p95 = Number.isFinite(h.p95_ttft_s) ? ` · p95 TTFT ${h.p95_ttft_s}s` : ''
    const tps = Number.isFinite(h.tokens_per_s) ? ' · ' + h.tokens_per_s.toFixed(1) + ' tok/s E2E' : ''
    detail.textContent = `${h.requests} req · ${h.success || 0} ok · ${Math.round((h.failure_rate || 0) * 100)}% fail${ttft}${p95}${tps}`
    detail.title = 'gateway timeouts ' + (h.gateway_timeouts || 0) + '; rate limits ' + (h.rate_limited || 0)
      + '; too slow ' + (h.too_slow || 0) + '; slow streak ' + (h.slow_streak || 0) + '; hard failures ' + (h.consecutive_failures || 0)
      + '; reasoning tokens ' + (h.reasoning_tokens || 0) + '; length finishes ' + (h.length_finishes || 0)
      + '; tool calls ' + (h.tool_calls || 0) + '; repeated responses ' + (h.high_repetition_responses || 0)
      + '; max visible repeat ' + (Number.isFinite(h.max_visible_repeat_ratio) ? h.max_visible_repeat_ratio.toFixed(2) : 'n/a')
    info.appendChild(detail)
    if (h.circuit_open) {
      const badge = document.createElement('span'); badge.className = 'health-badge health-bad'; badge.textContent = 'circuit open'
      info.appendChild(badge)
    } else if (healthDegradedCount(h) > 0) {
      const badge = document.createElement('span'); badge.className = 'health-badge health-slow'; badge.textContent = lang === 'zh' ? '降級' : 'degraded'
      info.appendChild(badge)
    } else if ((h.high_repetition_responses || 0) > 0) {
      const badge = document.createElement('span'); badge.className = 'health-badge health-slow'
      badge.textContent = (lang === 'zh' ? '重複 ×' : 'repeat ×') + h.high_repetition_responses
      badge.title = 'Repeated-shingle heuristic; open details for the raw ratio. This is a warning, not an automatic failure.'
      info.appendChild(badge)
    }
    item.appendChild(info)
    box.appendChild(item)
  }
}

async function pollHealth() {
  try {
    const [rows, traffic] = await Promise.all([
      api('GET', '/api/model-health'),
      api('GET', '/ops/traffic').catch(() => null)
    ])
    const map = rows && typeof rows === 'object' ? rows : {}
    const measured = new Map(((traffic && traffic.models) || []).map(r => [r.model, r]))
    const healthRows = { ...map }
    allModels = allModels.map(m => {
      const t = measured.get(m.id)
      const h = map[m.id] || m.health || null
      if (!t) return { ...m, health: h }
      // Pool counters reset on restart; the traffic store keeps the last samples,
      // with p95 TTFT and tokens/s that the pool does not track.
      const merged = {
        ...(h || {}),
        requests: Math.max((h && h.requests) || 0, t.samples || 0),
        samples: t.samples,
        reliability: t.reliability,
        p95_ttft_s: t.ttft_p95_s,
        total_p50_s: t.total_p50_s,
        tokens_per_s: t.tokens_per_s,
        reasoning_tokens: t.reasoning_tokens,
        tool_call_responses: t.tool_call_responses,
        tool_calls: t.tool_calls,
        length_finishes: t.length_finishes,
        max_visible_repeat_ratio: t.max_visible_repeat_ratio,
        max_reasoning_repeat_ratio: t.max_reasoning_repeat_ratio,
        high_repetition_responses: t.high_repetition_responses
      }
      healthRows[m.id] = { ...(healthRows[m.id] || {}), ...merged }
      return { ...m, health: merged }
    })
    renderHealth(healthRows)
    if (allModels.length) renderModelList()
  } catch (e) {
    const st = $('healthStatus')
    if (st) { st.className = 'catalog-status warn'; st.textContent = `Health unavailable: ${e.message}` }
  }
}

/* ── Daily stats ──────────────────────────────
   The panel's primary content is live traffic: today and 7-day speed and
   reliability from the 30-day daily rollup. Rows from the nightly Team bench
   (quality per model) follow, for models without traffic. */
let benchByModel = new Map()
function benchWhen(epochSeconds) {
  if (!Number.isFinite(epochSeconds)) return ''
  return new Date(epochSeconds * 1000).toLocaleString([], { day: '2-digit', month: 'short', hour: '2-digit', minute: '2-digit' })
}

function benchDate(value) {
  const t = Date.parse(value)
  if (!Number.isFinite(t)) return value || ''
  return new Date(t).toLocaleDateString([], { day: '2-digit', month: 'short' })
}

function appendModelName(info, id) {
  // Same naming as the model list: the official catalog name with the raw id
  // next to it; models outside the current catalog fall back to the id.
  const m = allModels.find(x => x.id === id)
  const officialName = typeof m?.catalog?.display_name === 'string' ? m.catalog.display_name : ''
  const name = document.createElement('span'); name.className = 'browser-name'; name.textContent = officialName || id
  info.appendChild(name)
  if (officialName && officialName !== id) {
    const sub = document.createElement('span'); sub.className = 'browser-id'; sub.textContent = id
    info.appendChild(sub)
  }
}

function trafficStatRow(id, dayRow, weekRow) {
  const item = document.createElement('div'); item.className = 'browser-item'
  const info = document.createElement('div'); info.className = 'browser-info'
  appendModelName(info, id)
  const speed = row => (row && Number.isFinite(row.tokens_per_s) ? row.tokens_per_s.toFixed(1) + ' tok/s' : null)
  const reqs = row => (row ? row.requests + (lang === 'zh' ? ' 請求' : ' req') : null)
  const parts = []
  if (lang === 'zh') {
    parts.push('今日 ' + (reqs(dayRow) || '—') + (speed(dayRow) ? ' · ' + speed(dayRow) : ''))
    parts.push('7天 ' + (reqs(weekRow) || '—') + (speed(weekRow) ? ' · ' + speed(weekRow) : ''))
  } else {
    parts.push('today ' + (reqs(dayRow) || '—') + (speed(dayRow) ? ' · ' + speed(dayRow) : ''))
    parts.push('7 days ' + (reqs(weekRow) || '—') + (speed(weekRow) ? ' · ' + speed(weekRow) : ''))
  }
  const detail = document.createElement('span'); detail.className = 'browser-date'
  detail.textContent = parts.join(' · ')
  const p50 = dayRow && Number.isFinite(dayRow.ttft_p50_s) ? 'today p50 TTFT ~' + dayRow.ttft_p50_s + 's; ' : ''
  const p95w = weekRow && Number.isFinite(weekRow.ttft_p95_s) ? 'week p95 TTFT ~' + weekRow.ttft_p95_s + 's (bucket resolution); ' : ''
  detail.title = p50 + p95w + 'end-to-end tok/s from the daily rollup'
  info.appendChild(detail)
  const rel = weekRow && Number.isFinite(weekRow.reliability) ? weekRow.reliability : (dayRow && Number.isFinite(dayRow.reliability) ? dayRow.reliability : null)
  if (rel !== null) {
    const badge = document.createElement('span'); badge.className = rel >= 0.98 ? 'health-badge' : 'health-badge health-slow'
    badge.textContent = (lang === 'zh' ? '成功率 ' : 'ok ') + Math.round(rel * 100) + '%'
    info.appendChild(badge)
  }
  item.appendChild(info)
  return item
}

function renderBench(data, history) {
  const box = $('benchList')
  if (!box) return
  box.innerHTML = ''
  const bench = (data && data.bench) || {}
  const ranking = (data && data.ranking) || {}
  const models = Array.isArray(data && data.models) ? data.models : []
  benchByModel = new Map(models.map(row => [row.model, row]))
  const today = new Map((((history && history.today) || [])).map(r => [r.model, r]))
  const week = new Map((((history && history.week) || [])).map(r => [r.model, r]))
  const trafficIds = [...new Set([...today.keys(), ...week.keys()])]
    .sort((a, b) => ((week.get(b) || {}).requests || 0) - ((week.get(a) || {}).requests || 0)
      || ((today.get(b) || {}).requests || 0) - ((today.get(a) || {}).requests || 0)
      || String(a).localeCompare(String(b)))
  $('benchCount').textContent = String(Math.max(models.length, trafficIds.length))
  const status = $('benchStatus')
  const parts = []
  if (Number.isFinite(bench.updated_epoch_s)) parts.push(`Bench ${benchWhen(bench.updated_epoch_s)}${bench.fresh === false ? ' (stale)' : ''}`)
  else parts.push('Bench not run yet')
  if (Number.isFinite(ranking.updated_epoch_s)) parts.push(`ranking ${benchWhen(ranking.updated_epoch_s)}`)
  if (trafficIds.length) parts.push(lang === 'zh' ? `流量統計涵蓋 ${trafficIds.length} 個模型` : `traffic history covers ${trafficIds.length} model(s)`)
  const errors = [bench.error, ranking.error].filter(Boolean)
  status.className = 'catalog-status' + (errors.length || bench.fresh === false ? ' warn' : '')
  status.textContent = parts.join(' · ') + (errors.length ? ` · ${errors.join('; ')}` : '')
  if (!trafficIds.length && !models.length) {
    box.innerHTML = '<div class="browser-empty">No daily bench yet and no traffic history. Speed and reliability appear after real requests; the nightly job runs the Team bench on the models OpenVidia serves.</div>'
    return
  }
  for (const id of trafficIds) {
    box.appendChild(trafficStatRow(id, today.get(id), week.get(id)))
  }
  const withTraffic = new Set(trafficIds)
  for (const row of models.filter(m => !withTraffic.has(m.model))) {
    const item = document.createElement('div'); item.className = 'browser-item'
    const info = document.createElement('div'); info.className = 'browser-info'
    appendModelName(info, row.model)
    const detail = document.createElement('span'); detail.className = 'browser-date'
    const quality = Number.isFinite(row.quality) ? `quality ${row.quality.toFixed(2)}` : 'quality not measured'
    const seconds = Number.isFinite(row.seconds) ? ` · ${row.seconds}s` : ''
    const when = row.quality_when ? ` · ${benchDate(row.quality_when)}` : ''
    detail.textContent = `${quality}${seconds}${when}`
    info.appendChild(detail)
    if (row.quality_source) {
      const badge = document.createElement('span'); badge.className = 'health-badge'; badge.textContent = row.quality_source
      info.appendChild(badge)
    }
    const measured = Date.parse(row.quality_when)
    if (Number.isFinite(measured) && Date.now() - measured > 24 * 3600 * 1000) {
      const badge = document.createElement('span'); badge.className = 'health-badge health-bad'; badge.textContent = 'stale'
      info.appendChild(badge)
    }
    item.appendChild(info)
    box.appendChild(item)
  }
}

async function pollBench() {
  try {
    const [data, traffic] = await Promise.all([
      api('GET', '/ops/bench'),
      api('GET', '/ops/traffic').catch(() => null)
    ])
    renderBench(data, traffic && traffic.history)
  } catch (e) {
    const st = $('benchStatus')
    if (st) { st.className = 'catalog-status warn'; st.textContent = `Bench unavailable: ${e.message}` }
  }
}

async function pollProofs() {
  try {
    const res = await api('GET', '/api/model-proofs')
    const map = res && res.proofs && typeof res.proofs === 'object' ? res.proofs : {}
    proofsByModel = new Map(Object.entries(map))
    if (allModels.length) renderModelList()
  } catch (_) {}
}

function renderProbeStatus(st) {
  lastProbeStatus = st
  const bar = $('probeProgressBar')
  const autoChk = $('autoProbeToggle')
  const nextEl = $('autoProbeNext')
  const pauseBtn = $('probePauseBtn')
  const cancelBtn = $('probeCancelBtn')
  if (autoChk) autoChk.checked = Boolean(st && st.auto_enabled)
  if (pauseBtn) {
    const canPause = Boolean(st && st.running && st.source !== 'single' && !st.cancel_requested)
    pauseBtn.hidden = !canPause
    if (canPause) {
      pauseBtn.textContent = st.paused ? t('resume_job') : t('pause_job')
      pauseBtn.title = t('pause_probe_tip')
    }
  }
  if (cancelBtn) {
    const canCancel = Boolean(st && st.running)
    cancelBtn.hidden = !canCancel
    cancelBtn.disabled = Boolean(st && st.cancel_requested)
    if (canCancel) {
      cancelBtn.textContent = st.cancel_requested ? t('cancelling_job') : t('cancel_job')
      cancelBtn.title = t('cancel_probe_tip')
    }
  }
  if (nextEl) {
    if (st && st.auto_enabled && Number.isFinite(st.next_run_epoch_s)) {
      const when = new Date(st.next_run_epoch_s * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
      nextEl.textContent = lang === 'zh' ? `下次自動檢測：${when}` : `Next auto: ${when}`
    } else {
      nextEl.textContent = ''
    }
  }
  if (!bar) return
  if (!st || !st.running) {
    bar.classList.add('hidden')
    bar.textContent = ''
    return
  }
  bar.classList.remove('hidden')
  const cur = st.current_model || '…'
  const stepKeys = {
    fetching: 'probe_fetching', waiting_pool: 'probe_waiting_pool', starting: 'probe_starting',
    queued: 'probe_queued', finishing: 'probe_finished', reply: 'probe_reply', stream: 'probe_stream',
    tools: 'probe_tools', context: 'probe_context', output: 'probe_output', vision: 'probe_vision',
    pacing: 'probe_pacing', paused: 'probe_paused', cancelling: 'cancelling_job',
  }
  let stepText = t(stepKeys[st.current_step] || 'probe_generic')
  if (st.paused) {
    stepText = t('probe_paused')
  } else if (Number.isFinite(st.current_call) && st.current_call > 0) {
    stepText += ` · ${t('probe_call')} ${st.current_call}`
  }
  if (!st.paused && st.current_step === 'waiting_pool' && st.last_error) stepText += ` — ${st.last_error}`
  if (st.paused && st.last_error) stepText += ` — ${st.last_error}`
  bar.textContent = st.total > 0
    ? (lang === 'zh'
      ? `進度 ${st.completed}/${st.total}（成功 ${st.passed} · 失敗 ${st.failed}）— ${cur}：${stepText}`
      : `Progress ${st.completed}/${st.total} (${st.passed} passed · ${st.failed} failed) — ${cur}: ${stepText}`)
    : stepText
}

let _wasProbing = false
let _tzSyncBusy = false
function localTimezoneInfo() {
  let name = ''
  try { name = Intl.DateTimeFormat().resolvedOptions().timeZone || '' } catch (_) {}
  return { offsetMin: -new Date().getTimezoneOffset(), name }
}
async function syncTimezoneIfNeeded(st) {
  if (!st || !st.auto_enabled || _tzSyncBusy) return
  const { offsetMin, name } = localTimezoneInfo()
  if (st.tz_offset_secs === offsetMin * 60 && (!name || st.tz_name === name)) return
  _tzSyncBusy = true
  try {
    const r = await api('POST', '/api/probe/timezone', { tz_offset_min: offsetMin, tz_name: name || undefined })
    if (r && r.status) renderProbeStatus(r.status)
  } catch (_) {} finally {
    _tzSyncBusy = false
  }
}
async function pollProbeStatus() {
  try {
    const res = await api('GET', '/api/probe/status')
    if (!res || !res.status) return
    renderProbeStatus(res.status)
    await syncTimezoneIfNeeded(res.status)
    if (_wasProbing && !res.status.running) {
      await Promise.all([fetchModels(), pollProofs(), pollHealth()])
    }
    _wasProbing = Boolean(res.status.running)
  } catch (_) {}
}

function renderRankings() {
  const speedBox = $('rankSpeedList')
  const capBox = $('rankCapList')
  if (!speedBox || !capBox) return
  const models = allModels.filter(m => m.id !== 'openvidia' && !m.unavailable)
  if (!models.length) {
    speedBox.innerHTML = `<div class="browser-empty">${t('rank_empty_speed')}</div>`
    capBox.innerHTML = `<div class="browser-empty">${t('rank_empty_cap')}</div>`
    return
  }

  const speedRows = models.map(m => {
    const p = proofsByModel.get(m.id)
    const h = m.health || {}
    // Only timing learned from real traffic participates in this panel.
    const ttft = Number.isFinite(h.p95_ttft_s) ? h.p95_ttft_s
      : (Number.isFinite(h.median_ttft) ? h.median_ttft : null)
    const tps = Number.isFinite(h.tokens_per_s) ? h.tokens_per_s : null
    const down = Boolean(h.circuit_open)
    const degraded = !down && healthDegradedCount(h) > 0
    return { m, ttft, tps, down, degraded, p }
  }).filter(r => r.ttft !== null || r.tps !== null)
    .sort((a, b) => Number(a.down) - Number(b.down)
      || Number(a.degraded) - Number(b.degraded)
      || ((a.ttft ?? 999) - (b.ttft ?? 999))
      || ((b.tps ?? 0) - (a.tps ?? 0)))

  speedBox.innerHTML = speedRows.length ? '' : `<div class="browser-empty">${t('rank_empty_speed')}</div>`
  speedRows.slice(0, 20).forEach((r, idx) => {
    const el = document.createElement('div'); el.className = 'rank-item'
    const top = document.createElement('div'); top.className = 'rank-item-top'
    const left = document.createElement('span'); left.textContent = `#${idx + 1} ${r.m.id}`
    const right = document.createElement('span')
    right.textContent = r.down ? (lang === 'zh' ? '電路開啟' : 'circuit open') : [
      r.ttft !== null ? r.ttft.toFixed(2) + 's TTFT' : '',
      r.tps !== null ? r.tps.toFixed(1) + ' tok/s E2E' : '',
      r.degraded ? (lang === 'zh' ? '降級' : 'degraded') : '',
    ].filter(Boolean).join(' · ')
    top.appendChild(left); top.appendChild(right)
    const meta = document.createElement('div'); meta.className = 'rank-item-meta'
    meta.textContent = explainModel(r.m, r.p, benchByModel.get(r.m.id))
    el.appendChild(top); el.appendChild(meta)
    el.onclick = () => setModel(r.m.id)
    speedBox.appendChild(el)
  })

  const capRows = models.map(m => {
    const p = proofsByModel.get(m.id)
    const b = benchByModel.get(m.id)
    const ev = validationState(m)
    const down = Boolean(m.health && m.health.circuit_open)
    const degraded = !down && healthDegradedCount(m.health) > 0
    const q = b && Number.isFinite(b.quality) ? b.quality : null
    return { m, p, b, ev, q, down, degraded }
  }).sort((a, b) => a.m.id.localeCompare(b.m.id))

  capBox.innerHTML = ''
  capRows.forEach(r => {
    const el = document.createElement('div'); el.className = 'rank-item'
    const top = document.createElement('div'); top.className = 'rank-item-top'
    const left = document.createElement('span'); left.textContent = r.m.id
    const right = document.createElement('span')
    const ctxKnown = Boolean(r.p && Number.isFinite(r.p.context_tokens) && r.p.context_tokens > 0)
    const visionKnown = Boolean(r.p && typeof r.p.vision === 'boolean')
    const benchKnown = r.q !== null
    const benchAt = r.b && r.b.quality_when ? Date.parse(r.b.quality_when) : NaN
    const benchStale = benchKnown && Number.isFinite(benchAt) && Date.now() - benchAt > 24 * 3600 * 1000
    const healthKnown = Boolean(r.m.health && (Number.isFinite(r.m.health.consecutive_failures) || typeof r.m.health.circuit_open === 'boolean'))
    const toolsKnown = Boolean(r.m.validation && typeof r.m.validation === 'object')
    const facts = [toolsKnown, benchKnown, ctxKnown, visionKnown, healthKnown].filter(Boolean).length
    right.textContent = facts + '/5 ' + t('evidence_facts')
    top.appendChild(left); top.appendChild(right)
    const meta = document.createElement('div'); meta.className = 'rank-item-meta'
    const parts = [r.ev.eligible ? t('tools_passed') : r.ev.label]
    parts.push(t('evidence_bench') + ': ' + (benchKnown ? r.q.toFixed(2) + (benchStale ? ' (' + t('evidence_stale') + ')' : '') : t('evidence_not_measured')))
    parts.push(t('evidence_context') + ': ' + (ctxKnown ? formatTokens(r.p.context_tokens) : t('evidence_not_measured')))
    parts.push(t('evidence_vision') + ': ' + (visionKnown ? (r.p.vision ? t('evidence_yes') : t('evidence_no')) : t('evidence_not_measured')))
    parts.push(t('evidence_stability') + ': ' + (healthKnown ? (r.down ? t('evidence_unstable') : (r.degraded ? t('evidence_degraded') : t('evidence_stable'))) : t('evidence_no_live')))
    meta.textContent = parts.join(' · ')
    el.appendChild(top); el.appendChild(meta)
    el.onclick = () => setModel(r.m.id)
    capBox.appendChild(el)
  })
}

const selAllEl = $('selectAllModels')
if (selAllEl) {
  selAllEl.addEventListener('change', () => {
    const list = getFilteredModels().filter(m => !m.unavailable)
    if (selAllEl.checked) list.forEach(m => selectedModels.add(m.id))
    else list.forEach(m => selectedModels.delete(m.id))
    renderModelList()
  })
}
const batchBtn = $('batchCheckBtn')
if (batchBtn) {
  batchBtn.addEventListener('click', async () => {
    const ids = [...selectedModels]
    if (!ids.length) return toast(lang === 'zh' ? '請先勾選至少一個模型' : 'Select at least one model first', 'warn')
    try {
      const r = await api('POST', '/api/probe/batch', { models: ids })
      toast(lang === 'zh' ? `已排入 ${r.queued} 個模型慢速檢測` : `Queued ${r.queued} model(s) for slow probing`, 'ok')
      await pollProbeStatus()
    } catch (e) { toast(e.message, 'error') }
  })
}
const batchAllBtn = $('batchAllBtn')
if (batchAllBtn) {
  batchAllBtn.addEventListener('click', async () => {
    try {
      const r = await api('POST', '/api/probe/batch', {})
      toast(lang === 'zh' ? `已排入全部 ${r.queued} 個模型慢速輪詢` : `Queued all ${r.queued} model(s) for slow polling`, 'ok')
      await pollProbeStatus()
    } catch (e) { toast(e.message, 'error') }
  })
}
const probePauseBtn = $('probePauseBtn')
if (probePauseBtn) {
  probePauseBtn.addEventListener('click', async () => {
    const nextPaused = !(lastProbeStatus && lastProbeStatus.paused)
    probePauseBtn.disabled = true
    try {
      const r = await api('POST', '/api/probe/pause', { paused: nextPaused })
      if (r && r.status) renderProbeStatus(r.status)
      toast(nextPaused ? t('job_paused_toast') : t('job_resumed_toast'), 'ok')
    } catch (e) {
      toast(e.message, 'error')
    } finally {
      probePauseBtn.disabled = false
    }
  })
}
const probeCancelBtn = $('probeCancelBtn')
if (probeCancelBtn) {
  probeCancelBtn.addEventListener('click', async () => {
    if (!confirm(t('cancel_probe_tip'))) return
    probeCancelBtn.disabled = true
    try {
      const r = await api('POST', '/api/probe/cancel', {})
      if (r && r.status) renderProbeStatus(r.status)
      toast(t('job_cancelled_toast'), 'ok')
      await pollProbeStatus()
    } catch (e) {
      toast(e.message, 'error')
      probeCancelBtn.disabled = false
    }
  })
}
const autoToggle = $('autoProbeToggle')
if (autoToggle) {
  autoToggle.addEventListener('change', async () => {
    try {
      const zone = localTimezoneInfo()
      const r = await api('POST', '/api/probe/auto', {
        enabled: autoToggle.checked,
        tz_offset_min: zone.offsetMin,
        tz_name: zone.name || undefined,
      })
      if (r && r.status) renderProbeStatus(r.status)
      toast(autoToggle.checked
        ? (lang === 'zh' ? '已開啟每 6 小時自動慢速輪詢 (00/06/12/18)' : '6h auto-probe enabled (00/06/12/18)')
        : (lang === 'zh' ? '已關閉定時自動檢測' : '6h auto-probe disabled'), 'ok')
    } catch (e) {
      autoToggle.checked = !autoToggle.checked
      toast(e.message, 'error')
    }
  })
}

function defaultPreviewPayload() {
  const selected = activeModel && activeModel.includes('/') && activeModel !== 'openvidia/openvidia'
    ? activeModel
    : 'nvidia/nemotron-3.5-super-vl-120b-a12b'
  return JSON.stringify({
    model: selected,
    messages: [{ role: 'user', content: 'Replace with the actual harness messages' }],
    reasoning_effort: 'medium',
    tools: [{
      type: 'function',
      function: { name: 'list_projects', description: 'List projects', parameters: { type: 'object', properties: {} } },
    }],
    tool_choice: 'required',
  }, null, 2)
}
const payloadPreviewBtn = $('payloadPreviewBtn')
if (payloadPreviewBtn) {
  payloadPreviewBtn.addEventListener('click', async () => {
    const input = $('payloadPreviewInput')
    const output = $('payloadPreviewResult')
    if (!input || !output) return
    if (!input.value.trim()) input.value = defaultPreviewPayload()
    let payload
    try {
      payload = JSON.parse(input.value)
    } catch (e) {
      return toast('Invalid JSON: ' + e.message, 'error')
    }
    payloadPreviewBtn.disabled = true
    try {
      const preview = await api('POST', '/api/payload-preview', payload)
      output.hidden = false
      output.textContent = JSON.stringify(preview, null, 2)
    } catch (e) {
      output.hidden = false
      output.textContent = e.message
      toast(e.message, 'error')
    } finally {
      payloadPreviewBtn.disabled = false
    }
  })
}

/* ── Init ───────────────────────────────────── */
;(async () => {
  try {
    const d = await api('GET', '/api/keys'); keys = d.keys || []
    // Draw the key list immediately, before the catalog finishes: keys must be
    // visible even when /v1/models is slow or timed out (defect D10).
    renderKeys(await api('GET', '/api/keys/stats').catch(() => null))
    if (keys.length) toast(`${keys.length} keys loaded`, 'ok')
    await loadModel()
    await loadPresets()
    await loadCloudScope()
    await fetchModels()
    // Enrich the key list with stats once they arrive; do not change what the
    // list shows once the catalog is loaded.
    renderKeys(await api('GET', '/api/keys/stats').catch(() => null))
    if (keys.length) toast(`${keys.length} keys loaded`, 'ok')
  } catch (e) { toast(e && e.message ? e.message : 'Request failed', 'error') }
  await updateRunningState()
  renderCliTabs()
  renderCliMode()
  renderUsage()
  await pollHealth()
  await pollBench()
  await pollProofs()
  await pollProbeStatus()
  setInterval(pollKeyStats, 2000)
  setInterval(pollHealth, 5000)
  setInterval(pollBench, 60000)
  setInterval(pollProbeStatus, 3000)
})()
