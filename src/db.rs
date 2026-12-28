//! SQLite 存取。所有時間都存 unix 秒（INTEGER），顯示時才轉成當地時間。

use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Datelike, Local, TimeZone};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Params};
use serde_json::{Map, Value, json};

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS conversations(
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  title      TEXT NOT NULL DEFAULT '新對話',
  summary      TEXT NOT NULL DEFAULT '',     -- 較早內容的摘要（對話太長時自動產生）
  summary_upto INTEGER NOT NULL DEFAULT 0,   -- 摘要涵蓋到哪一則訊息（含），之後的才原文送給模型
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS messages(
  id             INTEGER PRIMARY KEY AUTOINCREMENT,
  role           TEXT NOT NULL,              -- user | assistant | tool | event
  content        TEXT NOT NULL DEFAULT '',
  tool_calls     TEXT,                       -- assistant 才有，JSON 陣列
  tool_call_id   TEXT,                       -- tool 才有
  conversation_id INTEGER,                   -- NULL 代表背景事件，所有對話都看得到
  created_at     INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS reminders(
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  text       TEXT NOT NULL,
  due_at     INTEGER NOT NULL,
  status     TEXT NOT NULL DEFAULT 'pending',  -- pending | fired | done
  repeat     TEXT NOT NULL DEFAULT '',         -- '' | daily | weekdays | weekly | monthly
  created_at INTEGER NOT NULL,
  fired_at   INTEGER
);
CREATE TABLE IF NOT EXISTS goals(
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  title       TEXT NOT NULL,
  note        TEXT NOT NULL DEFAULT '',
  target_date TEXT,                            -- YYYY-MM-DD
  progress    INTEGER NOT NULL DEFAULT 0,      -- 0..100
  status      TEXT NOT NULL DEFAULT 'active',  -- active | done | archived
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS tasks(
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  title        TEXT NOT NULL,
  instructions TEXT NOT NULL,
  status       TEXT NOT NULL DEFAULT 'queued', -- queued | running | done | failed | cancelled
  result       TEXT NOT NULL DEFAULT '',
  error        TEXT NOT NULL DEFAULT '',
  run_at       INTEGER,                        -- 排定的開始時間；NULL 代表馬上
  repeat       TEXT NOT NULL DEFAULT '',       -- 同 reminders.repeat
  kind         TEXT NOT NULL DEFAULT '',       -- '' 是使用者交辦的；patrol 是定時巡視，做完就刪，結果寫在動態
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS approvals(
  id             INTEGER PRIMARY KEY AUTOINCREMENT,
  tool           TEXT NOT NULL,
  summary        TEXT NOT NULL,
  args           TEXT NOT NULL,                -- JSON
  origin         TEXT NOT NULL,                -- chat | brief | task
  status         TEXT NOT NULL DEFAULT 'pending', -- pending | running | approved | rejected | failed
  result         TEXT NOT NULL DEFAULT '',
  conversation_id INTEGER,                     -- chat 來源才有，決定後用來接續對話
  message_id     INTEGER,                      -- chat 來源才有，提出這個呼叫的 assistant 訊息
  tool_call_id   TEXT,                         -- chat 來源才有，對應 assistant 的 tool_calls
  task_id        INTEGER,                      -- task 來源才有，哪個背景任務在等這個決定
  created_at     INTEGER NOT NULL,
  decided_at     INTEGER
);
CREATE TABLE IF NOT EXISTS feed(
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  kind       TEXT NOT NULL,                    -- brief | reminder | task | patrol | notice
  title      TEXT NOT NULL,
  body       TEXT NOT NULL DEFAULT '',
  ref_id     INTEGER,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS permissions(
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  kind       TEXT NOT NULL,                    -- fs_read | fs_write | web | tool
  scope      TEXT NOT NULL,                    -- 資料夾、主機名稱或工具名稱
  created_at INTEGER NOT NULL,
  UNIQUE(kind, scope)
);
CREATE TABLE IF NOT EXISTS memories(
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  text       TEXT NOT NULL,                    -- 每個對話都會讓模型看到
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS rules(
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  text       TEXT NOT NULL,                    -- 長期交代：每次巡視都要看的事
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS pages(
  url        TEXT PRIMARY KEY,                 -- 巡視看過的網頁，下次比對有沒有變
  text       TEXT NOT NULL,
  seen_at    INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS skills(
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  name       TEXT NOT NULL UNIQUE,
  when_to_use TEXT NOT NULL,                   -- 什麼時候用。名稱和這一欄每個對話都看得到，步驟要用時才讀
  steps      TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions(
  id         TEXT PRIMARY KEY,                 -- 登入後發的隨機編號，cookie 裡放的是它，不是密語
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS kv(
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS reminders_due ON reminders(status, due_at);
"#;

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

impl Db {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(SCHEMA)?;
        // 舊資料庫的 messages 還沒有 conversation_id：補上欄位，原有的對話歸入第一個對話。
        // 事件維持 NULL（所有對話都看得到）。欄位不設預設值，每個 INSERT 都要自己寫清楚。
        if add_column(&conn, "messages", "conversation_id", "INTEGER")? {
            conn.execute("UPDATE messages SET conversation_id=1 WHERE role!='event'", [])?;
        }
        // 一個對話都沒有才補。不能只看編號 1 在不在，不然使用者刪掉它，重啟後又會冒出來。
        conn.execute(
            "INSERT INTO conversations(id,title,created_at,updated_at) SELECT 1,'對話',strftime('%s','now'),strftime('%s','now') WHERE NOT EXISTS (SELECT 1 FROM conversations)",
            [],
        )?;
        add_column(&conn, "approvals", "conversation_id", "INTEGER")?;
        add_column(&conn, "approvals", "message_id", "INTEGER")?;
        add_column(&conn, "approvals", "tool_call_id", "TEXT")?;
        add_column(&conn, "approvals", "task_id", "INTEGER")?;
        add_column(&conn, "conversations", "summary", "TEXT NOT NULL DEFAULT ''")?;
        add_column(&conn, "conversations", "summary_upto", "INTEGER NOT NULL DEFAULT 0")?;
        add_column(&conn, "reminders", "repeat", "TEXT NOT NULL DEFAULT ''")?;
        add_column(&conn, "tasks", "run_at", "INTEGER")?;
        add_column(&conn, "tasks", "repeat", "TEXT NOT NULL DEFAULT ''")?;
        add_column(&conn, "tasks", "kind", "TEXT NOT NULL DEFAULT ''")?;
        // 看過信件（或看過這種內容）的標記：這些只能給 mail.rs 的 MAIL_MODEL 看。設了就不拿掉。
        for table in ["conversations", "tasks", "approvals", "feed"] {
            add_column(&conn, table, "mail", "INTEGER NOT NULL DEFAULT 0")?;
        }
        add_column(&conn, "approvals", "warning", "TEXT NOT NULL DEFAULT ''")?;
        // 上次關機時執行到一半的批准：不確定做完沒有，不能自動重做（可能是寫入）。
        conn.execute(
            "UPDATE approvals SET status='failed', result='程式在執行途中被關閉，不確定有沒有完成', decided_at=strftime('%s','now') WHERE status='running'",
            [],
        )?;
        // 上次關機時還在跑的任務，重新排隊（從頭做）；它當時在等的批准請求已經沒有人等了，一起清掉。
        conn.execute("UPDATE tasks SET status='queued' WHERE status='running'", [])?;
        conn.execute("DELETE FROM approvals WHERE task_id IS NOT NULL AND status='pending'", [])?;
        // 舊版把「永久允許讀取的資料夾」存成 kv 裡的一個 JSON 陣列，搬進權限表。
        let old: Option<String> = conn.query_row("SELECT value FROM kv WHERE key='fs_approvals'", [], |r| r.get(0)).ok();
        if let Some(old) = old {
            for root in serde_json::from_str::<Vec<String>>(&old).unwrap_or_default() {
                conn.execute("INSERT OR IGNORE INTO permissions(kind,scope,created_at) VALUES('fs_read',?1,strftime('%s','now'))", [root])?;
            }
            conn.execute("DELETE FROM kv WHERE key='fs_approvals'", [])?;
        }
        Ok(Db(Arc::new(Mutex::new(conn))))
    }

    /// 借用連線做一段同步工作。不要在 closure 裡 await。
    pub fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, String> {
        let conn = self.0.lock().unwrap_or_else(|e| e.into_inner());
        f(&conn).map_err(|e| format!("資料庫錯誤：{e}"))
    }

    pub fn rows(&self, sql: &str, params: impl Params) -> Result<Vec<Value>, String> {
        self.with(|c| rows(c, sql, params))
    }

    pub fn exec(&self, sql: &str, params: impl Params) -> Result<usize, String> {
        self.with(|c| c.execute(sql, params))
    }

    /// 回傳單一整數的查詢，例如 `SELECT COUNT(*) …`。
    pub fn count(&self, sql: &str, params: impl Params) -> Result<i64, String> {
        self.with(|c| c.query_row(sql, params, |r| r.get(0)))
    }

    /// 執行 INSERT 並回傳新的 id。
    pub fn insert(&self, sql: &str, params: impl Params) -> Result<i64, String> {
        self.with(|c| {
            c.execute(sql, params)?;
            Ok(c.last_insert_rowid())
        })
    }

    pub fn kv_get(&self, key: &str) -> Option<String> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT value FROM kv WHERE key=?1")?;
            let mut it = stmt.query([key])?;
            match it.next()? {
                Some(row) => Ok(Some(row.get::<_, String>(0)?)),
                None => Ok(None),
            }
        })
        .ok()
        .flatten()
    }

    pub fn kv_set(&self, key: &str, value: &str) -> Result<(), String> {
        self.exec(
            "INSERT INTO kv(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [key, value],
        )
        .map(|_| ())
    }
}

/// 舊資料庫缺這個欄位就補上。回傳是否真的新增了。
fn add_column(conn: &Connection, table: &str, column: &str, decl: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let exists = stmt.query_map([], |r| r.get::<_, String>(1))?.any(|name| name.as_deref() == Ok(column));
    if !exists {
        conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"), [])?;
    }
    Ok(!exists)
}

/// 把查詢結果轉成 JSON 物件陣列，欄位名就是 key。
pub fn rows(conn: &Connection, sql: &str, params: impl Params) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare(sql)?;
    let names: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    let mapped = stmt.query_map(params, |row| {
        let mut m = Map::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            let v = match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(f) => json!(f),
                ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
                ValueRef::Blob(_) => Value::Null,
            };
            m.insert(name.clone(), v);
        }
        Ok(Value::Object(m))
    })?;
    mapped.collect()
}

pub fn now() -> i64 {
    Local::now().timestamp()
}

pub fn local(ts: i64) -> DateTime<Local> {
    Local.timestamp_opt(ts, 0).single().unwrap_or_else(Local::now)
}

/// 給模型和使用者看的時間，例如「12/21（週一）14:30」。
pub fn fmt_time(ts: i64) -> String {
    let t = local(ts);
    format!("{}（{}）{}", t.format("%m/%d"), weekday(&t), t.format("%H:%M"))
}

pub fn weekday(t: &impl Datelike) -> &'static str {
    ["週一", "週二", "週三", "週四", "週五", "週六", "週日"][t.weekday().num_days_from_monday() as usize]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deleted_first_conversation_stays_deleted() {
        let path = std::env::temp_dir().join(format!("link_x_db_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let ids = |db: &Db| db.rows("SELECT id FROM conversations ORDER BY id", []).unwrap().iter().map(|r| r["id"].as_i64().unwrap()).collect::<Vec<_>>();
        let db = Db::open(&path).unwrap();
        assert_eq!(ids(&db), [1]);
        db.exec("INSERT INTO conversations(id,created_at,updated_at) VALUES(2,0,0)", []).unwrap();
        db.exec("DELETE FROM conversations WHERE id=1", []).unwrap();
        drop(db);
        assert_eq!(ids(&Db::open(&path).unwrap()), [2]);
        let _ = std::fs::remove_file(&path);
    }
}
