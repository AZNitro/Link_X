//! HTTP 端點：REST + 兩條 SSE（對話串流、即時事件），以及登入與來源檢查。

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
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
use crate::google;
use crate::mcp;
use crate::sched;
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
        .route("/push/{action}", post(push_set))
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
        .route("/permissions", get(permissions).post(permission_add))
        .route("/permissions/{id}", axum::routing::delete(permission_delete))
        .route("/memories", get(memories).post(memory_add))
        .route("/memories/{id}", axum::routing::patch(memory_patch).delete(memory_delete))
        .route("/patrol", get(patrol).post(patrol_now))
        .route("/rules", post(rule_add))
        .route("/rules/{id}", axum::routing::patch(rule_patch).delete(rule_delete))
        .route("/skills", get(skills).post(skill_save))
        .route("/skills/{id}", axum::routing::delete(skill_delete))
        .route("/mcp", get(mcp_list).post(mcp_add))
        .route("/mcp/{name}", axum::routing::delete(mcp_remove))
        .route("/mcp/{name}/test", post(mcp_test))
        .route("/google", get(google_status))
        .route("/google/{account}", axum::routing::delete(google_disconnect))
        .route("/google/connect", post(google_connect))
        .route("/google/callback", get(google_callback))
        .route("/models", get(models))
        .route("/warm", post(warm))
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

/// 登入多久後要重新登入（30 天）。
pub const SESSION_SECS: i64 = 30 * 86_400;

/// cookie 裡放的是登入時發的隨機編號，不是密語本身：密語只在登入那一次經過網路，
/// 登出或換密語後舊的 cookie 就沒用了。
fn authed(state: &AppState, headers: &HeaderMap) -> bool {
    if state.cfg.token.is_none() {
        return true;
    }
    let Some(id) = cookie_token(headers) else { return false };
    state.db.count("SELECT COUNT(*) FROM sessions WHERE id=?1 AND created_at>?2", params![id, db::now() - SESSION_SECS]).unwrap_or(0) > 0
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
    // Google 登入完轉回來的那一次是從別的網站過來的，瀏覽器不會帶登入 cookie；它靠一次性的 state 核對。
    let open = matches!(path, "/api/session" | "/api/login" | "/api/google/callback");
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
    let id = match google::random_hex() {
        Ok(id) => id,
        Err(e) => return ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e}，沒辦法登入。")).into_response(),
    };
    if let Err(e) = state.db.exec("INSERT INTO sessions(id,created_at) VALUES(?1,?2)", params![id, db::now()]) {
        return ApiError::from(e).into_response();
    }
    let cookie = format!("link_x={id}; Path=/; HttpOnly; SameSite=Strict; Max-Age={SESSION_SECS}");
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true}))).into_response()
}

async fn logout(State(state): St, headers: HeaderMap) -> Response {
    if let Some(id) = cookie_token(&headers)
        && let Err(e) = state.db.exec("DELETE FROM sessions WHERE id=?1", [id])
    {
        return ApiError::from(e).into_response();
    }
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
        "push": {"topic": crate::push::topic(&state), "details": crate::push::details(&state), "server": state.cfg.ntfy_url},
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
    if let Some(h) = body["patrol_hours"].as_i64() {
        if ![0, 1, 2, 4, 8, 24].contains(&h) {
            return Err(bad("巡視間隔只能是 0（關掉）、1、2、4、8 或 24 小時"));
        }
        state.db.kv_set("patrol_hours", &h.to_string())?;
    }
    if let Some(on) = body["push_details"].as_bool() {
        state.db.kv_set("push_details", if on { "1" } else { "" })?;
    }
    get_state(State(state)).await
}

/// 使用者點進輸入框，可能要開口了：在背景先暖機，不讓畫面等。
async fn warm(State(state): St, Query(q): Query<std::collections::HashMap<String, String>>) -> ApiResult {
    let id = q.get("conversation_id").and_then(|v| v.parse().ok());
    tokio::spawn(async move { crate::agent::warm(&state, id).await });
    Ok(Json(json!({})))
}

/// 手機通知：開（每次開都換一個新的主題）、關、傳一則測試。
async fn push_set(State(state): St, Path(action): Path<String>) -> ApiResult {
    match action.as_str() {
        "on" => state.db.kv_set("ntfy_topic", &format!("link-x-{}", &crate::google::random_hex()?[..32]))?,
        "off" => state.db.kv_set("ntfy_topic", "")?,
        "test" => crate::push::send(&state, "測試通知：收得到就設定好了").await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e))?,
        _ => return Err(bad("只能 on、off 或 test")),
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
    state.db.with(|c| {
        let tx = c.unchecked_transaction()?;
        tx.execute("DELETE FROM messages WHERE conversation_id=?1 AND role IN ('user','assistant','tool')", [id])?;
        tx.execute("UPDATE conversations SET summary='', summary_upto=0 WHERE id=?1", [id])?;
        tx.commit()
    })?;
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
        // 背景事件只留提醒和任務（有按鈕可以按）。巡視看「動態」，背景工作的批准看批准視窗和「任務」頁，不塞進每個對話。
        "SELECT id,role,content,created_at FROM messages
         WHERE id<?1 AND (conversation_id=?2 OR (conversation_id IS NULL AND json_extract(content,'$.type') IN ('reminder','task')))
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
    Ok(Json(json!({"items": rows, "more": rows.len() as i64 == limit, "answering": state.answering.load(std::sync::atomic::Ordering::SeqCst) == conv})))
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
    agent::run_brief(state.clone(), true).await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e))?;
    // 今天已經有摘要了，排程就不用再產生一次。
    state.db.kv_set("last_brief_date", &chrono::Local::now().format("%Y-%m-%d").to_string())?;
    Ok(Json(json!({"ok": true})))
}

// ───────────────────────── 提醒 ─────────────────────────

async fn reminders(State(state): St) -> ApiResult {
    let rows = state.db.rows(
        "SELECT id,text,due_at,status,fired_at,repeat FROM reminders
         WHERE status!='done' OR fired_at > ?1 OR created_at > ?1
         ORDER BY CASE status WHEN 'fired' THEN 0 WHEN 'pending' THEN 1 ELSE 2 END, due_at LIMIT 100",
        [db::now() - 86_400],
    )?;
    Ok(Json(json!({"items": rows})))
}

async fn reminder_add(State(state): St, Json(body): Json<Value>) -> ApiResult {
    let due = body["due_at"].as_i64().ok_or_else(|| bad("請選提醒時間"))?;
    let id = tools::add_reminder(&state, body["text"].as_str().unwrap_or(""), due, body["repeat"].as_str().unwrap_or("")).map_err(|e| bad(&e))?;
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
    let res = tools::execute(&state, "add_goal", &body, false).map_err(|e| bad(&e))?;
    Ok(Json(json!({"ok": true, "message": res})))
}

async fn goal_patch(State(state): St, Path(id): Path<i64>, Json(mut body): Json<Value>) -> ApiResult {
    body["id"] = json!(id);
    if let Some(title) = body["title"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
        state.db.exec("UPDATE goals SET title=?2 WHERE id=?1", params![id, title])?;
    }
    tools::execute(&state, "update_goal", &body, false).map_err(|e| bad(&e))?;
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
        "SELECT id,title,instructions,status,result,error,run_at,repeat,created_at,updated_at FROM tasks ORDER BY id DESC LIMIT 50",
        [],
    )?;
    Ok(Json(json!({"items": rows})))
}

async fn task_add(State(state): St, Json(body): Json<Value>) -> ApiResult {
    let res = tools::execute(&state, "start_task", &body, false).map_err(|e| bad(&e))?;
    Ok(Json(json!({"ok": true, "message": res})))
}

async fn task_cancel(State(state): St, Path(id): Path<i64>) -> ApiResult {
    state.db.exec(
        "UPDATE tasks SET status='cancelled', updated_at=?2 WHERE id=?1 AND status IN ('queued','running')",
        params![id, db::now()],
    )?;
    // 它正在等的批准請求也一起收掉，免得使用者批准一個已經沒有人等的動作。
    state.db.exec(
        "UPDATE approvals SET status='rejected', result='任務已取消', decided_at=?2 WHERE task_id=?1 AND status='pending'",
        params![id, db::now()],
    )?;
    state.notify(json!({"type": "approvals"}));
    // 正在跑的就真的停下來，把閘道的額度還回去。
    let running = state.running_tasks.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    if let Some(handle) = running {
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
    let mut rows = state.db.rows(
        "SELECT a.id,a.tool,a.summary,a.args,a.origin,a.status,a.result,a.created_at,a.decided_at,a.mail,a.warning,t.title AS task_title
         FROM approvals a LEFT JOIN tasks t ON t.id=a.task_id
         ORDER BY CASE a.status WHEN 'pending' THEN 0 ELSE 1 END, a.id DESC LIMIT 40",
        [],
    )?;
    // 等決定的那幾筆，補上批准視窗要用的資訊（能不能「以後都允許」、要提醒的事）。
    for r in rows.iter_mut().filter(|r| r["status"] == "pending") {
        let args: Value = serde_json::from_str(r["args"].as_str().unwrap_or("{}")).unwrap_or(Value::Null);
        r["info"] = tools::approval_info(r["tool"].as_str().unwrap_or(""), &args, r["origin"].as_str().unwrap_or(""), r["mail"] != 0, r["warning"].as_str().unwrap_or(""));
    }
    Ok(Json(json!({"items": rows})))
}

/// 權限表：使用者允許過、之後不用再問的事。權限頁在這裡看、加、撤銷。
async fn permissions(State(state): St) -> ApiResult {
    Ok(Json(json!({"items": state.db.rows("SELECT id,kind,scope,created_at FROM permissions ORDER BY kind, scope", [])?})))
}

async fn permission_add(State(state): St, Json(body): Json<Value>) -> ApiResult {
    tools::allow(&state, body["kind"].as_str().unwrap_or(""), body["scope"].as_str().unwrap_or("")).map_err(|e| bad(&e))?;
    Ok(Json(json!({"ok": true})))
}

async fn permission_delete(State(state): St, Path(id): Path<i64>) -> ApiResult {
    if !tools::revoke(&state, id)? {
        return Err(ApiError(StatusCode::NOT_FOUND, "沒有這條權限".into()));
    }
    Ok(Json(json!({"ok": true})))
}

// ───────────────────────── 記憶 ─────────────────────────

async fn memories(State(state): St) -> ApiResult {
    Ok(Json(json!({"items": state.db.rows("SELECT id,text,created_at FROM memories ORDER BY id", [])?})))
}

async fn memory_add(State(state): St, Json(body): Json<Value>) -> ApiResult {
    let res = tools::execute(&state, "remember", &body, false).map_err(|e| bad(&e))?;
    Ok(Json(json!({"ok": true, "message": res})))
}

async fn memory_patch(State(state): St, Path(id): Path<i64>, Json(mut body): Json<Value>) -> ApiResult {
    body["id"] = json!(id);
    memory_add(State(state), Json(body)).await
}

async fn memory_delete(State(state): St, Path(id): Path<i64>) -> ApiResult {
    state.db.exec("DELETE FROM memories WHERE id=?1", [id])?;
    state.notify(json!({"type": "memories"}));
    Ok(Json(json!({"ok": true})))
}

// ───────────────────────── 巡視與做法庫 ─────────────────────────

async fn patrol(State(state): St) -> ApiResult {
    Ok(Json(json!({
        "items": state.db.rows("SELECT id,text,created_at FROM rules ORDER BY id", [])?,
        "hours": state.patrol_hours(),
        "last_at": state.db.kv_get("patrol_at").and_then(|s| s.parse::<i64>().ok()),
        "note": state.db.kv_get("patrol_note"),
        "running": state.db.count("SELECT COUNT(*) FROM tasks WHERE kind='patrol' AND status IN ('queued','running')", [])? > 0,
    })))
}

async fn patrol_now(State(state): St) -> ApiResult {
    sched::queue_patrol(&state).map_err(|e| bad(&e))?;
    Ok(Json(json!({"ok": true})))
}

async fn rule_add(State(state): St, Json(body): Json<Value>) -> ApiResult {
    let res = tools::execute(&state, "add_rule", &body, false).map_err(|e| bad(&e))?;
    Ok(Json(json!({"ok": true, "message": res})))
}

async fn rule_patch(State(state): St, Path(id): Path<i64>, Json(mut body): Json<Value>) -> ApiResult {
    body["id"] = json!(id);
    rule_add(State(state), Json(body)).await
}

async fn rule_delete(State(state): St, Path(id): Path<i64>) -> ApiResult {
    tools::execute(&state, "remove_rule", &json!({"id": id}), false).map_err(|e| ApiError(StatusCode::NOT_FOUND, e))?;
    Ok(Json(json!({"ok": true})))
}

async fn skills(State(state): St) -> ApiResult {
    Ok(Json(json!({"items": state.db.rows("SELECT id,name,when_to_use,steps,updated_at FROM skills ORDER BY name", [])?})))
}

/// 使用者自己在畫面上寫的，不用再批准。同名的就是修改。
async fn skill_save(State(state): St, Json(body): Json<Value>) -> ApiResult {
    let res = tools::execute(&state, "save_skill", &body, false).map_err(|e| bad(&e))?;
    Ok(Json(json!({"ok": true, "message": res})))
}

async fn skill_delete(State(state): St, Path(id): Path<i64>) -> ApiResult {
    state.db.exec("DELETE FROM skills WHERE id=?1", [id])?;
    state.notify(json!({"type": "skills"}));
    Ok(Json(json!({"ok": true})))
}

// ───────────────────────── MCP server ─────────────────────────

/// 新增 server 等於讓這台電腦執行一個指令，所以只收從這台電腦自己連進來的請求：
/// 就算登入密語在區網被看走，也不能拿來在主機上跑程式。
fn local_only(addr: &SocketAddr) -> Result<(), ApiError> {
    if addr.ip().to_canonical().is_loopback() {
        return Ok(());
    }
    Err(ApiError(StatusCode::FORBIDDEN, "新增或移除 MCP server 會在主機上執行指令，只能在執行 Link_X 的那台電腦上（用 127.0.0.1 開啟）操作。".into()))
}

async fn mcp_list(State(state): St, ConnectInfo(addr): ConnectInfo<SocketAddr>) -> ApiResult {
    Ok(Json(json!({"items": state.mcp.list(), "editable": local_only(&addr).is_ok()})))
}

async fn mcp_add(State(state): St, ConnectInfo(addr): ConnectInfo<SocketAddr>, Json(body): Json<Value>) -> ApiResult {
    local_only(&addr)?;
    let cfg = mcp::ServerConfig {
        command: body["command"].as_str().unwrap_or("").trim().to_string(),
        args: body["args"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect(),
        ..Default::default()
    };
    let tools = state.mcp.add(body["name"].as_str().unwrap_or("").trim(), cfg).await.map_err(|e| bad(&e))?;
    state.notify(json!({"type": "mcp"}));
    Ok(Json(json!({"ok": true, "tools": tools})))
}

async fn mcp_test(State(state): St, Path(name): Path<String>) -> ApiResult {
    let res = state.mcp.test(&name).await;
    state.notify(json!({"type": "mcp"}));
    Ok(Json(json!({"ok": true, "tools": res.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e))?})))
}

async fn mcp_remove(State(state): St, ConnectInfo(addr): ConnectInfo<SocketAddr>, Path(name): Path<String>) -> ApiResult {
    local_only(&addr)?;
    if !state.mcp.remove(&name).await? {
        return Err(ApiError(StatusCode::NOT_FOUND, "沒有這個 MCP server".into()));
    }
    state.notify(json!({"type": "mcp"}));
    Ok(Json(json!({"ok": true})))
}

// ───────────────────────── 連接 Google ─────────────────────────

async fn google_status(State(state): St) -> ApiResult {
    Ok(Json(json!({"accounts": [state.google.status(), state.uco.status()]})))
}

fn google_account<'a>(state: &'a AppState, key: &str) -> Result<&'a google::Google, ApiError> {
    [&state.google, &state.uco].into_iter().find(|g| g.slot.key == key).ok_or_else(|| bad("沒有這個 Google 帳號的位置"))
}

/// 回傳 Google 同意頁的網址，由前端打開。Google 只准桌面程式轉回本機位址，
/// 所以只能在用 127.0.0.1 或 localhost 開啟 Link_X 的瀏覽器上做（SSH 通道也可以）。
async fn google_connect(State(state): St, headers: HeaderMap, Json(body): Json<Value>) -> ApiResult {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    if !matches!(host_only(host), "localhost" | "127.0.0.1" | "::1") {
        return Err(bad("連接 Google 要在電腦上用 http://127.0.0.1 開啟 Link_X 來做。連接一次之後，手機和其他裝置都能用。"));
    }
    let services: Vec<&str> = body["services"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let url = google_account(&state, body["account"].as_str().unwrap_or(""))?.start(&format!("http://{host}"), &services).map_err(|e| bad(&e))?;
    Ok(Json(json!({"url": url})))
}

async fn google_callback(State(state): St, Query(q): Query<std::collections::HashMap<String, String>>) -> Response {
    let get = |k: &str| q.get(k).map(String::as_str);
    let code = get("code").ok_or(get("error").unwrap_or("沒有收到代碼"));
    let login = get("state").unwrap_or("");
    // 看是哪個帳號在等這次登入；都不是的話交給個人帳號那邊回報錯誤。
    let account = if state.uco.expects(login) { &state.uco } else { &state.google };
    let done = match account.finish(login, code).await {
        // 使用者剛剛在 Google 按了同意，就是允許讀取；記進權限表，之後在權限頁可以撤銷。
        // 先清掉這個帳號舊的：這次沒勾的服務不該留著上次的權限。新增活動每次都要問，不記。
        Ok(services) => tools::revoke_google(&state, account)
            .and_then(|_| services.iter().filter(|s| *s != "calendar_add").try_for_each(|s| tools::allow(&state, "google", s))),
        Err(e) => Err(e),
    };
    if let Err(e) = done {
        account.set_error(&e);
    } else if !account.account().is_empty() && state.google.account() == state.uco.account() {
        account.set_error("兩邊連到同一個 Google 帳號了。如果選錯，請中斷後重新連接，在 Google 的畫面選對帳號。");
    }
    state.notify(json!({"type": "google"}));
    // 結果在設定頁看，不放在網址裡。
    axum::response::Redirect::to("/?google").into_response()
}

async fn google_disconnect(State(state): St, Path(key): Path<String>) -> ApiResult {
    let account = google_account(&state, &key)?;
    let revoked = account.disconnect().await?;
    tools::revoke_google(&state, account)?;
    state.notify(json!({"type": "google"}));
    Ok(Json(json!({"ok": true, "revoked": revoked})))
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
