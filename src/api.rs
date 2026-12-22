//! HTTP 端點：REST + 兩條 SSE（對話串流、即時事件），以及登入與來源檢查。

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::params;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::agent;
use crate::db;
use crate::tools;
use crate::web;
use crate::AppState;

type St = State<Arc<AppState>>;

pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

/// 內部錯誤（資料庫、閘道）一律回 500 加上原因。
impl From<String> for ApiError {
    fn from(msg: String) -> Self {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, msg)
    }
}

fn bad(msg: &str) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.to_string())
}

type ApiResult = Result<Json<Value>, ApiError>;

pub fn router(state: Arc<AppState>) -> Router {
    let api = Router::new()
        .route("/session", get(session))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/state", get(get_state))
        .route("/thread", get(thread))
        .route("/conversations", get(conversations).post(conversation_new))
        .route("/conversations/{id}", axum::routing::patch(conversation_patch).delete(conversation_delete))
        .route("/conversations/{id}/clear", post(conversation_clear))
        .route("/chat", post(chat))
        .route("/events", get(events))
        .route("/feed", get(feed))
        .route("/brief", post(brief_now))
        .route("/reminders", get(reminders).post(reminder_add))
        .route("/reminders/{id}/done", post(reminder_done))
        .route("/reminders/{id}", axum::routing::delete(reminder_delete))
        .route("/goals", get(goals).post(goal_add))
        .route("/goals/{id}", axum::routing::patch(goal_patch).delete(goal_delete))
        .route("/tasks", get(tasks).post(task_add))
        .route("/tasks/{id}/cancel", post(task_cancel))
        .route("/tasks/{id}", axum::routing::delete(task_delete))
        .route("/approvals", get(approvals))
        .route("/approvals/{id}/{decision}", post(approval_decide))
        .route("/fs-approvals", get(fs_approvals).delete(fs_approval_delete))
        .route("/models", get(models))
        .route("/settings", axum::routing::put(settings_put))
        .route("/transcribe", post(transcribe).layer(DefaultBodyLimit::max(25 * 1024 * 1024)));

    Router::new()
        .nest("/api", api)
        .fallback(web::serve)
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

// ───────────────────────── 保護 ─────────────────────────

fn cookie_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').filter_map(|kv| kv.trim().strip_prefix("link_x=")).next().map(str::to_string)
}

fn same(a: &str, b: &str) -> bool {
    // 比對時間不隨內容變化，避免從回應時間猜出密語。
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn authed(state: &AppState, headers: &HeaderMap) -> bool {
    match &state.cfg.token {
        None => true,
        Some(t) => cookie_token(headers).is_some_and(|c| same(&c, t)),
    }
}

fn host_only(hostport: &str) -> &str {
    if let Some(rest) = hostport.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("");
    }
    hostport.rsplit_once(':').map(|(h, _)| h).unwrap_or(hostport)
}

/// 三道檢查：
/// 1. 沒設登入時只接受用本機名稱連進來的請求（擋 DNS rebinding）。
/// 2. 會改資料的請求，來源網頁必須是自己（擋其他網站偷偷送請求）。
/// 3. 有設登入時，/api 需要登入 cookie。
async fn guard(State(state): St, req: Request, next: Next) -> Response {
    let headers = req.headers();
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let path = req.uri().path();

    if state.cfg.token.is_none() && !matches!(host_only(host), "localhost" | "127.0.0.1" | "::1") {
        return ApiError(StatusCode::FORBIDDEN, "沒有設定登入保護時，只能用 localhost 或 127.0.0.1 開啟。".into()).into_response();
    }
    if req.method() != Method::GET && req.method() != Method::HEAD
        && let Some(origin) = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) {
            let origin_host = origin.split("://").nth(1).unwrap_or("");
            if origin_host != host {
                return ApiError(StatusCode::FORBIDDEN, "請求來源不是這個頁面。".into()).into_response();
            }
        }
    let open = matches!(path, "/api/session" | "/api/login");
    if path.starts_with("/api/") && !open && !authed(&state, headers) {
        return ApiError(StatusCode::UNAUTHORIZED, "請先登入。".into()).into_response();
    }
    next.run(req).await
}

async fn session(State(state): St, headers: HeaderMap) -> Json<Value> {
    Json(json!({
        "app_name": state.cfg.app_name,
        "auth_required": state.cfg.token.is_some(),
        "authed": authed(&state, &headers),
    }))
}

async fn login(State(state): St, Json(body): Json<Value>) -> Response {
    let Some(token) = &state.cfg.token else {
        return Json(json!({"ok": true})).into_response();
    };
    if !same(body["token"].as_str().unwrap_or(""), token) {
        tokio::time::sleep(Duration::from_millis(800)).await; // 拖慢亂猜
        return ApiError(StatusCode::UNAUTHORIZED, "密語不對。".into()).into_response();
    }
    let cookie = format!("link_x={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000");
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true}))).into_response()
}

async fn logout() -> Response {
    ([(header::SET_COOKIE, "link_x=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0")], Json(json!({"ok": true}))).into_response()
}

// ───────────────────────── 狀態與設定 ─────────────────────────

async fn get_state(State(state): St) -> ApiResult {
    let count = |sql: &str| state.db.count(sql, []).unwrap_or(0);
    Ok(Json(json!({
        "app_name": state.cfg.app_name,
        "model": state.model(),
        "reasoning_effort": state.reasoning_effort().unwrap_or_default(),
        "brief_time": state.brief_time(),
        "asr_model": state.cfg.asr_model,
        "gateway": state.llm.base,
        "auth_required": state.cfg.token.is_some(),
        "now": db::now(),
        "waiting": {
            "approvals": count("SELECT COUNT(*) FROM approvals WHERE status='pending'"),
            "reminders": count("SELECT COUNT(*) FROM reminders WHERE status='fired'"),
        }
    })))
}

async fn settings_put(State(state): St, Json(body): Json<Value>) -> ApiResult {
    if let Some(m) = body["model"].as_str() {
        if m.len() > 120 {
            return Err(bad("模型名稱太長"));
        }
        state.db.kv_set("model", m.trim())?;
    }
    if let Some(e) = body["reasoning_effort"].as_str() {
        if !["", "low", "medium", "high", "xhigh"].contains(&e) {
            return Err(bad("思考量只能是 low、medium、high、xhigh 或留空"));
        }
        state.db.kv_set("reasoning_effort", e)?;
    }
    if let Some(t) = body["brief_time"].as_str() {
        if chrono::NaiveTime::parse_from_str(t, "%H:%M").is_err() || t.len() != 5 {
            return Err(bad("摘要時間格式要是 HH:MM"));
        }
        state.db.kv_set("brief_time", t)?;
    }
    get_state(State(state)).await
}

async fn models(State(state): St) -> ApiResult {
    let list = state.llm.models().await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e))?;
    // 語音辨識模型不能拿來對話，濾掉。
    let chat: Vec<Value> = list
        .into_iter()
        .filter(|m| m["mode"].as_str().is_none_or(|mode| mode == "chat"))
        .map(|m| json!({"id": m["id"], "context": m["max_input_tokens"]}))
        .collect();
    Ok(Json(json!({"models": chat})))
}

// ───────────────────────── 對話 ─────────────────────────

fn conv_exists(state: &AppState, id: i64) -> bool {
    state.db.rows("SELECT id FROM conversations WHERE id=?1", [id]).map(|r| !r.is_empty()).unwrap_or(false)
}

async fn conversations(State(state): St) -> ApiResult {
    let rows = state.db.rows(
        "SELECT c.id, c.title, c.created_at, c.updated_at,
                (SELECT COUNT(*) FROM messages m WHERE m.conversation_id=c.id AND m.role IN ('user','assistant')) AS count
         FROM conversations c ORDER BY c.updated_at DESC, c.id DESC",
        [],
    )?;
    Ok(Json(json!({"items": rows})))
}

async fn conversation_new(State(state): St) -> ApiResult {
    let now = db::now();
    let id = state.db.insert("INSERT INTO conversations(title,created_at,updated_at) VALUES('新對話',?1,?2)", params![now, now])?;
    Ok(Json(json!({"id": id})))
}

async fn conversation_patch(State(state): St, Path(id): Path<i64>, Json(body): Json<Value>) -> ApiResult {
    if !conv_exists(&state, id) {
        return Err(ApiError(StatusCode::NOT_FOUND, "找不到這個對話".into()));
    }
    let title = body["title"].as_str().unwrap_or("").trim();
    if title.is_empty() || title.chars().count() > 80 {
        return Err(bad("標題長度要 1 到 80 個字"));
    }
    state.db.exec("UPDATE conversations SET title=?2 WHERE id=?1", params![id, title])?;
    Ok(Json(json!({"ok": true})))
}

async fn conversation_clear(State(state): St, Path(id): Path<i64>) -> ApiResult {
    if !conv_exists(&state, id) {
        return Err(ApiError(StatusCode::NOT_FOUND, "找不到這個對話".into()));
    }
    state.db.exec("DELETE FROM messages WHERE conversation_id=?1 AND role IN ('user','assistant','tool')", [id])?;
    state.notify(json!({"type": "thread"}));
    Ok(Json(json!({"ok": true})))
}

async fn conversation_delete(State(state): St, Path(id): Path<i64>) -> ApiResult {
    if !conv_exists(&state, id) {
        return Err(ApiError(StatusCode::NOT_FOUND, "找不到這個對話".into()));
    }
    // 對話、它的訊息、它還沒決定的批准請求一起刪，要嘛全刪要嘛都不動。
    // 至少保留一個對話，刪到最後一個時自動補一個新的。
    // ponytail: 這裡自己刪而不用外鍵 ON DELETE CASCADE，因為 SQLite 不能替舊資料庫的現有表格補外鍵，
    // 新舊資料庫行為會不一樣。
    let now = db::now();
    state.db.with(|c| {
        let tx = c.unchecked_transaction()?;
        tx.execute("DELETE FROM messages WHERE conversation_id=?1", [id])?;
        tx.execute("DELETE FROM approvals WHERE conversation_id=?1 AND status='pending'", [id])?;
        tx.execute("DELETE FROM conversations WHERE id=?1", [id])?;
        tx.execute(
            "INSERT INTO conversations(title,created_at,updated_at) SELECT '新對話',?1,?1 WHERE NOT EXISTS (SELECT 1 FROM conversations)",
            [now],
        )?;
        tx.commit()
    })?;
    state.notify(json!({"type": "approvals"}));
    state.notify(json!({"type": "conversations"}));
    Ok(Json(json!({"ok": true})))
}

async fn thread(State(state): St, Query(q): Query<std::collections::HashMap<String, String>>) -> ApiResult {
    let before: i64 = q.get("before").and_then(|v| v.parse().ok()).unwrap_or(i64::MAX);
    let limit: i64 = q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(80).clamp(1, 300);
    let conv: i64 = q.get("conversation_id").and_then(|v| v.parse().ok()).unwrap_or(1);
    let mut rows = state.db.rows(
        "SELECT id,role,content,created_at FROM messages
         WHERE id<?1 AND (conversation_id=?2 OR conversation_id IS NULL)
           AND (role IN ('user','event') OR (role='assistant' AND content!=''))
         ORDER BY id DESC LIMIT ?3",
        params![before, conv, limit],
    )?;
    rows.reverse();
    for r in rows.iter_mut() {
        if r["role"] == "event" {
            let ev: Value = serde_json::from_str(r["content"].as_str().unwrap_or("{}")).unwrap_or(Value::Null);
            r["event"] = ev;
            r["content"] = json!("");
        }
    }
    Ok(Json(json!({"items": rows, "more": rows.len() as i64 == limit})))
}

async fn chat(State(state): St, Json(body): Json<Value>) -> Result<Response, ApiError> {
    let text = body["text"].as_str().unwrap_or("").trim().to_string();
    if text.is_empty() {
        return Err(bad("訊息是空的"));
    }
    if text.chars().count() > 20_000 {
        return Err(bad("訊息太長（上限 20,000 字）"));
    }
    let conv: i64 = body["conversation_id"].as_i64().unwrap_or(1);
    if !conv_exists(&state, conv) {
        return Err(bad("找不到這個對話"));
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    // 在獨立的工作裡跑，頁面關掉也會跑完並存檔。
    tokio::spawn(agent::run_chat(state, conv, text, tx));
    let stream = async_stream::stream! {
        while let Some(v) = rx.recv().await {
            yield Ok::<_, Infallible>(Event::default().data(v.to_string()));
        }
    };
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))).into_response())
}

async fn events(State(state): St) -> Response {
    let mut rx = state.events.subscribe();
    let stream = async_stream::stream! {
        yield Ok::<_, Infallible>(Event::default().data(r#"{"type":"hello"}"#));
        loop {
            match rx.recv().await {
                Ok(msg) => yield Ok(Event::default().data(msg)),
                // 漏接了幾則：叫前端全部重新整理一次。
                Err(RecvError::Lagged(_)) => yield Ok(Event::default().data(r#"{"type":"resync"}"#)),
                Err(RecvError::Closed) => break,
            }
        }
    };
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(20))).into_response()
}

async fn transcribe(State(state): St, headers: HeaderMap, body: Bytes) -> ApiResult {
    if body.is_empty() {
        return Err(bad("沒有收到聲音"));
    }
    let mime = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("audio/webm").to_string();
    let text = state
        .llm
        .transcribe(body.to_vec(), &mime, &state.cfg.asr_model)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(json!({"text": text})))
}

// ───────────────────────── 動態 ─────────────────────────

async fn feed(State(state): St) -> ApiResult {
    let rows = state.db.rows("SELECT id,kind,title,body,ref_id,created_at FROM feed ORDER BY id DESC LIMIT 60", [])?;
    Ok(Json(json!({"items": rows})))
}

async fn brief_now(State(state): St) -> ApiResult {
    agent::run_brief(state.clone()).await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e))?;
    // 今天已經有摘要了，排程就不用再產生一次。
    state.db.kv_set("last_brief_date", &chrono::Local::now().format("%Y-%m-%d").to_string())?;
    Ok(Json(json!({"ok": true})))
}

// ───────────────────────── 提醒 ─────────────────────────

async fn reminders(State(state): St) -> ApiResult {
    let rows = state.db.rows(
        "SELECT id,text,due_at,status,fired_at FROM reminders
         WHERE status!='done' OR fired_at > ?1 OR created_at > ?1
         ORDER BY CASE status WHEN 'fired' THEN 0 WHEN 'pending' THEN 1 ELSE 2 END, due_at LIMIT 100",
        [db::now() - 86_400],
    )?;
    Ok(Json(json!({"items": rows})))
}

async fn reminder_add(State(state): St, Json(body): Json<Value>) -> ApiResult {
    let text = body["text"].as_str().unwrap_or("").trim();
    let due = body["due_at"].as_i64().ok_or_else(|| bad("請選提醒時間"))?;
    if text.is_empty() {
        return Err(bad("請輸入要提醒的事"));
    }
    if due < db::now() - 60 {
        return Err(bad("這個時間已經過了"));
    }
    let id = state.db.insert("INSERT INTO reminders(text,due_at,created_at) VALUES(?1,?2,?3)", params![text, due, db::now()])?;
    state.notify(json!({"type": "reminders"}));
    Ok(Json(json!({"id": id})))
}

async fn reminder_done(State(state): St, Path(id): Path<i64>) -> ApiResult {
    state.db.exec("UPDATE reminders SET status='done' WHERE id=?1", [id])?;
    state.notify(json!({"type": "reminders"}));
    Ok(Json(json!({"ok": true})))
}

async fn reminder_delete(State(state): St, Path(id): Path<i64>) -> ApiResult {
    state.db.exec("DELETE FROM reminders WHERE id=?1", [id])?;
    state.notify(json!({"type": "reminders"}));
    Ok(Json(json!({"ok": true})))
}

// ───────────────────────── 目標 ─────────────────────────

async fn goals(State(state): St) -> ApiResult {
    let rows = state.db.rows(
        "SELECT id,title,note,target_date,progress,status,updated_at FROM goals WHERE status!='archived'
         ORDER BY CASE status WHEN 'active' THEN 0 ELSE 1 END, id DESC LIMIT 100",
        [],
    )?;
    Ok(Json(json!({"items": rows})))
}

async fn goal_add(State(state): St, Json(body): Json<Value>) -> ApiResult {
    let res = tools::execute(&state, "add_goal", &body).map_err(|e| bad(&e))?;
    Ok(Json(json!({"ok": true, "message": res})))
}

async fn goal_patch(State(state): St, Path(id): Path<i64>, Json(mut body): Json<Value>) -> ApiResult {
    body["id"] = json!(id);
    if let Some(title) = body["title"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
        state.db.exec("UPDATE goals SET title=?2 WHERE id=?1", params![id, title])?;
    }
    tools::execute(&state, "update_goal", &body).map_err(|e| bad(&e))?;
    Ok(Json(json!({"ok": true})))
}

async fn goal_delete(State(state): St, Path(id): Path<i64>) -> ApiResult {
    state.db.exec("DELETE FROM goals WHERE id=?1", [id])?;
    state.notify(json!({"type": "goals"}));
    Ok(Json(json!({"ok": true})))
}

// ───────────────────────── 任務與批准 ─────────────────────────

async fn tasks(State(state): St) -> ApiResult {
    let rows = state.db.rows(
        "SELECT id,title,instructions,status,result,error,created_at,updated_at FROM tasks ORDER BY id DESC LIMIT 50",
        [],
    )?;
    Ok(Json(json!({"items": rows})))
}

async fn task_add(State(state): St, Json(body): Json<Value>) -> ApiResult {
    let res = tools::execute(&state, "start_task", &body).map_err(|e| bad(&e))?;
    Ok(Json(json!({"ok": true, "message": res})))
}

async fn task_cancel(State(state): St, Path(id): Path<i64>) -> ApiResult {
    state.db.exec(
        "UPDATE tasks SET status='cancelled', updated_at=?2 WHERE id=?1 AND status IN ('queued','running')",
        params![id, db::now()],
    )?;
    // 正在跑的就真的停下來，把閘道的額度還回去。
    let running = state.running_task.lock().unwrap_or_else(|e| e.into_inner()).take_if(|(running_id, _)| *running_id == id);
    if let Some((_, handle)) = running {
        handle.abort();
    }
    state.notify(json!({"type": "tasks"}));
    Ok(Json(json!({"ok": true})))
}

async fn task_delete(State(state): St, Path(id): Path<i64>) -> ApiResult {
    state.db.exec("DELETE FROM tasks WHERE id=?1 AND status NOT IN ('queued','running')", [id])?;
    state.notify(json!({"type": "tasks"}));
    Ok(Json(json!({"ok": true})))
}

async fn approvals(State(state): St) -> ApiResult {
    let rows = state.db.rows(
        "SELECT id,tool,summary,args,origin,status,result,created_at,decided_at FROM approvals
         ORDER BY CASE status WHEN 'pending' THEN 0 ELSE 1 END, id DESC LIMIT 40",
        [],
    )?;
    Ok(Json(json!({"items": rows})))
}

/// 已永久允許讀取的資料夾清單（前端在設定裡顯示、可以撤銷）。
async fn fs_approvals(State(state): St) -> ApiResult {
    let items: Vec<Value> = tools::fs_approvals(&state.db).into_iter().map(|root| json!({"root": root})).collect();
    Ok(Json(json!({"items": items})))
}

async fn fs_approval_delete(State(state): St, Json(body): Json<Value>) -> ApiResult {
    let root = body["root"].as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| bad("缺少 root"))?;
    let removed = tools::remove_fs_approval(&state, root)?;
    if removed {
        Ok(Json(json!({"removed": true, "root": root})))
    } else {
        Err(ApiError(StatusCode::NOT_FOUND, "這個資料夾不在永久允許清單裡".into()))
    }
}

async fn approval_decide(State(state): St, Path((id, decision)): Path<(i64, String)>) -> ApiResult {
    if !matches!(decision.as_str(), "approve" | "approve_always" | "reject") {
        return Err(bad("只能 approve、approve_always 或 reject"));
    }
    let out = tools::decide(&state, id, &decision).await.map_err(|e| ApiError(StatusCode::CONFLICT, e))?;
    // 對話裡提出的請求決定後，把結果接回原對話，讓模型繼續回答。
    if let (Some(conv), Some(message_id), Some(call_id)) = (out["conversation_id"].as_i64(), out["message_id"].as_i64(), out["tool_call_id"].as_str()) {
        let status = out["status"].as_str().unwrap_or("").to_string();
        let result = out["result"].as_str().unwrap_or("").to_string();
        tokio::spawn(agent::resume_after_decision(state.clone(), conv, message_id, call_id.to_string(), status, result));
    }
    Ok(Json(out))
}
