# DSH 智能體團隊路由

OpenVidia 3.2.0 的 `dsh-team-awareness` 讓 DSH 的 Lead 與多個 subagent
共用 `openvidia` 這個 alias，同時把各個 Agent Session 分散到目前可用的路由候選模型。
同一 Session 的後續步驟留在原模型，不同 Session 則盡量分到不同模型。

這個功能只改變 OpenVidia 的模型選擇。DSH 仍負責建立團隊、派工、共享任務板與回傳結果。

## 1. 更新 DSH provider 設定

在目前使用的 DSH profile 補上 `headers` 與 `compat`。Windows 預設 profile 是
`C:\Users\<使用者>\.dsh\profiles\desktop\cordis.patch.yml`；其他平台在 DSH 的
profile 目錄下找同名檔案。修改前先關閉 DSH，或修改後重新啟動 DSH。

找到現有的 `id: llm-pi-ai`，在其 `providers.openvidia-lan` 加入以下三塊。
不要另外建立第二個同名 provider：

```yaml
- id: llm-pi-ai
  name: "@deepseek-ai/dsh-llm-pi-ai"
  config:
    providers:
      openvidia-lan:
        apiKeyEnv: OPENVIDIA_LAN_API_KEY
        api: openai-completions
        baseURL: http://192.168.1.135:1919/v1
        headers:
          x-openvidia-team: "1"
          x-openvidia-agent: dsh
        compat:
          promptCacheKeyMode: enabled
        models:
          - id: openvidia
            name: openvidia_auto
```

三個欄位各自的作用：

| 設定 | 作用 |
|---|---|
| `x-openvidia-team: "1"` | 告訴 OpenVidia 這個 provider 的 alias 請求使用團隊租約；一般 OpenAI 相容客戶端不會被影響 |
| `x-openvidia-agent: dsh` | 只挑選 `agente` 為空或 `dsh` 的路由項目 |
| `compat.promptCacheKeyMode: enabled` | DSH 的 pi-ai adapter 把每個 Agent Session 自己的 id 放進 `prompt_cache_key`；OpenVidia 讀取後會移除，不轉送給 NVIDIA |

`headers` 是整個 provider 共用的靜態標頭；真正區分 Lead 和各個 subagent 的是 DSH
自動帶入的 session id。若 profile 原本還有 `nvidia/nemotron-3.5-super-vl-120b-a12b`
等明確模型 id，可以保留供手動指定。只有 `id: openvidia` 會自動分散；指定
`provider/model` 的請求維持原模型，這是刻意的行為。

DSH 的 `agent-default-model` 繼續設為 `provider: openvidia-lan`、`model: openvidia`。
Team 的 worker 若繼承父代理模型，便會一起使用這個 alias。若某個 worker 手動指定
其他 provider 或上表中的明確模型 id，那個 worker 就不受 OpenVidia 團隊平衡影響。

## 2. 在路由表放入多個候選

OpenVidia 必須是 **Auto** 模型選擇模式；**Fixed** 模式永遠只用 Dashboard 目前固定的
模型。Auto 模式也不需要重開服務即可讀到新的 `instradamento.json`。

團隊平衡只會使用請求命中的那個 route 裡列出的模型，不會把其他 route 的模型拉進來。
DSH 帶 `tools` 的請求通常命為 `code:medium:short`；內容變長或出現
分析、架構、安全等關鍵字時會命為 `code:hard:short` 或 `code:hard:long`。
因此這幾條常用 route 都要列出多個真的可用的候選，否則只有一項的 route 無從分散。

以下是 `~/.config/openvidia/instradamento.json` 的節錄；實際模型請換成自己的 key
帳戶可用、且 NVIDIA NIM 對應端點確實提供的模型：

```json
{
  "rotte": {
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
    ]
  }
}
```

`agente: ""` 對所有 agent 開放；也可以另列 `agente: "dsh"` 的專屬候選。
若某項寫了其他 agent 名稱，帶 `x-openvidia-agent: dsh` 的請求不會入選它。
模型必須通過當時的可用性檢查：熔斷開啟或剛收到 `not-served` 的模型不會被選入租約。

## 3. 實際上如何分配

1. DSH Team 建立 Lead 和每個 subagent，各自有獨立的 Session id。
2. 某 Session 的第一步帶 `prompt_cache_key` 抵達 OpenVidia；OpenVidia 依內容選出
   route，列出該 route 中目前可用的候選。
3. OpenVidia 在**同一個鎖內**選出目前持有最少租約的候選並登記租約，所以多個
   subagent 同時送出第一步時，不會都看到同一份舊負載而全擠到同一顆模型。
   租約數相同時按 route 順序循環分配。普通 session pin 也計入模型租約數。
4. 同一 Session 後續的每一步沿用原模型，租約每次使用刷新，滑動有效期兩小時。
5. 若原模型熔斷或不再提供，舊租約被移除，下一次請求重新平衡；同一個請求內的
   既有 failover 規則不變。

這裡的「負載」是**活躍 Session 租約數**，不是即時 tok/s、進行中請求數或每分鐘
配額用量。它解決的是多個 Agent Session 長期全落在 route 第一名的問題，不宣稱能
預測某顆模型當下快慢。租約只存在記憶體，OpenVidia 重開後全部清除；最多保留
1,024 筆，超額時淘汰最久未使用的租約。

OpenVidia 仍共用同一個 key pool。兩把 key、每把上限 28 RPM 時，所有 Session、
所有模型的總輸送量上限仍是 56 RPM。分散模型讓多個對話較能並行使用這 56 RPM，
並避免一個慢模型卡住整隊；它不會增加 key 的配額。

## 4. 在 DSH 啟動真正的並行團隊

Team 功能本身不會把任何一句話自動拆成平行工作。Lead 要把互不依賴的任務同時派出，
例如在一個回合要求它建立三個 subagent，分別處理不同模組、測試或唯讀調查；一次只
分派一項並等待結果，仍然是一條序列。DSH 的 `maxTasks: 256` 是共享任務板的容量，
不是同時執行的 worker 數；預設 subagent 並行上限是 8。

團隊 worker 共用同一個 repo checkout，沒有 worktree 或檔案鎖；`writeScopes` 只是
提示。請把不同檔案的修改分給不同 worker，或讓調查類 worker 唯讀。OpenVidia 只負責
選擇模型，不能阻止兩個 Agent 同時改壞同一個檔案。

## 5. 驗證

讓 DSH 團隊開始一輪工作後，查看受保護的 `GET /api/status` 的 `team` 欄位，或看
Dashboard 自動路由旁的活躍團隊租約提示：

```json
"team": {
  "pins_total": 4,
  "team_pins": 3,
  "team_by_model": {
    "z-ai/glm-5.3-flash": 1,
    "qwen/qwen4-35b-a3b": 1,
    "nvidia/nemotron-3.5-super-vl-120b-a12b": 1
  },
  "all_by_model": {
    "z-ai/glm-5.3-flash": 2,
    "qwen/qwen4-35b-a3b": 1,
    "nvidia/nemotron-3.5-super-vl-120b-a12b": 1
  },
  "pin_ttl_seconds": 7200,
  "max_pins": 1024
}
```

`team_pins` 是團隊模式持有的 Session 租約；`pins_total` 還包括一般 session pin。
剛建立三個 worker 時，若目標 route 有三個可用候選，應該看到三個模型各一筆；
同一 worker 後續步驟不應新增第四筆租約。

實作與回歸測試在 `rust/crates/ov-app/src/route.rs`、`routing.rs` 和
`rust/crates/ov-app/src/proxy.rs`；完整的代理路徑測試在
`rust/crates/ov-app/tests/model_choice_and_swap.rs`。一般路由格式見
[SMART-ROUTING.md](SMART-ROUTING.md)。
