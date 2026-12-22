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
            "remember",
            "記住一件關於使用者、以後每個對話都用得到的事（偏好、習慣、固定行程、稱呼）。只記使用者自己說的。",
            json!({ "text": {"type": "string", "description": "要記住的事，一句話"} }),
            &["text"],
        ),
        spec(
            "forget",
            "刪掉一則記住的事（使用者說不用記了，或內容已經不對）。",
            json!({ "id": {"type": "integer", "description": "記憶的編號"} }),
            &["id"],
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

/// 背景任務能用的工具：查資料的、存筆記的，加上 MCP 工具。
/// 不給提醒、目標、再開任務這些：任務是無人看著在跑的，不讓它自己改使用者的安排。
pub fn task_specs(state: &AppState) -> Value {
    let Value::Array(mut picked) = specs(state, &["search_text", "read_pdf", "web_fetch", "save_note"]) else { unreachable!() };
    picked.extend(state.mcp.specs());
    Value::Array(picked)
}

// ───────────────────────── 權限 ─────────────────────────
//
// 每個會動到資料庫以外的工具呼叫，都對應到「一種權限 + 一個或多個範圍」：
//   fs_read  讀取資料夾    範圍是資料夾
//   fs_write 寫入資料夾    範圍是資料夾
//   web      連到網站      範圍是主機名稱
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
        "save_note" => return scoped("tool", vec![name.to_string()]),
        "search_text" => return scoped("fs_read", paths(&["path"], resolve_path)),
        "read_pdf" => return scoped("fs_read", paths(&["path"], fs_root)),
        "web_fetch" => return scoped("web", url_host(&text(args, "url")).into_iter().collect()),
        _ => {}
    }
    let rest = name.strip_prefix("mcp__")?;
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

/// 要不要先問使用者。助理自己主動提出的動作（每日摘要後的建議）永遠先問，權限表蓋不過它。
pub fn needs_approval(state: &AppState, name: &str, args: &Value, origin: Origin) -> bool {
    needs_approval_for(name, args, origin, &|kind, scope| is_allowed(&state.db, kind, scope))
}

fn needs_approval_for(name: &str, args: &Value, origin: Origin, allowed: &dyn Fn(&str, &str) -> bool) -> bool {
    origin == Origin::Brief || need(name, args).is_some_and(|n| !covered(name, &n, allowed))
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
pub fn approval_info(tool: &str, args: &Value, origin: &str) -> Value {
    let n = need(tool, args).filter(|n| n.remember && origin != "brief");
    let label = n.as_ref().map(|n| match n.kind {
        "fs_read" => "以後都允許讀取這個資料夾",
        "fs_write" => "以後都允許寫入這個資料夾",
        "web" => "以後都允許這個網站",
        _ => "以後都允許這個動作",
    });
    let overwrite = tool.ends_with("__write_file") && args["path"].as_str().is_some_and(|p| std::path::Path::new(p).exists());
    json!({
        "remember_label": label,
        "remember_kind": n.as_ref().map(|n| n.kind),
        "remember_scopes": n.map(|n| n.scopes).unwrap_or_default(),
        "warning": overwrite.then_some("這個檔案已經存在，批准後會被整個蓋掉。"),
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
        "tool" if scope == "save_note" || scope.starts_with("mcp__") => scope.to_string(),
        "tool" => return Err("只有存筆記檔（save_note）和 MCP 工具可以設成不用問".into()),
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

/// 執行前先檢查參數；送批准前也會檢查，避免把不能執行的請求丟給使用者。
pub fn check(name: &str, args: &Value) -> Result<(), String> {
    if name.starts_with("mcp__") {
        return Ok(()); // 參數交給 MCP server 驗證。
    }
    match name {
        "add_reminder" => check_reminder(&text(args, "text"), parse_due(&text(args, "due_at"))?, &text(args, "repeat")),
        "close_reminder" | "update_goal" | "forget" => int(args, "id").map(|_| ()).ok_or_else(|| "缺少編號 id".to_string()),
        "remember" => {
            let t = text(args, "text");
            if t.is_empty() {
                return Err("缺少要記住的內容 text".into());
            }
            if t.chars().count() > MAX_MEMORY_CHARS {
                return Err(format!("太長了，一則最多 {MAX_MEMORY_CHARS} 字，請濃縮成一句話"));
            }
            Ok(())
        }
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
        "remember" => format!("記住：{}", text(args, "text")),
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
        "read_pdf" => format!("讀 PDF {}", text(args, "path")),
        "web_fetch" => format!("抓網頁 {}", text(args, "url")),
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
            let repeat = text(args, "repeat");
            let id = add_reminder(state, &text(args, "text"), due, &repeat)?;
            let rep = repeat_label(&repeat);
            Ok(format!("已設定提醒 #{id}：{}，時間 {}{}", text(args, "text"), db::fmt_time(due), if rep.is_empty() { String::new() } else { format!("，之後{rep}重複") }))
        }
        "remember" => {
            if state.db.count("SELECT COUNT(*) FROM memories", [])? >= MAX_MEMORIES {
                return Err(format!("記憶已經有 {MAX_MEMORIES} 則，滿了。請先請使用者刪掉不需要的。"));
            }
            let id = state.db.insert("INSERT INTO memories(text,created_at) VALUES(?1,?2)", params![text(args, "text"), now])?;
            state.notify(json!({"type": "memories"}));
            Ok(format!("已記住 #{id}：{}", text(args, "text")))
        }
        "forget" => {
            let id = int(args, "id").unwrap_or(0);
            let n = state.db.exec("DELETE FROM memories WHERE id=?1", [id])?;
            state.notify(json!({"type": "memories"}));
            if n == 0 { Err(format!("找不到記憶 #{id}")) } else { Ok(format!("記憶 #{id} 已刪除")) }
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
                "INSERT INTO tasks(title,instructions,run_at,repeat,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?5)",
                params![text(args, "title"), text(args, "instructions"), run_at, repeat, now],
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

/// 檔案、網頁、MCP 工具輸出的上限（字元）。超過就截斷，免得一個大檔案塞滿模型的上下文和資料庫。
const MAX_TOOL_OUTPUT: usize = 20_000;

fn clip(s: String) -> String {
    match s.char_indices().nth(MAX_TOOL_OUTPUT) {
        Some((cut, _)) => format!("{}\n…（內容太長，只保留前 {MAX_TOOL_OUTPUT} 字，全部共 {} 字）", &s[..cut], s.chars().count()),
        None => s,
    }
}

/// 執行工具；MCP 工具走非同步呼叫，內建工具走同步的 `execute`。
pub async fn execute_async(state: &AppState, name: &str, args: &Value) -> Result<String, String> {
    if !name.starts_with("mcp__") && !matches!(name, "search_text" | "read_pdf" | "web_fetch") {
        return execute(state, name, args);
    }
    check(name, args)?;
    let res = match name {
        "search_text" => {
            // 走訪磁碟是同步的，丟到專門的執行緒，不卡住其他請求。
            let (root, query) = (text(args, "path"), text(args, "query"));
            tokio::task::spawn_blocking(move || builtin::search_text(&root, &query)).await.unwrap_or_else(|e| Err(format!("搜尋中斷：{e}")))
        }
        "read_pdf" => builtin::read_pdf(&text(args, "path"), int(args, "first_page"), int(args, "last_page")).await,
        "web_fetch" => builtin::web_fetch(&text(args, "url"), state.cfg.fetch_private).await,
        _ => state.mcp.call(name, args).await,
    };
    res.map(clip).map_err(clip)
}

/// 對話裡的哪一個工具呼叫：決定後靠它把結果接回原對話。
pub struct ChatCall<'a> {
    pub conversation_id: i64,
    /// 提出這個呼叫的 assistant 訊息。
    pub message_id: i64,
    pub tool_call_id: &'a str,
}

/// 建立一筆等使用者決定的請求，回傳它的編號。所有需要批准的動作都從這裡進來。
/// `call` 只有對話裡提出的請求才有；`task_id` 只有背景任務提出的才有。
pub fn request_approval(state: &AppState, name: &str, args: &Value, origin: Origin, call: Option<ChatCall>, task_id: Option<i64>) -> Result<i64, String> {
    check(name, args)?;
    let sum = summary(name, args);
    let conversation_id = call.as_ref().map(|c| c.conversation_id);
    let id = state.db.insert(
        "INSERT INTO approvals(tool,summary,args,origin,conversation_id,message_id,tool_call_id,task_id,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![name, sum, args.to_string(), origin.as_str(), conversation_id, call.as_ref().map(|c| c.message_id), call.as_ref().map(|c| c.tool_call_id), task_id, db::now()],
    )?;
    state.thread_event(conversation_id, json!({"type": "approval", "approval_id": id, "summary": sum, "origin": origin.as_str()}));
    state.notify(json!({"type": "approvals"}));
    Ok(id)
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
    let mut remembered: Vec<String> = Vec::new();
    if allow_always && status == "approved" && row["origin"] != "brief"
        && let Some(n) = need(tool, &args).filter(|n| n.remember)
    {
        for scope in &n.scopes {
            if allow(state, n.kind, scope).is_ok() {
                remembered.push(scope.clone());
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
        assert_eq!(n("save_note", json!({})), scoped("tool", "save_note"));
        assert_eq!(n("search_text", json!({"path": "/nx/docs", "query": "x"})), scoped("fs_read", "/nx/docs"));
        assert_eq!(n("read_pdf", json!({"path": "/nx/docs/a.pdf"})), scoped("fs_read", "/nx/docs"));
        assert_eq!(n("web_fetch", json!({"url": "https://News.Example.com/a?b=1"})), scoped("web", "news.example.com"));
        assert_eq!(n("mcp__filesystem__write_file", json!({"path": "/nx/docs/a.md", "content": "x"})), scoped("fs_write", "/nx/docs"));
        assert_eq!(
            n("mcp__filesystem__move_file", json!({"source": "/nx/a/x", "destination": "/nx/b/x"})),
            Some(Need { kind: "fs_write", scopes: vec!["/nx/a".into(), "/nx/b".into()], remember: true })
        );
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
    fn clips_long_tool_output() {
        assert_eq!(clip("短的".into()), "短的");
        let long = clip("字".repeat(MAX_TOOL_OUTPUT + 5));
        assert!(long.starts_with(&"字".repeat(MAX_TOOL_OUTPUT)) && !long.starts_with(&"字".repeat(MAX_TOOL_OUTPUT + 1)));
        assert!(long.contains(&format!("共 {} 字", MAX_TOOL_OUTPUT + 5)));
    }
}
