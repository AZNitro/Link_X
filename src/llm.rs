//! 跟 OpenAI 相容閘道（LiteLLM）講話：串流對話、工具呼叫、模型清單、語音辨識。

use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

pub struct Llm {
    http: reqwest::Client,
    pub base: String,
    key: String,
    /// 閘道預設每把金鑰同時 2 個請求，這裡自己先排隊，避免吃 429。
    sem: Semaphore,
    stream: bool,
}

#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Default)]
pub struct Reply {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
}

/// 呼叫閘道失敗。`status` 是 HTTP 狀態碼（連不上或串流中斷時沒有），
/// 呼叫端要分辨錯誤種類時看它，不用去比對訊息文字。
#[derive(Debug)]
pub struct LlmError {
    pub status: Option<u16>,
    pub message: String,
}

impl From<String> for LlmError {
    fn from(message: String) -> Self {
        LlmError { status: None, message }
    }
}

impl From<LlmError> for String {
    fn from(e: LlmError) -> Self {
        e.message
    }
}

pub enum Chunk<'a> {
    /// 模型正在思考（reasoning），還沒開始輸出答案。
    Thinking,
    Text(&'a str),
}

pub struct ChatOpts<'a> {
    pub model: &'a str,
    /// 只有設定了才送出；有些模型不認得這個參數。
    pub reasoning_effort: Option<&'a str>,
    /// 最多輸出幾個 token。平常不限，暖機才用。
    pub max_tokens: Option<u32>,
}

impl Llm {
    pub fn new(base: String, key: String, stream: bool, concurrency: usize) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            // 模型第一次載入可能要幾十秒，逾時放寬到 10 分鐘。
            .read_timeout(Duration::from_secs(600))
            .build()
            .expect("建立 HTTP client 失敗");
        Llm { http, base: base.trim_end_matches('/').to_string(), key, sem: Semaphore::new(concurrency.max(1)), stream }
    }

    pub async fn chat(
        &self,
        opts: &ChatOpts<'_>,
        messages: &[Value],
        tools: Option<&Value>,
        mut on: impl FnMut(Chunk) + Send,
    ) -> Result<Reply, LlmError> {
        let _permit = self.sem.acquire().await.map_err(|_| "LLM 佇列已關閉".to_string())?;

        let mut body = json!({ "model": opts.model, "messages": messages, "stream": self.stream });
        if self.stream {
            body["stream_options"] = json!({ "include_usage": true }); // 最後多送一塊用量，記錄速度用
        }
        if let Some(t) = tools {
            body["tools"] = t.clone();
        }
        if let Some(e) = opts.reasoning_effort {
            body["reasoning_effort"] = json!(e);
        }
        if let Some(n) = opts.max_tokens {
            body["max_tokens"] = json!(n);
        }
        let url = format!("{}/chat/completions", self.base);
        let started = Instant::now();
        let mut first: Option<Duration> = None;
        let mut usage = Value::Null;

        let mut attempt = 0u64;
        let resp = loop {
            attempt += 1;
            match self.http.post(&url).bearer_auth(&self.key).json(&body).send().await {
                Ok(r) if r.status().is_success() => break r,
                Ok(r) => {
                    let status = r.status();
                    let text = r.text().await.unwrap_or_default();
                    let busy = status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE;
                    if busy && attempt < 3 {
                        tokio::time::sleep(Duration::from_secs(attempt * 3)).await;
                        continue;
                    }
                    return Err(LlmError { status: Some(status.as_u16()), message: explain(status, &text, opts.model) });
                }
                Err(e) => return Err(self.connect_error(&e).into()),
            }
        };

        let mut reply = Reply::default();
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut thinking_sent = false;

        if !self.stream {
            let v: Value = resp.json().await.map_err(|e| format!("閘道回應不是 JSON：{e}"))?;
            usage = v["usage"].clone();
            absorb(&v["choices"][0]["message"], &mut reply, &mut calls, &mut thinking_sent, &mut on);
        } else {
            let mut buf: Vec<u8> = Vec::new();
            let mut stream = resp.bytes_stream();
            'outer: while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| format!("回應串流中斷：{e}"))?;
                buf.extend_from_slice(&chunk);
                // 以換行切行；換行不會出現在多位元組字元中間，所以切完再解 UTF-8 是安全的。
                while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
                    let raw: Vec<u8> = buf.drain(..=pos).collect();
                    let line = String::from_utf8_lossy(&raw);
                    let Some(data) = line.trim().strip_prefix("data:") else { continue };
                    let data = data.trim();
                    if data == "[DONE]" {
                        break 'outer;
                    }
                    let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
                    if let Some(err) = v.get("error") {
                        let msg = err["message"].as_str().map(str::to_string).unwrap_or_else(|| err.to_string());
                        return Err(format!("閘道在串流中回報錯誤：{msg}").into());
                    }
                    if v["usage"].is_object() {
                        usage = v["usage"].clone();
                    }
                    let choice = &v["choices"][0];
                    if first.is_none() && ["content", "reasoning_content", "reasoning", "tool_calls"].iter().any(|k| !matches!(&choice["delta"][k], Value::Null) && choice["delta"][k] != "") {
                        first = Some(started.elapsed());
                    }
                    let delta = if choice["delta"].is_object() { &choice["delta"] } else { &choice["message"] };
                    absorb(delta, &mut reply, &mut calls, &mut thinking_sent, &mut on);
                }
            }
        }

        // 每次呼叫記一行速度，不記內容。「快取」是閘道說它重用了多少輸入；沒回報就是 ?。
        let n = |v: &Value| v.as_u64().map_or("?".to_string(), |n| n.to_string());
        eprintln!(
            "LLM {} 訊息{} 輸入{} 快取{} 輸出{} 第一個字{:.2}秒 全部{:.2}秒",
            opts.model,
            messages.len(),
            n(&usage["prompt_tokens"]),
            n(&usage["prompt_tokens_details"]["cached_tokens"]),
            n(&usage["completion_tokens"]),
            first.unwrap_or_else(|| started.elapsed()).as_secs_f64(),
            started.elapsed().as_secs_f64(),
        );

        // 閘道沒給 id 時自己編；帶上時間，同一個對話裡前後幾輪才不會撞號。
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        reply.tool_calls = calls
            .into_iter()
            .enumerate()
            .filter(|(_, c)| !c.name.is_empty())
            .map(|(i, mut c)| {
                if c.id.is_empty() {
                    c.id = format!("call_{stamp}_{i}");
                }
                if c.arguments.trim().is_empty() {
                    c.arguments = "{}".into();
                }
                c
            })
            .collect();
        Ok(reply)
    }

    /// 閘道上這把金鑰可用的模型（原始 JSON）。
    pub async fn models(&self) -> Result<Vec<Value>, String> {
        let url = format!("{}/models", self.base);
        let r = self.http.get(&url).bearer_auth(&self.key).send().await.map_err(|e| self.connect_error(&e))?;
        let status = r.status();
        let text = r.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(explain(status, &text, ""));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("模型清單不是 JSON：{e}"))?;
        Ok(v["data"].as_array().cloned().unwrap_or_default())
    }

    /// 語音轉文字（OpenAI /audio/transcriptions 格式）。
    pub async fn transcribe(&self, audio: Vec<u8>, mime: &str, model: &str) -> Result<String, String> {
        let _permit = self.sem.acquire().await.map_err(|_| "LLM 佇列已關閉".to_string())?;
        let ext = if mime.contains("mp4") || mime.contains("m4a") {
            "m4a"
        } else if mime.contains("ogg") {
            "ogg"
        } else if mime.contains("wav") {
            "wav"
        } else {
            "webm"
        };
        let part = reqwest::multipart::Part::bytes(audio)
            .file_name(format!("voice.{ext}"))
            .mime_str(mime.split(';').next().unwrap_or("audio/webm"))
            .map_err(|e| format!("音檔格式不支援：{e}"))?;
        let form = reqwest::multipart::Form::new().text("model", model.to_string()).part("file", part);
        let url = format!("{}/audio/transcriptions", self.base);
        let r = self.http.post(&url).bearer_auth(&self.key).multipart(form).send().await.map_err(|e| self.connect_error(&e))?;
        let status = r.status();
        let text = r.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(explain(status, &text, model));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("語音辨識回應不是 JSON：{e}"))?;
        Ok(v["text"].as_str().unwrap_or_default().trim().to_string())
    }

    fn connect_error(&self, e: &reqwest::Error) -> String {
        if e.is_connect() {
            format!("連不到模型閘道（{}）。SSH 通道有開嗎？在閘道那台機器上執行就不用通道。", self.base)
        } else if e.is_timeout() {
            "等模型回應逾時。模型可能還在載入，稍後再試。".to_string()
        } else if self.base.starts_with("https://") && !cfg!(feature = "tls") {
            "這個執行檔沒有編入 TLS，連不了 https:// 的閘道。請用 `cargo build --release --features tls` 重新編譯。".to_string()
        } else {
            format!("連線到模型閘道失敗：{e}")
        }
    }
}

/// 把一塊 delta（或非串流的 message）併進目前的回覆。
fn absorb(
    delta: &Value,
    reply: &mut Reply,
    calls: &mut Vec<ToolCall>,
    thinking_sent: &mut bool,
    on: &mut (impl FnMut(Chunk) + Send),
) {
    let reasoning = delta["reasoning_content"].as_str().or_else(|| delta["reasoning"].as_str()).unwrap_or("");
    if !reasoning.is_empty() && !*thinking_sent && reply.content.is_empty() {
        *thinking_sent = true;
        on(Chunk::Thinking);
    }
    if let Some(text) = delta["content"].as_str()
        && !text.is_empty() {
            reply.content.push_str(text);
            on(Chunk::Text(text));
        }
    if let Some(list) = delta["tool_calls"].as_array() {
        for (pos, tc) in list.iter().enumerate() {
            let idx = tc["index"].as_u64().map(|n| n as usize).unwrap_or(pos);
            if idx > 32 {
                continue;
            }
            while calls.len() <= idx {
                calls.push(ToolCall { id: String::new(), name: String::new(), arguments: String::new() });
            }
            let call = &mut calls[idx];
            if let Some(id) = tc["id"].as_str()
                && !id.is_empty() {
                    call.id = id.to_string();
                }
            let f = &tc["function"];
            if let Some(name) = f["name"].as_str()
                && call.name.is_empty() {
                    call.name = name.to_string();
                }
            match &f["arguments"] {
                Value::String(s) => call.arguments.push_str(s),
                Value::Object(_) => call.arguments = f["arguments"].to_string(),
                _ => {}
            }
        }
    }
}

fn explain(status: StatusCode, body: &str, model: &str) -> String {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().or_else(|| v["error"].as_str()).map(str::to_string))
        .unwrap_or_else(|| body.chars().take(240).collect());
    match status.as_u16() {
        401 => "金鑰無效、過期或已撤銷（401）。請檢查啟動時的 GB10_LLM_KEY。".to_string(),
        403 => format!("這把金鑰不能用模型「{model}」（403）。到設定換一個模型，或請管理者開通。"),
        429 => "請求太頻繁（429）。閘道限制每分鐘次數和同時請求數，稍等再試。".to_string(),
        _ => format!("模型閘道回應 {}：{}", status.as_u16(), detail),
    }
}
