# Linux 從零開始安裝與啟用指南（支援區網 / Tailscale 常駐）

本指南適用於**從未安裝過 OpenVidia 的 Linux 主機**（無論是 `x86_64` 一般 PC，或是 `arm64 / aarch64` 低功耗開發板如 Raspberry Pi、ARM 小主機），目標是讓它 24 小時在背景運行，並從另一台電腦或手機透過網頁管理與連線。

---

## 1. 準備環境（首次安裝才需要）

由於目前包含區網與新版 Web UI 的改動在原始碼中，且 ARM64 沒有預編譯 Release，請直接從原始碼編譯安裝：

1. **安裝系統相依工具**（以 Debian / Ubuntu 為例）：
   ```bash
   sudo apt update
   sudo apt install -y git curl build-essential pkg-config
   ```
2. **安裝 Rust 1.89 或更新版本**（若尚未安裝）：
   ```bash
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   source "$HOME/.cargo/env"
   rustc --version
   ```
   > 確認 `~/.local/bin` 在你的 `PATH` 中（若不在，可加進 `~/.bashrc` 或 `~/.zshrc`：`export PATH="$HOME/.local/bin:$PATH"`）。

---

## 2. 下載、編譯並安裝服務

```bash
git clone https://github.com/okiedokie404/openvidia_lan.git
cd openvidia_lan
./install.sh --service
```

這個步驟不需要 `root`，會自動完成：
- 編譯 release 版二進位檔並安裝到 `~/.local/bin/openvidia-rs`
- 安裝 systemd user 服務到 `~/.config/systemd/user/openvidia-rs.service`
- 啟用並啟動 `openvidia-rs.service`

---

## 3. 放入第一把 NVIDIA NIM Key 與設定常駐

OpenVidia 啟動時若發現完全沒有 Key 會先退出，因此首次啟動前請先準備設定檔，或確認服務狀態：

1. **建立設定目錄並放入至少一把 Key**（也可以先放一把，等進網頁後再批次貼上其餘多把）：
   ```bash
   mkdir -p ~/.config/openvidia
   chmod 700 ~/.config/openvidia
   cat << 'EOF' > ~/.config/openvidia/keys.json
   [
     "nvapi-你的第一把KEY"
   ]
   EOF
   chmod 600 ~/.config/openvidia/keys.json
   ```
   *(若尚未取得 Key，可到 NVIDIA Build / NIM 官網申請免費 API Key。)*

2. **開啟區網 / Tailscale 監聽模式**：
   使用 systemd override 加入 `OPENVIDIA_LAN=1`：
   ```bash
   systemctl --user edit openvidia-rs.service
   ```
   在編輯器最上方（註解提示允許寫入的區域）貼上：
   ```ini
   [Service]
   Environment=OPENVIDIA_LAN=1
   ```
   儲存離開後重新載入並重啟服務：
   ```bash
   systemctl --user daemon-reload
   systemctl --user restart openvidia-rs.service
   systemctl --user status openvidia-rs.service
   ```

3. **確保登出 SSH 後服務仍持續運行（低功耗 24/7 掛機必做）**：
   ```bash
   sudo loginctl enable-linger "$USER"
   ```
   *(不開 linger 的話，SSH 斷線後 Linux 會自動把該使用者的 `systemd --user` 服務全部停掉。)*

4. **取得網頁管理 Token**：
   服務第一次成功啟動後會自動產生 `control_token`，印出它以備等下登入網頁使用：
   ```bash
   cat ~/.config/openvidia/control_token
   ```

*(若本機有開 `ufw` 防火牆，記得只對區網與 Tailscale 放行 `1919` port，例如：)*
```bash
sudo ufw allow from 192.168.0.0/16 to any port 1919 proto tcp
sudo ufw allow from 100.64.0.0/10 to any port 1919 proto tcp
```

---

## 4. 從另一台電腦或手機打開網頁管理

1. 在主力 PC 或手機瀏覽器打開：
   - **家裡區網**：`http://<Linux設備區網IP>:1919/`（或 `http://<主機名>.local:1919/`）
   - **出門在外（Tailscale）**：`http://<Linux設備Tailscale-IP>:1919/`
2. 網頁會跳出 **Control Token Required** 視窗，貼上剛剛 `cat ~/.config/openvidia/control_token` 的內容並按 **Connect**。
3. 進入後可點擊右上角 **中文** 按鈕切換成繁體中文介面。
4. **批次匯入多把 Key**：
   - 切到 **Key 池管理** 分頁 → 點 **+ 新增 Key**。
   - 直接把多把 `nvapi-...` Key（一行一把）貼進輸入框，按 **匯入**（或 `Ctrl+Enter`）。
5. **挑選並驗證模型**：
   - 切到 **模型選擇** 分頁 → 點 **重新整理目錄**。
   - 可在 **Recent** 或 **All** 找到想用的模型，點擊 **Check tools** 驗證串流與 Tool Calling；通過後點該模型設為預設（Active Model）。

---

## 5. 讓主力 PC 上的 Coding Agent 連到這台 Linux 主機

1. 在網頁切換到 **連線設定（Connect / CLI）** 分頁。
2. 選擇你正在用的工具（**OpenCode**、**Codex CLI**、**Claude Code**、**Grok**、**Jcode**）。
3. 頁面會自動把範例裡的 `baseURL` 帶入你目前的連線網址（例如 `http://192.168.1.50:1919/v1`），直接複製設定貼到主力 PC 對應的設定檔即可開始使用，主力 PC 不需要再跑任何 proxy。

---

## 6. 日常維運指令（在 Linux 主機上）

- **查看即時運作日誌**：
  ```bash
  journalctl --user -u openvidia-rs.service -f
  ```
- **檢查服務是否正常**：
  ```bash
  curl http://127.0.0.1:1919/health
  ```
- **更新程式碼後重新編譯部署**：
  ```bash
  cd ~/openvidia_lan
  git pull
  ./install.sh --service
  ```
