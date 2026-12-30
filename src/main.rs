//! Link_X：接自己 LiteLLM 閘道的個人助理。
//! 後端負責對話、工具、排程和資料；前端是內嵌在執行檔裡的網頁。

mod agent;
mod api;
mod builtin;
mod db;
mod google;
mod mail;
mod llm;
mod mcp;
mod page;
mod push;
mod sched;
mod tools;
mod web;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::broadcast;

pub struct Config {
    pub app_name: String,
    pub bind: SocketAddr,
    pub default_model: String,
    pub asr_model: String,
    /// 設了才需要登入。綁在非本機位址時一定要設。
    pub token: Option<String>,
    pub data_dir: PathBuf,
    /// 讓 web_fetch 也能抓本機和區網的位址。預設不行。
    pub fetch_private: bool,
    /// 自己架的 SearXNG 網址。沒設就沒有上網搜尋。
    pub search_url: Option<String>,
    /// 手機通知送到哪個 ntfy 伺服器。
    pub ntfy_url: String,
    /// 安靜這麼多秒之後才做對話摘要。
    pub summary_wait_secs: i64,
    /// 等批准的事放多久沒人理，才通知手機（秒）。
    pub push_wait_secs: i64,
}

pub struct AppState {
    pub cfg: Config,
    pub db: db::Db,
    pub llm: llm::Llm,
    /// 已連線的 MCP server（沒有設定檔時為空）。
    pub mcp: Arc<mcp::McpManager>,
    /// 個人的 Google 帳號：行事曆。
    pub google: google::Google,
    /// UCO 學校的 Google 帳號：讀信。
    pub uco: google::Google,
    /// 推給所有開著的頁面的即時事件（JSON 字串）。
    pub events: broadcast::Sender<String>,
    /// 對話一次只跑一輪，避免兩個分頁同時送出時歷史交錯。
    pub chat_lock: tokio::sync::Mutex<()>,
    /// 正在回答的對話編號，0 是沒有。前端靠它顯示「思考中」（批准之後的接續沒有串流可看）。
    /// 有 `chat_lock` 擋著，同時最多一個。
    pub answering: std::sync::atomic::AtomicI64,
    /// 閘道最近一次算過對話開頭的時間，和那是哪個對話（0 是還沒有歷史的）；正在暖機時鎖著（見 `agent::warm`）。
    pub warm: tokio::sync::Mutex<(i64, i64)>,
    /// 太長而被省略過的工具結果全文，給 `read_more` 拿（見 `tools::clip`）。
    pub cut: std::sync::Mutex<std::collections::VecDeque<tools::Cut>>,
    /// 還沒結束的背景任務（編號和中止把手），取消時用來真的停下它。停下來等批准的也在裡面。
    pub running_tasks: std::sync::Mutex<std::collections::HashMap<i64, tokio::task::AbortHandle>>,
    /// 正在產生摘要的對話，避免同一個對話同時摘要兩次。
    pub summarizing: std::sync::Mutex<std::collections::HashSet<i64>>,
}

impl AppState {
    pub fn notify(&self, v: Value) {
        let _ = self.events.send(v.to_string());
    }

    pub fn model(&self) -> String {
        self.db.kv_get("model").filter(|s| !s.is_empty()).unwrap_or_else(|| self.cfg.default_model.clone())
    }

    /// 這個對話或任務（`table` 是 conversations 或 tasks）看過信件了沒有。查不到就當作看過。
    pub fn seen_mail(&self, table: &str, id: i64) -> bool {
        self.db.count(&format!("SELECT COUNT(*) FROM {table} WHERE id=?1 AND mail=1"), [id]).unwrap_or(1) > 0
    }

    /// 記下看過信件。要在信件內容存進資料庫之前呼叫。
    pub fn mark_mail(&self, table: &str, id: i64) -> Result<(), String> {
        self.db.exec(&format!("UPDATE {table} SET mail=1 WHERE id=?1"), [id]).map(|_| ())
    }

    /// 要用哪個模型：內容裡有信件的，不管設定選了什麼都只用 `MAIL_MODEL`。
    /// 一律先把要送的內容讀出來，再看有沒有標記：標記比內容先寫，這個順序才不會漏。
    pub fn model_for(&self, mail: bool) -> String {
        if mail { mail::MAIL_MODEL.to_string() } else { self.model() }
    }

    /// 沒設定過時用 medium：預設模型 muse 不指定的話會用最慢的 xhigh。
    /// 使用者在設定選了「不指定」（存成空字串）才真的不送。
    pub fn reasoning_effort(&self) -> Option<String> {
        self.db.kv_get("reasoning_effort").or_else(|| Some("medium".into())).filter(|s| !s.is_empty())
    }

    pub fn brief_time(&self) -> String {
        self.db.kv_get("brief_time").filter(|s| s.len() == 5).unwrap_or_else(|| "08:00".into())
    }

    /// 每隔幾小時巡視一次；0 是不巡視。
    pub fn patrol_hours(&self) -> i64 {
        self.db.kv_get("patrol_hours").and_then(|s| s.parse().ok()).unwrap_or(4)
    }

    /// 在對話串裡插入一筆事件（工具結果、提醒到期、任務完成…）。不會送給模型。
    /// `conversation_id` 是事件所屬的對話；`None` 是背景事件，其中提醒和任務所有對話都看得到，其他的不顯示在對話裡。
    pub fn thread_event(&self, conversation_id: Option<i64>, payload: Value) {
        if let Err(e) = self.db.insert(
            "INSERT INTO messages(role,content,conversation_id,created_at) VALUES('event',?1,?2,?3)",
            rusqlite::params![payload.to_string(), conversation_id, db::now()],
        ) {
            eprintln!("寫入對話事件失敗：{e}");
        }
        self.notify(json!({"type": "thread"}));
    }

    pub fn feed_add(&self, kind: &str, title: &str, body: &str, ref_id: Option<i64>) {
        self.feed_add_from(kind, title, body, ref_id, false);
    }

    /// `mail` 是內容有沒有來自信件的部分。
    pub fn feed_add_from(&self, kind: &str, title: &str, body: &str, ref_id: Option<i64>, mail: bool) {
        if let Err(e) = self.db.insert(
            "INSERT INTO feed(kind,title,body,ref_id,created_at,mail) VALUES(?1,?2,?3,?4,?5,?6)",
            rusqlite::params![kind, title, body, ref_id, db::now(), mail],
        ) {
            eprintln!("寫入動態失敗：{e}");
        }
        push::feed(self, kind, title, mail);
        self.notify(json!({"type": "feed", "kind": kind, "title": title}));
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

#[tokio::main]
async fn main() {
    let key = env("GB10_LLM_KEY").or_else(|| env("OPENAI_API_KEY")).unwrap_or_else(|| {
        eprintln!("找不到金鑰。請先設定環境變數：export GB10_LLM_KEY=sk-你的金鑰");
        std::process::exit(2);
    });
    let base = env("LLM_BASE_URL").or_else(|| env("OPENAI_BASE_URL")).unwrap_or_else(|| "http://127.0.0.1:4000/v1".into());
    let bind: SocketAddr = env("LINK_X_BIND").unwrap_or_else(|| "127.0.0.1:8787".into()).parse().unwrap_or_else(|e| {
        eprintln!("LINK_X_BIND 格式不對（例如 127.0.0.1:8787）：{e}");
        std::process::exit(2);
    });
    let token = env("LINK_X_TOKEN");
    if !bind.ip().is_loopback() && token.is_none() {
        eprintln!(
            "LINK_X_BIND 設成 {bind}，同一個網路上的人都連得到。\n請同時設定登入密語：export LINK_X_TOKEN=<一串夠長的隨機字>"
        );
        std::process::exit(2);
    }
    if token.as_deref().is_some_and(|t| t.len() < 12) {
        eprintln!("LINK_X_TOKEN 太短，至少 12 個字元。");
        std::process::exit(2);
    }
    let data_dir = PathBuf::from(env("LINK_X_DATA").unwrap_or_else(|| "data".into()));
    if let Err(e) = std::fs::create_dir_all(data_dir.join("notes")) {
        eprintln!("建立資料夾 {} 失敗：{e}", data_dir.display());
        std::process::exit(2);
    }
    // 對話和筆記只給自己看：共用主機上其他帳號不能讀這個資料夾。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o700));
    }
    let db = db::Db::open(&data_dir.join("link_x.db")).unwrap_or_else(|e| {
        eprintln!("開啟資料庫失敗：{e}");
        std::process::exit(2);
    });
    // 密語換了（或拿掉了），之前登入的裝置全部要重新登入。資料庫裡只留密語的指紋，不留密語本身。
    // 超過 30 天的登入也順手清掉。
    let token_tag = {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        token.hash(&mut h);
        format!("{:016x}", h.finish())
    };
    let changed = db.kv_get("token_tag").as_deref() != Some(token_tag.as_str());
    let cleared = db
        .exec("DELETE FROM sessions WHERE ?1 OR created_at<?2", rusqlite::params![changed, db::now() - api::SESSION_SECS])
        .and_then(|_| db.kv_set("token_tag", &token_tag));
    if let Err(e) = cleared {
        eprintln!("整理登入紀錄失敗：{e}");
        std::process::exit(2);
    }

    let mcp_config = PathBuf::from(env("LINK_X_MCP_CONFIG").unwrap_or_else(|| data_dir.join("mcp.json").to_string_lossy().into_owned()));
    let mcp_idle_secs = env("LINK_X_MCP_IDLE_SECS").and_then(|v| v.parse().ok()).unwrap_or(600); // 要夠久：瀏覽器一關，等批准時開著的網頁就沒了
    let mcp = mcp::McpManager::init(mcp_config, mcp_idle_secs).await;

    let stream = env("LLM_STREAM").map(|v| v != "0").unwrap_or(true);
    let concurrency = env("LLM_CONCURRENCY").and_then(|v| v.parse().ok()).unwrap_or(2);
    let (events, _) = broadcast::channel(64);
    let google = google::Google::new(google::PERSONAL, &data_dir, env("LINK_X_GOOGLE_BASE"));
    let uco = google::Google::new(google::UCO, &data_dir, env("LINK_X_GOOGLE_BASE"));
    let state = Arc::new(AppState {
        cfg: Config {
            app_name: env("LINK_X_NAME").unwrap_or_else(|| "Link_X".into()),
            bind,
            default_model: env("LLM_MODEL").unwrap_or_else(|| "muse-glimmer-1.5".into()),
            asr_model: env("ASR_MODEL").unwrap_or_else(|| "breeze-asr-25".into()),
            token,
            data_dir,
            fetch_private: env("LINK_X_FETCH_PRIVATE").is_some_and(|v| v == "1"),
            search_url: env("LINK_X_SEARCH_URL"),
            ntfy_url: env("LINK_X_NTFY_URL").unwrap_or_else(|| "https://ntfy.sh".into()),
            summary_wait_secs: env("LINK_X_SUMMARY_WAIT_SECS").and_then(|v| v.parse().ok()).unwrap_or(90),
            push_wait_secs: env("LINK_X_PUSH_WAIT_SECS").and_then(|v| v.parse().ok()).unwrap_or(60),
        },
        db,
        llm: llm::Llm::new(base.clone(), key, stream, concurrency),
        mcp,
        google,
        uco,
        events,
        chat_lock: tokio::sync::Mutex::new(()),
        answering: Default::default(),
        warm: Default::default(),
        cut: Default::default(),
        running_tasks: Default::default(),
        summarizing: Default::default(),
    });

    tokio::spawn(sched::run(state.clone()));
    let st = state.clone();
    tokio::spawn(async move { agent::warm(&st, None).await });

    let app = api::router(state.clone());
    let listener = tokio::net::TcpListener::bind(bind).await.unwrap_or_else(|e| {
        eprintln!("無法使用 {bind}：{e}\n換一個埠試試：export LINK_X_BIND=127.0.0.1:8788");
        std::process::exit(2);
    });
    println!("{} 已啟動", state.cfg.app_name);
    println!("  介面：http://{bind}");
    println!("  模型閘道：{base}（預設模型 {}）", state.model());
    println!("  資料：{}", state.cfg.data_dir.display());
    println!("  登入保護：{}", if state.cfg.token.is_some() { "開" } else { "關（只接受本機連線）" });

    // 即時事件的連線會一直開著，所以 Ctrl-C 時直接結束，不等它們關閉。資料在 SQLite（WAL），不會遺失。
    tokio::select! {
        r = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()) => {
            if let Err(e) = r {
                eprintln!("伺服器錯誤：{e}");
            }
        }
        _ = tokio::signal::ctrl_c() => println!("\n已停止。"),
    }
}
