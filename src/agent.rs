//! 助理的三種工作：對話（含工具呼叫）、每日摘要、背景任務。

use std::collections::HashSet;
use std::sync::Arc;

use chrono::Local;
use rusqlite::params;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use crate::AppState;
use crate::db;
use crate::llm::{ChatOpts, Chunk, LlmError};
use crate::tools::{self, Origin};

/// 一輪對話最多連續呼叫幾次模型（每次工具呼叫算一次）。
const MAX_ROUNDS: usize = 6;
/// 送給模型的歷史大約上限（字元）。
const HISTORY_BUDGET: usize = 40_000;

fn now_line() -> String {
    let now = Local::now();
    format!("現在時間：{}（{}）{}，時區 UTC{}。", now.format("%Y-%m-%d"), db::weekday(&now), now.format("%H:%M"), now.format("%:z"))
}

/// 目標、提醒、任務、待批准的現況，放進系統提示讓模型知道編號和狀態。
pub fn snapshot(state: &AppState) -> String {
    let mut out = String::new();
    let rows = |sql: &str| state.db.rows(sql, []).unwrap_or_default();

    out.push_str("[進行中的目標]\n");
    let goals = rows("SELECT id,title,progress,target_date FROM goals WHERE status='active' ORDER BY id LIMIT 20");
    if goals.is_empty() {
        out.push_str("（無）\n");
    }
    for g in &goals {
        let due = g["target_date"].as_str().map(|d| format!("，預計 {d}")).unwrap_or_default();
        out.push_str(&format!("#{} {}（進度 {}%{}）\n", g["id"], g["title"].as_str().unwrap_or(""), g["progress"], due));
    }

    out.push_str("[未完成的提醒]\n");
    let rems = rows("SELECT id,text,due_at,status FROM reminders WHERE status IN ('pending','fired') ORDER BY due_at LIMIT 20");
    if rems.is_empty() {
        out.push_str("（無）\n");
    }
    for r in &rems {
        let late = if r["status"] == "fired" { "，時間已到、使用者還沒標記完成" } else { "" };
        out.push_str(&format!(
            "#{} {}（{}{}）\n",
            r["id"],
            r["text"].as_str().unwrap_or(""),
            db::fmt_time(r["due_at"].as_i64().unwrap_or(0)),
            late
        ));
    }

    out.push_str("[最近的背景任務]\n");
    let tasks = rows("SELECT id,title,status FROM tasks ORDER BY id DESC LIMIT 8");
    if tasks.is_empty() {
        out.push_str("（無）\n");
    }
    for t in &tasks {
        let st = match t["status"].as_str().unwrap_or("") {
            "queued" => "排隊中",
            "running" => "執行中",
            "done" => "已完成",
            "failed" => "失敗",
            _ => "已取消",
        };
        out.push_str(&format!("#{} {}（{st}）\n", t["id"], t["title"].as_str().unwrap_or("")));
    }

    let pend = rows("SELECT id,summary FROM approvals WHERE status='pending' ORDER BY id LIMIT 10");
    if !pend.is_empty() {
        out.push_str("[等使用者批准]\n");
        for a in &pend {
            out.push_str(&format!("#{} {}\n", a["id"], a["summary"].as_str().unwrap_or("")));
        }
    }
    let decided = rows("SELECT summary,status FROM approvals WHERE status IN ('approved','rejected','failed') ORDER BY decided_at DESC LIMIT 5");
    if !decided.is_empty() {
        out.push_str("[最近的批准結果]\n");
        for a in &decided {
            let st = match a["status"].as_str().unwrap_or("") {
                "approved" => "已批准並完成",
                "rejected" => "使用者拒絕",
                _ => "批准了但執行失敗",
            };
            out.push_str(&format!("{}：{st}\n", a["summary"].as_str().unwrap_or("")));
        }
    }
    out
}

fn system_prompt(state: &AppState) -> String {
    let mcp_note = if state.mcp.specs().is_empty() {
        "沒有連接 MCP 工具時，不要假裝能上網或讀取使用者的信件、行事曆或檔案。".to_string()
    } else {
        "名稱以 mcp__ 開頭的是 MCP 工具。讀檔案或列資料夾時，使用者第一次看某個資料夾會先問他「單次同意」或「以後都允許」，已永久允許的資料夾不再問；寫入、移動、刪除檔案每次都會先問。送出後請使用者到「等你決定」按按鈕，不要說已經執行。".to_string()
    };
    format!(
        "你是「{name}」，使用者的個人助理。一律用繁體中文（台灣用語）回答，除非使用者要求別的語言。回答簡短直接，不要客套。\n\
         {now}\n\n\
         你可以用工具替使用者做事：設定提醒、管理目標、把較長的工作交給背景任務、把內容存成筆記。\n\
         規則：\n\
         - 使用者要你在某個時間提醒他，就用 add_reminder。時間不明確（例如只說「晚點」）先問清楚。\n\
         - 需要較長篇幅的寫作、整理、規劃，用 start_task 交給背景執行，並告訴使用者完成後會通知。簡短的問題直接回答。\n\
         - save_note 要等使用者批准才會執行。送出後請使用者到「等你決定」按批准，不要說已經存好。\n\
         - 工具回報失敗時，照實告訴使用者原因，不要假裝成功。\n\
         - {mcp_note} 不知道的事就說不知道。\n\
         - 工具成功後用一句話確認結果即可。\n\n\
         目前狀態：\n{snap}",
        name = state.cfg.app_name,
        now = now_line(),
        snap = snapshot(state),
    )
}

/// 從資料庫取出某個對話的最近訊息，整理成模型接受的順序。
fn history(state: &AppState, conversation_id: i64) -> Vec<Value> {
    let mut rows = state
        .db
        .rows(
            "SELECT role,content,tool_calls,tool_call_id FROM messages
             WHERE conversation_id=?1 AND role IN ('user','assistant','tool') ORDER BY id DESC LIMIT 120",
            [conversation_id],
        )
        .unwrap_or_default();
    // 超過預算就停，但至少留到最近一則使用者訊息：不能把一組工具呼叫從中間切斷，
    // 否則後面的檢查會把整組丟掉，模型就什麼都看不到。
    let mut used = 0usize;
    let mut keep = 0usize;
    let mut has_user = false;
    for r in &rows {
        used += r["content"].as_str().map(str::len).unwrap_or(0) + r["tool_calls"].as_str().map(str::len).unwrap_or(0);
        if used > HISTORY_BUDGET && has_user {
            break;
        }
        keep += 1;
        has_user |= r["role"] == "user";
    }
    rows.truncate(keep);
    rows.reverse();

    // 1) 有 tool_calls 的 assistant 訊息，後面必須接齊每個呼叫的結果；不齊的整組丟掉。
    let mut clean: Vec<Value> = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        let r = &rows[i];
        let role = r["role"].as_str().unwrap_or("");
        let calls: Vec<Value> = r["tool_calls"].as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        if role == "assistant" && !calls.is_empty() {
            let want: HashSet<&str> = calls.iter().filter_map(|c| c["id"].as_str()).collect();
            let mut j = i + 1;
            let mut got: HashSet<&str> = HashSet::new();
            while j < rows.len() && rows[j]["role"] == "tool" {
                if let Some(id) = rows[j]["tool_call_id"].as_str() {
                    got.insert(id);
                }
                j += 1;
            }
            if want.is_subset(&got) {
                clean.push(json!({"role": "assistant", "content": r["content"], "tool_calls": calls}));
                for t in &rows[i + 1..j] {
                    clean.push(json!({"role": "tool", "tool_call_id": t["tool_call_id"], "content": t["content"]}));
                }
            }
            i = j;
        } else if role == "tool" {
            i += 1; // 落單的工具結果
        } else {
            if !r["content"].as_str().unwrap_or("").is_empty() {
                clean.push(json!({"role": role, "content": r["content"]}));
            }
            i += 1;
        }
    }

    // 2) 開頭必須是 user；連續的 user 訊息合併成一則（有些模型的範本要求一問一答交替）。
    let start = clean.iter().position(|m| m["role"] == "user").unwrap_or(clean.len());
    let mut out: Vec<Value> = Vec::new();
    for m in clean.into_iter().skip(start) {
        if m["role"] == "user"
            && let Some(last) = out.last_mut()
                && last["role"] == "user" {
                    let merged = format!("{}\n\n{}", last["content"].as_str().unwrap_or(""), m["content"].as_str().unwrap_or(""));
                    last["content"] = json!(merged);
                    continue;
                }
        out.push(m);
    }
    out
}

fn tools_unsupported(err: &LlmError) -> bool {
    let low = err.message.to_lowercase();
    err.status == Some(400) && (low.contains("tool") || low.contains("function"))
}

/// 把 Markdown 壓成一行純文字，給清單預覽用。
fn plain_preview(md: &str, max: usize) -> String {
    let mut out = String::new();
    for line in md.lines() {
        let l = line.trim().trim_start_matches(['#', '>', '-', '*', ' ']).replace(['*', '`'], "");
        if l.trim().is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(l.trim());
    }
    let cut: String = out.chars().take(max).collect();
    if out.chars().count() > max { format!("{cut}…") } else { cut }
}

/// 處理使用者送來的一句話。進度用 `tx` 串流回前端；即使前端斷線也會跑完並存檔。
pub async fn run_chat(state: Arc<AppState>, conversation_id: i64, text: String, tx: UnboundedSender<Value>) {
    let _guard = state.chat_lock.lock().await;
    let now = db::now();
    let run = async {
        let id = state.db.insert(
            "INSERT INTO messages(role,content,conversation_id,created_at) VALUES('user',?1,?2,?3)",
            params![text, conversation_id, now],
        )?;
        let _ = tx.send(json!({"type": "user", "id": id, "created_at": now}));
        // 第一句就當對話標題；之後更新最後活動時間。
        let first = state.db.count("SELECT COUNT(*) FROM messages WHERE conversation_id=?1 AND role='user'", [conversation_id])? == 1;
        if first {
            let title: String = text.trim().chars().take(24).collect();
            state.db.exec("UPDATE conversations SET title=?2, updated_at=?3 WHERE id=?1", params![conversation_id, title, now])?;
        } else {
            state.db.exec("UPDATE conversations SET updated_at=?2 WHERE id=?1", params![conversation_id, now])?;
        }
        run_rounds(&state, conversation_id, &tx).await
    };
    if let Err(e) = run.await {
        let _ = tx.send(json!({"type": "error", "message": e}));
    }
}

/// 批准決定後接續對話：把真正的工具結果存成 tool 訊息，再讓模型繼續回答。
/// `message_id` 是當初提出這個呼叫的 assistant 訊息。
/// 沒有 SSE 觀眾，進度和錯誤都寫成對話串事件，前端收到通知會重新載入。
pub async fn resume_after_decision(state: Arc<AppState>, conversation_id: i64, message_id: i64, tool_call_id: String, status: String, result: String) {
    let _guard = state.chat_lock.lock().await;
    // 等待期間使用者已經接著聊，或對話被刪了：結果不能插進後面的對話裡。
    // 使用者仍然看得到決定（對話串事件），模型也看得到（系統提示的「最近的批准結果」）。
    let last = state
        .db
        .rows(
            "SELECT id,tool_calls FROM messages WHERE conversation_id=?1 AND role IN ('user','assistant') ORDER BY id DESC LIMIT 1",
            [conversation_id],
        )
        .unwrap_or_default();
    let Some(asked) = last.first().filter(|m| m["id"].as_i64() == Some(message_id)) else { return };

    let text = match status.as_str() {
        "approved" => result,
        "rejected" => "使用者拒絕了這個工具請求，沒有執行。".to_string(),
        _ => format!("使用者批准了，但執行失敗：{result}"),
    };
    let run = async {
        state.db.insert(
            "INSERT INTO messages(role,content,tool_call_id,conversation_id,created_at) VALUES('tool',?1,?2,?3,?4)",
            params![text, tool_call_id, conversation_id, db::now()],
        )?;
        // 同一則訊息裡還有別的呼叫在等批准：每個呼叫都有結果了，才讓模型繼續。
        let calls: Vec<Value> = asked["tool_calls"].as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        let answered = state.db.rows(
            "SELECT tool_call_id FROM messages WHERE conversation_id=?1 AND role='tool' AND id>?2",
            params![conversation_id, message_id],
        )?;
        if !calls.iter().all(|c| answered.iter().any(|t| t["tool_call_id"] == c["id"])) {
            return Ok(());
        }
        let (tx, _) = tokio::sync::mpsc::unbounded_channel::<Value>();
        run_rounds(&state, conversation_id, &tx).await
    };
    if let Err(e) = run.await {
        state.thread_event(Some(conversation_id), json!({"type": "error", "message": e}));
    }
}

/// 對話迴圈：重複呼叫模型、執行工具，直到模型不再要工具。
/// 需要批准的工具只送出請求；這一輪的其他工具照常執行，然後停下來等，
/// 全部決定後由 `resume_after_decision` 接續。
async fn run_rounds(state: &Arc<AppState>, conversation_id: i64, tx: &UnboundedSender<Value>) -> Result<(), String> {
    let tool_specs = tools::specs(state, &[]);
    let model = state.model();
    let effort = state.reasoning_effort();
    let opts = ChatOpts { model: &model, reasoning_effort: effort.as_deref() };
    let save_tool_result = |call_id: &str, text: &str| {
        state.db.insert(
            "INSERT INTO messages(role,content,tool_call_id,conversation_id,created_at) VALUES('tool',?1,?2,?3,?4)",
            params![text, call_id, conversation_id, db::now()],
        )
    };

    let mut use_tools = true;
    for _ in 0..MAX_ROUNDS {
        let mut msgs = vec![json!({"role": "system", "content": system_prompt(state)})];
        msgs.extend(history(state, conversation_id));

        let call = |with_tools: bool| {
            let txc = tx.clone();
            state.llm.chat(&opts, &msgs, if with_tools { Some(&tool_specs) } else { None }, move |c| {
                let _ = match c {
                    Chunk::Thinking => txc.send(json!({"type": "thinking"})),
                    Chunk::Text(t) => txc.send(json!({"type": "delta", "text": t})),
                };
            })
        };
        let mut reply = call(use_tools).await;
        if let Err(e) = &reply {
            // 有些模型不接受 tools 參數：這一輪改成純聊天，並讓使用者知道。
            if use_tools && tools_unsupported(e) {
                use_tools = false;
                let _ = tx.send(json!({"type": "notice", "message": format!("模型「{model}」不支援工具呼叫，現在只能純聊天。要設提醒或交辦任務，請到設定換成支援工具的模型。")}));
                reply = call(false).await;
            }
        }
        let reply = reply?;

        if reply.tool_calls.is_empty() {
            let content = reply.content.trim();
            if content.is_empty() {
                return Err("模型這次沒有回任何內容。再試一次，或到設定換一個模型。".into());
            }
            let id = state.db.insert(
                "INSERT INTO messages(role,content,conversation_id,created_at) VALUES('assistant',?1,?2,?3)",
                params![content, conversation_id, db::now()],
            )?;
            let _ = tx.send(json!({"type": "done", "id": id}));
            state.notify(json!({"type": "thread"}));
            return Ok(());
        }

        // 模型要用工具：先存它的要求，再逐一執行並存結果。
        let calls_json: Vec<Value> = reply
            .tool_calls
            .iter()
            .map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.arguments}}))
            .collect();
        let message_id = state.db.insert(
            "INSERT INTO messages(role,content,tool_calls,conversation_id,created_at) VALUES('assistant',?1,?2,?3,?4)",
            params![reply.content.trim(), Value::Array(calls_json).to_string(), conversation_id, db::now()],
        )?;
        let _ = tx.send(json!({"type": "round"}));

        let mut waiting = false;
        for call in &reply.tool_calls {
            let Ok(args) = serde_json::from_str::<Value>(&call.arguments) else {
                save_tool_result(&call.id, "失敗：工具參數不是合法的 JSON")?;
                continue;
            };
            if tools::needs_approval(state, &call.name, &args, Origin::Chat) {
                // 需要批准：只送出請求。不要寫假的 tool 結果，否則模型會以為沒執行、又重送一筆。
                let asked = tools::ChatCall { conversation_id, message_id, tool_call_id: &call.id };
                match tools::request_approval(state, &call.name, &args, Origin::Chat, Some(asked)) {
                    Ok(id) => {
                        let _ = tx.send(json!({"type": "approval", "approval_id": id, "summary": tools::summary(&call.name, &args)}));
                        waiting = true;
                    }
                    Err(e) => {
                        save_tool_result(&call.id, &format!("失敗：{e}"))?;
                    }
                }
                continue;
            }
            let sum = tools::summary(&call.name, &args);
            let res = tools::execute_async(state, &call.name, &args).await;
            let ev = json!({"type": "tool", "ok": res.is_ok(), "summary": sum, "detail": res.clone().err()});
            state.thread_event(Some(conversation_id), ev.clone());
            let _ = tx.send(ev);
            save_tool_result(&call.id, &res.unwrap_or_else(|e| format!("失敗：{e}")))?;
        }
        if waiting {
            return Ok(());
        }
    }
    Err("這一輪用了太多次工具，先停在這裡。可以再說一次你要的結果。".into())
}

/// 產生每日摘要，放進動態；之後視情況提出最多兩個建議動作（要使用者批准）。
pub async fn run_brief(state: Arc<AppState>) -> Result<(), String> {
    let model = state.model();
    let effort = state.reasoning_effort();
    let opts = ChatOpts { model: &model, reasoning_effort: effort.as_deref() };
    let snap = snapshot(&state);

    let msgs = vec![
        json!({"role": "system", "content": format!(
            "你是「{}」，使用者的個人助理。用繁體中文（台灣用語）。{}",
            state.cfg.app_name, now_line()
        )}),
        json!({"role": "user", "content": format!(
            "根據下面的狀態，寫今天的摘要給我。\n\
             格式：第一行用一句話總結今天；接著用條列列出今天要注意的事（最多 5 點，到期或逾期的排前面）；\
             最後可以加一句具體的建議。\n\
             只能根據下面的資料，不要編造不存在的事項。如果什麼都沒有，就簡短說今天沒有排定的事，\
             並建議我可以設定一個目標或提醒。\n\n{snap}"
        )}),
    ];
    let reply = state.llm.chat(&opts, &msgs, None, |_| {}).await?;
    let body = reply.content.trim();
    if body.is_empty() {
        return Err("模型沒有產生摘要內容".into());
    }
    state.feed_add("brief", &format!("{} 的摘要", Local::now().format("%m/%d")), body, None);

    // 有東西可以推進（進行中的目標、還沒完成的提醒）、而且待批准的不多時，才讓助理主動提建議。
    let has_material = state
        .db
        .count("SELECT (SELECT COUNT(*) FROM goals WHERE status='active') + (SELECT COUNT(*) FROM reminders WHERE status IN ('pending','fired'))", [])
        .unwrap_or(0)
        > 0;
    let pending = state.db.count("SELECT COUNT(*) FROM approvals WHERE status='pending'", []).unwrap_or(0);
    if has_material && pending < 3 {
        let ask = vec![
            msgs[0].clone(),
            json!({"role": "user", "content": format!(
                "下面是我的目前狀態。如果有明顯值得做的下一步（例如目標快到期卻沒有提醒），\
                 就呼叫工具提出，最多 2 個；這些動作會先給我批准才執行。\
                 沒有明顯該做的事，就只回答「無」，不要勉強提。\n\n{snap}"
            )}),
        ];
        let proposal_tools = tools::specs(&state, &["add_reminder", "start_task"]);
        if let Ok(r) = state.llm.chat(&opts, &ask, Some(&proposal_tools), |_| {}).await {
            for call in r.tool_calls.iter().take(2) {
                if let Ok(args) = serde_json::from_str::<Value>(&call.arguments)
                    && let Err(e) = tools::request_approval(&state, &call.name, &args, Origin::Brief, None)
                {
                    eprintln!("摘要的建議沒有送出：{e}");
                }
            }
        }
    }
    Ok(())
}

/// 執行一個背景任務：把說明交給模型，結果存回任務並通知。
pub async fn run_task(state: Arc<AppState>, id: i64, title: String, instructions: String) {
    let model = state.model();
    let effort = state.reasoning_effort();
    let opts = ChatOpts { model: &model, reasoning_effort: effort.as_deref() };
    let msgs = vec![
        json!({"role": "system", "content": format!(
            "你在背景替使用者完成一項任務。用繁體中文（台灣用語），以 Markdown 輸出完整成果。\
             直接給成果，不要寒暄，也不要反問。你不能上網；需要查證的地方請標明「待確認」。{}",
            now_line()
        )}),
        json!({"role": "user", "content": format!("任務：{title}\n\n{instructions}")}),
    ];
    let res = state.llm.chat(&opts, &msgs, None, |_| {}).await;
    let now = db::now();
    let (ok, feed_title, feed_body) = match res {
        Ok(r) if !r.content.trim().is_empty() => {
            let body = r.content.trim().to_string();
            let n = state
                .db
                .exec("UPDATE tasks SET status='done', result=?2, updated_at=?3 WHERE id=?1 AND status='running'", params![id, body, now])
                .unwrap_or(0);
            if n == 0 {
                return; // 執行途中被取消
            }
            let preview = plain_preview(&body, 120);
            (true, format!("任務完成：{title}"), preview)
        }
        other => {
            let err = match other {
                Err(e) => e.message,
                Ok(_) => "模型沒有產生內容".to_string(),
            };
            let n = state
                .db
                .exec("UPDATE tasks SET status='failed', error=?2, updated_at=?3 WHERE id=?1 AND status='running'", params![id, err, now])
                .unwrap_or(0);
            if n == 0 {
                return;
            }
            (false, format!("任務失敗：{title}"), err)
        }
    };
    state.feed_add("task", &feed_title, &feed_body, Some(id));
    state.thread_event(None, json!({"type": "task", "task_id": id, "title": title, "ok": ok}));
    state.notify(json!({"type": "tasks"}));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_strips_markdown() {
        assert_eq!(plain_preview("# 成果\n\n這是**重點**。\n- 第一\n```\ncode\n```", 50), "成果 這是重點。 第一 code");
        assert_eq!(plain_preview("一二三四五六", 3), "一二三…");
    }

    #[test]
    fn detects_models_without_tools() {
        let err = |status, message: &str| LlmError { status, message: message.into() };
        assert!(tools_unsupported(&err(Some(400), "模型閘道回應 400：gemma3:1b does not support tools")));
        assert!(!tools_unsupported(&err(Some(401), "金鑰無效、過期或已撤銷（401）。")));
        assert!(!tools_unsupported(&err(None, "回應串流中斷：tool 400")));
    }
}
