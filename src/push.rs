//! 手機通知：送到 ntfy，網頁關著也收得到。使用者在設定裡開啟才會送。
//!
//! 預設只說「你有一個提醒」這類的話；使用者打開「顯示內容」才送標題（提醒的內容、任務名稱）。
//! 內文一律不送，等批准的一律只說有事，從信裡看來的也不送標題。
//! 主題名稱是隨機產生的，知道它的人就看得到通知，所以把它當密碼看待。

use std::time::Duration;

use serde_json::json;

use crate::AppState;

/// 目前的主題；沒開啟就是 `None`。
pub fn topic(state: &AppState) -> Option<String> {
    state.db.kv_get("ntfy_topic").filter(|t| !t.is_empty())
}

/// 通知要不要帶提醒的內容和任務名稱。沒設定過就是不帶。
pub fn details(state: &AppState) -> bool {
    state.db.kv_get("push_details").as_deref() == Some("1")
}

/// 動態裡多了一筆，通知手機。來自信件的（`mail`）不管怎麼設定都不帶標題：通知伺服器是別人的。
pub fn feed(state: &AppState, kind: &str, title: &str, mail: bool) {
    queue(state, if details(state) && !mail { title } else { plain(kind) });
}

/// 不帶內容的說法。不認得的種類也不透露標題。
fn plain(kind: &str) -> &'static str {
    match kind {
        "reminder" => "你有一個提醒",
        "brief" => "今天的摘要好了",
        "task" => "有一個背景任務結束了",
        "patrol" => "巡視有發現",
        _ => "有新的動態，打開來看看",
    }
}

/// 送一則，等到有結果才回來。給「傳一則測試」用。
pub async fn send(state: &AppState, message: &str) -> Result<(), String> {
    let topic = topic(state).ok_or("手機通知還沒開啟")?;
    post(&state.cfg.ntfy_url, &topic, &state.cfg.app_name, message).await
}

/// 在背景送，不讓呼叫的人等。網路剛好斷掉就再試兩次，還是不行就記下來。
/// ponytail: 等待中的通知只在記憶體裡，剛好那時重啟就沒了；要保證送到再存進資料庫。
pub fn queue(state: &AppState, message: &str) {
    let Some(topic) = topic(state) else { return };
    let (url, app, message) = (state.cfg.ntfy_url.clone(), state.cfg.app_name.clone(), message.to_string());
    tokio::spawn(async move {
        let mut last = String::new();
        for wait in [0, 10, 60] {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            match post(&url, &topic, &app, &message).await {
                Ok(()) => return,
                Err(e) => last = e,
            }
        }
        eprintln!("手機通知沒有送出：{last}");
    });
}

/// 有事等使用者決定，放了一陣子還沒人理，就通知一次。排程每次都會呼叫。
/// 先等一下是因為人在畫面前的話馬上就會按掉，不用吵手機。
pub fn waiting_approvals(state: &AppState) {
    if topic(state).is_none() {
        return;
    }
    let told: i64 = state.db.kv_get("push_approval").and_then(|s| s.parse().ok()).unwrap_or(0);
    let rows = state
        .db
        .rows(
            "SELECT id,tool FROM approvals WHERE status='pending' AND id>?1 AND created_at<=?2 ORDER BY id DESC",
            [told, crate::db::now() - state.cfg.push_wait_secs],
        )
        .unwrap_or_default();
    let Some(newest) = rows.first() else { return };
    // 先記下通知到哪一筆，存不起來就不送，免得每 5 秒吵一次。
    if state.db.kv_set("push_approval", &newest["id"].to_string()).is_err() {
        return;
    }
    queue(state, if rows.iter().any(|r| r["tool"] == "hand_over") { "需要你到電腦上接手瀏覽器" } else { "有事等你決定，打開來看看" });
}

async fn post(url: &str, topic: &str, title: &str, message: &str) -> Result<(), String> {
    // ntfy 超過 4096 位元組會改成附件，手機上看不到內容。
    let message: String = message.chars().take(300).collect();
    let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).build().map_err(|e| e.to_string())?;
    // 主題放在內容裡不放在網址：網址會被沿路的記錄檔記下來。without_url 也是同樣的理由。
    let r = client
        .post(url)
        .json(&json!({"topic": topic, "title": title, "message": message}))
        .send()
        .await
        .map_err(|e| format!("連不到通知伺服器：{}", e.without_url()))?;
    if r.status().is_success() { Ok(()) } else { Err(format!("通知伺服器回應 {}", r.status().as_u16())) }
}
