//! 助理能做的動作（工具），以及「先問過使用者才做」的批准流程。

use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone};
use rusqlite::params;
use serde_json::{Value, json};

use crate::AppState;
use crate::db;

#[derive(Clone, Copy, PartialEq)]
pub enum Origin {
    /// 使用者在對話裡要求的。
    Chat,
    /// 助理自己主動提出的（例如每日摘要後的建議）。
    Brief,
}

impl Origin {
    fn as_str(self) -> &'static str {
        match self {
            Origin::Chat => "chat",
            Origin::Brief => "brief",
        }
    }
}

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": { "type": "object", "properties": properties, "required": required }
        }
    })
}

/// 給模型的工具清單（OpenAI tools 格式）。`only` 為空表示全部。
pub fn specs(only: &[&str]) -> Value {
    let all = vec![
        spec(
            "add_reminder",
            "在指定時間提醒使用者一件事。",
            json!({
                "text": {"type": "string", "description": "要提醒的內容，簡短一句"},
                "due_at": {"type": "string", "description": "提醒時間，當地時間，格式 YYYY-MM-DD HH:MM"}
            }),
            &["text", "due_at"],
        ),
        spec(
            "close_reminder",
            "把一個提醒標記為完成（使用者說做完了或不需要了）。",
            json!({ "id": {"type": "integer", "description": "提醒的編號"} }),
            &["id"],
        ),
        spec(
            "add_goal",
            "新增一個使用者想長期追蹤的目標。",
            json!({
                "title": {"type": "string", "description": "目標名稱"},
                "note": {"type": "string", "description": "補充說明，可省略"},
                "target_date": {"type": "string", "description": "預計完成日，格式 YYYY-MM-DD，可省略"}
            }),
            &["title"],
        ),
        spec(
            "update_goal",
            "更新目標的進度、狀態或說明。",
            json!({
                "id": {"type": "integer", "description": "目標的編號"},
                "progress": {"type": "integer", "description": "進度百分比 0 到 100"},
                "status": {"type": "string", "enum": ["active", "done", "archived"]},
                "note": {"type": "string"}
            }),
            &["id"],
        ),
        spec(
            "start_task",
            "把需要較長時間的寫作、整理或規劃交給背景執行，完成後會通知使用者。",
            json!({
                "title": {"type": "string", "description": "任務名稱，簡短"},
                "instructions": {"type": "string", "description": "完整的任務說明，包含使用者給的所有條件"}
            }),
            &["title", "instructions"],
        ),
        spec(
            "save_note",
            "把一段內容存成筆記檔（Markdown）。需要使用者批准後才會真的寫入。",
            json!({
                "title": {"type": "string", "description": "筆記標題"},
                "content": {"type": "string", "description": "筆記內容，Markdown"}
            }),
            &["title", "content"],
        ),
    ];
    let picked: Vec<Value> = all
        .into_iter()
        .filter(|s| only.is_empty() || only.contains(&s["function"]["name"].as_str().unwrap_or("")))
        .collect();
    Value::Array(picked)
}

/// 會動到資料庫以外的東西，或是助理自己主動提出的動作，都要先問。
pub fn needs_approval(name: &str, origin: Origin) -> bool {
    name == "save_note" || origin == Origin::Brief
}

fn text(args: &Value, key: &str) -> String {
    args[key].as_str().unwrap_or("").trim().to_string()
}

/// 模型有時會把數字放進字串，兩種都接受。
fn int(args: &Value, key: &str) -> Option<i64> {
    match &args[key] {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.round() as i64)),
        Value::String(s) => s.trim().trim_start_matches('#').parse().ok(),
        _ => None,
    }
}

pub fn parse_due(s: &str) -> Result<i64, String> {
    let s = s.trim().replace('T', " ").replace('/', "-");
    let naive = ["%Y-%m-%d %H:%M", "%Y-%m-%d %H:%M:%S"]
        .iter()
        .find_map(|f| NaiveDateTime::parse_from_str(&s, f).ok())
        .or_else(|| NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(9, 0, 0)))
        .ok_or_else(|| format!("看不懂時間「{s}」，請用 YYYY-MM-DD HH:MM"))?;
    let local = Local.from_local_datetime(&naive).earliest().ok_or("這個時間在當地不存在（日光節約時間交界）")?;
    Ok(local.timestamp())
}

fn valid_date(s: &str) -> bool {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

/// 執行前先檢查參數；送批准前也會檢查，避免把不能執行的請求丟給使用者。
pub fn check(name: &str, args: &Value) -> Result<(), String> {
    match name {
        "add_reminder" => {
            if text(args, "text").is_empty() {
                return Err("缺少提醒內容 text".into());
            }
            let due = parse_due(&text(args, "due_at"))?;
            if due < db::now() - 60 {
                return Err(format!("時間 {} 已經過了，現在是 {}。請重新確認日期。", db::fmt_time(due), db::fmt_time(db::now())));
            }
            Ok(())
        }
        "close_reminder" | "update_goal" => int(args, "id").map(|_| ()).ok_or_else(|| "缺少編號 id".to_string()),
        "add_goal" => {
            if text(args, "title").is_empty() {
                return Err("缺少目標名稱 title".into());
            }
            let d = text(args, "target_date");
            if !d.is_empty() && !valid_date(&d) {
                return Err(format!("看不懂日期「{d}」，請用 YYYY-MM-DD"));
            }
            Ok(())
        }
        "start_task" => {
            if text(args, "title").is_empty() || text(args, "instructions").is_empty() {
                return Err("任務需要 title 和 instructions".into());
            }
            Ok(())
        }
        "save_note" => {
            if text(args, "title").is_empty() || text(args, "content").is_empty() {
                return Err("筆記需要 title 和 content".into());
            }
            Ok(())
        }
        other => Err(format!("沒有「{other}」這個工具")),
    }
}

/// 給使用者看的一句話說明。
pub fn summary(name: &str, args: &Value) -> String {
    match name {
        "add_reminder" => {
            let when = parse_due(&text(args, "due_at")).map(db::fmt_time).unwrap_or_else(|_| text(args, "due_at"));
            format!("提醒「{}」，時間 {}", text(args, "text"), when)
        }
        "close_reminder" => format!("完成提醒 #{}", int(args, "id").unwrap_or(0)),
        "add_goal" => format!("新增目標「{}」", text(args, "title")),
        "update_goal" => {
            let mut parts = Vec::new();
            if let Some(p) = int(args, "progress") {
                parts.push(format!("進度 {}%", p.clamp(0, 100)));
            }
            match text(args, "status").as_str() {
                "done" => parts.push("標記完成".into()),
                "archived" => parts.push("封存".into()),
                "active" => parts.push("重新啟用".into()),
                _ => {}
            }
            if !text(args, "note").is_empty() {
                parts.push("更新說明".into());
            }
            format!("更新目標 #{}：{}", int(args, "id").unwrap_or(0), parts.join("、"))
        }
        "start_task" => format!("背景任務「{}」", text(args, "title")),
        "save_note" => format!("把「{}」存成筆記檔", text(args, "title")),
        other => other.to_string(),
    }
}

/// 真的去做。回傳給模型看的結果文字。
pub fn execute(state: &AppState, name: &str, args: &Value) -> Result<String, String> {
    check(name, args)?;
    let now = db::now();
    match name {
        "add_reminder" => {
            let due = parse_due(&text(args, "due_at"))?;
            let id = state.db.insert(
                "INSERT INTO reminders(text,due_at,created_at) VALUES(?1,?2,?3)",
                params![text(args, "text"), due, now],
            )?;
            state.notify(json!({"type": "reminders"}));
            Ok(format!("已設定提醒 #{id}：{}，時間 {}", text(args, "text"), db::fmt_time(due)))
        }
        "close_reminder" => {
            let id = int(args, "id").unwrap_or(0);
            let n = state.db.exec("UPDATE reminders SET status='done' WHERE id=?1 AND status!='done'", [id])?;
            state.notify(json!({"type": "reminders"}));
            if n == 0 { Err(format!("找不到未完成的提醒 #{id}")) } else { Ok(format!("提醒 #{id} 已完成")) }
        }
        "add_goal" => {
            let d = text(args, "target_date");
            let id = state.db.insert(
                "INSERT INTO goals(title,note,target_date,created_at,updated_at) VALUES(?1,?2,?3,?4,?4)",
                params![text(args, "title"), text(args, "note"), if d.is_empty() { None } else { Some(d) }, now],
            )?;
            state.notify(json!({"type": "goals"}));
            Ok(format!("已新增目標 #{id}：{}", text(args, "title")))
        }
        "update_goal" => {
            let id = int(args, "id").unwrap_or(0);
            let status = text(args, "status");
            if !status.is_empty() && !["active", "done", "archived"].contains(&status.as_str()) {
                return Err("status 只能是 active、done 或 archived".into());
            }
            let n = state.db.exec(
                "UPDATE goals SET
                   progress = COALESCE(?2, progress),
                   status   = COALESCE(NULLIF(?3,''), status),
                   note     = COALESCE(NULLIF(?4,''), note),
                   updated_at = ?5
                 WHERE id=?1",
                params![id, int(args, "progress").map(|p| p.clamp(0, 100)), status, text(args, "note"), now],
            )?;
            state.notify(json!({"type": "goals"}));
            if n == 0 { Err(format!("找不到目標 #{id}")) } else { Ok(format!("目標 #{id} 已更新")) }
        }
        "start_task" => {
            let id = state.db.insert(
                "INSERT INTO tasks(title,instructions,created_at,updated_at) VALUES(?1,?2,?3,?3)",
                params![text(args, "title"), text(args, "instructions"), now],
            )?;
            state.notify(json!({"type": "tasks"}));
            Ok(format!("任務 #{id}「{}」已排入背景執行，完成後會通知使用者", text(args, "title")))
        }
        "save_note" => {
            let title = text(args, "title");
            let slug: String = title
                .chars()
                .map(|c| if c.is_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .split('-')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("-")
                .chars()
                .take(40)
                .collect();
            let file = format!("{}-{}.md", Local::now().format("%Y%m%d-%H%M%S"), if slug.is_empty() { "note".into() } else { slug });
            let path = state.cfg.data_dir.join("notes").join(&file);
            std::fs::write(&path, format!("# {title}\n\n{}\n", text(args, "content")))
                .map_err(|e| format!("寫入 {} 失敗：{e}", path.display()))?;
            Ok(format!("已存成 {}", path.display()))
        }
        other => Err(format!("沒有「{other}」這個工具")),
    }
}

/// 建立一筆等使用者決定的請求，回傳它的編號。
pub fn request_approval(state: &AppState, name: &str, args: &Value, origin: Origin) -> Result<i64, String> {
    check(name, args)?;
    let sum = summary(name, args);
    let id = state.db.insert(
        "INSERT INTO approvals(tool,summary,args,origin,created_at) VALUES(?1,?2,?3,?4,?5)",
        params![name, sum, args.to_string(), origin.as_str(), db::now()],
    )?;
    state.thread_event(json!({"type": "approval", "approval_id": id, "summary": sum, "origin": origin.as_str()}));
    state.notify(json!({"type": "approvals"}));
    Ok(id)
}

/// 使用者按下批准或拒絕。
pub fn decide(state: &AppState, id: i64, approve: bool) -> Result<Value, String> {
    let row = state
        .db
        .rows("SELECT tool,summary,args FROM approvals WHERE id=?1 AND status='pending'", [id])?
        .into_iter()
        .next()
        .ok_or("這個請求已經處理過了")?;
    let tool = row["tool"].as_str().unwrap_or("");
    let sum = row["summary"].as_str().unwrap_or("").to_string();
    let args: Value = serde_json::from_str(row["args"].as_str().unwrap_or("{}")).unwrap_or(Value::Null);

    let (status, result) = if approve {
        match execute(state, tool, &args) {
            Ok(r) => ("approved", r),
            Err(e) => ("failed", e),
        }
    } else {
        ("rejected", String::new())
    };
    state.db.exec(
        "UPDATE approvals SET status=?2, result=?3, decided_at=?4 WHERE id=?1",
        params![id, status, result, db::now()],
    )?;
    state.thread_event(json!({"type": "decision", "approval_id": id, "status": status, "summary": sum, "result": result}));
    state.notify(json!({"type": "approvals"}));
    Ok(json!({"id": id, "status": status, "result": result}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_due_times() {
        let a = parse_due("2030-01-02 09:30").unwrap();
        assert_eq!(parse_due("2030-01-02T09:30").unwrap(), a);
        assert_eq!(parse_due("2030/01/02 09:30:00").unwrap(), a);
        assert_eq!(parse_due("2030-01-02").unwrap(), parse_due("2030-01-02 09:00").unwrap());
        assert!(parse_due("明天早上").is_err());
    }

    #[test]
    fn rejects_past_and_incomplete_requests() {
        assert!(check("add_reminder", &json!({"text": "x", "due_at": "2020-01-01 09:00"})).is_err());
        assert!(check("add_reminder", &json!({"due_at": "2030-01-01 09:00"})).is_err());
        assert!(check("add_goal", &json!({"title": "x", "target_date": "soon"})).is_err());
        assert!(check("update_goal", &json!({"id": "#3", "progress": 40})).is_ok());
        assert!(check("rm_rf", &json!({})).is_err());
    }

    #[test]
    fn approval_policy() {
        assert!(needs_approval("save_note", Origin::Chat));
        assert!(!needs_approval("add_reminder", Origin::Chat));
        assert!(needs_approval("add_reminder", Origin::Brief));
    }
}
