//! 把瀏覽器工具的網頁快照整理得短一點再給模型：內容和能點的東西都留著，只拿掉重複和用不到的標記。
//! 快照一行一個元素（`uid=1_2 link "名稱" url="…"`，縮排是層級）。課表那種頁面有八成是選項、uid 和重複的網址。

const HEADER: &str = "## Latest page snapshot\n";
/// 告訴模型哪些東西被整理過。`verbose` 的快照不整理，需要時可以自己要。
const NOTE: &str = "（整理過：純文字不標 uid，同一層的用「 | 」隔開；下拉選單的選項列在一起，用 fill 填選項的文字來選；\
                    網站內的網址省略開頭。純文字也要點的話，用 take_snapshot 加 verbose:true 看原樣。）\n";

/// 整理工具輸出裡的快照；沒有快照就原樣回傳。
pub fn compact(out: String) -> String {
    let Some(at) = out.find(HEADER) else { return out };
    let (before, tree) = (&out[..at], &out[at + HEADER.len()..]);
    let mut c = Compact::default();
    // 名稱裡可能有換行，所以不是 uid= 開頭的行都接在上一個元素後面。
    let mut node = String::new();
    for line in tree.lines() {
        if line.trim_start().starts_with("uid=") && !node.is_empty() {
            c.add(&node);
            node.clear();
        } else if !node.is_empty() {
            node.push('\n');
        }
        node.push_str(line);
    }
    c.add(&node);
    c.flush();
    format!("{before}{HEADER}{NOTE}{}", c.out)
}

#[derive(Default)]
struct Compact {
    out: String,
    /// 網站的開頭，例如 `https://example.com`；自己網站的網址省略它。
    origin: String,
    /// 這一頁的網址，不含 `#` 後面；指到同一頁的連結只留 `#…`。
    page: String,
    /// 目前這個元素的上層：縮排、名稱、是不是原生的下拉選單。
    parents: Vec<(usize, String, bool)>,
    /// 還沒寫出去的一串純文字或選項，和它們的縮排。
    run: Vec<String>,
    run_indent: usize,
    run_options: bool,
    /// 剛遇到換行：下一段文字和前一段是同一格，用「 / 」接。
    line_break: bool,
}

impl Compact {
    fn add(&mut self, node: &str) {
        let body = node.trim_start();
        let indent = node.len() - body.len();
        let Some((_, rest)) = body.strip_prefix("uid=").and_then(|r| r.split_once(' ')) else {
            // 看不懂的行照抄。
            self.flush();
            if !body.is_empty() {
                self.out.push_str(node);
                self.out.push('\n');
            }
            return;
        };
        self.parents.retain(|(i, _, _)| *i < indent);
        let (role, attrs) = if rest.starts_with('"') { ("", rest) } else { rest.split_once(' ').unwrap_or((rest, "")) };
        let name = quoted(attrs);
        let parent = self.parents.last();

        if role == "LineBreak" {
            self.line_break = true;
            return;
        }
        // 上層的名稱已經包含的文字和小圖（連結裡的字、按鈕裡的圖示）不用再寫一次。
        if (role.is_empty() || role == "image") && !name.trim().is_empty() && parent.is_some_and(|(_, n, _)| n.contains(name.trim())) {
            return;
        }
        if role.is_empty() && attrs.ends_with('"') {
            return self.text(indent, name.trim(), false);
        }
        // 原生下拉選單的選項本來就不能點，只能用 fill 選，所以不需要 uid。
        if role == "option" && parent.is_some_and(|(_, _, select)| *select) {
            return self.text(indent, name.trim(), true);
        }

        self.flush();
        let mut line = node.to_string();
        if let Some((head, url)) = split_url(node) {
            if role == "RootWebArea" {
                self.origin = reqwest::Url::parse(url).map(|u| u.origin().ascii_serialization()).unwrap_or_default();
                self.page = url.split('#').next().unwrap_or("").to_string();
                line = format!("{head} url=\"{}\"", readable(url));
            } else if role == "image" {
                line = head.to_string();
            } else {
                let within = |base: &str, next: char| url.strip_prefix(base).filter(|u| !base.is_empty() && u.starts_with(next));
                let local = within(&self.page, '#').or_else(|| within(&self.origin, '/')).unwrap_or(url);
                line = format!("{head} url=\"{}\"", readable(local));
            }
        }
        self.out.push_str(&line);
        self.out.push('\n');
        // 只有這幾種的名稱是由裡面的字組成的。別的（網頁標題、區塊的標籤）剛好包含同樣的字時，裡面的字要留著。
        let title = if ["link", "button", "heading", "tab", "menuitem"].contains(&role) { name.to_string() } else { String::new() };
        self.parents.push((indent, title, role == "combobox" && attrs.contains("haspopup=\"menu\"")));
    }

    fn text(&mut self, indent: usize, text: &str, option: bool) {
        if text.is_empty() {
            return;
        }
        if indent != self.run_indent || option != self.run_options {
            self.flush();
        }
        (self.run_indent, self.run_options) = (indent, option);
        match self.run.last_mut() {
            Some(last) if self.line_break => *last = format!("{last} / {text}"),
            _ => self.run.push(text.to_string()),
        }
        self.line_break = false;
    }

    fn flush(&mut self) {
        self.line_break = false;
        if self.run.is_empty() {
            return;
        }
        let label = if self.run_options { "選項：" } else { "" };
        self.out.push_str(&format!("{}{label}{}\n", " ".repeat(self.run_indent), self.run.join(" | ")));
        self.run.clear();
    }
}

/// 開頭那對引號裡的名稱；沒有名稱就是空的。名稱裡可能有引號，所以找後面接空白和屬性、或到底的那個。
fn quoted(s: &str) -> &str {
    let Some(s) = s.strip_prefix('"') else { return "" };
    let end = s
        .match_indices('"')
        .map(|(i, _)| i)
        .find(|i| {
            let after = &s[i + 1..];
            after.is_empty() || after.strip_prefix(' ').is_some_and(|a| a.starts_with(|c: char| c.is_ascii_lowercase()) && !a.contains(" \"") )
        })
        .unwrap_or_else(|| s.rfind('"').unwrap_or(s.len()));
    &s[..end]
}

/// 把最後的 `url="…"` 拆出來。
fn split_url(node: &str) -> Option<(&str, &str)> {
    let (head, url) = node.rsplit_once(" url=\"")?;
    Some((head, url.strip_suffix('"')?))
}

/// 網址裡編碼過的中文還原成字（`%E8%87%BA` → `臺`），短很多，瀏覽器也照樣能開。
/// 只還原非 ASCII 的字：`%2F`、`%26` 這些還原了意思會變。
fn readable(url: &str) -> String {
    let b = url.as_bytes();
    let hex = |i: usize| (b.get(i) == Some(&b'%')).then(|| url.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten().filter(|v| *v >= 0x80);
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let mut bytes = Vec::new();
        while let Some(v) = hex(i + bytes.len() * 3) {
            bytes.push(v);
        }
        let len = bytes.len() * 3;
        match String::from_utf8(bytes) {
            Ok(s) if len > 0 => out.push_str(&s),
            Err(_) => out.push_str(&url[i..i + len]), // 不是 UTF-8（例如 Big5）就不動
            Ok(_) => {
                let c = url[i..].chars().next().unwrap_or_default();
                out.push(c);
                i += c.len_utf8();
                continue;
            }
        }
        i += len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_content_and_clickables_but_drops_noise() {
        let snap = r##"Successfully clicked on the element
## Latest page snapshot
uid=1_0 RootWebArea "課程" url="https://a.edu.tw/list?x=1"
  uid=1_1 combobox expandable haspopup="menu" value="四Ａ"
    uid=1_2 option "三Ａ"
    uid=1_3 option "四Ａ" selectable selected
  uid=1_4 "課程"
  uid=1_5 "作業 "系統" 一"
  uid=1_6 LineBreak "
"
  uid=1_7 "王大明"
  uid=1_8 link "查看 查看" url="https://a.edu.tw/list?x=1#"
    uid=1_9 image "查看" url="https://a.edu.tw/b.gif"
    uid=1_10 "查看"
  uid=1_11 "2"
  uid=1_12 " "
  uid=1_13 link "下一頁" url="https://a.edu.tw/list?x=1&_p=2"
  uid=1_14 link "外面" url="https://b.org/%E8%87%BA%2F%A4%A4"
  uid=1_15 image "警告" url="https://a.edu.tw/w.gif"
  uid=1_16 listbox "建議"
    uid=1_17 option "台中"
  uid=1_18 region "共 2 件"
    uid=1_19 "2"
    uid=1_20 image url="https://a.edu.tw/x.gif"
  uid=1_21 textbox "姓名" value="王 "小" 明""##;
        let want = r##"  uid=1_1 combobox expandable haspopup="menu" value="四Ａ"
    選項：三Ａ | 四Ａ
  課程 | 作業 "系統" 一 / 王大明
  uid=1_8 link "查看 查看" url="#"
  2
  uid=1_13 link "下一頁" url="/list?x=1&_p=2"
  uid=1_14 link "外面" url="https://b.org/臺%2F%A4%A4"
  uid=1_15 image "警告"
  uid=1_16 listbox "建議"
    uid=1_17 option "台中"
  uid=1_18 region "共 2 件"
    2
    uid=1_20 image
  uid=1_21 textbox "姓名" value="王 "小" 明"
"##;
        let got = compact(snap.to_string());
        assert!(got.starts_with("Successfully clicked on the element\n## Latest page snapshot\n（整理過"));
        let body = got.split_once("url=\"https://a.edu.tw/list?x=1\"\n").unwrap().1;
        assert_eq!(body, want);
        assert_eq!(compact("Successfully clicked".into()), "Successfully clicked");
    }

    /// 用真的快照檢查：`LINK_X_SNAP=檔案 cargo test real_snapshot -- --nocapture`
    #[test]
    fn real_snapshot() {
        let Ok(path) = std::env::var("LINK_X_SNAP") else { return };
        let raw = std::fs::read_to_string(path).unwrap();
        let out = compact(raw.clone());
        eprintln!("{} → {} 字\n{out}", raw.chars().count(), out.chars().count());
    }
}
