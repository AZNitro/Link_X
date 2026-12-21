//! Link_X：接自己 LiteLLM 閘道的個人助理。
//! 後端負責對話、工具、排程和資料；前端是內嵌在執行檔裡的網頁。

mod agent;
mod api;
mod db;
mod llm;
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
}

pub struct AppState {
    pub cfg: Config,
    pub db: db::Db,
    pub llm: llm::Llm,
    /// 推給所有開著的頁面的即時事件（JSON 字串）。
    pub events: broadcast::Sender<String>,
    /// 對話一次只跑一輪，避免兩個分頁同時送出時歷史交錯。
    pub chat_lock: tokio::sync::Mutex<()>,
}

impl AppState {
    pub fn notify(&self, v: Value) {
        let _ = self.events.send(v.to_string());
    }

    pub fn model(&self) -> String {
        self.db.kv_get("model").filter(|s| !s.is_empty()).unwrap_or_else(|| self.cfg.default_model.clone())
    }

    pub fn reasoning_effort(&self) -> Option<String> {
        self.db.kv_get("reasoning_effort").filter(|s| !s.is_empty())
    }

    pub fn brief_time(&self) -> String {
        self.db.kv_get("brief_time").filter(|s| s.len() == 5).unwrap_or_else(|| "08:00".into())
    }

    /// 在對話串裡插入一筆事件（工具結果、提醒到期、任務完成…）。不會送給模型。
    pub fn thread_event(&self, payload: Value) {
        let _ = self.db.insert(
            "INSERT INTO messages(role,content,created_at) VALUES('event',?1,?2)",
            rusqlite::params![payload.to_string(), db::now()],
        );
        self.notify(json!({"type": "thread"}));
    }

    pub fn feed_add(&self, kind: &str, title: &str, body: &str, ref_id: Option<i64>) {
        let _ = self.db.insert(
            "INSERT INTO feed(kind,title,body,ref_id,created_at) VALUES(?1,?2,?3,?4,?5)",
            rusqlite::params![kind, title, body, ref_id, db::now()],
        );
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

    let stream = env("LLM_STREAM").map(|v| v != "0").unwrap_or(true);
    let concurrency = env("LLM_CONCURRENCY").and_then(|v| v.parse().ok()).unwrap_or(2);
    let (events, _) = broadcast::channel(64);
    let state = Arc::new(AppState {
        cfg: Config {
            app_name: env("LINK_X_NAME").unwrap_or_else(|| "Link_X".into()),
            bind,
            default_model: env("LLM_MODEL").unwrap_or_else(|| "nemotron-lightning".into()),
            asr_model: env("ASR_MODEL").unwrap_or_else(|| "breeze-asr-25".into()),
            token,
            data_dir,
        },
        db,
        llm: llm::Llm::new(base.clone(), key, stream, concurrency),
        events,
        chat_lock: tokio::sync::Mutex::new(()),
    });

    tokio::spawn(sched::run(state.clone()));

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
        r = axum::serve(listener, app) => {
            if let Err(e) = r {
                eprintln!("伺服器錯誤：{e}");
            }
        }
        _ = tokio::signal::ctrl_c() => println!("\n已停止。"),
    }
}
