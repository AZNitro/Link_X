//! MCP stdio client：啟動外部 MCP server 子程序，列出工具並呼叫。
//!
//! 設定檔（`LINK_X_MCP_CONFIG`，預設 `./data/mcp.json`），格式同 Claude 的
//! `mcpServers`：
//!
//! ```json
//! {
//!   "mcpServers": {
//!     "filesystem": {
//!       "command": "npx",
//!       "args": ["-y", "@modelcontextprotocol/server-filesystem", "/home/user/Documents/Link_X"],
//!       "env": {}
//!     }
//!   }
//! }
//! ```
//!
//! 沒有設定檔時不啟動任何 server，行為與未加入 MCP 相同。
//!
//! Server 用時才啟動：啟動時只探測一次工具清單就關閉；
//! 第一次呼叫工具時重新啟動，閒置逾時（預設 60 秒）後自動關閉。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use std::sync::Mutex as StdMutex;
use tokio::sync::Mutex;

#[derive(Debug, Clone, Default)]
pub struct ServerConfig {
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
}

pub fn load_config(path: &Path) -> Vec<(String, ServerConfig)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        eprintln!("MCP 設定檔 {} 解析失敗，略過 MCP 工具", path.display());
        return Vec::new();
    };
    let servers = value.get("mcpServers").unwrap_or(&value);
    let Some(map) = servers.as_object() else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(name, cfg)| {
            let cfg = cfg.as_object()?;
            let command = cfg.get("command")?.as_str()?.to_string();
            let args = cfg
                .get("args")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let env = cfg
                .get("env")
                .and_then(Value::as_object)
                .map(|e| {
                    e.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            Some((name.clone(), ServerConfig { command, args, env }))
        })
        .collect()
}

fn tool_spec(server: &str, tool: &Value) -> Value {
    let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
    let parameters = tool
        .get("inputSchema")
        .filter(|s| s.is_object())
        .cloned()
        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
    json!({
        "type": "function",
        "function": {
            "name": format!("mcp__{server}__{name}"),
            "description": tool.get("description").and_then(Value::as_str).unwrap_or("MCP 工具"),
            "parameters": parameters
        }
    })
}

/// 把 `tools/call` 的回傳整理成給模型看的文字。
fn format_result(result: &Value) -> Result<String, String> {
    if result.get("isError").and_then(Value::as_bool).unwrap_or(false) {
        let msg = content_text(result).unwrap_or_else(|| "MCP 工具回報錯誤".to_string());
        return Err(msg);
    }
    match content_text(result) {
        Some(t) if !t.is_empty() => Ok(t),
        _ => Ok(result.to_string()),
    }
}

fn content_text(result: &Value) -> Option<String> {
    let items = result.get("content")?.as_array()?;
    let parts: Vec<String> = items
        .iter()
        .map(|item| match item.get("type").and_then(Value::as_str) {
            Some("text") => item.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
            _ => item.to_string(),
        })
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

struct Inner {
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
    next_id: i64,
}

struct Client {
    server: String,
    inner: Mutex<Inner>,
}

impl Client {
    async fn spawn(server: &str, cfg: &ServerConfig) -> Result<(Self, Vec<Value>), String> {
        let mut command = Command::new(&cfg.command);
        command.args(&cfg.args).envs(&cfg.env);
        command.stdin(std::process::Stdio::piped());
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());
        // 啟動到一半失敗或逾時，Client 被丟掉時子程序也要跟著結束，不留孤兒。
        command.kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|e| format!("啟動 MCP server {server}（{}）失敗：{e}", cfg.command))?;
        let mut stderr = BufReader::new(child.stderr.take().expect("stderr 已設定 piped"));
        let drain_name = server.to_string();
        tokio::spawn(async move {
            let mut line = String::new();
            while stderr.read_line(&mut line).await.map(|n| n > 0).unwrap_or(false) {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    eprintln!("[mcp:{drain_name}] {trimmed}");
                }
                line.clear();
            }
        });

        let stdin = child.stdin.take().expect("stdin 已設定 piped");
        let stdout = child.stdout.take().expect("stdout 已設定 piped");
        let client = Self {
            server: server.to_string(),
            inner: Mutex::new(Inner {
                child,
                stdin,
                reader: BufReader::new(stdout),
                next_id: 1,
            }),
        };
        let _ = client
            .request("initialize", json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "Link_X", "version": env!("CARGO_PKG_VERSION")}
            }))
            .await?;
        client.notify("notifications/initialized", json!({})).await?;
        let listed = client.request("tools/list", json!({})).await?;
        let tools = listed
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|t| tool_spec(server, t))
            .collect();
        Ok((client, tools))
    }

    async fn send(&self, inner: &mut Inner, payload: Value) -> Result<(), String> {
        let mut line = payload.to_string();
        line.push('\n');
        inner.stdin.write_all(line.as_bytes()).await.map_err(|e| format!("寫入 MCP server {} 失敗：{e}", self.server))?;
        inner.stdin.flush().await.map_err(|e| format!("寫入 MCP server {} 失敗：{e}", self.server))
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let mut inner = self.inner.lock().await;
        let id = inner.next_id;
        inner.next_id += 1;
        self.send(
            &mut inner,
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )
        .await?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            let mut line = String::new();
            let n = tokio::time::timeout_at(deadline, inner.reader.read_line(&mut line))
                .await
                .map_err(|_| format!("等待 MCP server {} 超時", self.server))?
                .map_err(|e| format!("讀取 MCP server {} 失敗：{e}", self.server))?;
            if n == 0 {
                return Err(format!("MCP server {} 已結束", self.server));
            }
            let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if value.get("id").and_then(Value::as_i64) == Some(id) {
                if let Some(err) = value.get("error") {
                    return Err(format!(
                        "MCP server {} 回報錯誤：{}",
                        self.server,
                        err.get("message").and_then(Value::as_str).unwrap_or(&err.to_string())
                    ));
                }
                return Ok(value.get("result").cloned().unwrap_or(Value::Null));
            }
            // 沒有 id 的通知或別人的回應，略過。
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let mut inner = self.inner.lock().await;
        self.send(&mut inner, json!({"jsonrpc": "2.0", "method": method, "params": params})).await
    }

    async fn call_tool(&self, tool: &str, args: &Value) -> Result<String, String> {
        let result = self
            .request(
                "tools/call",
                json!({"name": tool, "arguments": if args.is_object() { args.clone() } else { json!({}) }}),
            )
            .await?;
        format_result(&result)
    }

    /// 終止子程序；之後的呼叫會重新啟動。
    async fn shutdown(&self) {
        let mut inner = self.inner.lock().await;
        let _ = inner.child.kill().await;
        let _ = inner.child.wait().await;
    }
}

pub struct McpManager {
    configs: HashMap<String, ServerConfig>,
    clients: Mutex<HashMap<String, Arc<Client>>>,
    /// 每次呼叫後更新，閒置檢查器據此判斷要不要關閉。
    last_used: Mutex<HashMap<String, Instant>>,
    specs: StdMutex<Vec<Value>>,
    idle: Duration,
}

impl McpManager {
    /// 探測每個 server 的工具清單後立即關閉，之後用時才重新啟動。
    pub async fn init(configs: Vec<(String, ServerConfig)>, idle_secs: u64) -> Arc<Self> {
        let manager = Arc::new(Self {
            configs: configs.into_iter().collect(),
            clients: Mutex::new(HashMap::new()),
            last_used: Mutex::new(HashMap::new()),
            specs: StdMutex::new(Vec::new()),
            idle: Duration::from_secs(idle_secs.max(1)),
        });
        // 同時探測：一個 server 卡住（最多等 120 秒）不會讓其他的排隊等它。
        let probes = manager.configs.iter().map(|(name, cfg)| async move { (name, Client::spawn(name, cfg).await) });
        for (name, probed) in futures_util::future::join_all(probes).await {
            match probed {
                Ok((client, specs)) => {
                    eprintln!("MCP server {name} 可用（{} 個工具，閒置時不執行）", specs.len());
                    client.shutdown().await;
                    manager.specs.lock().expect("mcp specs lock").extend(specs);
                }
                Err(e) => eprintln!("{e}，略過此 MCP server"),
            }
        }
        let reaper = manager.clone();
        let half = (manager.idle.as_secs() / 2).max(1);
        let tick = Duration::from_secs(half.min(10));
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(tick).await;
                let expired: Vec<String> = reaper
                    .last_used
                    .lock()
                    .await
                    .iter()
                    .filter(|(_, at)| at.elapsed() >= reaper.idle)
                    .map(|(name, _)| name.clone())
                    .collect();
                for name in expired {
                    reaper.shutdown_idle(&name).await;
                }
            }
        });
        manager
    }

    pub fn specs(&self) -> Vec<Value> {
        self.specs.lock().expect("mcp specs lock").clone()
    }

    async fn ensure_client(&self, server: &str) -> Result<Arc<Client>, String> {
        let mut clients = self.clients.lock().await;
        if let Some(client) = clients.get(server) {
            return Ok(client.clone());
        }
        let cfg = self
            .configs
            .get(server)
            .cloned()
            .ok_or_else(|| format!("沒有設定 MCP server {server}"))?;
        let (client, _) = Client::spawn(server, &cfg).await?;
        let client = Arc::new(client);
        clients.insert(server.to_string(), client.clone());
        Ok(client)
    }

    async fn shutdown_idle(&self, server: &str) {
        let mut clients = self.clients.lock().await;
        if let Some(client) = clients.remove(server) {
            drop(clients);
            client.shutdown().await;
            eprintln!("MCP server {server} 閒置逾時，已關閉");
        }
    }

    pub async fn call(&self, namespaced: &str, args: &Value) -> Result<String, String> {
        let rest = namespaced.strip_prefix("mcp__").ok_or_else(|| format!("不是 MCP 工具：{namespaced}"))?;
        let (server, tool) = rest.split_once("__").ok_or_else(|| format!("MCP 工具名稱不對：{namespaced}"))?;
        // 呼叫前後都記一次：只在結束後記的話，閒置很久後的第一次呼叫會帶著舊時間，
        // 回收器馬上就把剛啟動的 server 關掉。
        self.last_used.lock().await.insert(server.to_string(), Instant::now());
        let client = self.ensure_client(server).await?;
        let result = client.call_tool(tool, args).await;
        self.last_used.lock().await.insert(server.to_string(), Instant::now());
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_config() {
        let dir = std::env::temp_dir().join("link_x_mcp_test.json");
        std::fs::write(
            &dir,
            r#"{"mcpServers":{"fs":{"command":"npx","args":["-y","server"],"env":{"X":"1"}}}}"#,
        )
        .unwrap();
        let configs = load_config(&dir);
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].0, "fs");
        assert_eq!(configs[0].1.command, "npx");
        assert_eq!(configs[0].1.env.get("X").map(String::as_str), Some("1"));
        std::fs::remove_file(dir).ok();
    }

    #[test]
    fn namespaces_tool_specs() {
        let spec = tool_spec("fs", &json!({"name": "read_file", "description": "讀檔", "inputSchema": {"type": "object", "properties": {}}}));
        assert_eq!(spec["function"]["name"], "mcp__fs__read_file");
        assert_eq!(spec["function"]["parameters"]["type"], "object");
    }

    #[test]
    fn formats_tool_results() {
        let ok = json!({"content": [{"type": "text", "text": "hello"}, {"type": "text", "text": "world"}]});
        assert_eq!(format_result(&ok).unwrap(), "hello\nworld");
        let err = json!({"isError": true, "content": [{"type": "text", "text": "boom"}]});
        assert_eq!(format_result(&err).unwrap_err(), "boom");
    }
}
