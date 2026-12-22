# Link_X

接自己模型閘道（LiteLLM）的個人助理。Rust 後端，網頁前端，編譯後是一個執行檔。
畫面上顯示的名稱可以用 `LINK_X_NAME` 換掉。

## 它能做什麼

| 功能 | 說明 |
|---|---|
| 多條對話 | 可切換多個對話、各有標題（第一句自動命名），可新建、清除、改名或刪除；重開後紀錄還在 |
| 動態 | 每天定時產生摘要；提醒到期、任務完成也記在這裡 |
| 任務與待批准 | 較長的工作交給背景執行；需要你同意的動作先排在「等你決定」 |
| 目標與提醒 | 目標有進度條；提醒到時間會通知，可在對話裡用講的設定 |

助理目前能用的工具：設定提醒、完成提醒、新增目標、更新目標、開始背景任務、存成筆記檔。
它不能上網，也讀不到信件或行事曆。

### 什麼時候會先問你

- 把內容寫成筆記檔（寫到資料庫以外的地方）：一律先問。
- 助理自己主動提出的動作（每日摘要後的建議）：一律先問。
- 你在對話裡直接要求的提醒、目標、背景任務：直接做，並在對話串留下紀錄。

## 需要什麼

- Rust 1.85 以上（`rustup` 安裝即可）
- C 編譯器（編 SQLite 用；Linux 裝 `build-essential`，Windows 用 Rust 預設的 MSVC 工具）
- 一把 LiteLLM 金鑰，以及連得到閘道的網路（例如 SSH 通道）

## 啟動

### 做法一：在自己電腦上跑（建議先這樣）

另開一個視窗把閘道的通道開著：

```bash
ssh -N -L 4000:127.0.0.1:4000 <帳號>@<GB10 主機>
```

然後：

```bash
export GB10_LLM_KEY=sk-你的金鑰        # PowerShell：$env:GB10_LLM_KEY = "sk-你的金鑰"
cargo run --release
```

瀏覽器開 <http://127.0.0.1:8787>。

### 做法二：在 GB10 上跑

好處是不關機，每日摘要和提醒會一直運作。有兩件事要先注意：

1. **一定要設登入密語。** GB10 是多人共用的，同一台機器上的其他帳號都連得到 `127.0.0.1`。
2. 常駐服務會佔用共用機器的資源，先跟管理者說一聲。

```bash
export GB10_LLM_KEY=sk-你的金鑰
export LINK_X_TOKEN=<一串夠長的隨機字，至少 12 個字元>
./target/release/link_x
```

在自己電腦上把埠轉過來，再開 <http://127.0.0.1:8787>：

```bash
ssh -N -L 8787:127.0.0.1:8787 <帳號>@<GB10 主機>
```

### 手機和 Quest 3

它們不方便開 SSH 通道，所以要讓 Link_X 聽區域網路的位址，並設登入密語：

```bash
export LINK_X_BIND=0.0.0.0:8787
export LINK_X_TOKEN=<一串夠長的隨機字>
```

然後在手機或 Quest 3 的瀏覽器開 `http://<那台電腦的區網 IP>:8787`。

- 這是沒有加密的 HTTP，只適合在自己信任的網路用。要更安全，建議用 Tailscale 這類私人網路，或在前面放一個有 HTTPS 的反向代理。
- 瀏覽器規定麥克風只能在 `localhost` 或 HTTPS 使用，所以區網 HTTP 下「語音」按鈕不會出現。
- 在 Quest 的瀏覽器會自動用特大字，也可以在「設定」改。
- 可以從瀏覽器選單「加到主畫面／安裝」當成 app 開。

## 設定

| 環境變數 | 預設 | 說明 |
|---|---|---|
| `GB10_LLM_KEY` | 無（必填） | 閘道金鑰；也接受 `OPENAI_API_KEY` |
| `LLM_BASE_URL` | `http://127.0.0.1:4000/v1` | 閘道網址；也接受 `OPENAI_BASE_URL` |
| `LLM_MODEL` | `nemotron-lightning` | 預設模型，之後可在介面的「設定」換 |
| `ASR_MODEL` | `breeze-asr-25` | 語音輸入用的辨識模型 |
| `LINK_X_BIND` | `127.0.0.1:8787` | 聽哪個位址和埠 |
| `LINK_X_TOKEN` | 無 | 登入密語；綁在非本機位址時必填 |
| `LINK_X_DATA` | `./data` | 資料庫和筆記的位置（權限 700） |
| `LINK_X_NAME` | `Link_X` | 顯示名稱 |
| `LLM_CONCURRENCY` | `2` | 同時送給閘道的請求數（閘道預設每把金鑰 2 個） |
| `LINK_X_MCP_CONFIG` | `<資料目錄>/mcp.json` | MCP server 設定檔路徑，沒有此檔案時不啟用 MCP |
| `LLM_STREAM` | `1` | 設 `0` 改用非串流，除錯用 |
| `TZ` | 系統時區 | 提醒時間用的時區，例如 `Asia/Taipei` |

模型、思考量（`reasoning_effort`）、每日摘要時間、文字大小、深淺色，都在介面右上角的「設定」。

閘道是 `https://` 時要多編一個功能：`cargo build --release --features tls`。

## 模型怎麼選

- 要用提醒、目標、任務這些功能，模型必須支援工具呼叫。`nemotron-lightning` 可以。
- 選到不支援工具的模型時，Link_X 會退回純聊天，並在畫面上告訴你。
- `muse-glimmer-1.5` 請在設定把思考量設成 `low` 或 `high`，不設會用最慢的 `xhigh`。
- 模型清單裡的 `claude-*` 是閘道轉送到雲端的，對話內容會離開 GB10。

## 程式結構

```
src/main.rs    啟動、設定、共用狀態
src/db.rs      SQLite 結構與存取
src/llm.rs     跟閘道講話：串流、工具呼叫、模型清單、語音辨識
src/tools.rs   助理能做的動作，以及批准流程
src/agent.rs   對話迴圈、每日摘要、背景任務
src/sched.rs   排程：提醒到期、每日摘要、任務佇列
src/api.rs     HTTP 端點、登入、來源檢查
src/web.rs     把前端檔案編進執行檔
web/           前端（HTML、CSS、JS，沒有建置步驟）
dev/           假閘道和測試
```

資料都在 `LINK_X_DATA`：`link_x.db` 是 SQLite，`notes/` 是批准後存下的筆記。金鑰只在後端，瀏覽器拿不到。

## MCP（擴充工具）

Link_X 支援 stdio 傳輸的 [MCP](https://modelcontextprotocol.io) server。先安裝 server 本身（大多數官方 server 用 `npx` 或 `uvx` 直接跑），再在設定檔裡登記，啟動 Link_X 時會自動啟動它們並把工具加進聊天。

把下面存成 `<資料目錄>/mcp.json`（或用 `LINK_X_MCP_CONFIG` 指定別的路徑），然後重啟 Link_X：

```json
{
  "mcpServers": {
    "filesystem": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "/home/使用者/文件"]
    },
    "fetch": {
      "command": "uvx",
      "args": ["mcp-server-fetch"]
    }
  }
}
```

每個 server 可以帶 `env`（環境變數，例如金鑰）。工具會以 `mcp__<server>__<工具名>` 的形式出現，**一律需要你在介面上批准**才會執行，啟動時若某個 server 連不上，只會跳過它、不影響其他功能。目前只支援 stdio，遠端 HTTP/SSE 尚未支援。

### 檔案工具的同意方式

`filesystem` server 以啟動 Link_X 的使用者身份執行，不用 sudo，讀取受系統檔案權限限制。設定檔的根目錄可以放開到 `/`（例如 `data/mcp.json`），真正的安全線是批准：

- **只讀**工具（列目錄、讀檔案、搜尋）：第一次看某個資料夾時跳出「等你決定」，可選「批准」（只這一次）或「以後都允許這個資料夾」（之後看這個資料夾及子目錄不再問）。
- **寫入、移動、刪除**工具：每次都問，不進永久同意清單。
- 永久允許的資料夾清單在「設定」裡看得到，可以隨時撤銷。

判斷「是不是已允許的資料夾」的規則：

- 一次讀多個檔案時，**每一個**路徑都要在已允許的資料夾裡，否則照樣問。
- 路徑會先解開 `..` 和符號連結再比對：已允許的資料夾裡有個連結指到外面，算外面的資料夾。
- 相對路徑和 `~` 開頭的路徑每次都問（實際指到哪裡由 server 決定，Link_X 判斷不了）。

工具輸出超過 20,000 字會截斷，免得一個大檔案塞滿模型的上下文。

一次回覆裡有多個工具呼叫時，不用批准的照常執行，需要批准的各自出現在「等你決定」；全部決定完，助理才接著回答。等待期間如果你已經接著聊別的，批准照樣會執行，但結果只顯示在對話串的事件裡，不會插進後面的對話。

Server 用時才啟動、閒置自動關閉：啟動 Link_X 時只探測一次工具清單就關閉，第一次呼叫工具時才重新啟動，閒置逾時（`LINK_X_MCP_IDLE_SECS`，預設 60 秒）後自動關閉，不用另外開關服務。`LINK_X_MCP_IDLE_SECS` 也可寫進環境變數調整。

## 測試

不需要真的閘道，用假閘道就能跑：

```bash
python3 dev/mock_gateway.py 4000 &                       # 假閘道，金鑰 sk-test
GB10_LLM_KEY=sk-test LINK_X_DATA=/tmp/pd cargo run &    # Link_X
cargo test                                               # 單元測試
python3 dev/e2e_test.py http://127.0.0.1:8787 /tmp/pd    # 端到端測試，要用全新的資料夾
python3 dev/ui_check.py /tmp/shots                       # 用無頭瀏覽器操作介面並截圖（需要 playwright）
```

要連檔案工具的批准一起測，啟動 Link_X 前先登記假的 MCP server（沒登記時這一段會自動略過）：

```bash
mkdir -p /tmp/pd && echo '{"mcpServers":{"filesystem":{"command":"python3","args":["'$PWD'/dev/mock_mcp.py"]}}}' > /tmp/pd/mcp.json
```

## 已知限制

- 只用假閘道測過，還沒接過真的 GB10 閘道。真模型的工具呼叫行為可能和假閘道不同。
- Quest 3、iPhone、Android 實機都還沒測過；桌面版和手機尺寸是用 Chrome 測的。
- 還沒有外部連接（信件、行事曆、網頁搜尋）。
- 背景任務一次跑一個。
- 單一使用者：一個執行檔一份資料，沒有多帳號。
