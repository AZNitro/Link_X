#!/usr/bin/env python3
"""把 Chrome MCP（Google 的 chrome-devtools-mcp）登記到 Link_X 的 mcp.json，讓助理能操作瀏覽器。
用法：python3 dev/setup_chrome_mcp.py [資料目錄，預設 ./data]，然後重啟 Link_X。要裝 Chrome 和 Node.js。

會開出看得到的 Chrome 視窗（headless 比較容易被網站擋；電腦沒有螢幕時才自己在 args 加 --headless），每次都是全新的設定檔（沒有任何登入），不能執行助理給的 JavaScript、不能開本機檔案，
也連不到這台電腦和區網：不然網頁或模型可以叫它打開 Link_X 自己的介面，替你按批准。
"""
import base64, json, os, sys

VERSION = "1.17.0"  # 固定版本；要更新時先看過它的改版說明，再跑一次 README 的測試

# 每個連線（含轉址、網頁裡的圖片）都先查名稱指到哪裡，內部位址一律送到不通的代理。
PAC = r"""
function FindProxyForURL(url, host) {
  var no = "PROXY 127.0.0.1:9", ips = dnsResolveEx(host);
  if (!ips) return no;
  ips = ips.split(";");
  for (var i = 0; i < ips.length; i++) {
    var ip = ips[i].toLowerCase();
    if (ip.indexOf(":") >= 0) { if (!/^[23]/.test(ip) || /^2002:/.test(ip)) return no; continue; }
    if (/^(0|10|127)\.|^192\.168\.|^169\.254\.|^172\.(1[6-9]|2\d|3[01])\.|^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.|^(22[4-9]|2[3-5]\d)\./.test(ip)) return no;
  }
  return "DIRECT";
}
"""
# Chrome 連本機位址時會跳過上面那段，所以這幾種另外擋。
LOCAL = ["localhost", "*.localhost", "localhost.", "*.localhost.", "127.*", "0.0.0.0", "169.254.*", "::*", "[::*", "fe80:*", "[fe80:*"]

data = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "data")
files = os.path.join(data, "browser")  # 瀏覽器工具只能讀寫這個資料夾
os.makedirs(files, exist_ok=True)
args = ["-y", f"chrome-devtools-mcp@{VERSION}", "--isolated",
        "--no-usage-statistics", "--no-performance-crux", "--no-javascript-evaluation", "--no-file-navigations",
        "--no-category-performance", "--no-category-network", "--no-category-emulation", "--no-category-memory",
        "--no-devtools-comments", "--no-page-id-routing", "--filesystem-root", files,
        "--chrome-arg=--proxy-pac-url=data:application/x-ns-proxy-autoconfig;base64," + base64.b64encode(PAC.encode()).decode(),
        "--chrome-arg=--host-resolver-rules=" + ",".join(f"MAP {h} ~NOTFOUND" for h in LOCAL)]

path = os.path.join(data, "mcp.json")
root = json.load(open(path, encoding="utf-8")) if os.path.exists(path) else {"mcpServers": {}}
(root["mcpServers"] if "mcpServers" in root else root)["chrome"] = {"command": "npx", "args": args}
with open(path + ".tmp", "w", encoding="utf-8") as f:
    json.dump(root, f, ensure_ascii=False, indent=2)
os.replace(path + ".tmp", path)
print(f"已登記 chrome 到 {path}，重啟 Link_X 後生效。")
