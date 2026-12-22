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

/// 給模型的工具清單（OpenAI tools 格式）。`only` 為空表示全部（含已連線的 MCP 工具）。
pub fn specs(state: &AppState, only: &[&str]) -> Value {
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
    let mut picked: Vec<Value> = all
        .into_iter()
        .filter(|s| only.is_empty() || only.contains(&s["function"]["name"].as_str().unwrap_or("")))
        .collect();
    if only.is_empty() {
        picked.extend(state.mcp.specs());
    }
    Value::Array(picked)
}

/// 會動到資料庫以外的東西，或是助理自己主動提出的動作，都要先問。
/// MCP 工具一律先問，例外是「只讀」檔案工具：只要該資料夾已永久同意，就不再問。
pub fn needs_approval(state: &AppState, name: &str, args: &Value, origin: Origin) -> bool {
    needs_approval_for(name, args, origin, &|root| is_fs_approved(&state.db, root))
}

fn needs_approval_for(name: &str, args: &Value, origin: Origin, is_approved: &dyn Fn(&str) -> bool) -> bool {
    if origin == Origin::Brief {
        return true; // 助理主動提出的建議永遠先問。
    }
    if name == "save_note" {
        return true;
    }
    if name.starts_with("mcp__") {
        // 只讀檔案工具：這次要看的「每一個」資料夾都已永久同意才放行。
        // 其他 MCP 工具拿不到資料夾清單（空的），一律先問。
        let roots = fs_read_roots(name, args);
        return roots.is_empty() || !roots.iter().all(|r| is_approved(r));
    }
    false
}

/// 只讀的 filesystem 工具：看目錄、讀檔案、查資訊，不寫入。
pub const FS_READ_TOOLS: &[&str] = &[
    "read_file",
    "read_text_file",
    "read_media_file",
    "read_multiple_files",
    "list_directory",
    "list_directory_with_sizes",
    "directory_tree",
    "search_files",
    "get_file_info",
    "list_allowed_directories",
];

/// 把路徑字串做詞彙正規化（`.`、`..`、重複斜線），不碰磁碟、不需要權限。
/// 例如 `/home/user/Documents/../Downloads` 會變成 `/home/user/Downloads`。
pub fn normalize_path(raw: &str) -> String {
    use std::path::Component;
    let mut out: Vec<String> = Vec::new();
    for c in std::path::Path::new(raw).components() {
        match c {
            Component::RootDir => out.push(String::new()),
            Component::CurDir => {}
            Component::ParentDir => {
                if out.len() > 1 || (out.len() == 1 && !out[0].is_empty()) {
                    out.pop();
                }
            }
            Component::Normal(s) => out.push(s.to_string_lossy().into_owned()),
            Component::Prefix(_) => {}
        }
    }
    if out.is_empty() || !out[0].is_empty() {
        out.insert(0, String::new());
    }
    format!("/{}", out[1..].join("/"))
}

/// 路徑實際指到哪裡：先解開符號連結（已允許的資料夾裡有個連結指到外面，不能算在裡面），
/// 路徑不存在時退回詞彙正規化。
/// ponytail: 只解開呼叫時給的這個路徑；directory_tree、search_files 往下走時遇到的連結
/// 由 MCP server 自己的允許目錄把關。
fn resolve_path(raw: &str) -> String {
    match std::fs::canonicalize(raw) {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(_) => normalize_path(raw),
    }
}

/// 路徑所屬的資料夾（父目錄）。讀檔 `/home/user/Documents/a.md` 的資料夾是
/// `/home/user/Documents`。
pub fn fs_root(raw: &str) -> String {
    let resolved = resolve_path(raw);
    let p = std::path::Path::new(&resolved);
    p.parent().map(|x| x.display().to_string()).unwrap_or_else(|| "/".to_string())
}

/// 列目錄的工具：以目錄本身為單位（不要誤放行它的上一層）。
const FS_DIR_TOOLS: &[&str] = &["list_directory", "list_directory_with_sizes", "directory_tree", "search_files"];

/// 這個呼叫若是只讀 filesystem 工具，回傳它要看的資料夾清單（已正規化）。
/// 列目錄用目錄本身、讀檔案用父目錄；`paths` 陣列會逐一展開。
/// 寫入工具和 `list_allowed_directories`（無路徑）回傳空（永遠要問）。
/// 只要有一個路徑不是絕對路徑（相對路徑、`~`）也回傳空：它實際指到哪裡由 MCP server
/// 決定，這裡判斷不了。
pub fn fs_read_roots(name: &str, args: &Value) -> Vec<String> {
    let Some(rest) = name.strip_prefix("mcp__filesystem__") else {
        return Vec::new();
    };
    if !FS_READ_TOOLS.contains(&rest) {
        return Vec::new();
    }
    let paths: Vec<&str> = args["path"]
        .as_str()
        .into_iter()
        .chain(args["paths"].as_array().into_iter().flatten().filter_map(Value::as_str))
        .collect();
    if paths.iter().any(|p| !p.starts_with('/')) {
        return Vec::new();
    }
    paths.into_iter().map(|p| if FS_DIR_TOOLS.contains(&rest) { resolve_path(p) } else { fs_root(p) }).collect()
}

const FS_APPROVALS_KEY: &str = "fs_approvals";

pub fn fs_approvals(db: &db::Db) -> Vec<String> {
    db
        .kv_get(FS_APPROVALS_KEY)
        .and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|r| normalize_path(&r))
        .collect()
}

/// 只要清單裡有任一資料夾等於目標、或目標在該資料夾之內，就算同意。
/// 永久同意 `/home/user/Documents` 後，看它的子目錄也不再問。
pub fn is_fs_approved(db: &db::Db, root: &str) -> bool {
    let root = normalize_path(root);
    fs_approvals(db).iter().any(|r| root == *r || root.starts_with(&format!("{r}/")) || r == "/")
}

pub fn add_fs_approval(state: &AppState, root: &str) -> Result<(), String> {
    let root = normalize_path(root);
    let mut list = fs_approvals(&state.db);
    if !list.contains(&root) {
        list.push(root);
        state.db.kv_set(FS_APPROVALS_KEY, &serde_json::to_string(&list).unwrap_or_else(|_| "[]".into()))?;
        state.notify(json!({"type": "fs-approvals"}));
    }
    Ok(())
}

pub fn remove_fs_approval(state: &AppState, root: &str) -> Result<bool, String> {
    let root = normalize_path(root);
    let list = fs_approvals(&state.db);
    if !list.contains(&root) {
        return Ok(false);
    }
    let rest: Vec<String> = list.into_iter().filter(|r| r != &root).collect();
    state.db.kv_set(FS_APPROVALS_KEY, &serde_json::to_string(&rest).unwrap_or_else(|_| "[]".into()))?;
    state.notify(json!({"type": "fs-approvals"}));
    Ok(true)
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
    if name.starts_with("mcp__") {
        return Ok(()); // 參數交給 MCP server 驗證。
    }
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
    if let Some(rest) = name.strip_prefix("mcp__") {
        let (server, tool) = rest.split_once("__").unwrap_or(("", rest));
        if server == "filesystem" {
            if let Some(p) = args["path"].as_str() {
                return format!("MCP filesystem::{tool}（{p}）");
            }
            if let Some(list) = args["paths"].as_array() {
                let paths: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
                if !paths.is_empty() {
                    return format!("MCP filesystem::{tool}（{}）", paths.join("、"));
                }
            }
            return format!("MCP filesystem::{tool}");
        }
        return format!("MCP {server}::{tool}（參數：{}）", args);
    }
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
            let stem = format!("{}-{}", Local::now().format("%Y%m%d-%H%M%S"), if slug.is_empty() { "note".into() } else { slug });
            let body = format!("# {title}\n\n{}\n", text(args, "content"));
            // create_new：同一秒存兩份同名筆記時不能蓋掉前一份，改在檔名後面加編號。
            use std::io::Write;
            let mut n = 1;
            let path = loop {
                let file = if n == 1 { format!("{stem}.md") } else { format!("{stem}-{n}.md") };
                let path = state.cfg.data_dir.join("notes").join(file);
                match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                    Ok(mut f) => {
                        f.write_all(body.as_bytes()).map_err(|e| format!("寫入 {} 失敗：{e}", path.display()))?;
                        break path;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
                    Err(e) => return Err(format!("寫入 {} 失敗：{e}", path.display())),
                }
            };
            Ok(format!("已存成 {}", path.display()))
        }
        other => Err(format!("沒有「{other}」這個工具")),
    }
}

/// MCP 工具輸出的上限（字元）。超過就截斷，免得一個大檔案塞滿模型的上下文和資料庫。
const MAX_TOOL_OUTPUT: usize = 20_000;

fn clip(s: String) -> String {
    match s.char_indices().nth(MAX_TOOL_OUTPUT) {
        Some((cut, _)) => format!("{}\n…（內容太長，只保留前 {MAX_TOOL_OUTPUT} 字，全部共 {} 字）", &s[..cut], s.chars().count()),
        None => s,
    }
}

/// 執行工具；MCP 工具走非同步呼叫，內建工具走同步的 `execute`。
pub async fn execute_async(state: &AppState, name: &str, args: &Value) -> Result<String, String> {
    if name.starts_with("mcp__") {
        check(name, args)?;
        state.mcp.call(name, args).await.map(clip).map_err(clip)
    } else {
        execute(state, name, args)
    }
}

/// 對話裡的哪一個工具呼叫：決定後靠它把結果接回原對話。
pub struct ChatCall<'a> {
    pub conversation_id: i64,
    /// 提出這個呼叫的 assistant 訊息。
    pub message_id: i64,
    pub tool_call_id: &'a str,
}

/// 建立一筆等使用者決定的請求，回傳它的編號。`call` 只有對話裡提出的請求才有。
pub fn request_approval(state: &AppState, name: &str, args: &Value, origin: Origin, call: Option<ChatCall>) -> Result<i64, String> {
    check(name, args)?;
    let sum = summary(name, args);
    let conversation_id = call.as_ref().map(|c| c.conversation_id);
    let id = state.db.insert(
        "INSERT INTO approvals(tool,summary,args,origin,conversation_id,message_id,tool_call_id,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![name, sum, args.to_string(), origin.as_str(), conversation_id, call.as_ref().map(|c| c.message_id), call.as_ref().map(|c| c.tool_call_id), db::now()],
    )?;
    state.thread_event(conversation_id, json!({"type": "approval", "approval_id": id, "summary": sum, "origin": origin.as_str()}));
    state.notify(json!({"type": "approvals"}));
    Ok(id)
}

/// 使用者按下「批准」「以後都允許」或「拒絕」。
/// `approve_always` 只對只讀 filesystem 工具有意義：先真的執行，成功後才把
/// 這個呼叫涉及的資料夾記進永久同意清單；寫入工具即使選了也只算單次批准。
pub async fn decide(state: &AppState, id: i64, decision: &str) -> Result<Value, String> {
    // 先把這筆請求搶下來（pending → running）再執行：連按兩下或兩個分頁同時按，只有一個會做。
    if state.db.exec("UPDATE approvals SET status='running' WHERE id=?1 AND status='pending'", [id])? == 0 {
        return Err("這個請求已經處理過了".into());
    }
    let row = state
        .db
        .rows("SELECT tool,summary,args,origin,conversation_id,message_id,tool_call_id FROM approvals WHERE id=?1", [id])?
        .into_iter()
        .next()
        .ok_or("找不到這個請求")?;
    let tool = row["tool"].as_str().unwrap_or("");
    let sum = row["summary"].as_str().unwrap_or("").to_string();
    let args: Value = serde_json::from_str(row["args"].as_str().unwrap_or("{}")).unwrap_or(Value::Null);

    let allow_always = decision == "approve_always";
    let (status, mut result) = if decision == "reject" {
        ("rejected", String::new())
    } else {
        match execute_async(state, tool, &args).await {
            Ok(r) => ("approved", r),
            Err(e) => ("failed", e),
        }
    };
    let mut allowed_roots: Vec<String> = Vec::new();
    if allow_always && status == "approved" {
        for root in fs_read_roots(tool, &args) {
            if add_fs_approval(state, &root).is_ok() {
                allowed_roots.push(root);
            }
        }
        if !allowed_roots.is_empty() {
            result = format!("{result}\n（已永久允許：{}）", allowed_roots.join("、"));
        }
    }
    state.db.exec(
        "UPDATE approvals SET status=?2, result=?3, decided_at=?4 WHERE id=?1 AND status='running'",
        params![id, status, result, db::now()],
    )?;
    state.thread_event(
        row["conversation_id"].as_i64(),
        json!({"type": "decision", "approval_id": id, "status": status, "summary": sum, "result": result}),
    );
    state.notify(json!({"type": "approvals"}));
    Ok(json!({
        "id": id, "status": status, "result": result,
        "allow_always": !allowed_roots.is_empty(),
        "allowed_roots": allowed_roots,
        "origin": row["origin"].as_str().unwrap_or(""),
        "conversation_id": row["conversation_id"],
        "message_id": row["message_id"],
        "tool_call_id": row["tool_call_id"],
    }))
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
        let never = |_: &str| false;
        assert!(needs_approval_for("save_note", &json!({}), Origin::Chat, &never));
        assert!(!needs_approval_for("add_reminder", &json!({}), Origin::Chat, &never));
        assert!(needs_approval_for("add_reminder", &json!({}), Origin::Brief, &never));
        // 寫入工具永遠要問；只讀工具看同意清單。
        assert!(needs_approval_for("mcp__filesystem__write_file", &json!({"path": "/nx/user/x"}), Origin::Chat, &never));
        assert!(needs_approval_for("mcp__filesystem__list_directory", &json!({"path": "/nx/user/Documents"}), Origin::Chat, &never));
        let approved = |root: &str| root == "/nx/user/Documents";
        assert!(!needs_approval_for("mcp__filesystem__list_directory", &json!({"path": "/nx/user/Documents"}), Origin::Chat, &approved));
        assert!(needs_approval_for("mcp__filesystem__list_directory", &json!({"path": "/nx/user/Downloads"}), Origin::Chat, &approved));
        // 多個路徑：每一個都要在清單裡，不能只看第一個。
        let two = |second: &str| json!({"paths": ["/nx/user/Documents/a.md", second]});
        assert!(!needs_approval_for("mcp__filesystem__read_multiple_files", &two("/nx/user/Documents/b.md"), Origin::Chat, &approved));
        assert!(needs_approval_for("mcp__filesystem__read_multiple_files", &two("/etc/shadow"), Origin::Chat, &approved));
        // 相對路徑指到哪裡由 server 決定，判斷不了就問。
        assert!(needs_approval_for("mcp__filesystem__list_directory", &json!({"path": "nx/user/Documents"}), Origin::Chat, &approved));
        // Brief 永遠要問，即使資料夾已同意。
        assert!(needs_approval_for("mcp__filesystem__list_directory", &json!({"path": "/nx/user/Documents"}), Origin::Brief, &approved));
    }

    #[test]
    fn fs_roots_and_normalization() {
        assert_eq!(normalize_path("/nx/user/Documents/../Downloads/"), "/nx/user/Downloads");
        assert_eq!(normalize_path("//nx//user/./x"), "/nx/user/x");
        assert_eq!(fs_root("/nx/user/Documents/a.md"), "/nx/user/Documents");
        assert_eq!(fs_read_roots("mcp__filesystem__list_directory", &json!({"path": "/nx/user/Documents"})), vec!["/nx/user/Documents".to_string()]);
        assert_eq!(fs_read_roots("mcp__filesystem__read_file", &json!({"path": "/nx/user/Documents/a.md"})), vec!["/nx/user/Documents".to_string()]);
        assert_eq!(fs_read_roots("mcp__filesystem__read_multiple_files", &json!({"paths": ["/a/b.md", "/c/d.md"]})), vec!["/a".to_string(), "/c".to_string()]);
        assert!(fs_read_roots("mcp__filesystem__write_file", &json!({"path": "/nx/user/x"})).is_empty());
        assert!(fs_read_roots("mcp__filesystem__list_allowed_directories", &json!({})).is_empty());
        assert!(fs_read_roots("mcp__other__list_directory", &json!({"path": "/x"})).is_empty());
        assert!(fs_read_roots("mcp__filesystem__read_multiple_files", &json!({"paths": ["/a/b.md", "c/d.md"]})).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_does_not_inherit_approval() {
        // 已允許的資料夾裡有個連結指到外面：要算成外面那個資料夾。
        let base = std::env::temp_dir().join(format!("link_x_symlink_test_{}", std::process::id()));
        let (inside, outside) = (base.join("inside"), base.join("outside"));
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, inside.join("link")).unwrap();
        let real_outside = std::fs::canonicalize(&outside).unwrap().to_string_lossy().into_owned();
        let via_link = inside.join("link").to_string_lossy().into_owned();
        assert_eq!(fs_read_roots("mcp__filesystem__list_directory", &json!({"path": via_link})), vec![real_outside]);
        std::fs::remove_dir_all(base).ok();
    }

    #[test]
    fn clips_long_tool_output() {
        assert_eq!(clip("短的".into()), "短的");
        let long = clip("字".repeat(MAX_TOOL_OUTPUT + 5));
        assert!(long.starts_with(&"字".repeat(MAX_TOOL_OUTPUT)) && !long.starts_with(&"字".repeat(MAX_TOOL_OUTPUT + 1)));
        assert!(long.contains(&format!("共 {} 字", MAX_TOOL_OUTPUT + 5)));
    }
}
