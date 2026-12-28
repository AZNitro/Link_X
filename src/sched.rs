//! 常駐排程：提醒到期、每日摘要、背景任務佇列。

use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, Timelike};
use rusqlite::params;
use serde_json::json;

use crate::AppState;
use crate::agent;
use crate::db;
use crate::push;
use crate::tools;

pub async fn run(state: Arc<AppState>) {
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        fire_reminders(&state);
        maybe_brief(&state);
        maybe_patrol(&state);
        start_next_task(&state);
        push::waiting_approvals(&state);
    }
}

fn fire_reminders(state: &Arc<AppState>) {
    let now = db::now();
    let due = state
        .db
        .rows("SELECT id,text,due_at,repeat FROM reminders WHERE status='pending' AND due_at<=?1 ORDER BY due_at", [now])
        .unwrap_or_default();
    for r in due {
        let id = r["id"].as_i64().unwrap_or(0);
        let text = r["text"].as_str().unwrap_or("");
        if state.db.exec("UPDATE reminders SET status='fired', fired_at=?2 WHERE id=?1 AND status='pending'", params![id, now]).unwrap_or(0) == 0 {
            continue;
        }
        // 重複的提醒：這一次到期了，同時排好下一次（另一筆）。刪掉那一筆就是停止重複。
        // 之前幾次到期還沒按完成的，由這一次取代，不然每天多一筆沒處理的。
        let repeat = r["repeat"].as_str().unwrap_or("");
        if let Some(next) = tools::next_occurrence(r["due_at"].as_i64().unwrap_or(now), repeat, now) {
            let res = state.db.with(|c| {
                c.execute("UPDATE reminders SET status='done' WHERE status='fired' AND repeat=?1 AND text=?2 AND id!=?3", params![repeat, text, id])?;
                c.execute("INSERT INTO reminders(text,due_at,repeat,created_at) VALUES(?1,?2,?3,?4)", params![text, next, repeat, now])
            });
            if let Err(e) = res {
                eprintln!("排下一次提醒失敗：{e}");
            }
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
        if let Err(e) = agent::run_brief(st.clone(), false).await {
            st.feed_add("notice", "今天的摘要沒有產生", &format!("{e}\n可以按「現在產生摘要」再試一次。"), None);
        }
    });
}

/// 只在白天巡視，半夜不吵人。ponytail: 時段寫死；有人要別的時段再做成設定。
const PATROL_HOURS: std::ops::Range<u32> = 8..22;

/// 該不該巡視了。`last` 是上一次開始的時間，沒巡視過是 0。
fn patrol_due(hour: u32, every: i64, last: i64, now: i64) -> bool {
    every > 0 && PATROL_HOURS.contains(&hour) && now - last >= every * 3600
}

fn maybe_patrol(state: &Arc<AppState>) {
    let last = state.db.kv_get("patrol_at").and_then(|s| s.parse().ok()).unwrap_or(0);
    // 沒有長期交代就沒有要看的東西，queue_patrol 會回錯誤，不用理。
    if patrol_due(Local::now().hour(), state.patrol_hours(), last, db::now()) {
        let _ = queue_patrol(state);
    }
}

/// 排一次巡視。巡視就是一個特別的背景任務，排隊、取消、等批准都走同一套。
pub fn queue_patrol(state: &AppState) -> Result<(), String> {
    if state.db.count("SELECT COUNT(*) FROM rules", [])? == 0 {
        return Err("還沒有長期交代，沒有東西可以看".into());
    }
    if state.db.count("SELECT COUNT(*) FROM tasks WHERE kind='patrol' AND status IN ('queued','running')", [])? > 0 {
        return Err("已經在巡視了".into());
    }
    let now = db::now();
    state.db.kv_set("patrol_at", &now.to_string())?;
    state.db.insert("INSERT INTO tasks(title,instructions,kind,created_at,updated_at) VALUES('巡視','照長期交代看一遍','patrol',?1,?1)", [now])?;
    state.notify(json!({"type": "tasks"}));
    Ok(())
}

/// 同時開著的任務上限，包含停下來等批准的。
const MAX_OPEN_TASKS: i64 = 4;

/// 一次只跑一個背景任務，把閘道的額度留給對話。停下來等使用者批准的不算在跑：它沒有在用模型，
/// 不該讓後面的任務跟著等。批准之後它會接著跑，那時可能短暫有兩個以上同時在跑，由閘道的排隊控制。
fn start_next_task(state: &Arc<AppState>) {
    let count = |cond: &str| state.db.count(&format!("SELECT COUNT(*) FROM tasks t WHERE status='running' {cond}"), []).unwrap_or(MAX_OPEN_TASKS);
    let busy = count("AND NOT EXISTS (SELECT 1 FROM approvals a WHERE a.task_id=t.id AND a.status='pending')");
    if busy > 0 || count("") >= MAX_OPEN_TASKS {
        return;
    }
    let next = state
        .db
        .rows(
            "SELECT id,title,instructions,run_at,repeat,kind,mail FROM tasks WHERE status='queued' AND (run_at IS NULL OR run_at<=?1) ORDER BY id LIMIT 1",
            [db::now()],
        )
        .unwrap_or_default();
    let Some(t) = next.into_iter().next() else { return };
    let id = t["id"].as_i64().unwrap_or(0);
    let now = db::now();
    if state.db.exec("UPDATE tasks SET status='running', updated_at=?2 WHERE id=?1 AND status='queued'", params![id, now]).unwrap_or(0) == 0 {
        return;
    }
    // 定期的任務：這一次開始跑的同時排好下一次（另一筆排隊中的任務）。取消那一筆就是停止重複。
    let repeat = t["repeat"].as_str().unwrap_or("");
    if let Some(next_at) = tools::next_occurrence(t["run_at"].as_i64().unwrap_or(now), repeat, now)
        && let Err(e) = state.db.insert(
            "INSERT INTO tasks(title,instructions,run_at,repeat,created_at,updated_at,mail) VALUES(?1,?2,?3,?4,?5,?5,?6)",
            params![t["title"].as_str().unwrap_or(""), t["instructions"].as_str().unwrap_or(""), next_at, repeat, now, t["mail"].as_i64().unwrap_or(1)],
        )
    {
        eprintln!("排下一次任務失敗：{e}");
    }
    state.notify(json!({"type": "tasks"}));
    let title = t["title"].as_str().unwrap_or("").to_string();
    let instructions = t["instructions"].as_str().unwrap_or("").to_string();
    let patrol = t["kind"] == "patrol";
    // 留著中止把手，使用者取消時才能真的停下它。先拿鎖再開始跑，免得任務結束得比登記還快。
    let mut open = state.running_tasks.lock().unwrap_or_else(|e| e.into_inner());
    let st = state.clone();
    let handle = tokio::spawn(async move {
        if patrol {
            agent::run_patrol(&st, id).await;
        } else {
            agent::run_task(st.clone(), id, title, instructions).await;
        }
        st.running_tasks.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    });
    open.insert(id, handle.abort_handle());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patrols_only_in_daytime_and_after_the_interval() {
        let now = 1_000_000;
        assert!(patrol_due(8, 4, 0, now));
        assert!(patrol_due(21, 4, now - 4 * 3600, now));
        assert!(!patrol_due(12, 4, now - 4 * 3600 + 1, now)); // 還沒到
        assert!(!patrol_due(22, 4, 0, now) && !patrol_due(3, 4, 0, now)); // 半夜
        assert!(!patrol_due(12, 0, 0, now)); // 關掉
    }
}
