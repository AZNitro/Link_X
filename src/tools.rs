//! 助理能做的動作（工具），以及「先問過使用者才做」的批准流程。

use chrono::{Datelike, Days, Local, Months, NaiveDate, NaiveDateTime, TimeZone, Weekday};
use rusqlite::params;
use serde_json::{Value, json};

use crate::AppState;
use crate::builtin;
use crate::db;

#[derive(Clone, Copy, PartialEq)]
pub enum Origin {
    /// 使用者在對話裡要求的。
    Chat,
    /// 助理自己主動提出的（例如每日摘要後的建議）。
    Brief,
    /// 使用者交辦的背景任務在執行途中要用的。
    Task,
}

impl Origin {
    fn as_str(self) -> &'static str {
        match self {
            Origin::Chat => "chat",
            Origin::Brief => "brief",
            Origin::Task => "task",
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
                "due_at": {"type": "string", "description": "提醒時間（重複的提醒填第一次的時間），當地時間，格式 YYYY-MM-DD HH:MM"},
                "repeat": {"type": "string", "enum": ["daily", "weekdays", "weekly", "monthly"], "description": "要重複才填：每天、週一到週五、每週、每月"}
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
            "把需要較長時間的寫作、整理或規劃交給背景執行，完成後會通知使用者。可以排在之後的時間，也可以定期重複。",
            json!({
                "title": {"type": "string", "description": "任務名稱，簡短"},
                "instructions": {"type": "string", "description": "完整的任務說明，包含使用者給的所有條件"},
                "run_at": {"type": "string", "description": "要晚點才開始才填，當地時間，格式 YYYY-MM-DD HH:MM；不填就是現在"},
                "repeat": {"type": "string", "enum": ["daily", "weekdays", "weekly", "monthly"], "description": "要定期重複才填"}
            }),
            &["title", "instructions"],
        ),
        spec(
            "search_text",
            "在一個資料夾（含子資料夾）的文字檔裡找關鍵字，回傳出現的檔案、行號和那一行。用來找「哪個檔案寫了某件事」。不看 PDF 的內容。",
            json!({
                "path": {"type": "string", "description": "要找的資料夾，完整路徑，以 / 開頭"},
                "query": {"type": "string", "description": "要找的字，不分大小寫"}
            }),
            &["path", "query"],
        ),
        spec(
            "read_pdf",
            "把一份 PDF 的文字讀出來。太長會截斷，可以用 first_page、last_page 一次讀幾頁。",
            json!({
                "path": {"type": "string", "description": "PDF 檔的完整路徑，以 / 開頭"},
                "first_page": {"type": "integer", "description": "從第幾頁開始，可省略"},
                "last_page": {"type": "integer", "description": "讀到第幾頁，可省略"}
            }),
            &["path"],
        ),
        spec(
            "web_fetch",
            "抓一個網頁，回傳它的文字內容。要有完整網址；這不是搜尋引擎。",
            json!({ "url": {"type": "string", "description": "完整網址，http:// 或 https:// 開頭"} }),
            &["url"],
        ),
        spec(
            "read_more",
            "工具結果太長時中間會省略。用這個拿省略的部分，不用重新呼叫原本的工具。知道要找什麼就填 query，比整段讀快。",
            json!({
                "id": {"type": "string", "description": "省略的地方寫的 id"},
                "query": {"type": "string", "description": "只看提到這個字的段落。用短的詞"},
                "from": {"type": "integer", "description": "從第幾個字開始，可省略"}
            }),
            &["id"],
        ),
        spec(
            "search_history",
            "在以前的對話裡找使用者或助理說過的話，回傳對話標題、時間和那一段。使用者提到以前聊過的事時用。",
            json!({ "query": {"type": "string", "description": "要找的關鍵字，多個用空白隔開，例如「牙醫 約診」。用短的詞，不要整句"} }),
            &["query"],
        ),
        spec(
            "remember",
            "記住一件關於使用者、以後每個對話都用得到的事（偏好、習慣、固定行程、稱呼）。只記使用者自己說的。",
            json!({
                "text": {"type": "string", "description": "要記住的事，一句話"},
                "id": {"type": "integer", "description": "要改掉舊的那一則才填它的編號，例如使用者說習慣改了"}
            }),
            &["text"],
        ),
        spec(
            "forget",
            "刪掉一則記住的事（使用者說不用記了，或內容已經不對）。",
            json!({ "id": {"type": "integer", "description": "記憶的編號"} }),
            &["id"],
        ),
        spec(
            "add_rule",
            "記下一條長期交代：系統會每隔幾小時去看一次，有值得說的才通知使用者。例如「這個網頁有新公告告訴我」「目標一週沒進度提醒我」。只記使用者自己要求的。",
            json!({
                "text": {"type": "string", "description": "要留意什麼、什麼情況要通知。要看網頁就附完整網址。只要網頁出現某些字才通知的，在最後加「關鍵字：Rust、Cargo」這樣一段（連常見的別名、英文寫法一起列），系統平常先找這些字，有出現才請你看"},
                "id": {"type": "integer", "description": "要改掉舊的那一條才填它的編號"}
            }),
            &["text"],
        ),
        spec(
            "remove_rule",
            "刪掉一條長期交代（使用者說不用再留意了）。",
            json!({ "id": {"type": "integer", "description": "長期交代的編號"} }),
            &["id"],
        ),
        spec(
            "save_skill",
            "把一套做事的步驟存進做法庫，以後遇到同樣的情況照著做。使用者批准後才會存。名稱一樣的會被換掉。",
            json!({
                "name": {"type": "string", "description": "做法的名稱，簡短"},
                "when": {"type": "string", "description": "什麼情況下要用，一句話"},
                "steps": {"type": "string", "description": "完整的步驟和注意事項，Markdown"}
            }),
            &["name", "when", "steps"],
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
    let mut all = all;
    if state.google.has("calendar") {
        all.push(spec(
            "calendar_events",
            "查使用者 Google 行事曆上的行程。回傳日期、時間、標題、地點。",
            json!({
                "from": {"type": "string", "description": "從哪一天開始，格式 YYYY-MM-DD，不填是今天"},
                "to": {"type": "string", "description": "到哪一天為止（含），不填是開始後 7 天"},
                "query": {"type": "string", "description": "只找提到這個字的行程，可省略"}
            }),
            &[],
        ));
    }
    if can_add_event(state) {
        all.push(spec(
            "add_event",
            "在使用者的 Google 行事曆新增一個活動。每次都會先給使用者看過才加，同時段有別的行程系統會一起提醒他。不能加來賓，也不能改或刪現有的活動。",
            json!({
                "title": {"type": "string", "description": "活動標題"},
                "start": {"type": "string", "description": "開始，當地時間，格式 YYYY-MM-DD HH:MM；整天的活動只寫 YYYY-MM-DD"},
                "end": {"type": "string", "description": "結束，格式跟 start 一樣；整天的活動寫最後一天。不填是 1 小時（整天的就是當天）"},
                "location": {"type": "string", "description": "地點，可省略"},
                "calendar": {"type": "string", "description": "日曆的名稱，使用者有指定才填；不填是主要日曆"}
            }),
            &["title", "start"],
        ));
    }
    if state.uco.has("gmail") {
        all.push(spec(
            "mail_search",
            "搜尋使用者的學校信箱（UCO），回傳每封信的編號、時間、寄件人、主旨和開頭。只能看，不能寄信、刪信或改信。",
            json!({ "query": {"type": "string", "description": "Gmail 搜尋語法，例如 from:王老師、subject:報告、is:unread、newer_than:7d、in:inbox，可以用空白組合"} }),
            &["query"],
        ));
        all.push(spec(
            "mail_read",
            "讀一封信的全文。",
            json!({ "id": {"type": "string", "description": "mail_search 回傳的信件編號"} }),
            &["id"],
        ));
    }
    if state.db.count("SELECT COUNT(*) FROM skills", []).unwrap_or(0) > 0 {
        all.push(spec(
            "read_skill",
            "讀出做法庫裡某個做法的完整步驟。",
            json!({ "name": {"type": "string", "description": "做法的名稱，照做法庫裡寫的"} }),
            &["name"],
        ));
    }
    if state.cfg.search_url.is_some() {
        all.push(spec(
            "web_search",
            "用搜尋引擎找網頁，回傳標題、網址和摘要。要看全文再用 web_fetch 抓。",
            json!({ "query": {"type": "string", "description": "搜尋的關鍵字"} }),
            &["query"],
        ));
    }
    if state.mcp.has_browser() {
        all.push(spec(
            "hand_over",
            "瀏覽器遇到驗證碼、「證明你是真人」之類只有使用者能過的畫面時，把瀏覽器交給使用者。使用者處理好之後會回傳當時的網頁內容。",
            json!({ "reason": {"type": "string", "description": "哪個網站、要使用者做什麼，一句話"} }),
            &["reason"],
        ));
    }
    let mut picked: Vec<Value> = all
        .into_iter()
        .filter(|s| only.is_empty() || only.contains(&s["function"]["name"].as_str().unwrap_or("")))
        .collect();
    if only.is_empty() {
        picked.extend(state.mcp.specs());
    }
    Value::Array(picked)
}

/// 可以新增活動了沒有：要能看日曆清單，也要有寫入的權限（以前連接的帳號沒有，要重新連接）。
pub fn can_add_event(state: &AppState) -> bool {
    state.google.has("calendar") && state.google.has("calendar_add")
}

/// 背景任務能用的工具：查資料的、存筆記的，加上 MCP 工具。
/// 不給提醒、目標、再開任務這些：任務是無人看著在跑的，不讓它自己改使用者的安排。
pub fn task_specs(state: &AppState) -> Value {
    let Value::Array(mut picked) = specs(state, &["search_text", "search_history", "read_pdf", "web_fetch", "web_search", "calendar_events", "mail_search", "mail_read", "read_more", "read_skill", "save_note", "hand_over"]) else { unreachable!() };
    picked.extend(state.mcp.specs());
    Value::Array(picked)
}

// ───────────────────────── 權限 ─────────────────────────
//
// 每個會動到資料庫以外的工具呼叫，都對應到「一種權限 + 一個或多個範圍」：
//   fs_read  讀取資料夾    範圍是資料夾
//   fs_write 寫入資料夾    範圍是資料夾
//   web      連到網站      範圍是主機名稱
//   google   讀 Google 的資料  範圍是 calendar 或 gmail
//   tool     執行某個工具  範圍是工具名稱
// 使用者允許過的（permissions 表）直接做，沒有的送到「等你決定」。
// 不管是內建工具還是 MCP 工具、是對話還是背景任務提出的，都走這一套。

/// 一個工具呼叫需要的權限。
#[derive(Debug, PartialEq)]
pub struct Need {
    pub kind: &'static str,
    /// 這次涉及的範圍，每一個都被允許才不用問。
    pub scopes: Vec<String>,
    /// 能不能選「以後都允許」。判斷不了範圍（相對路徑、不認得的檔案工具）時不行，每次都問。
    pub remember: bool,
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
/// 會改動檔案的 filesystem 工具。
const FS_WRITE_TOOLS: &[&str] = &["write_file", "edit_file", "create_directory", "move_file"];
/// 列目錄的工具：以目錄本身為單位（不要誤放行它的上一層）。
const FS_DIR_TOOLS: &[&str] = &["list_directory", "list_directory_with_sizes", "directory_tree", "search_files"];
/// 會遞迴走進子資料夾的 filesystem 工具。
const FS_TREE_TOOLS: &[&str] = &["directory_tree", "search_files"];
/// 檢查連結時最多看幾個項目。
const MAX_TREE_WALK: usize = 100_000;

/// 這個呼叫需要什麼權限。None 代表只動 Link_X 自己的資料庫（提醒、目標、任務、記憶），不用問。
pub fn need(name: &str, args: &Value) -> Option<Need> {
    let scoped = |kind, scopes: Vec<String>| Some(Need { kind, remember: !scopes.is_empty(), scopes });
    let paths = |keys: &[&str], f: fn(&str) -> String| arg_paths(args, keys).into_iter().map(f).collect::<Vec<_>>();
    match name {
        "save_note" | "web_search" => return scoped("tool", vec![name.to_string()]),
        // 做法之後每次都會照著做，等於長期指示：每次都要使用者看過內容，不能設成不用問。
        "save_skill" => return scoped("tool", Vec::new()),
        // 不是要權限，是真的要使用者動手：每次都停下來等。
        "hand_over" => return scoped("tool", Vec::new()),
        "search_text" => return scoped("fs_read", paths(&["path"], resolve_path)),
        "read_pdf" => return scoped("fs_read", paths(&["path"], fs_root)),
        "calendar_events" => return scoped("google", vec!["calendar".to_string()]),
        "mail_search" | "mail_read" => return scoped("google", vec!["gmail".to_string()]),
        // 會改到使用者真的行事曆：每次都要看過標題、時間和日曆，不能設成不用問。
        "add_event" => return scoped("tool", Vec::new()),
        "web_fetch" => return scoped("web", url_host(&text(args, "url")).into_iter().collect()),
        _ => {}
    }
    let rest = name.strip_prefix("mcp__")?;
    // 瀏覽器開網址：跟抓網頁一樣以網站為單位。之後在網頁裡點到別的網站不會再經過這裡。
    if matches!(rest, "chrome__navigate_page" | "chrome__new_page") && !text(args, "url").is_empty() {
        return scoped("web", url_host(&text(args, "url")).into_iter().collect());
    }
    let Some(tool) = rest.strip_prefix("filesystem__") else {
        return scoped("tool", vec![name.to_string()]); // 其他 MCP 工具：以工具為單位
    };
    if FS_READ_TOOLS.contains(&tool) {
        return scoped("fs_read", fs_read_roots(name, args));
    }
    if FS_WRITE_TOOLS.contains(&tool) {
        return scoped("fs_write", paths(&["path", "source", "destination"], fs_root));
    }
    // 不認得的檔案工具：不知道它會動哪裡，每次都問。
    Some(Need { kind: "tool", scopes: Vec::new(), remember: false })
}

/// 瀏覽器工具除了工具本身，還會碰到電腦上的檔案時，另外需要的資料夾權限：
/// 把網頁、截圖、錄影、報告存成檔案要能寫入，上傳檔案到網站要能讀取。
/// 參數名稱照 chrome-devtools-mcp 1.17.0；升級時要看有沒有新的路徑參數。
fn file_need(name: &str, args: &Value) -> Option<Need> {
    let tool = name.strip_prefix("mcp__chrome__")?;
    let given = |k: &str| !matches!(&args[k], Value::Null) && args[k] != ""; // 空字串對它來說是不存檔
    let (kind, scopes): (_, Vec<String>) = if tool == "upload_file" {
        // 參數不是一般的字串清單時，看不出是哪些檔案，當作判斷不了。
        let files = args["filePaths"].as_array().filter(|a| a.iter().all(|p| p.as_str().is_some_and(|p| p.starts_with('/'))));
        ("fs_read", files.into_iter().flatten().filter_map(Value::as_str).map(fs_root).collect())
    } else if given("filePath") {
        ("fs_write", arg_paths(args, &["filePath"]).into_iter().map(fs_root).collect())
    } else if given("outputDirPath") {
        ("fs_write", arg_paths(args, &["outputDirPath"]).into_iter().map(resolve_path).collect())
    } else {
        return None;
    };
    Some(Need { kind, remember: !scopes.is_empty(), scopes })
}

/// 這個呼叫需要的所有權限，每一個都要有才不用問。
fn needs(name: &str, args: &Value) -> Vec<Need> {
    need(name, args).into_iter().chain(file_need(name, args)).collect()
}

/// 選「以後都允許」時要記下的權限。有一個判斷不了範圍就都不能記。
fn grants(name: &str, args: &Value) -> Vec<(&'static str, String)> {
    let needs = needs(name, args);
    if needs.iter().any(|n| !n.remember) {
        return Vec::new();
    }
    needs.into_iter().flat_map(|n| n.scopes.into_iter().map(move |s| (n.kind, s))).collect()
}

/// 這個呼叫會不會把內容帶出去或留下來。看過信件的對話和任務，這種動作每次都問，「以後都允許」也不算：
/// 信是別人寫的，可能騙助理把信的內容送走；存下來的東西，之後換成雲端模型也看得到。
/// 沒列在這裡的都算會。連網站不在這裡判斷：要有那個網站自己的允許（`*` 所有網站不算），見 `needs_approval`。
fn sends_out(name: &str, args: &Value) -> bool {
    if file_need(name, args).is_some() {
        return true;
    }
    if let Some(tool) = name.strip_prefix("mcp__filesystem__") {
        return !FS_READ_TOOLS.contains(&tool);
    }
    !matches!(
        name,
        "mail_search" | "mail_read" | "read_more" | "calendar_events" | "search_history" | "read_skill" | "search_text" | "read_pdf" | "web_fetch"
            | "mcp__chrome__take_snapshot" | "mcp__chrome__list_pages" | "mcp__chrome__wait_for"
    ) && need(name, args).is_none_or(|n| n.kind != "web")
}

/// 要不要先問使用者。助理自己主動提出的動作（每日摘要後的建議）永遠先問，權限表蓋不過它。
/// `mail` 是這個對話或任務看過信件了沒有。
pub fn needs_approval(state: &AppState, name: &str, args: &Value, origin: Origin, mail: bool) -> bool {
    (mail && sends_out(name, args))
        || needs_approval_for(name, args, origin, &|kind, scope| {
            is_allowed(&state.db, kind, scope) && !(mail && kind == "web" && !site_allowed(&state.db, scope))
        })
}

/// 這個網站（或它的上層網域）有自己的允許，不是靠 `*`。
fn site_allowed(db: &db::Db, host: &str) -> bool {
    let rows = db.rows("SELECT scope FROM permissions WHERE kind='web' AND scope!='*'", []).unwrap_or_default();
    rows.iter().any(|r| rule_matches("web", host, "web", r["scope"].as_str().unwrap_or("")))
}

fn needs_approval_for(name: &str, args: &Value, origin: Origin, allowed: &dyn Fn(&str, &str) -> bool) -> bool {
    origin == Origin::Brief || needs(name, args).iter().any(|n| !covered(name, n, allowed))
}

/// 這次需要的權限是不是都已經允許了。
fn covered(name: &str, need: &Need, allowed: &dyn Fn(&str, &str) -> bool) -> bool {
    if !need.remember || !need.scopes.iter().all(|s| allowed(need.kind, s)) {
        return false;
    }
    // MCP 那兩個會往下走整棵樹的工具：樹裡有連結指到還沒允許的資料夾，也要先問。
    let recursive = FS_TREE_TOOLS.iter().any(|t| name == format!("mcp__filesystem__{t}"));
    !(recursive && !allowed("fs_read", "/") && need.scopes.iter().any(|r| tree_links_escape(std::path::Path::new(r), &|p| allowed("fs_read", p))))
}

/// `root` 底下有沒有符號連結指到還沒允許的資料夾（不跟著連結走，只看它指到哪）。
/// 指到檔案的連結不算：遞迴的工具只會列出連結本身的名字。
/// ponytail: 每次呼叫都同步走一遍，上限 10 萬個項目；超過就當作有（先問）。
/// 常對很大的資料夾搜尋而覺得慢或一直被問時，改成快取結果。
fn tree_links_escape(root: &std::path::Path, is_approved: &dyn Fn(&str) -> bool) -> bool {
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_TREE_WALK {
                return true;
            }
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_symlink()
                && let Ok(target) = std::fs::canonicalize(entry.path())
                && target.is_dir()
                && !is_approved(&target.to_string_lossy())
            {
                return true;
            }
        }
    }
    false
}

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

/// 路徑實際指到哪裡：解開符號連結（已允許的資料夾裡有個連結指到外面，不能算在裡面）。
/// 路徑還不存在（例如要新建的檔案）時，往上找到存在的那一層解開，再把剩下的接回去：
/// 不然「已允許的資料夾/指到外面的連結/新檔案」會被當成在已允許的資料夾裡。
fn resolve_path(raw: &str) -> String {
    if let Ok(p) = std::fs::canonicalize(raw) {
        return p.to_string_lossy().into_owned();
    }
    let mut cur = std::path::PathBuf::from(normalize_path(raw));
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while let (Some(name), Some(parent)) = (cur.file_name().map(|n| n.to_owned()), cur.parent().map(|p| p.to_path_buf())) {
        tail.push(name);
        cur = parent;
        if let Ok(real) = std::fs::canonicalize(&cur) {
            return tail.iter().rev().fold(real, |p, n| p.join(n)).to_string_lossy().into_owned();
        }
    }
    normalize_path(raw)
}

/// 路徑所屬的資料夾（父目錄）。讀檔 `/home/user/Documents/a.md` 的資料夾是
/// `/home/user/Documents`。
pub fn fs_root(raw: &str) -> String {
    let resolved = resolve_path(raw);
    let p = std::path::Path::new(&resolved);
    p.parent().map(|x| x.display().to_string()).unwrap_or_else(|| "/".to_string())
}

/// 參數裡的路徑：`keys` 指定的欄位，加上 `paths` 陣列。
/// 只要有一個不是絕對路徑（相對路徑、`~`）就回傳空的：它實際指到哪裡這裡判斷不了。
fn arg_paths<'a>(args: &'a Value, keys: &[&str]) -> Vec<&'a str> {
    let paths: Vec<&str> = keys
        .iter()
        .filter_map(|k| args[*k].as_str())
        .chain(args["paths"].as_array().into_iter().flatten().filter_map(Value::as_str))
        .collect();
    if paths.iter().any(|p| !p.starts_with('/')) { Vec::new() } else { paths }
}

/// 這個呼叫若是只讀 filesystem 工具，回傳它要看的資料夾清單（已解開連結）。
/// 列目錄用目錄本身、讀檔案用父目錄。寫入工具和沒有路徑的工具回傳空的。
pub fn fs_read_roots(name: &str, args: &Value) -> Vec<String> {
    let Some(rest) = name.strip_prefix("mcp__filesystem__") else {
        return Vec::new();
    };
    if !FS_READ_TOOLS.contains(&rest) {
        return Vec::new();
    }
    arg_paths(args, &["path"]).into_iter().map(|p| if FS_DIR_TOOLS.contains(&rest) { resolve_path(p) } else { fs_root(p) }).collect()
}

/// 網址的主機名稱（小寫）。不是 http/https 就沒有。
fn url_host(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw.trim()).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.host_str().map(str::to_lowercase)).flatten()
}

/// 一條允許規則蓋不蓋得到這次要的範圍。
fn rule_matches(kind: &str, scope: &str, rule_kind: &str, rule_scope: &str) -> bool {
    match kind {
        // 資料夾：規則是它本身或它的上層。能寫的資料夾也能讀。
        "fs_read" | "fs_write" => {
            (rule_kind == kind || (kind == "fs_read" && rule_kind == "fs_write"))
                && (rule_scope == "/" || scope == rule_scope || scope.starts_with(&format!("{rule_scope}/")))
        }
        // 網站：規則是它本身或它的上層網域；`*` 是所有網站。
        "web" => rule_kind == kind && (rule_scope == "*" || scope == rule_scope || scope.ends_with(&format!(".{rule_scope}"))),
        _ => rule_kind == kind && rule_scope == scope,
    }
}

/// ponytail: 只有「允許」規則，沒有「這裡例外、還是要問」。要在已允許的資料夾裡排除某個子資料夾時，
/// 再替 permissions 加一個 effect 欄，並規定範圍比較小的規則優先。
pub fn is_allowed(db: &db::Db, kind: &str, scope: &str) -> bool {
    let scope = if kind.starts_with("fs_") { normalize_path(scope) } else { scope.to_string() };
    db.rows("SELECT kind,scope FROM permissions", [])
        .unwrap_or_default()
        .iter()
        .any(|r| rule_matches(kind, &scope, r["kind"].as_str().unwrap_or(""), r["scope"].as_str().unwrap_or("")))
}

/// 批准視窗要多顯示的東西：能不能選「以後都允許」（按鈕上的字、會記下哪些範圍），以及要特別提醒的事。
/// `mail` 是提出的對話或任務看過信件，`warning` 是送出請求時就查好的提醒（例如撞期）。
pub fn approval_info(tool: &str, args: &Value, origin: &str, mail: bool, warning: &str) -> Value {
    let guarded = mail && sends_out(tool, args);
    let grants = if origin == "brief" || guarded { Vec::new() } else { grants(tool, args) };
    // 同時要工具和資料夾兩種權限時，按鈕寫資料夾那個（排在後面）；會記下的全部另外列出來。
    let label = grants.last().map(|(kind, _)| match *kind {
        "fs_read" => "以後都允許讀取這個資料夾",
        "fs_write" => "以後都允許寫入這個資料夾",
        "web" => "以後都允許這個網站",
        "google" => "以後都允許讀取",
        _ => "以後都允許這個動作",
    });
    let target = if tool.ends_with("__write_file") { &args["path"] } else { &args["filePath"] };
    let overwrite = target.as_str().is_some_and(|p| std::path::Path::new(p).is_file());
    let mut warnings: Vec<&str> = Vec::new();
    if !warning.is_empty() {
        warnings.push(warning);
    }
    if overwrite {
        warnings.push("這個檔案已經存在，批准後會被整個蓋掉。");
    }
    if mail && !matches!(tool, "mail_search" | "mail_read" | "calendar_events") {
        warnings.push("助理在這裡看過你的信。批准前看一下內容有沒有信裡的東西：批准後會送出去或存下來，之後換成雲端模型也看得到。");
    }
    json!({
        "remember_label": label,
        "remember": grants.iter().map(|(kind, scope)| json!({"kind": kind, "scope": scope})).collect::<Vec<_>>(),
        "warning": warnings.join("\n"),
    })
}

/// 新增一條允許規則（使用者在批准視窗選「以後都允許」，或在權限頁手動加）。
pub fn allow(state: &AppState, kind: &str, scope: &str) -> Result<(), String> {
    let scope = scope.trim();
    let scope = match kind {
        "fs_read" | "fs_write" if scope.starts_with('/') => normalize_path(scope),
        "fs_read" | "fs_write" => return Err("資料夾要寫完整路徑，以 / 開頭".into()),
        "web" => {
            let host = url_host(scope).unwrap_or_else(|| scope.to_lowercase());
            if host.is_empty() || host.contains(['/', ' ', ':']) {
                return Err("請填網站的主機名稱，例如 example.com（填 * 是所有網站）".into());
            }
            host
        }
        "google" if matches!(scope, "calendar" | "gmail") => scope.to_string(),
        "tool" if matches!(scope, "save_note" | "web_search") || scope.starts_with("mcp__") => scope.to_string(),
        "tool" => return Err("只有存筆記檔（save_note）、上網搜尋（web_search）和 MCP 工具可以設成不用問".into()),
        _ => return Err("沒有這種權限".into()),
    };
    state.db.exec("INSERT OR IGNORE INTO permissions(kind,scope,created_at) VALUES(?1,?2,?3)", params![kind, scope, db::now()])?;
    state.notify(json!({"type": "permissions"}));
    Ok(())
}

/// 撤銷一條規則。回傳原本有沒有。
pub fn revoke(state: &AppState, id: i64) -> Result<bool, String> {
    let n = state.db.exec("DELETE FROM permissions WHERE id=?1", [id])?;
    state.notify(json!({"type": "permissions"}));
    Ok(n > 0)
}

/// 中斷或重新連接一個 Google 帳號時，拿掉它的允許規則，不動另一個帳號的。
pub fn revoke_google(state: &AppState, account: &crate::google::Google) -> Result<(), String> {
    for service in account.offers() {
        state.db.exec("DELETE FROM permissions WHERE kind='google' AND scope=?1", [service])?;
    }
    state.notify(json!({"type": "permissions"}));
    Ok(())
}

/// Link_X 自己的檔案（資料庫、Google 憑證、MCP 設定，都在資料目錄最上層）不給助理的工具碰，
/// 就算那個資料夾允許過也一樣：裡面有憑證，被讀出來就會進到模型和對話紀錄。
/// 筆記等子資料夾不受影響。會改動檔案的工具，連資料目錄本身和它的上層也不能動。
fn own_file(data_dir: &std::path::Path, name: &str, args: &Value) -> Result<(), String> {
    if !name.starts_with("mcp__") && !matches!(name, "read_pdf") {
        return Ok(());
    }
    let Ok(own) = std::fs::canonicalize(data_dir) else { return Ok(()) };
    let writes = FS_WRITE_TOOLS.iter().any(|t| name.ends_with(&format!("__{t}")));
    // 各家 MCP 工具的路徑參數名稱不一定，所以每個字串都看，只跳過要寫進去的內文。
    let paths = args.as_object().into_iter().flatten().filter(|(k, _)| *k != "content").flat_map(|(_, v)| match v {
        Value::Array(a) => a.iter().collect::<Vec<_>>(),
        v => vec![v],
    });
    let home = std::env::var("HOME").unwrap_or_default();
    for p in paths.filter_map(Value::as_str) {
        let p = p.strip_prefix("file://").unwrap_or(p);
        let p = p.strip_prefix("~/").map_or_else(|| p.to_string(), |rest| format!("{home}/{rest}"));
        // 相對路徑從目前資料夾算起，MCP server 也是在這裡啟動的。
        let real = std::path::PathBuf::from(resolve_path(&p));
        if !real.is_absolute() {
            continue;
        }
        // 只擋檔案：資料目錄底下的子資料夾（例如 notes）照常可以列。
        if (real.parent() == Some(own.as_path()) && !real.is_dir()) || (writes && own.starts_with(&real)) {
            return Err("這是 Link_X 自己的資料或憑證，助理不能讀寫。".into());
        }
    }
    Ok(())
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

/// 重複的週期。空字串是不重複。
pub const REPEATS: &[&str] = &["", "daily", "weekdays", "weekly", "monthly"];

pub fn repeat_label(repeat: &str) -> &'static str {
    match repeat {
        "daily" => "每天",
        "weekdays" => "週一到週五",
        "weekly" => "每週",
        "monthly" => "每月",
        _ => "",
    }
}

fn check_repeat(repeat: &str) -> Result<(), String> {
    if REPEATS.contains(&repeat) { Ok(()) } else { Err("repeat 只能是 daily、weekdays、weekly、monthly，或不填".into()) }
}

/// 重複的提醒或任務下一次的時間：從 `due` 一次一次往後推，直到晚於 `now`
/// （程式關了幾天再開，只補最近一次，不會連發一串）。不重複時回傳 None。
/// ponytail: 每月是「加一個月」。29 到 31 日遇到較短的月份會提前到月底，之後就停在那一天；
/// 要固定「每月最後一天」時再多存一個原始日期。
pub fn next_occurrence(due: i64, repeat: &str, now: i64) -> Option<i64> {
    let mut t = db::local(due).naive_local();
    loop {
        t = match repeat {
            "daily" => t.checked_add_days(Days::new(1))?,
            "weekly" => t.checked_add_days(Days::new(7))?,
            "monthly" => t.checked_add_months(Months::new(1))?,
            "weekdays" => {
                let mut n = t.checked_add_days(Days::new(1))?;
                while matches!(n.weekday(), Weekday::Sat | Weekday::Sun) {
                    n = n.checked_add_days(Days::new(1))?;
                }
                n
            }
            _ => return None,
        };
        // 當地不存在的時間（日光節約交界）就跳過這一次。
        if let Some(ts) = Local.from_local_datetime(&t).earliest().map(|d| d.timestamp())
            && ts > now
        {
            return Some(ts);
        }
    }
}

/// 提醒的檢查只有這一份：模型的工具和畫面上的表單都走這裡。
fn check_reminder(text: &str, due: i64, repeat: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("請輸入要提醒的事".into());
    }
    if due < db::now() - 60 {
        return Err(format!("時間 {} 已經過了，現在是 {}。請重新確認日期。", db::fmt_time(due), db::fmt_time(db::now())));
    }
    check_repeat(repeat)
}

/// 新增提醒，回傳編號。
pub fn add_reminder(state: &AppState, text: &str, due: i64, repeat: &str) -> Result<i64, String> {
    check_reminder(text, due, repeat)?;
    let id = state.db.insert(
        "INSERT INTO reminders(text,due_at,repeat,created_at) VALUES(?1,?2,?3,?4)",
        params![text.trim(), due, repeat, db::now()],
    )?;
    state.notify(json!({"type": "reminders"}));
    Ok(id)
}

/// 記憶的上限：每則都會放進每個對話的系統提示，不能無限長。
const MAX_MEMORIES: i64 = 50;
const MAX_MEMORY_CHARS: usize = 300;
/// 長期交代的上限：每條每次巡視都要看一遍。
const MAX_RULES: i64 = 20;
/// 做法庫的上限：名稱和用途每個對話都看得到，步驟要能一次讀完。
const MAX_SKILLS: i64 = 30;
const MAX_SKILL_CHARS: usize = 8000;

/// 記憶和長期交代都是一句話的清單。有 `id` 就改那一則，沒有就新增。回傳編號。
fn save_line(state: &AppState, table: &str, max: i64, args: &Value) -> Result<i64, String> {
    let line = text(args, "text");
    let id = match int(args, "id") {
        Some(id) => {
            if state.db.exec(&format!("UPDATE {table} SET text=?2 WHERE id=?1"), params![id, line])? == 0 {
                return Err(format!("找不到 #{id}"));
            }
            id
        }
        None => {
            if state.db.count(&format!("SELECT COUNT(*) FROM {table}"), [])? >= max {
                return Err(format!("已經有 {max} 則，滿了。請先請使用者刪掉不需要的。"));
            }
            state.db.insert(&format!("INSERT INTO {table}(text,created_at) VALUES(?1,?2)"), params![line, db::now()])?
        }
    };
    state.notify(json!({"type": table}));
    Ok(id)
}

/// 搜尋以前的對話時最多用幾個關鍵字、回幾段、同一個對話最多幾段、每段在關鍵字前後各留幾個字。
const HISTORY_WORDS: usize = 5;
const HISTORY_HITS: usize = 10;
const HISTORY_HITS_PER_CONV: usize = 3;
const HISTORY_AROUND: usize = 100;

/// 在所有對話裡找使用者和助理說過的話。符合的關鍵字越多排越前面，一樣多就新的在前。
/// 不找工具結果：那是檔案和網頁的內容，不是聊過的事。
/// `current` 是正在問的對話：還沒濃縮成摘要的部分模型本來就看得到，跳過，不然最先找到的永遠是這句問題自己。
/// ponytail: 整張表掃一遍。SQLite 的 trigram 全文索引找不到兩個字的中文詞；訊息多到會慢時，三個字以上的再改走索引。
/// 第二個回傳值是找到的內容有沒有來自看過信件的對話。
fn search_history(db: &db::Db, query: &str, current: Option<i64>) -> Result<(String, bool), String> {
    let words: Vec<String> = query.split_whitespace().take(HISTORY_WORDS).map(str::to_lowercase).collect();
    // 對話編號是整數，直接寫進 SQL；使用者的字一律用參數。
    let current = current.unwrap_or(0);
    let score = (1..=words.len()).map(|i| format!("(instr(lower(m.content), ?{i})>0)")).collect::<Vec<_>>().join("+");
    let rows = db.rows(
        &format!(
            "SELECT * FROM (SELECT m.id, m.role, m.content, m.created_at, m.conversation_id, c.title, c.mail, {score} AS score
             FROM messages m JOIN conversations c ON c.id=m.conversation_id WHERE m.role IN ('user','assistant')
                AND NOT (m.conversation_id={current} AND m.id>c.summary_upto))
             WHERE score>0 ORDER BY score DESC, id DESC LIMIT 200"
        ),
        rusqlite::params_from_iter(&words),
    )?;
    let mut per_conv: std::collections::HashMap<i64, usize> = std::collections::HashMap::new();
    let mut out: Vec<String> = Vec::new();
    let mut mail = false;
    for r in &rows {
        let n = per_conv.entry(r["conversation_id"].as_i64().unwrap_or(0)).or_default();
        if *n >= HISTORY_HITS_PER_CONV {
            continue;
        }
        *n += 1;
        mail |= r["mail"] != 0;
        out.push(format!(
            "- {}，對話「{}」，{}：{}",
            db::local(r["created_at"].as_i64().unwrap_or(0)).format("%Y-%m-%d %H:%M"),
            r["title"].as_str().unwrap_or(""),
            if r["role"] == "user" { "使用者" } else { "助理" },
            excerpt(r["content"].as_str().unwrap_or(""), &words)
        ));
        if out.len() == HISTORY_HITS {
            break;
        }
    }
    if out.is_empty() {
        return Ok((format!("以前的對話裡沒有提到「{query}」。可以換個說法或更短的詞再找一次。"), false));
    }
    Ok((format!("以前的對話（文中的「明天」「下週」是從那一則的日期算起）：\n{}", out.join("\n")), mail))
}

/// 第一個出現的關鍵字前後的一段，壓成一行。
fn excerpt(content: &str, words: &[String]) -> String {
    let chars: Vec<char> = content.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).collect();
    let low: Vec<char> = chars.iter().map(|c| c.to_ascii_lowercase()).collect();
    let at = words
        .iter()
        .filter_map(|w| {
            let w: Vec<char> = w.chars().map(|c| c.to_ascii_lowercase()).collect();
            low.windows(w.len()).position(|s| s == w)
        })
        .min()
        .unwrap_or(0);
    let (from, to) = (at.saturating_sub(HISTORY_AROUND), (at + HISTORY_AROUND).min(chars.len()));
    let mid: String = chars[from..to].iter().collect();
    format!("{}{}{}", if from > 0 { "…" } else { "" }, mid.trim(), if to < chars.len() { "…" } else { "" })
}

/// 執行前先檢查參數；送批准前也會檢查，避免把不能執行的請求丟給使用者。
pub fn check(name: &str, args: &Value) -> Result<(), String> {
    if name.starts_with("mcp__") {
        return Ok(()); // 參數交給 MCP server 驗證。
    }
    match name {
        "add_reminder" => check_reminder(&text(args, "text"), parse_due(&text(args, "due_at"))?, &text(args, "repeat")),
        "close_reminder" | "update_goal" | "forget" | "remove_rule" => int(args, "id").map(|_| ()).ok_or_else(|| "缺少編號 id".to_string()),
        "remember" | "add_rule" => {
            let t = text(args, "text");
            if t.is_empty() {
                return Err("缺少內容 text".into());
            }
            if t.chars().count() > MAX_MEMORY_CHARS {
                return Err(format!("太長了，一則最多 {MAX_MEMORY_CHARS} 字，請濃縮成一句話"));
            }
            Ok(())
        }
        "save_skill" => {
            if text(args, "name").is_empty() || text(args, "when").is_empty() || text(args, "steps").is_empty() {
                return Err("做法需要名稱 name、什麼時候用 when 和步驟 steps".into());
            }
            if text(args, "name").chars().count() > 40 || text(args, "when").chars().count() > 200 || text(args, "steps").chars().count() > MAX_SKILL_CHARS {
                return Err(format!("太長了：名稱最多 40 字、什麼時候用最多 200 字、步驟最多 {MAX_SKILL_CHARS} 字"));
            }
            Ok(())
        }
        "read_skill" if text(args, "name").is_empty() => Err("缺少做法的名稱 name".into()),
        "read_skill" => Ok(()),
        "web_search" if text(args, "query").is_empty() => Err("缺少要搜尋的字 query".into()),
        "web_search" => Ok(()),
        "hand_over" if text(args, "reason").is_empty() => Err("要說明請使用者做什麼 reason".into()),
        "hand_over" => Ok(()),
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
            let at = text(args, "run_at");
            if !at.is_empty() {
                parse_due(&at)?;
            }
            check_repeat(&text(args, "repeat"))
        }
        "save_note" => {
            if text(args, "title").is_empty() || text(args, "content").is_empty() {
                return Err("筆記需要 title 和 content".into());
            }
            Ok(())
        }
        "search_text" | "read_pdf" => {
            let path = text(args, "path");
            if !path.starts_with('/') {
                return Err("path 要是完整路徑，以 / 開頭".into());
            }
            if name == "search_text" && text(args, "query").is_empty() {
                return Err("缺少要找的字 query".into());
            }
            if name == "read_pdf" && !path.to_lowercase().ends_with(".pdf") {
                return Err("read_pdf 只能讀 .pdf 檔".into());
            }
            Ok(())
        }
        "calendar_events" => crate::google::date_range(&text(args, "from"), &text(args, "to"), Local::now().date_naive()).map(|_| ()),
        "add_event" => crate::google::NewEvent::parse(args).map(|_| ()),
        "mail_search" if text(args, "query").is_empty() => Err("缺少要找的條件 query，例如 in:inbox newer_than:7d".into()),
        "mail_search" => Ok(()),
        "mail_read" if text(args, "id").is_empty() || !text(args, "id").chars().all(|c| c.is_ascii_alphanumeric()) => {
            Err("id 要是 mail_search 回傳的信件編號".into())
        }
        "mail_read" => Ok(()),
        "read_more" if text(args, "id").is_empty() => Err("缺少 id，省略的地方有寫".into()),
        "read_more" => Ok(()),
        "search_history" if text(args, "query").is_empty() => Err("缺少要找的字 query".into()),
        "search_history" => Ok(()),
        "web_fetch" => url_host(&text(args, "url")).map(|_| ()).ok_or_else(|| "url 要是 http:// 或 https:// 開頭的完整網址".to_string()),
        other => Err(format!("沒有「{other}」這個工具")),
    }
}

/// 給使用者看的一句話說明。
pub fn summary(name: &str, args: &Value) -> String {
    if let Some(rest) = name.strip_prefix("mcp__") {
        let (server, tool) = rest.split_once("__").unwrap_or(("", rest));
        if server == "filesystem" {
            let paths: Vec<&str> = ["path", "source", "destination"]
                .iter()
                .filter_map(|k| args[*k].as_str())
                .chain(args["paths"].as_array().into_iter().flatten().filter_map(Value::as_str))
                .collect();
            return if paths.is_empty() { format!("MCP filesystem::{tool}") } else { format!("MCP filesystem::{tool}（{}）", paths.join("、")) };
        }
        // 完整參數在批准視窗裡看；這裡只留一行。
        let brief: String = args.to_string().chars().take(120).collect();
        return format!("MCP {server}::{tool}（{brief}）");
    }
    match name {
        "add_reminder" => {
            let when = parse_due(&text(args, "due_at")).map(db::fmt_time).unwrap_or_else(|_| text(args, "due_at"));
            let rep = repeat_label(&text(args, "repeat"));
            format!("提醒「{}」，時間 {}{}", text(args, "text"), when, if rep.is_empty() { String::new() } else { format!("，{rep}重複") })
        }
        "remember" => format!("{}：{}", if int(args, "id").is_some() { "改記憶" } else { "記住" }, text(args, "text")),
        "add_rule" => format!("{}：{}", if int(args, "id").is_some() { "改長期交代" } else { "長期留意" }, text(args, "text")),
        "remove_rule" => format!("刪掉長期交代 #{}", int(args, "id").unwrap_or(0)),
        "save_skill" => format!("把「{}」存進做法庫（有同名的會被換掉）", text(args, "name")),
        "read_skill" => format!("看做法「{}」", text(args, "name")),
        "web_search" => format!("上網搜尋「{}」", text(args, "query")),
        "hand_over" => format!("接手瀏覽器：{}", text(args, "reason")),
        "forget" => format!("忘掉記憶 #{}", int(args, "id").unwrap_or(0)),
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
        "start_task" => {
            let at = parse_due(&text(args, "run_at")).map(|t| format!("，{} 開始", db::fmt_time(t))).unwrap_or_default();
            let rep = repeat_label(&text(args, "repeat"));
            format!("背景任務「{}」{at}{}", text(args, "title"), if rep.is_empty() { String::new() } else { format!("，{rep}重複") })
        }
        "save_note" => format!("把「{}」存成筆記檔", text(args, "title")),
        "search_text" => format!("在 {} 找「{}」", text(args, "path"), text(args, "query")),
        "calendar_events" => {
            let (from, to, q) = (text(args, "from"), text(args, "to"), text(args, "query"));
            let range = match (from.is_empty(), to.is_empty()) {
                (true, true) => "（今天起 7 天）".to_string(),
                (_, true) => format!("（{from} 起 7 天）"),
                (true, _) => format!("（今天到 {to}）"),
                _ => format!("（{from} 到 {to}）"),
            };
            format!("看 Google 行事曆{range}{}", if q.is_empty() { String::new() } else { format!("，找「{q}」") })
        }
        "add_event" => match crate::google::NewEvent::parse(args) {
            Ok(ev) => {
                let place = if ev.location.is_empty() { String::new() } else { format!("，地點：{}", ev.location) };
                let cal = text(args, "calendar");
                format!("新增行事曆活動「{}」，{}{place}，日曆：{}", ev.title, ev.when(), if cal.is_empty() { "主要日曆" } else { &cal })
            }
            Err(_) => "新增行事曆活動".into(),
        },
        "mail_search" => format!("在學校信箱找「{}」", text(args, "query")),
        "mail_read" => "讀一封學校信箱的信".into(),
        "search_history" => format!("在以前的對話裡找「{}」", text(args, "query")),
        "read_more" => match text(args, "query") {
            q if q.is_empty() => "接著讀剛才省略的部分".into(),
            q => format!("在剛才的長內容裡找「{q}」"),
        },
        "read_pdf" => format!("讀 PDF {}", text(args, "path")),
        "web_fetch" => format!("抓網頁 {}", text(args, "url")),
        other => other.to_string(),
    }
}

/// 真的去做。回傳給模型看的結果文字。`mail` 是提出的對話或任務看過信件了沒有：它開的任務也要跟著標記。
pub fn execute(state: &AppState, name: &str, args: &Value, mail: bool) -> Result<String, String> {
    check(name, args)?;
    let now = db::now();
    match name {
        "add_reminder" => {
            let due = parse_due(&text(args, "due_at"))?;
            let repeat = text(args, "repeat");
            let id = add_reminder(state, &text(args, "text"), due, &repeat)?;
            let rep = repeat_label(&repeat);
            Ok(format!("已設定提醒 #{id}：{}，時間 {}{}", text(args, "text"), db::fmt_time(due), if rep.is_empty() { String::new() } else { format!("，之後{rep}重複") }))
        }
        "remember" => {
            let id = save_line(state, "memories", MAX_MEMORIES, args)?;
            Ok(format!("已記住 #{id}：{}", text(args, "text")))
        }
        "forget" => {
            let id = int(args, "id").unwrap_or(0);
            let n = state.db.exec("DELETE FROM memories WHERE id=?1", [id])?;
            state.notify(json!({"type": "memories"}));
            if n == 0 { Err(format!("找不到記憶 #{id}")) } else { Ok(format!("記憶 #{id} 已刪除")) }
        }
        "add_rule" => {
            let id = save_line(state, "rules", MAX_RULES, args)?;
            let when = match state.patrol_hours() {
                0 => "但定時巡視現在是關的，要使用者到「任務」頁打開".to_string(),
                h => format!("每 {h} 小時會看一次（白天），有事才通知"),
            };
            Ok(format!("已記下長期交代 #{id}：{}。{when}", text(args, "text")))
        }
        "remove_rule" => {
            let id = int(args, "id").unwrap_or(0);
            let n = state.db.exec("DELETE FROM rules WHERE id=?1", [id])?;
            state.notify(json!({"type": "rules"}));
            if n == 0 { Err(format!("找不到長期交代 #{id}")) } else { Ok(format!("長期交代 #{id} 已刪除")) }
        }
        "save_skill" => {
            let skill = text(args, "name");
            let exists = state.db.count("SELECT COUNT(*) FROM skills WHERE name=?1", [&skill])? > 0;
            if !exists && state.db.count("SELECT COUNT(*) FROM skills", [])? >= MAX_SKILLS {
                return Err(format!("做法庫已經有 {MAX_SKILLS} 個，滿了。請先請使用者刪掉不需要的。"));
            }
            state.db.exec(
                "INSERT INTO skills(name,when_to_use,steps,updated_at) VALUES(?1,?2,?3,?4)
                 ON CONFLICT(name) DO UPDATE SET when_to_use=excluded.when_to_use, steps=excluded.steps, updated_at=excluded.updated_at",
                params![skill, text(args, "when"), text(args, "steps"), now],
            )?;
            state.notify(json!({"type": "skills"}));
            Ok(format!("做法「{skill}」已{}", if exists { "更新" } else { "存進做法庫" }))
        }
        "read_skill" => {
            let skill = text(args, "name");
            let rows = state.db.rows("SELECT steps FROM skills WHERE name=?1", [&skill])?;
            let row = rows.first().ok_or_else(|| format!("做法庫裡沒有「{skill}」"))?;
            Ok(format!("做法「{skill}」：\n{}", row["steps"].as_str().unwrap_or("")))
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
            let repeat = text(args, "repeat");
            // 要重複就一定要有起點；沒指定時間的重複任務從現在開始算。
            let run_at = parse_due(&text(args, "run_at")).ok().or((!repeat.is_empty()).then_some(now));
            let id = state.db.insert(
                "INSERT INTO tasks(title,instructions,run_at,repeat,created_at,updated_at,mail) VALUES(?1,?2,?3,?4,?5,?5,?6)",
                params![text(args, "title"), text(args, "instructions"), run_at, repeat, now, mail],
            )?;
            state.notify(json!({"type": "tasks"}));
            let when = match run_at {
                Some(t) if t > now => format!("排在 {} 開始", db::fmt_time(t)),
                _ => "已排入背景執行".to_string(),
            };
            let rep = repeat_label(&repeat);
            Ok(format!("任務 #{id}「{}」{when}{}，完成後會通知使用者", text(args, "title"), if rep.is_empty() { String::new() } else { format!("，之後{rep}重複") }))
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

/// 檔案、網頁、MCP 工具輸出的上限（字元）。超過就省略中間：模型每多讀一萬字，使用者大約多等 7 秒，
/// 而且整段會留在對話裡。省略的部分模型可以用 `read_more` 拿。
const MAX_TOOL_OUTPUT: usize = 12_000;
/// 太長時留給結尾的字數。網頁的翻頁按鈕、命令的錯誤訊息都在最後面，只留開頭會看不到。
const TOOL_OUTPUT_TAIL: usize = 3_000;
const TOOL_OUTPUT_HEAD: usize = MAX_TOOL_OUTPUT - TOOL_OUTPUT_TAIL;
/// 最多留幾份全文。
/// ponytail: 只放記憶體，重啟或太舊就沒了，模型會被告知重新呼叫原本的工具；常常拿不到再改存資料庫。
const MAX_CUTS: usize = 30;
const CUT_ID: &str = "read_more 的 id：";

/// 一份被省略過的工具結果。`owner` 是哪個對話或任務的，別的拿不到：裡面可能有信。
pub struct Cut {
    owner: (&'static str, i64),
    id: String,
    text: String,
}

/// 太長就省略中間，全文留給同一個對話或任務用 `read_more` 拿。編號由內容算出來，同樣的內容編號一樣。
pub fn clip(state: &AppState, caller: Caller, s: String) -> String {
    let total = s.chars().count();
    if total <= MAX_TOOL_OUTPUT {
        return s;
    }
    let Some(owner) = caller.row() else { return shorten(&s, total, "") };
    let mut h = std::hash::DefaultHasher::new();
    std::hash::Hash::hash(&s, &mut h);
    let id = format!("{:x}", std::hash::Hasher::finish(&h));
    let out = shorten(&s, total, &format!("缺的部分用 read_more 拿，{CUT_ID}{id}"));
    let mut cuts = state.cut.lock().unwrap_or_else(|e| e.into_inner());
    cuts.retain(|c| (c.owner, &c.id) != (owner, &id));
    cuts.push_back(Cut { owner, id, text: s });
    if cuts.len() > MAX_CUTS {
        cuts.pop_front();
    }
    out
}

fn shorten(s: &str, total: usize, how: &str) -> String {
    let at = |n: usize| s.char_indices().nth(n).map_or(s.len(), |(i, _)| i);
    format!(
        "{}\n…（內容太長，中間省略 {} 字，全部共 {total} 字。{how}）…\n{}",
        &s[..at(TOOL_OUTPUT_HEAD)],
        total - MAX_TOOL_OUTPUT,
        &s[at(total - TOOL_OUTPUT_TAIL)..]
    )
}

fn full(state: &AppState, caller: Caller, id: &str) -> Option<String> {
    let owner = caller.row()?;
    state.cut.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|c| c.owner == owner && c.id == id).map(|c| c.text.clone())
}

/// `clip` 省略過的換回全文；沒省略過、或已經拿不到，就原樣還回來。
pub fn unclip(state: &AppState, caller: Caller, s: String) -> String {
    let id = s.rsplit_once(CUT_ID).and_then(|(_, rest)| rest.split_once('）')).map(|(id, _)| id.to_string());
    id.and_then(|id| full(state, caller, &id)).unwrap_or(s)
}

/// 全文的其中一段：有 `query` 就給出現那個字的前後文，沒有就從第 `from` 個字開始接著讀。
fn more(all: &str, from: usize, query: &str) -> String {
    const AROUND: usize = 300;
    const HITS: usize = 8;
    let all: Vec<char> = all.chars().collect();
    let total = all.len();
    let piece = |a: usize, b: usize| all[a..b].iter().collect::<String>();
    if query.is_empty() {
        let from = from.min(total);
        let to = (from + TOOL_OUTPUT_HEAD).min(total);
        let rest = if to < total { format!("\n（後面還有 {} 字，要接著讀 from 填 {to}）", total - to) } else { String::new() };
        return format!("第 {from} 到 {to} 字，全部共 {total} 字：\n{}{rest}", piece(from, to));
    }
    let low = |c: &char| c.to_lowercase().next().unwrap_or(*c);
    let (hay, need): (Vec<char>, Vec<char>) = (all.iter().map(low).collect(), query.chars().map(|c| low(&c)).collect());
    let (mut out, mut i) = (Vec::new(), from);
    while i + need.len() <= total && out.len() < HITS {
        if hay[i..].starts_with(&need) {
            let end = (i + need.len() + AROUND).min(total);
            out.push(format!("［第 {i} 字］…{}…", piece(i.saturating_sub(AROUND), end)));
            i = end;
        } else {
            i += 1;
        }
    }
    if out.is_empty() {
        return format!("這份內容裡沒有「{query}」。換個說法，或不填 query、用 from 接著讀。");
    }
    let rest = if out.len() == HITS { format!("\n（後面可能還有，要接著找 from 填 {i}）") } else { String::new() };
    format!("「{query}」出現的地方：\n{}{rest}", out.join("\n"))
}

/// 只查資料、不影響別的呼叫，可以跟其他查詢同時跑的工具。瀏覽器不算：它們共用同一個網頁，要照順序。
/// `search_history` 也不算：要找到了才知道裡面有沒有信，得先記下標記才輪到下一個。
pub fn is_lookup(name: &str) -> bool {
    matches!(name, "search_text" | "read_pdf" | "web_fetch" | "web_search" | "calendar_events" | "mail_search" | "mail_read" | "read_skill" | "read_more")
        || name.strip_prefix("mcp__filesystem__").is_some_and(|t| FS_READ_TOOLS.contains(&t))
}

pub fn reads_mail(name: &str) -> bool {
    matches!(name, "mail_search" | "mail_read")
}

/// 哪個對話或背景任務要用工具。
#[derive(Clone, Copy)]
pub enum Caller {
    Chat(i64),
    Task(i64),
    /// 每日摘要後的建議：沒有接下去的對話。
    Nobody,
}

impl Caller {
    fn row(self) -> Option<(&'static str, i64)> {
        match self {
            Caller::Chat(id) => Some(("conversations", id)),
            Caller::Task(id) => Some(("tasks", id)),
            Caller::Nobody => None,
        }
    }

    pub fn seen_mail(self, state: &AppState) -> bool {
        self.row().is_some_and(|(table, id)| state.seen_mail(table, id))
    }

    /// 接下來會看到信件的內容。記不下來就不能給它看。
    fn mark_mail(self, state: &AppState) -> Result<(), String> {
        self.row().map_or(Ok(()), |(table, id)| state.mark_mail(table, id))
    }
}

/// 執行工具；MCP 工具走非同步呼叫，內建工具走同步的 `execute`。
pub async fn execute_async(state: &AppState, name: &str, args: &Value, caller: Caller) -> Result<String, String> {
    if !name.starts_with("mcp__") && !matches!(name, "search_text" | "search_history" | "read_pdf" | "web_fetch" | "web_search" | "calendar_events" | "add_event" | "mail_search" | "mail_read" | "read_more" | "hand_over") {
        return execute(state, name, args, caller.seen_mail(state));
    }
    check(name, args)?;
    own_file(&state.cfg.data_dir, name, args)?;
    let res = match name {
        "search_text" => {
            // 走訪磁碟是同步的，丟到專門的執行緒，不卡住其他請求。
            let (root, query) = (text(args, "path"), text(args, "query"));
            let own = std::fs::canonicalize(&state.cfg.data_dir).unwrap_or_default();
            tokio::task::spawn_blocking(move || builtin::search_text(&root, &query, &own)).await.unwrap_or_else(|e| Err(format!("搜尋中斷：{e}")))
        }
        "search_history" => {
            let current = if let Caller::Chat(id) = caller { Some(id) } else { None };
            let (found, mail) = search_history(&state.db, &text(args, "query"), current)?;
            if mail {
                caller.mark_mail(state)?;
            }
            Ok(found)
        }
        "mail_search" | "mail_read" => {
            caller.mark_mail(state)?;
            if name == "mail_read" { state.uco.mail_read(&text(args, "id")).await } else { state.uco.mail_search(&text(args, "query")).await.map(|(t, _)| t) }
        }
        "add_event" => {
            let ev = crate::google::NewEvent::parse(args)?;
            let id = text(args, "calendar_id");
            if id.is_empty() {
                return Err("還沒確定要加到哪個日曆".into()); // 一定先經過 request_approval，那裡會填
            }
            state.google.add_event(&ev, &id).await.map(|_| format!("已加進行事曆：「{}」，{}，日曆：{}", ev.title, ev.when(), text(args, "calendar")))
        }
        "read_more" => match full(state, caller, &text(args, "id")) {
            Some(all) => {
                let query = text(args, "query");
                let start = if query.is_empty() { TOOL_OUTPUT_HEAD } else { 0 };
                Ok(more(&all, int(args, "from").and_then(|n| usize::try_from(n).ok()).unwrap_or(start), &query))
            }
            None => Err("這份內容已經不在了，請重新呼叫原本的工具。".into()),
        },
        "web_search" => match &state.cfg.search_url {
            Some(base) => builtin::web_search(base, &text(args, "query")).await,
            None => Err("沒有設定搜尋引擎（LINK_X_SEARCH_URL）".into()),
        },
        "calendar_events" => state.google.calendar_events(&text(args, "from"), &text(args, "to"), &text(args, "query")).await.map(|(t, _)| t),
        "read_pdf" => builtin::read_pdf(&text(args, "path"), int(args, "first_page"), int(args, "last_page")).await,
        "web_fetch" => builtin::web_fetch(&text(args, "url"), state.cfg.fetch_private).await,
        // 使用者按了「處理好了」才會走到這裡：直接把現在的網頁交給模型。
        "hand_over" => state.mcp.call("mcp__chrome__take_snapshot", &json!({})).await.map(|page| format!("使用者處理好了。現在的網頁：\n{}", crate::page::compact(page))),
        _ if name.starts_with("mcp__chrome__") => {
            // 交給使用者的時候就是他的：別的對話或巡視不能同時把網頁換掉。沒人理的 30 分鐘後不算。
            if state.db.count("SELECT COUNT(*) FROM approvals WHERE tool='hand_over' AND status='pending' AND created_at>?1", [db::now() - HAND_OVER_SECS as i64])? > 0 {
                return Err("瀏覽器現在交給使用者了，要等他處理好（「等你決定」裡有一筆接手瀏覽器）。".into());
            }
            state.mcp.call(name, args).await.map(|page| {
                let hint = looks_like_human_check(&page);
                let page = if args["verbose"] == true { page } else { crate::page::compact(page) };
                if hint { format!("{HUMAN_CHECK_HINT}\n\n{page}") } else { page }
            })
        }
        _ => state.mcp.call(name, args).await,
    };
    match res {
        Ok(s) => Ok(clip(state, caller, s)),
        Err(s) => Err(clip(state, caller, s)),
    }
}

/// 瀏覽器交給使用者之後，最多保留多久。
const HAND_OVER_SECS: u64 = 30 * 60;
const HUMAN_CHECK_HINT: &str = "（這頁可能在擋機器人。如果看不到要找的內容，不要自己點驗證或一直重試，用 hand_over 請使用者接手。）";

/// 網頁看起來是不是在要人證明自己是真人。只用來提醒模型，猜錯也沒關係。
/// ponytail: 比對幾個常見的句子，遇到漏掉的再加。
fn looks_like_human_check(page: &str) -> bool {
    let page = page.to_lowercase();
    ["not a robot", "are you a robot", "are human", "you're human", "unusual traffic", "just a moment...", "security verification", "hcaptcha", "solve the captcha", "enter the characters", "不是機器人", "是真人", "异常流量", "異常流量"]
        .iter()
        .any(|s| page.contains(s))
}

/// 對話裡的哪一個工具呼叫：決定後靠它把結果接回原對話。
pub struct ChatCall<'a> {
    pub conversation_id: i64,
    /// 提出這個呼叫的 assistant 訊息。
    pub message_id: i64,
    pub tool_call_id: &'a str,
}

/// 建立一筆等使用者決定的請求，回傳它的編號和給人看的說明。所有需要批准的動作都從這裡進來。
/// `call` 只有對話裡提出的請求才有；`task_id` 只有背景任務提出的才有。
pub async fn request_approval(state: &AppState, name: &str, args: &Value, origin: Origin, call: Option<ChatCall<'_>>, task_id: Option<i64>) -> Result<(i64, String), String> {
    check(name, args)?;
    own_file(&state.cfg.data_dir, name, args)?;
    let mut args = args.clone();
    let mut warning = String::new();
    if name == "add_event" {
        // 使用者看到的就是會執行的：先把日曆確定下來（名稱和編號都由這裡填，不用模型給的），順便查有沒有撞期。
        let (id, calendar) = state.google.writable_calendar(&text(&args, "calendar")).await?;
        warning = state.google.event_warning(&crate::google::NewEvent::parse(&args)?, &id).await;
        args["calendar"] = json!(calendar);
        args["calendar_id"] = json!(id);
    }
    let args = &args;
    let sum = summary(name, args);
    let conversation_id = call.as_ref().map(|c| c.conversation_id);
    let mail = conversation_id.map(Caller::Chat).or(task_id.map(Caller::Task)).unwrap_or(Caller::Nobody).seen_mail(state);
    let id = state.db.insert(
        "INSERT INTO approvals(tool,summary,args,origin,conversation_id,message_id,tool_call_id,task_id,created_at,mail,warning) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![name, sum, args.to_string(), origin.as_str(), conversation_id, call.as_ref().map(|c| c.message_id), call.as_ref().map(|c| c.tool_call_id), task_id, db::now(), mail, warning],
    )?;
    state.thread_event(conversation_id, json!({"type": "approval", "approval_id": id, "summary": sum, "origin": origin.as_str()}));
    state.notify(json!({"type": "approvals"}));
    if name == "hand_over" {
        let mcp = state.mcp.clone();
        tokio::spawn(async move { mcp.hold_browser(std::time::Duration::from_secs(HAND_OVER_SECS)).await });
    }
    Ok((id, sum))
}

/// 使用者按下「批准一次」「以後都允許」或「拒絕」。
/// `approve_always`：先真的執行，成功後才把這次涉及的範圍記進權限表。
/// 助理主動提出的建議、以及判斷不了範圍的呼叫不能記，選了也只算批准一次。
pub async fn decide(state: &AppState, id: i64, decision: &str) -> Result<Value, String> {
    // 先把這筆請求搶下來（pending → running）再執行：連按兩下或兩個分頁同時按，只有一個會做。
    if state.db.exec("UPDATE approvals SET status='running' WHERE id=?1 AND status='pending'", [id])? == 0 {
        return Err("這個請求已經處理過了".into());
    }
    let row = state
        .db
        .rows("SELECT tool,summary,args,origin,conversation_id,message_id,tool_call_id,task_id,mail FROM approvals WHERE id=?1", [id])?
        .into_iter()
        .next()
        .ok_or("找不到這個請求")?;
    let tool = row["tool"].as_str().unwrap_or("");
    let sum = row["summary"].as_str().unwrap_or("").to_string();
    let args: Value = serde_json::from_str(row["args"].as_str().unwrap_or("{}")).unwrap_or(Value::Null);

    let allow_always = decision == "approve_always";
    let guarded = row["mail"] != 0 && sends_out(tool, &args);
    let to_remember = if guarded { Vec::new() } else { grants(tool, &args) }; // 執行前先算好：執行會建出檔案和資料夾，要記的是使用者看到的那些
    let (status, mut result) = if decision == "reject" {
        ("rejected", String::new())
    } else {
        let caller = row["conversation_id"].as_i64().map(Caller::Chat).or(row["task_id"].as_i64().map(Caller::Task)).unwrap_or(Caller::Nobody);
        match execute_async(state, tool, &args, caller).await {
            Ok(r) => ("approved", r),
            Err(e) => ("failed", e),
        }
    };
    let mut remembered: Vec<String> = Vec::new();
    if allow_always && status == "approved" && row["origin"] != "brief" {
        for (kind, scope) in to_remember {
            if allow(state, kind, &scope).is_ok() {
                remembered.push(scope);
            }
        }
        if !remembered.is_empty() {
            result = format!("{result}\n（以後都允許：{}）", remembered.join("、"));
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
        "remembered": remembered,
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
        let never = |_: &str, _: &str| false;
        assert!(needs_approval_for("save_note", &json!({}), Origin::Chat, &never));
        assert!(!needs_approval_for("add_reminder", &json!({}), Origin::Chat, &never));
        assert!(needs_approval_for("add_reminder", &json!({}), Origin::Brief, &never));
        // 寫入工具永遠要問；只讀工具看同意清單。
        assert!(needs_approval_for("mcp__filesystem__write_file", &json!({"path": "/nx/user/x"}), Origin::Chat, &never));
        assert!(needs_approval_for("mcp__filesystem__list_directory", &json!({"path": "/nx/user/Documents"}), Origin::Chat, &never));
        let approved = |kind: &str, root: &str| kind == "fs_read" && root == "/nx/user/Documents";
        assert!(!needs_approval_for("mcp__filesystem__list_directory", &json!({"path": "/nx/user/Documents"}), Origin::Chat, &approved));
        // 允許讀取不等於允許寫入。
        assert!(needs_approval_for("mcp__filesystem__write_file", &json!({"path": "/nx/user/Documents/a.md"}), Origin::Chat, &approved));
        assert!(needs_approval_for("mcp__filesystem__list_directory", &json!({"path": "/nx/user/Downloads"}), Origin::Chat, &approved));
        // 多個路徑：每一個都要在清單裡，不能只看第一個。
        let two = |second: &str| json!({"paths": ["/nx/user/Documents/a.md", second]});
        assert!(!needs_approval_for("mcp__filesystem__read_multiple_files", &two("/nx/user/Documents/b.md"), Origin::Chat, &approved));
        assert!(needs_approval_for("mcp__filesystem__read_multiple_files", &two("/etc/shadow"), Origin::Chat, &approved));
        // 相對路徑指到哪裡由 server 決定，判斷不了就問。
        assert!(needs_approval_for("mcp__filesystem__list_directory", &json!({"path": "nx/user/Documents"}), Origin::Chat, &approved));
        // Brief 永遠要問，即使資料夾已同意。
        assert!(needs_approval_for("mcp__filesystem__list_directory", &json!({"path": "/nx/user/Documents"}), Origin::Brief, &approved));
        // 背景任務和對話用同一套規則。
        assert!(!needs_approval_for("mcp__filesystem__list_directory", &json!({"path": "/nx/user/Documents"}), Origin::Task, &approved));
        assert!(needs_approval_for("save_note", &json!({}), Origin::Task, &never));
    }

    #[test]
    fn every_outside_action_maps_to_a_permission() {
        let n = |name: &str, args: Value| need(name, &args);
        let scoped = |kind, scope: &str| Some(Need { kind, scopes: vec![scope.to_string()], remember: true });
        // 只動自己資料庫的不用問。
        assert_eq!(n("add_reminder", json!({})), None);
        assert_eq!(n("remember", json!({"text": "x"})), None);
        assert_eq!(n("search_history", json!({"query": "x"})), None);
        assert_eq!(n("add_rule", json!({"text": "x"})), None);
        assert_eq!(n("read_skill", json!({"name": "x"})), None);
        assert_eq!(n("web_search", json!({"query": "x"})), scoped("tool", "web_search"));
        assert!(n("save_skill", json!({"name": "x"})).is_some_and(|n| !n.remember)); // 每次都要看過
        assert!(n("hand_over", json!({"reason": "x"})).is_some_and(|n| !n.remember)); // 每次都要停下來等人
        assert!(looks_like_human_check("checkbox \"I'm not a robot\"") && !looks_like_human_check("Protected by reCAPTCHA"));
        assert_eq!(n("save_note", json!({})), scoped("tool", "save_note"));
        assert_eq!(n("search_text", json!({"path": "/nx/docs", "query": "x"})), scoped("fs_read", "/nx/docs"));
        assert_eq!(n("calendar_events", json!({})), scoped("google", "calendar"));
        assert_eq!(n("read_pdf", json!({"path": "/nx/docs/a.pdf"})), scoped("fs_read", "/nx/docs"));
        assert_eq!(n("web_fetch", json!({"url": "https://News.Example.com/a?b=1"})), scoped("web", "news.example.com"));
        assert_eq!(n("mcp__filesystem__write_file", json!({"path": "/nx/docs/a.md", "content": "x"})), scoped("fs_write", "/nx/docs"));
        assert_eq!(
            n("mcp__filesystem__move_file", json!({"source": "/nx/a/x", "destination": "/nx/b/x"})),
            Some(Need { kind: "fs_write", scopes: vec!["/nx/a".into(), "/nx/b".into()], remember: true })
        );
        assert_eq!(n("mcp__chrome__navigate_page", json!({"type": "url", "url": "https://Example.com/a"})), scoped("web", "example.com"));
        assert_eq!(n("mcp__chrome__navigate_page", json!({"type": "back"})), scoped("tool", "mcp__chrome__navigate_page"));
        assert!(!n("mcp__chrome__new_page", json!({"url": "file:///etc/passwd"})).unwrap().remember);
        assert_eq!(n("mcp__browser__click", json!({"selector": "#x"})), scoped("tool", "mcp__browser__click"));
        // 判斷不了範圍的：要問，而且不能記。
        for (name, args) in [
            ("search_text", json!({"path": "docs", "query": "x"})),
            ("web_fetch", json!({"url": "ftp://example.com"})),
            ("mcp__filesystem__mystery", json!({"path": "/nx/docs"})),
            ("mcp__filesystem__list_allowed_directories", json!({})),
        ] {
            assert!(need(name, &args).is_some_and(|n| !n.remember), "{name}");
            assert!(needs_approval_for(name, &args, Origin::Chat, &|_, _| true), "{name}");
        }
    }

    #[test]
    fn browser_tools_need_the_folder_too_when_they_touch_files() {
        let page_only = |kind: &str, _: &str| kind == "tool";
        let with = |k: &'static str, dir: &'static str| move |kind: &str, scope: &str| kind == "tool" || (kind == k && scope == dir);
        let ask = |tool: &str, args: Value, ok: &dyn Fn(&str, &str) -> bool| needs_approval_for(&format!("mcp__chrome__{tool}"), &args, Origin::Chat, ok);
        // 只讀網頁：照舊，工具允許過就不用問。
        assert!(!ask("take_snapshot", json!({}), &page_only) && !ask("take_snapshot", json!({"filePath": ""}), &page_only));
        // 存成檔案：還要那個資料夾的寫入權限，能讀不算。
        for (tool, args) in [
            ("take_snapshot", json!({"filePath": "/nx/out/a.txt"})),
            ("take_screenshot", json!({"filePath": "/nx/other/../out/a.png"})),
            ("screencast_start", json!({"filePath": "/nx/out/a.mp4"})),
            ("lighthouse_audit", json!({"outputDirPath": "/nx/out"})),
        ] {
            assert!(ask(tool, args.clone(), &page_only) && ask(tool, args.clone(), &with("fs_read", "/nx/out")), "{tool}");
            assert!(!ask(tool, args.clone(), &with("fs_write", "/nx/out")), "{tool}");
            // 反過來，只有資料夾、沒有工具的允許也要問。
            assert!(ask(tool, args, &|kind, _| kind == "fs_write"), "{tool}");
        }
        // 上傳：要能讀那些檔案所在的每一個資料夾。
        let up = json!({"uid": "1", "filePaths": ["/nx/in/a", "/nx/secret/b"]});
        assert!(ask("upload_file", up.clone(), &with("fs_read", "/nx/in")) && !ask("upload_file", up, &|_, _| true));
        // 判斷不了是哪裡：每次都問，也不能記。
        for (tool, args) in [
            ("take_snapshot", json!({"filePath": "a.txt"})),
            ("take_snapshot", json!({"filePath": "~/a.txt"})),
            ("take_snapshot", json!({"filePath": ["/nx/out/a"]})),
            ("upload_file", json!({"filePaths": ["/nx/in/a", "b"]})),
            ("upload_file", json!({"filePaths": "/nx/in/a"})),
        ] {
            assert!(ask(tool, args.clone(), &|_, _| true) && grants(&format!("mcp__chrome__{tool}"), &args).is_empty(), "{tool} {args}");
        }
        assert_eq!(
            grants("mcp__chrome__take_snapshot", &json!({"filePath": "/nx/out/a.txt"})),
            vec![("tool", "mcp__chrome__take_snapshot".to_string()), ("fs_write", "/nx/out".to_string())]
        );
    }

    #[cfg(unix)]
    #[test]
    fn tools_cannot_touch_link_x_own_files() {
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("link_x_own_test_{}", std::process::id()));
        let own = base.join("data");
        std::fs::create_dir_all(own.join("notes")).unwrap();
        std::fs::write(own.join("google_token.json"), "x").unwrap();
        std::os::unix::fs::symlink(own.join("google_token.json"), base.join("link.json")).unwrap();
        let p = |s: &str| base.join(s).to_string_lossy().into_owned();
        let ok = |name: &str, args: Value| own_file(&own, name, &args).is_ok();
        assert!(!ok("mcp__filesystem__read_file", json!({"path": p("data/google_token.json")})));
        assert!(!ok("mcp__filesystem__read_file", json!({"path": p("data/notes/../google_token.json")})));
        assert!(!ok("mcp__filesystem__read_file", json!({"path": p("link.json")}))); // 從外面的連結繞進來
        assert!(!ok("mcp__other__open", json!({"uri": format!("file://{}", p("data/google_token.json"))})));
        assert!(ok("mcp__other__say", json!({"text": "一般的文字，不是路徑"})));
        assert!(!ok("mcp__other__cat", json!({"files": [p("x"), p("data/google_token.json")]})));
        assert!(!ok("mcp__filesystem__write_file", json!({"path": p("data/mcp.json"), "content": "{}"}))); // 還不存在的也不行
        assert!(!ok("mcp__filesystem__move_file", json!({"source": p("data"), "destination": p("y")})));
        assert!(ok("mcp__filesystem__read_file", json!({"path": p("data/notes/a.md")})));
        assert!(ok("mcp__filesystem__list_directory", json!({"path": p("data/notes")})));
        assert!(ok("mcp__filesystem__read_file", json!({"path": p("else.md")})));
        std::fs::remove_dir_all(base).ok();
    }

    #[test]
    fn rules_cover_children_but_not_siblings() {
        // 資料夾：本身和底下的都算，名字只是開頭一樣的不算。
        assert!(rule_matches("fs_read", "/a/docs", "fs_read", "/a/docs"));
        assert!(rule_matches("fs_read", "/a/docs/sub", "fs_read", "/a/docs"));
        assert!(!rule_matches("fs_read", "/a/docs2", "fs_read", "/a/docs"));
        assert!(rule_matches("fs_read", "/anything", "fs_read", "/"));
        // 能寫就能讀，反過來不行。
        assert!(rule_matches("fs_read", "/a/docs", "fs_write", "/a"));
        assert!(!rule_matches("fs_write", "/a/docs", "fs_read", "/a"));
        // 網站：本身和子網域算，只是結尾一樣的別的網域不算。
        assert!(rule_matches("web", "example.com", "web", "example.com"));
        assert!(rule_matches("web", "docs.example.com", "web", "example.com"));
        assert!(!rule_matches("web", "evilexample.com", "web", "example.com"));
        assert!(!rule_matches("web", "example.com.evil.net", "web", "example.com"));
        assert!(rule_matches("web", "whatever.org", "web", "*"));
        // 工具：名稱要一模一樣，而且不同種類的規則互不相通。
        assert!(rule_matches("tool", "save_note", "tool", "save_note"));
        assert!(!rule_matches("tool", "mcp__a__b", "tool", "mcp__a__bc"));
        assert!(!rule_matches("tool", "/", "fs_read", "/"));
        assert!(!rule_matches("web", "example.com", "tool", "example.com"));
    }

    #[cfg(unix)]
    #[test]
    fn new_file_under_a_link_counts_as_the_folder_the_link_points_to() {
        // 要新建的檔案還不存在，路徑解不開；不能因此把「連結/新檔案」當成在已允許的資料夾裡。
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("link_x_newfile_test_{}", std::process::id()));
        let (inside, outside) = (base.join("inside"), base.join("outside"));
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, inside.join("link")).unwrap();
        let new_file = inside.join("link/new.md").to_string_lossy().into_owned();
        let n = need("mcp__filesystem__write_file", &json!({"path": new_file, "content": "x"})).unwrap();
        assert_eq!(n.scopes, vec![outside.to_string_lossy().into_owned()]);
        std::fs::remove_dir_all(base).ok();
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

    #[cfg(unix)]
    #[test]
    fn tree_tools_ask_when_a_link_inside_leaves_the_approved_folder() {
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("link_x_tree_test_{}", std::process::id()));
        let (inside, outside) = (base.join("inside"), base.join("outside"));
        std::fs::create_dir_all(inside.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("f.txt"), "x").unwrap();
        let (inside_s, outside_s) = (inside.to_string_lossy().into_owned(), outside.to_string_lossy().into_owned());
        let only_inside = |_: &str, root: &str| root == inside_s || root.starts_with(&format!("{inside_s}/"));
        let both = |kind: &str, root: &str| only_inside(kind, root) || root == outside_s;
        let tree = |ok: &dyn Fn(&str, &str) -> bool| needs_approval_for("mcp__filesystem__directory_tree", &json!({"path": inside_s}), Origin::Chat, ok);

        // 指到檔案的連結不算，指到資料夾的才算。
        std::os::unix::fs::symlink(outside.join("f.txt"), inside.join("sub/file_link")).unwrap();
        assert!(!tree(&only_inside));
        std::os::unix::fs::symlink(&outside, inside.join("sub/dir_link")).unwrap();
        assert!(tree(&only_inside));
        assert!(!tree(&both));
        // 不往下走的工具不受影響。
        assert!(!needs_approval_for("mcp__filesystem__list_directory", &json!({"path": inside_s}), Origin::Chat, &only_inside));
        std::fs::remove_dir_all(base).ok();
    }

    #[test]
    fn repeats_advance_past_now() {
        let at = |s: &str| parse_due(s).unwrap();
        let mon = at("2030-01-07 09:00"); // 週一
        assert_eq!(next_occurrence(mon, "daily", mon), Some(at("2030-01-08 09:00")));
        assert_eq!(next_occurrence(mon, "weekly", mon), Some(at("2030-01-14 09:00")));
        assert_eq!(next_occurrence(mon, "monthly", mon), Some(at("2030-02-07 09:00")));
        // 週五的下一個工作日是週一。
        assert_eq!(next_occurrence(at("2030-01-11 09:00"), "weekdays", at("2030-01-11 09:00")), Some(at("2030-01-14 09:00")));
        // 關機三天後才開：只排下一次，不補中間的。
        assert_eq!(next_occurrence(mon, "daily", at("2030-01-10 12:00")), Some(at("2030-01-11 09:00")));
        assert_eq!(next_occurrence(mon, "", mon), None);
        assert!(check("add_reminder", &json!({"text": "x", "due_at": "2030-01-07 09:00", "repeat": "hourly"})).is_err());
        assert!(check("add_reminder", &json!({"text": "x", "due_at": "2030-01-07 09:00", "repeat": "daily"})).is_ok());
    }

    #[test]
    fn history_search_finds_short_chinese_words_and_ranks_by_matches() {
        let dir = std::env::temp_dir().join(format!("link_x_history_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = db::Db::open(&dir.join("t.db")).unwrap();
        db.exec("INSERT INTO conversations(id,title,created_at,updated_at) VALUES(2,'看診',0,0)", []).unwrap();
        let add = |conv: i64, role: &str, text: &str| {
            db.insert("INSERT INTO messages(role,content,conversation_id,created_at) VALUES(?1,?2,?3,0)", params![role, text, conv]).unwrap();
        };
        add(2, "user", "跟牙醫約診在下週三");
        add(1, "user", "牙醫很貴");
        add(1, "tool", "牙醫 約診 檔案內容");
        add(1, "user", "100% 確定 Rust");
        let hit = search_history(&db, "牙醫 約診", None).unwrap().0;
        let lines: Vec<&str> = hit.lines().skip(1).collect();
        assert_eq!(lines.len(), 2, "{hit}"); // 工具結果不算
        assert!(lines[0].contains("「看診」") && lines[0].contains("下週三"), "{hit}"); // 兩個字都中的在前
        assert!(search_history(&db, "rust", None).unwrap().0.contains("Rust")); // 不分大小寫
        assert!(search_history(&db, "50%", None).unwrap().0.contains("沒有提到")); // % 不是萬用字元
        for _ in 0..5 {
            add(1, "user", "牙醫");
        }
        assert_eq!(search_history(&db, "牙醫", None).unwrap().0.lines().skip(1).filter(|l| l.contains("「對話」")).count(), HISTORY_HITS_PER_CONV);
        // 正在問的對話：看得到的部分不算，已經濃縮進摘要的才找。
        assert!(!search_history(&db, "約診", Some(2)).unwrap().0.contains("「看診」"));
        db.exec("UPDATE conversations SET summary_upto=(SELECT MAX(id) FROM messages WHERE conversation_id=2) WHERE id=2", []).unwrap();
        assert!(search_history(&db, "約診", Some(2)).unwrap().0.contains("「看診」"));
        drop(db);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn excerpts_keep_the_text_around_the_word() {
        let long = format!("{}牙醫{}", "前".repeat(300), "後".repeat(300));
        let e = excerpt(&long, &["牙醫".into()]);
        assert!(e.starts_with('…') && e.ends_with('…') && e.contains("前牙醫後") && e.chars().count() <= 2 * HISTORY_AROUND + 2);
        assert_eq!(excerpt("短\n句", &["沒有".into()]), "短 句");
    }

    #[test]
    fn long_output_keeps_both_ends_and_the_middle_can_be_read() {
        let all = format!("頭{}牙醫在三樓{}尾", "字".repeat(10_000), "字".repeat(9_000));
        let total = all.chars().count();
        let short = shorten(&all, total, "");
        assert!(short.starts_with('頭') && short.ends_with('尾') && !short.contains("牙醫"));
        assert!(short.contains(&format!("省略 {} 字，全部共 {total} 字", total - MAX_TOOL_OUTPUT)));
        let next = more(&all, TOOL_OUTPUT_HEAD, "");
        assert!(next.contains("牙醫在三樓") && next.contains("from 填 18000"));
        assert!(more(&all, 18_000, "").ends_with('尾') && more(&all, 999_999, "").contains("全部共"));
        let hit = more(&all, 0, "牙醫");
        assert!(hit.contains("［第 10001 字］") && hit.chars().count() < 800);
        assert!(more(&all, 0, "沒有的字").contains("沒有「沒有的字」"));
        assert!(more("ABC", 0, "b").contains("ABC")); // 不分大小寫
    }

    #[test]
    fn only_independent_reads_run_together() {
        for name in ["web_search", "web_fetch", "mail_read", "mcp__filesystem__read_text_file"] {
            assert!(is_lookup(name), "{name}");
        }
        for name in ["search_history", "add_reminder", "start_task", "add_event", "hand_over", "mcp__chrome__take_snapshot", "mcp__filesystem__write_file", "mcp__other__get"] {
            assert!(!is_lookup(name), "{name}");
        }
    }

    #[test]
    fn after_reading_mail_only_local_lookups_skip_the_question() {
        for name in ["add_reminder", "remember", "start_task", "save_note", "web_search", "add_event", "forget", "mcp__filesystem__write_file", "mcp__chrome__fill", "mcp__chrome__click", "mcp__other__send", "還沒有的工具"] {
            assert!(sends_out(name, &json!({})), "{name}");
        }
        for name in ["mail_read", "calendar_events", "search_history", "mcp__filesystem__read_text_file", "mcp__chrome__take_snapshot"] {
            assert!(!sends_out(name, &json!({})), "{name}");
        }
        assert!(sends_out("mcp__chrome__take_snapshot", &json!({"filePath": "/tmp/x"})));
        assert!(!sends_out("mcp__chrome__navigate_page", &json!({"url": "https://example.com"}))); // 照網站的權限
    }
}
