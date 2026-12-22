//! 常駐排程：提醒到期、每日摘要、背景任務佇列。

use std::sync::Arc;
use std::time::Duration;

use chrono::Local;
use rusqlite::params;
use serde_json::json;

use crate::AppState;
use crate::agent;
use crate::db;

pub async fn run(state: Arc<AppState>) {
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        fire_reminders(&state);
        maybe_brief(&state);
        start_next_task(&state);
    }
}

fn fire_reminders(state: &Arc<AppState>) {
    let now = db::now();
    let due = state
        .db
        .rows("SELECT id,text FROM reminders WHERE status='pending' AND due_at<=?1 ORDER BY due_at", [now])
        .unwrap_or_default();
    for r in due {
        let id = r["id"].as_i64().unwrap_or(0);
        let text = r["text"].as_str().unwrap_or("");
        if state.db.exec("UPDATE reminders SET status='fired', fired_at=?2 WHERE id=?1 AND status='pending'", params![id, now]).unwrap_or(0) == 0 {
            continue;
        }
        state.feed_add("reminder", &format!("提醒：{text}"), "", Some(id));
        state.thread_event(None, json!({"type": "reminder", "reminder_id": id, "text": text}));
        state.notify(json!({"type": "reminder_fired", "id": id, "text": text}));
    }
}

/// 每天過了設定的時間、而且今天還沒產生過，就產生一次摘要。
fn maybe_brief(state: &Arc<AppState>) {
    let now = Local::now();
    let today = now.format("%Y-%m-%d").to_string();
    if now.format("%H:%M").to_string() < state.brief_time() {
        return;
    }
    if state.db.kv_get("last_brief_date").as_deref() == Some(today.as_str()) {
        return;
    }
    // 先記下日期，避免下一個 tick 重複產生；失敗時也只通知一次，可以手動重試。
    if state.db.kv_set("last_brief_date", &today).is_err() {
        return;
    }
    let st = state.clone();
    tokio::spawn(async move {
        if let Err(e) = agent::run_brief(st.clone()).await {
            st.feed_add("notice", "今天的摘要沒有產生", &format!("{e}\n可以按「現在產生摘要」再試一次。"), None);
        }
    });
}

/// 一次只跑一個背景任務，把閘道的額度留給對話。
fn start_next_task(state: &Arc<AppState>) {
    let running = state.db.rows("SELECT id FROM tasks WHERE status='running' LIMIT 1", []).unwrap_or_default();
    if !running.is_empty() {
        return;
    }
    let next = state
        .db
        .rows("SELECT id,title,instructions FROM tasks WHERE status='queued' ORDER BY id LIMIT 1", [])
        .unwrap_or_default();
    let Some(t) = next.into_iter().next() else { return };
    let id = t["id"].as_i64().unwrap_or(0);
    if state.db.exec("UPDATE tasks SET status='running', updated_at=?2 WHERE id=?1 AND status='queued'", params![id, db::now()]).unwrap_or(0) == 0 {
        return;
    }
    state.notify(json!({"type": "tasks"}));
    let title = t["title"].as_str().unwrap_or("").to_string();
    let instructions = t["instructions"].as_str().unwrap_or("").to_string();
    let handle = tokio::spawn(agent::run_task(state.clone(), id, title, instructions));
    // 留著中止把手，使用者取消時才能真的停下它。
    *state.running_task.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, handle.abort_handle()));
}
