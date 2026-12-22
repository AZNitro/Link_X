#!/usr/bin/env python3
"""開發用的假 LiteLLM 閘道：模擬串流、思考、工具呼叫、429、語音辨識。
用法：python3 dev/mock_gateway.py [埠，預設 4000]   金鑰固定是 sk-test
"""
import json, sys, time, datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

KEY = "sk-test"
state = {"429": 0, "requests": []}

def tool_call(name, args):
    return {"name": name, "arguments": json.dumps(args, ensure_ascii=False)}

def decide(body):
    msgs = body["messages"]
    tools = [t["function"]["name"] for t in body.get("tools", [])]
    last = msgs[-1]
    system = msgs[0]["content"] if msgs[0]["role"] == "system" else ""
    text = last.get("content") or ""
    full = text
    if last["role"] == "user":
        text = text.split("\n\n")[-1]  # 合併過的訊息只看最後一則
    now = datetime.datetime.now()
    if last["role"] == "tool":
        # 把這一組工具結果全部唸出來，測試才看得出模型有沒有收到每一個
        results = []
        for m in reversed(msgs):
            if m["role"] != "tool": break
            results.insert(0, m.get("content") or "")
        return {"text": "好了。" + "｜".join(results)}
    if "濃縮成摘要" in system:
        return {"text": "（測試摘要）使用者傳過很長的訊息。"}
    if "背景替使用者完成" in system:
        w = text.split()
        if text.startswith("工具搜尋"):  # 工具搜尋 <資料夾> <關鍵字>
            return {"calls": [tool_call("search_text", {"path": w[1], "query": w[2]})]}
        if text.startswith("工具存檔"):
            return {"calls": [tool_call("save_note", {"title": "任務筆記", "content": "任務寫的"})]}
        if text.startswith("工具亂叫"):  # 任務沒有這個工具，不該被執行
            return {"calls": [tool_call("add_reminder", {"text": "不該出現", "due_at": "2099-01-01 09:00"})]}
        time.sleep(1.5)
        return {"text": "# 成果\n\n這是**背景任務**的結果。\n\n- 第一點\n- 第二點\n\n```\ncode block\n```\n"}
    if "寫今天的摘要" in full and "[上一份摘要" in full:
        return {"text": "跟上次一樣，沒有新的事"}
    if "寫今天的摘要" in full:
        return {"text": "今天有一件事要注意。\n\n- 目標「測試目標」還沒有提醒\n\n建議先設一個提醒。"}
    if "最多 2 個" in full:
        if "add_reminder" in tools:
            due = (now + datetime.timedelta(days=1)).strftime("%Y-%m-%d 09:00")
            return {"calls": [tool_call("add_reminder", {"text": "檢查測試目標進度", "due_at": due})]}
        return {"text": "無"}
    if len(text) > 2000:
        return {"text": "收到長訊息"}
    if "看得到摘要嗎" in text:  # 回報系統提示裡有沒有摘要、這次送來幾則訊息
        return {"text": f"摘要={'有' if '（測試摘要）' in system else '無'}，訊息數={len(msgs)}"}
    if "記得什麼" in text:
        return {"text": f"記憶={'有' if '早上七點運動' in system else '無'}"}
    if "記住" in text:
        return {"calls": [tool_call("remember", {"text": "使用者早上七點運動"})]}
    if "每天提醒" in text:
        return {"calls": [tool_call("add_reminder", {"text": "每日喝水", "due_at": now.strftime("%Y-%m-%d %H:%M"), "repeat": "daily"})]}
    if "排程任務" in text:
        at = (now + datetime.timedelta(days=1)).strftime("%Y-%m-%d 09:00")
        return {"calls": [tool_call("start_task", {"title": "每週整理", "instructions": "整理這週的筆記", "run_at": at, "repeat": "weekly"})]}
    if "抓網頁" in text:
        return {"calls": [tool_call("web_fetch", {"url": text.split()[-1]})]}
    if "全文搜尋" in text:  # 全文搜尋 <資料夾> <關鍵字>
        w = text.split()
        return {"calls": [tool_call("search_text", {"path": w[1], "query": w[2]})]}
    if "讀PDF" in text:
        return {"calls": [tool_call("read_pdf", {"path": text.split()[-1]})]}
    if "讀檔" in text:  # 路徑寫在訊息裡，用空白隔開
        if "mcp__filesystem__read_multiple_files" not in tools:
            return {"text": "沒有檔案工具"}
        return {"calls": [tool_call("mcp__filesystem__read_multiple_files", {"paths": [w for w in text.split() if w.startswith("/")]})]}
    if "兩件事" in text:  # 一個要批准、一個直接執行
        return {"calls": [tool_call("save_note", {"title": "混合筆記", "content": "內容"}),
                          tool_call("add_goal", {"title": "混合目標"})]}
    if "兩份" in text:  # 兩個都要批准
        return {"calls": [tool_call("save_note", {"title": "第一份", "content": "內容"}),
                          tool_call("save_note", {"title": "第二份", "content": "內容"})]}
    if "429" in text and state["429"] < 1:
        state["429"] += 1
        return {"status": 429}
    if "壞掉" in text:
        return {"status": 401}
    if "過去" in text:
        return {"calls": [tool_call("add_reminder", {"text": "過期的", "due_at": "2020-01-01 09:00"})]}
    if "提醒" in text:
        return {"think": True, "pre": "我來設定。", "calls": [tool_call("add_reminder", {"text": "喝水", "due_at": now.strftime("%Y-%m-%d %H:%M")})]}
    if "筆記" in text:
        return {"calls": [tool_call("save_note", {"title": "會議/記錄 ../x", "content": "內容第一行\n- 重點"})]}
    if "任務" in text:
        return {"calls": [tool_call("start_task", {"title": "寫讀書計畫", "instructions": "幫我規劃一週的讀書計畫"})]}
    if "目標" in text:
        return {"calls": [tool_call("add_goal", {"title": "測試目標", "target_date": "2027-03-01"}),
                          tool_call("update_goal", {"id": "1", "progress": 30})]}
    if "空的" in text:
        return {"text": ""}
    return {"think": True, "text": "收到：" + text + "。這是**測試**回覆，含 `程式碼` 和清單：\n\n1. 第一\n2. 第二\n"}

class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass

    def _json(self, code, obj):
        data = json.dumps(obj, ensure_ascii=False).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def _auth(self):
        if self.headers.get("Authorization") != f"Bearer {KEY}":
            self._json(401, {"error": {"message": "Authentication Error, Invalid proxy server token passed."}})
            return False
        return True

    def do_GET(self):
        if self.path == "/health/liveliness":
            return self._json(200, "I'm alive!")
        if self.path == "/page":  # 給 web_fetch 抓的測試網頁
            data = '<html><head><title>測試頁</title><script>var x="腳本內容";</script></head><body><h1>網頁測試內容</h1><p>第二段 &amp; 符號</p></body></html>'.encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            return self.wfile.write(data)
        if self.path == "/redir-out":  # 轉到別的網站
            self.send_response(302)
            self.send_header("Location", "http://example.org/elsewhere")
            self.send_header("Content-Length", "0")
            return self.end_headers()
        if not self._auth(): return
        if self.path == "/v1/models":
            return self._json(200, {"object": "list", "data": [
                {"id": "breeze-asr-25", "mode": "audio_transcription"},
                {"id": "breeze2-8b", "mode": "chat", "max_input_tokens": 131072},
                {"id": "nemotron-lightning", "max_input_tokens": 131072},
                {"id": "muse-glimmer-1.5", "max_input_tokens": 131072}]})
        self._json(404, {"error": "not found"})

    def do_POST(self):
        n = int(self.headers.get("Content-Length", 0))
        raw = self.rfile.read(n)
        if not self._auth(): return
        if self.path == "/v1/audio/transcriptions":
            ok = b'name="model"' in raw and b'name="file"' in raw
            return self._json(200 if ok else 400, {"text": " 語音測試文字 "} if ok else {"error": {"message": "bad form"}})
        if self.path != "/v1/chat/completions":
            return self._json(404, {"error": "not found"})
        body = json.loads(raw)
        state["requests"].append(body)
        # 檢查訊息順序：tool 前面一定是帶 tool_calls 的 assistant 或另一個 tool
        prev = None
        for m in body["messages"]:
            if m["role"] == "tool" and not (prev and (prev["role"] == "tool" or prev.get("tool_calls"))):
                return self._json(400, {"error": {"message": "orphan tool message"}})
            if m["role"] == "user" and prev and prev["role"] == "user":
                return self._json(400, {"error": {"message": "two user messages in a row"}})
            prev = m
        if body.get("model") == "no-tools" and body.get("tools"):
            return self._json(400, {"error": {"message": "registry.ollama.ai/library/gemma3:1b does not support tools"}})
        d = decide(body)
        if d.get("status") == 429:
            return self._json(429, {"error": {"message": "Rate limit exceeded"}})
        if d.get("status") == 401:
            return self._json(401, {"error": {"message": "key expired"}})
        if not body.get("stream"):
            msg = {"role": "assistant", "content": d.get("text") or d.get("pre")}
            if d.get("calls"):
                msg["tool_calls"] = [{"id": f"call_{i}", "type": "function", "function": c} for i, c in enumerate(d["calls"])]
            return self._json(200, {"choices": [{"message": msg, "finish_reason": "stop"}]})

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        out = bytearray()
        def ev(delta):
            out.extend(("data: " + json.dumps({"choices": [{"index": 0, "delta": delta}]}, ensure_ascii=False) + "\n\n").encode())
        ev({"role": "assistant", "content": ""})
        if d.get("think"):
            for part in ["Here's a thinking", " process…"]:
                ev({"reasoning_content": part})
        text = d.get("text") or d.get("pre") or ""
        for i in range(0, len(text), 3):
            ev({"content": text[i:i+3]})
        for idx, c in enumerate(d.get("calls", [])):
            ev({"tool_calls": [{"index": idx, "id": f"chatcmpl-tool-{idx}{int(time.time()*1000)%100000}", "type": "function",
                                "function": {"name": c["name"], "arguments": ""}}]})
            a = c["arguments"]
            for i in range(0, len(a), 7):
                ev({"tool_calls": [{"index": idx, "function": {"arguments": a[i:i+7]}}]})
        out.extend(b"data: [DONE]\n\n")
        # 故意用奇怪的大小切開送出，測試多位元組字元被切斷的情況
        for i in range(0, len(out), 5):
            piece = bytes(out[i:i+5])
            self.wfile.write(f"{len(piece):x}\r\n".encode() + piece + b"\r\n")
            self.wfile.flush()
            if i % 200 == 0: time.sleep(0.01)
        self.wfile.write(b"0\r\n\r\n")

if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 4000
    print(f"mock gateway on 127.0.0.1:{port}, key {KEY}", flush=True)
    ThreadingHTTPServer(("127.0.0.1", port), H).serve_forever()
