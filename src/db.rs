//! SQLite 存取。所有時間都存 unix 秒（INTEGER），顯示時才轉成當地時間。

use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Local, TimeZone};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Params};
use serde_json::{Map, Value, json};

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS messages(
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  role         TEXT NOT NULL,              -- user | assistant | tool | event
  content      TEXT NOT NULL DEFAULT '',
  tool_calls   TEXT,                       -- assistant 才有，JSON 陣列
  tool_call_id TEXT,                       -- tool 才有
  created_at   INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS reminders(
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  text       TEXT NOT NULL,
  due_at     INTEGER NOT NULL,
  status     TEXT NOT NULL DEFAULT 'pending',  -- pending | fired | done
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
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS approvals(
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  tool       TEXT NOT NULL,
  summary    TEXT NOT NULL,
  args       TEXT NOT NULL,                    -- JSON
  origin     TEXT NOT NULL,                    -- chat | brief
  status     TEXT NOT NULL DEFAULT 'pending',  -- pending | approved | rejected | failed
  result     TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  decided_at INTEGER
);
CREATE TABLE IF NOT EXISTS feed(
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  kind       TEXT NOT NULL,                    -- brief | reminder | task | notice
  title      TEXT NOT NULL,
  body       TEXT NOT NULL DEFAULT '',
  ref_id     INTEGER,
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
        // 上次關機時還在跑的任務，重新排隊。
        conn.execute("UPDATE tasks SET status='queued' WHERE status='running'", [])?;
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

pub fn weekday(t: &DateTime<Local>) -> &'static str {
    use chrono::Datelike;
    ["週一", "週二", "週三", "週四", "週五", "週六", "週日"][t.weekday().num_days_from_monday() as usize]
}
