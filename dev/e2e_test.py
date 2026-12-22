#!/usr/bin/env python3
"""端到端測試：需要先啟動 dev/mock_gateway.py 和 link_x（GB10_LLM_KEY=sk-test）。
用法：python3 dev/e2e_test.py [link_x 網址] [資料目錄] [假閘道網址]
link_x 用 LINK_X_FETCH_PRIVATE=1 啟動才會測抓網頁（測試網頁在本機的假閘道上）。
"""
import json, sys, time, urllib.request, urllib.error, os, glob
from concurrent.futures import ThreadPoolExecutor

BASE = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:8787"
DATA = sys.argv[2] if len(sys.argv) > 2 else "/tmp/pd-data"
GATEWAY = sys.argv[3] if len(sys.argv) > 3 else "http://127.0.0.1:4000"
fails = []

def req(method, path, body=None, headers=None, raw=False):
    h = {"Content-Type": "application/json"} if body is not None and not raw else {}
    h.update(headers or {})
    data = body if raw else (json.dumps(body).encode() if body is not None else None)
    r = urllib.request.Request(BASE + path, data=data, method=method, headers=h)
    try:
        with urllib.request.urlopen(r, timeout=60) as resp:
            return resp.status, resp.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()

def j(method, path, body=None, **kw):
    s, t = req(method, path, body, **kw)
    return s, (json.loads(t) if t.startswith(("{", "[")) else t)

def chat(text, conv=1):
    s, t = req("POST", "/api/chat", {"text": text, "conversation_id": conv})
    assert s == 200, (s, t)
    return [json.loads(l[5:]) for l in t.splitlines() if l.startswith("data:")]

def check(name, cond, detail=""):
    print(("ok   " if cond else "FAIL ") + name + ("" if cond else f"  → {detail}"))
    if not cond: fails.append(name)

def types(evs): return [e["type"] for e in evs]

def thread(conv):
    return j("GET", f"/api/thread?conversation_id={conv}&limit=300")[1]["items"]

def replies(conv):
    return [x["content"] for x in thread(conv) if x["role"] == "assistant"]

def wait_reply(conv, count, secs=5):
    """等到這個對話有 count 則助理回覆，回傳最後一則；等不到回傳 None。"""
    for _ in range(int(secs / 0.2)):
        r = replies(conv)
        if len(r) >= count: return r[-1]
        time.sleep(0.2)
    return None

def notes(): return glob.glob(DATA + "/notes/*.md")

def pending(): return [x for x in j("GET", "/api/approvals")[1]["items"] if x["status"] == "pending"]

def perms(): return j("GET", "/api/permissions")[1]["items"]

def wait_task(title, want, secs=30):
    """等到這個標題的任務變成 want 狀態，回傳它；等不到回傳最後看到的。"""
    t = None
    for _ in range(int(secs / 0.5)):
        t = next((x for x in j("GET", "/api/tasks")[1]["items"] if x["title"] == title), None)
        if t and t["status"] == want: break
        time.sleep(0.5)
    return t

# 1 一般對話
ev = chat("哈囉")
check("對話：有思考、有文字、有結束", {"user", "thinking", "delta", "done"} <= set(types(ev)), types(ev))
check("對話：文字完整", "".join(e["text"] for e in ev if e["type"] == "delta").startswith("收到：哈囉"), ev)

# 2 提醒（工具直接執行）→ 幾秒內到期
ev = chat("幫我設一個提醒")
tool = [e for e in ev if e["type"] == "tool"]
check("提醒：工具執行成功", len(tool) == 1 and tool[0]["ok"] and "喝水" in tool[0]["summary"], ev)
check("提醒：模型收到結果後回覆", any(e["type"] == "delta" and "好了" in e["text"] for e in ev) or "好了" in "".join(e.get("text", "") for e in ev), ev)
s, r = j("GET", "/api/reminders")
check("提醒：已存入", len(r["items"]) == 1 and r["items"][0]["text"] == "喝水", r)

# 3 過去的時間 → 工具失敗、照實回報
ev = chat("設一個過去的提醒")
tool = [e for e in ev if e["type"] == "tool"]
check("過去時間：工具回報失敗", len(tool) == 1 and not tool[0]["ok"] and "已經過了" in (tool[0]["detail"] or ""), ev)

# 4 目標：一次兩個工具呼叫（id 是字串 "1"）
ev = chat("新增一個目標")
tool = [e for e in ev if e["type"] == "tool"]
check("目標：兩個工具都成功", len(tool) == 2 and all(t["ok"] for t in tool), ev)
s, r = j("GET", "/api/goals")
check("目標：進度已更新為 30", r["items"][0]["progress"] == 30 and r["items"][0]["target_date"] == "2027-03-01", r)

# 5 筆記需要批准
ev = chat("把這個存成筆記")
ap = [e for e in ev if e["type"] == "approval"]
check("筆記：送出批准請求而不是直接執行", len(ap) == 1 and not [e for e in ev if e["type"] == "tool"], ev)
check("筆記：批准前沒有寫檔", glob.glob(DATA + "/notes/*.md") == [])
s, r = j("POST", f"/api/approvals/{ap[0]['approval_id']}/approve")
check("筆記：批准後執行", s == 200 and r["status"] == "approved", r)
files = glob.glob(DATA + "/notes/*.md")
check("筆記：檔案寫在 notes 資料夾內、檔名安全", len(files) == 1 and "/" not in os.path.basename(files[0]) and ".." not in files[0], files)
check("筆記：內容正確", files and open(files[0]).read().startswith("# 會議/記錄 ../x\n\n內容第一行"), files)
s, r = j("POST", f"/api/approvals/{ap[0]['approval_id']}/approve")
check("筆記：不能重複批准", s == 409, (s, r))

# 6 拒絕
ev = chat("再存一次筆記")
ap = [e for e in ev if e["type"] == "approval"]
s, r = j("POST", f"/api/approvals/{ap[0]['approval_id']}/reject")
check("拒絕：狀態為 rejected、沒有多寫檔", r["status"] == "rejected" and len(glob.glob(DATA + "/notes/*.md")) == 1, r)

# 7 背景任務
ev = chat("開一個任務")
check("任務：已排入", any(e["type"] == "tool" and e["ok"] for e in ev), ev)
done = None
for _ in range(40):
    s, r = j("GET", "/api/tasks")
    if r["items"] and r["items"][0]["status"] == "done": done = r["items"][0]; break
    time.sleep(0.5)
check("任務：背景完成並有結果", done is not None and "背景任務" in done["result"], r)

# 8 提醒到期
fired = None
for _ in range(30):
    s, r = j("GET", "/api/reminders")
    if any(x["status"] == "fired" for x in r["items"]): fired = True; break
    time.sleep(0.5)
check("提醒：時間到會觸發", fired, r)
s, st = j("GET", "/api/state")
check("狀態：等你處理的提醒數 = 1", st["waiting"]["reminders"] == 1, st)

# 9 摘要 + 主動建議（要批准）
s, r = j("POST", "/api/brief")
check("摘要：產生成功", s == 200, r)
s, f = j("GET", "/api/feed")
kinds = [x["kind"] for x in f["items"]]
check("動態：有摘要、提醒、任務", {"brief", "reminder", "task"} <= set(kinds), kinds)
s, a = j("GET", "/api/approvals")
pend = [x for x in a["items"] if x["status"] == "pending"]
check("摘要：主動建議進入待批准（origin=brief）", len(pend) == 1 and pend[0]["origin"] == "brief" and pend[0]["tool"] == "add_reminder", a)
s, r = j("POST", f"/api/approvals/{pend[0]['id']}/approve")
s, rm = j("GET", "/api/reminders")
check("摘要：批准後提醒建立", any(x["text"] == "檢查測試目標進度" for x in rm["items"]), rm)

# 10 錯誤處理
ev = chat("這次會 429")
check("429：自動重試後成功", "done" in types(ev), ev)
ev = chat("金鑰壞掉")
check("401：回報清楚的錯誤", ev[-1]["type"] == "error" and "401" in ev[-1]["message"], ev)
ev = chat("回空的")
check("空回覆：回報錯誤", ev[-1]["type"] == "error", ev)
ev = chat("錯誤之後還能繼續聊")
check("錯誤後：連續的 user 訊息被合併、對話可繼續", "done" in types(ev), ev)

# 11 對話串
s, t = j("GET", "/api/thread")
roles = [x["role"] for x in t["items"]]
evtypes = [x["event"]["type"] for x in t["items"] if x["role"] == "event"]
check("對話串：含使用者、助理、事件", {"user", "assistant", "event"} <= set(roles), roles)
check("對話串：事件種類齊全", {"tool", "approval", "decision", "task", "reminder"} <= set(evtypes), evtypes)
check("對話串：不外露 tool 訊息", "tool" not in roles, roles)

# 12 手動新增 / 修改 / 驗證
s, r = j("POST", "/api/reminders", {"text": "手動提醒", "due_at": int(time.time()) + 3600}); check("API：新增提醒", s == 200, r)
s, r = j("POST", "/api/reminders", {"text": "", "due_at": int(time.time()) + 3600}); check("API：空提醒被擋", s == 400, r)
s, r = j("POST", "/api/reminders", {"text": "x", "due_at": 1000}); check("API：過去時間被擋", s == 400, r)
s, r = j("POST", "/api/goals", {"title": "手動目標", "target_date": "亂寫"}); check("API：壞日期被擋", s == 400, r)
s, r = j("PATCH", "/api/goals/1", {"progress": 250}); s2, g = j("GET", "/api/goals")
check("API：進度上限 100", [x for x in g["items"] if x["id"] == 1][0]["progress"] == 100, g)
s, r = j("PUT", "/api/settings", {"brief_time": "25:99"}); check("設定：壞時間被擋", s == 400, r)
s, r = j("PUT", "/api/settings", {"model": "breeze2-8b", "reasoning_effort": "low", "brief_time": "07:30"})
check("設定：儲存成功", s == 200 and r["model"] == "breeze2-8b" and r["brief_time"] == "07:30" and r["reasoning_effort"] == "low", r)
j("PUT", "/api/settings", {"model": "nemotron-lightning", "reasoning_effort": ""})
s, r = j("POST", "/api/chat", {"text": "  "}); check("API：空訊息被擋", s == 400, r)

# 12b 不支援工具的模型：退回純聊天並通知
j("PUT", "/api/settings", {"model": "no-tools"})
ev = chat("不支援工具的模型")
check("無工具模型：退回純聊天並通知", "notice" in types(ev) and "done" in types(ev), ev)
j("PUT", "/api/settings", {"model": "nemotron-lightning"})
s, f = j("GET", "/api/feed")
tk = [x for x in f["items"] if x["kind"] == "task"]
check("動態：任務預覽沒有 Markdown 符號", tk and "#" not in tk[0]["body"] and "*" not in tk[0]["body"], tk)

# 13 語音
s, r = j("POST", "/api/transcribe", b"\x1aE\xdf\xa3fakewebm", headers={"Content-Type": "audio/webm;codecs=opus"}, raw=True)
check("語音：轉出文字並去空白", s == 200 and r["text"] == "語音測試文字", (s, r))

# 14 防護
s, r = j("POST", "/api/brief", None, headers={"Origin": "http://evil.example"}); check("防護：外站來源的 POST 被擋", s == 403, (s, r))
s, r = j("GET", "/api/state", None, headers={"Host": "evil.example:8787"}); check("防護：非本機 Host 被擋（DNS rebinding）", s == 403, (s, r))
s, r = j("POST", "/api/approvals/1/approve", None, headers={"Origin": BASE}); check("防護：同源 POST 通過檢查", s in (200, 409), (s, r))
s, t = req("GET", "/"); check("靜態：首頁可開", s == 200 and "<!doctype html>" in t.lower(), s)
s, t = req("GET", "/../Cargo.toml"); check("靜態：不能讀其他檔案", s == 404, s)

# 15 批准流程：混合、多筆、連按、對話已往下走、對話已刪
conv = j("POST", "/api/conversations")[1]["id"]
ev = chat("一次做兩件事", conv)
ap = [e for e in ev if e["type"] == "approval"]; tool = [e for e in ev if e["type"] == "tool"]
check("混合：一個等批准、另一個照常執行、模型先不回答", len(ap) == 1 and len(tool) == 1 and tool[0]["ok"] and "done" not in types(ev), ev)
j("POST", f"/api/approvals/{ap[0]['approval_id']}/approve")
r = wait_reply(conv, 1)
check("混合：批准後模型接著回答，兩個結果都收到", r and "已存成" in r and "已新增目標" in r, r)
mine = [x["event"].get("summary", "") for x in thread(conv) if x["role"] == "event"]
other = [x["event"].get("summary", "") for x in thread(1) if x["role"] == "event"]
check("事件：只出現在自己的對話", any("混合" in x for x in mine) and not any("混合" in x for x in other), (mine, other))

ev = chat("存兩份", conv)
ap = [e["approval_id"] for e in ev if e["type"] == "approval"]
check("多筆：兩個請求都送出", len(ap) == 2, ev)
j("POST", f"/api/approvals/{ap[0]}/approve")
time.sleep(1)
check("多筆：只決定一個時模型先等", len(replies(conv)) == 1, replies(conv))
j("POST", f"/api/approvals/{ap[1]}/reject")
r = wait_reply(conv, 2)
check("多筆：全部決定後才接著回答，兩個結果都收到", r and "第一份" in r and "拒絕" in r, r)

before = len(notes())
ev = chat("把這個存成筆記", conv)
ap = [e["approval_id"] for e in ev if e["type"] == "approval"][0]
with ThreadPoolExecutor(8) as ex:
    codes = sorted(ex.map(lambda _: j("POST", f"/api/approvals/{ap}/approve")[0], range(8)))
check("連按：同時批准 8 次只執行 1 次", codes == [200] + [409] * 7 and len(notes()) == before + 1, (codes, len(notes()) - before))
check("連按：只接回一個結果、模型照常回答", wait_reply(conv, 3) is not None and len(replies(conv)) == 3, replies(conv))

ev = chat("把這個存成筆記", conv)
ap = [e["approval_id"] for e in ev if e["type"] == "approval"][0]
chat("哈囉", conv)
n = len(replies(conv))
s, r = j("POST", f"/api/approvals/{ap}/approve")
time.sleep(1)
check("已往下聊：批准照樣執行，但不把結果插進後面的對話", r["status"] == "approved" and len(replies(conv)) == n, (r, replies(conv)))
ev = chat("還能繼續聊嗎", conv)
check("已往下聊：之後對話正常", "done" in types(ev), ev)

before = len(notes())
ev = chat("把這個存成筆記", conv)
ap = [e["approval_id"] for e in ev if e["type"] == "approval"][0]
s, r = j("DELETE", f"/api/conversations/{conv}")
s, r = j("POST", f"/api/approvals/{ap}/approve")
s2, a = j("GET", "/api/approvals")
check("刪對話：還沒決定的請求一起消失、不會再執行", s == 409 and not [x for x in a["items"] if x["id"] == ap] and len(notes()) == before, (s, r))

# 16 檔案工具的批准（要在 mcp.json 登記 dev/mock_mcp.py，沒有就略過）
conv = j("POST", "/api/conversations")[1]["id"]
a_dir, b_dir = os.path.realpath(DATA + "/mcp_a"), os.path.realpath(DATA + "/mcp_b")
for d, name, text in ((a_dir, "a.md", "甲檔內容"), (b_dir, "b.md", "乙檔內容")):
    os.makedirs(d, exist_ok=True)
    open(f"{d}/{name}", "w", encoding="utf-8").write(text)
ev = chat(f"讀檔 {a_dir}/a.md", conv)
ap = [e["approval_id"] for e in ev if e["type"] == "approval"]
if not ap:
    print("略過 檔案工具（沒有設定 MCP）")
else:
    info = next(x for x in pending() if x["id"] == ap[0])["info"]
    check("檔案：批准視窗拿得到可以記住的範圍", info["remember_scopes"] == [a_dir] and "讀取" in info["remember_label"], info)
    s, r = j("POST", f"/api/approvals/{ap[0]}/approve_always")
    check("檔案：第一次要問，選「以後都允許」後記下資料夾", r["status"] == "approved" and r["remembered"] == [a_dir], r)
    check("檔案：權限表多一條讀取規則", [(p["kind"], p["scope"]) for p in perms()] == [("fs_read", a_dir)], perms())
    r = wait_reply(conv, 1)
    check("檔案：批准後模型讀到內容", r and "甲檔內容" in r, r)
    ev = chat(f"讀檔 {a_dir}/a.md", conv)
    check("檔案：已允許的資料夾不再問", "approval" not in types(ev) and any(e["type"] == "tool" and e["ok"] for e in ev), ev)
    ev = chat(f"讀檔 {a_dir}/a.md {b_dir}/b.md", conv)
    ap = [e["approval_id"] for e in ev if e["type"] == "approval"]
    check("檔案：多個路徑裡有一個沒允許就要問（不能只看第一個）", len(ap) == 1 and "tool" not in types(ev), ev)
    j("POST", f"/api/approvals/{ap[0]}/reject")
    r = wait_reply(conv, 3)
    check("檔案：拒絕後沒有讀到內容", r and "乙檔內容" not in r, r)
    os.symlink(b_dir, f"{a_dir}/link")
    ev = chat(f"讀檔 {a_dir}/link/b.md", conv)
    check("檔案：已允許的資料夾裡指到外面的連結要問", "approval" in types(ev), ev)

# 17 重複的提醒：到期時同時排好下一次
conv = j("POST", "/api/conversations")[1]["id"]
ev = chat("每天提醒我喝水", conv)
check("重複提醒：工具執行成功、說明裡有週期", any(e["type"] == "tool" and e["ok"] and "每天" in e["summary"] for e in ev), ev)
got = None
for _ in range(30):
    rs = [x for x in j("GET", "/api/reminders")[1]["items"] if x["text"] == "每日喝水"]
    if any(x["status"] == "fired" for x in rs) and any(x["status"] == "pending" for x in rs): got = rs; break
    time.sleep(0.5)
nxt = [x for x in (got or []) if x["status"] == "pending"]
check("重複提醒：到期後多一筆明天的", len(nxt) == 1 and nxt[0]["repeat"] == "daily" and 86000 < nxt[0]["due_at"] - time.time() < 86500, got)
s, r = j("POST", "/api/reminders", {"text": "亂填週期", "due_at": int(time.time()) + 3600, "repeat": "hourly"}); check("重複提醒：不認得的週期被擋", s == 400, r)
s, r = j("POST", "/api/reminders", {"text": "每週開會", "due_at": int(time.time()) + 3600, "repeat": "weekly"}); check("重複提醒：表單可以設週期", s == 200, r)

# 18 排在之後、會重複的任務
ev = chat("開一個排程任務", conv)
check("排程任務：工具執行成功", any(e["type"] == "tool" and e["ok"] and "每週" in e["summary"] for e in ev), ev)
time.sleep(6)
t = [x for x in j("GET", "/api/tasks")[1]["items"] if x["title"] == "每週整理"]
check("排程任務：時間還沒到不會開始", len(t) == 1 and t[0]["status"] == "queued" and t[0]["run_at"] > time.time() and t[0]["repeat"] == "weekly", t)
s, r = j("POST", "/api/tasks", {"title": "每日報告", "instructions": "寫今天的報告", "run_at": time.strftime("%Y-%m-%dT%H:%M"), "repeat": "daily"})
t = []
for _ in range(40):
    t = [x for x in j("GET", "/api/tasks")[1]["items"] if x["title"] == "每日報告"]
    if any(x["status"] == "done" for x in t): break
    time.sleep(0.5)
nxt = [x for x in t if x["status"] == "queued"]
check("排程任務：跑完一次後排好明天的", any(x["status"] == "done" for x in t) and len(nxt) == 1 and 86000 < nxt[0]["run_at"] - time.time() < 86500, t)
s, r = j("POST", "/api/tasks", {"title": "x", "instructions": "y", "repeat": "hourly"}); check("排程任務：不認得的週期被擋", s == 400, r)
for x in j("GET", "/api/tasks")[1]["items"]:
    if x["status"] == "queued": j("POST", f"/api/tasks/{x['id']}/cancel")

# 19 記憶：在一個對話記住的事，別的對話也看得到
ev = chat("請記住我的運動習慣", conv)
check("記憶：工具執行成功", any(e["type"] == "tool" and e["ok"] and "記住" in e["summary"] for e in ev), ev)
mem = j("GET", "/api/memories")[1]["items"]
check("記憶：已存入", len(mem) == 1 and "七點" in mem[0]["text"], mem)
other = j("POST", "/api/conversations")[1]["id"]
chat("你記得什麼", other)
check("記憶：新的對話也看得到", replies(other)[-1] == "記憶=有", replies(other))
j("DELETE", f"/api/memories/{mem[0]['id']}")
chat("你記得什麼", other)
check("記憶：刪掉後就看不到", replies(other)[-1] == "記憶=無", replies(other))
s, r = j("POST", "/api/memories", {"text": "長" * 301}); check("記憶：太長被擋", s == 400, r)

# 20 長對話：較早的內容變成摘要，不是直接丟掉
conv = j("POST", "/api/conversations")[1]["id"]
chat("a" * 16000, conv); chat("b" * 16000, conv)
time.sleep(1.5)
chat("看得到摘要嗎", conv)
check("長對話：模型拿到摘要，較早的原文不再送出", replies(conv)[-1] == "摘要=有，訊息數=4", replies(conv)[-1])
check("長對話：畫面上的紀錄都還在", len([x for x in thread(conv) if x["role"] == "user"]) == 3, len(thread(conv)))
j("POST", f"/api/conversations/{conv}/clear")
chat("看得到摘要嗎", conv)
check("長對話：清除對話後摘要也清掉", replies(conv)[-1].startswith("摘要=無"), replies(conv)[-1])

# 21 每日摘要：第二份會帶著上一份，講過的不再重複
s, r = j("POST", "/api/brief")
top = [x for x in j("GET", "/api/feed")[1]["items"] if x["kind"] == "brief"][0]
check("摘要：第二份看得到上一份，沒有新的事就只說一句", s == 200 and top["body"] == "跟上次一樣，沒有新的事", top)

# 22 從介面管理 MCP server
mock = os.path.join(os.path.dirname(os.path.abspath(__file__)), "mock_mcp.py")
before = {x["name"] for x in j("GET", "/api/mcp")[1]["items"]}
check("MCP：從本機連線可以編輯", j("GET", "/api/mcp")[1]["editable"] is True)
s, r = j("POST", "/api/mcp", {"name": "bad name", "command": "python3", "args": [mock]}); check("MCP：奇怪的名稱被擋", s == 400, r)
s, r = j("POST", "/api/mcp", {"name": "broken", "command": "/nx/no-such-program", "args": []})
check("MCP：連不上的不會存進去", s == 400 and "broken" not in open(DATA + "/mcp.json").read() if os.path.exists(DATA + "/mcp.json") else s == 400, r)
s, r = j("POST", "/api/mcp", {"name": "extra", "command": "python3", "args": [mock]})
check("MCP：新增成功並列出工具數", s == 200 and r["tools"] == 1, r)
saved = json.load(open(DATA + "/mcp.json"))["mcpServers"]
check("MCP：寫進設定檔，原有的還在", "extra" in saved and before <= set(saved), list(saved))
s, r = j("POST", "/api/mcp/extra/test"); check("MCP：測試連線", s == 200 and r["tools"] == 1, r)
s, r = j("DELETE", "/api/mcp/extra")
names = {x["name"] for x in j("GET", "/api/mcp")[1]["items"]}
check("MCP：移除後清單和設定檔都沒有了", s == 200 and names == before and "extra" not in json.load(open(DATA + "/mcp.json"))["mcpServers"], names)

# 23 權限表：加、列、撤銷
for body, why in (({"kind": "fs_read", "scope": "相對/路徑"}, "相對路徑"), ({"kind": "web", "scope": "a b"}, "不像主機名稱"),
                  ({"kind": "tool", "scope": "add_reminder"}, "不是可以免問的工具"), ({"kind": "nope", "scope": "x"}, "沒有這種")):
    s, r = j("POST", "/api/permissions", body); check(f"權限：{why}被擋", s == 400, (s, r))
n = len(perms())
s, r = j("POST", "/api/permissions", {"kind": "fs_write", "scope": DATA + "/x/../w/"})
s2, r2 = j("POST", "/api/permissions", {"kind": "fs_write", "scope": DATA + "/w"})
mine = [p for p in perms() if p["kind"] == "fs_write"]
check("權限：手動加的路徑會整理過，重複的不會多一條", s == 200 and s2 == 200 and len(perms()) == n + 1 and mine[0]["scope"] == os.path.normpath(DATA + "/w"), perms())
s, r = j("DELETE", f"/api/permissions/{mine[0]['id']}"); s2, r2 = j("DELETE", f"/api/permissions/{mine[0]['id']}")
check("權限：可以撤銷，撤銷過的再撤一次是 404", s == 200 and s2 == 404 and len(perms()) == n, (s, s2))

# 24 存筆記：選了「以後都允許」就不再問，撤銷後又會問
conv = j("POST", "/api/conversations")[1]["id"]
ev = chat("把這個存成筆記", conv)
ap = [e["approval_id"] for e in ev if e["type"] == "approval"][0]
info = next(x for x in pending() if x["id"] == ap)["info"]
check("存筆記：批准視窗有「以後都允許」", info["remember_scopes"] == ["save_note"] and info["remember_label"], info)
s, r = j("POST", f"/api/approvals/{ap}/approve_always")
check("存筆記：記下來了", r["status"] == "approved" and r["remembered"] == ["save_note"], r)
wait_reply(conv, 1)
ev = chat("把這個存成筆記", conv)
check("存筆記：之後不再問，直接做", "approval" not in types(ev) and any(e["type"] == "tool" and e["ok"] for e in ev), ev)
j("DELETE", f"/api/permissions/{next(p['id'] for p in perms() if p['scope'] == 'save_note')}")
ev = chat("把這個存成筆記", conv)
ap = [e["approval_id"] for e in ev if e["type"] == "approval"]
check("存筆記：撤銷後又會問", len(ap) == 1, ev)
j("POST", f"/api/approvals/{ap[0]}/reject"); wait_reply(conv, 3)

# 25 上網抓網頁：以網站為單位允許
conv = j("POST", "/api/conversations")[1]["id"]
ev = chat(f"抓網頁 {GATEWAY}/page", conv)
ap = [e["approval_id"] for e in ev if e["type"] == "approval"]
check("抓網頁：第一次連這個網站要問", len(ap) == 1 and "tool" not in types(ev), ev)
info = next(x for x in pending() if x["id"] == ap[0])["info"]
check("抓網頁：可以記住的是網站，不是整個網路", info["remember_scopes"] == ["127.0.0.1"] and "網站" in info["remember_label"], info)
s, r = j("POST", f"/api/approvals/{ap[0]}/approve_always")
if "內部網路" in r["result"]:
    check("抓網頁：預設不抓本機和內部網路的位址", r["status"] == "failed" and r["remembered"] == [], r)
    print("略過 抓網頁的內容（要用 LINK_X_FETCH_PRIVATE=1 啟動）")
    wait_reply(conv, 1)
else:
    check("抓網頁：批准後抓到內容", r["status"] == "approved" and r["remembered"] == ["127.0.0.1"], r)
    r = wait_reply(conv, 1)
    check("抓網頁：模型拿到的是文字，沒有腳本和標籤", r and "網頁測試內容" in r and "第二段 & 符號" in r and "腳本內容" not in r and "<h1>" not in r, r)
    ev = chat(f"抓網頁 {GATEWAY}/redir-out", conv)
    tool = [e for e in ev if e["type"] == "tool"]
    check("抓網頁：允許過的網站不再問", "approval" not in types(ev) and len(tool) == 1 and tool[0]["ok"], ev)
    check("抓網頁：轉到別的網站不會自己跟過去", "轉到別的網站：http://example.org/elsewhere" in replies(conv)[-1], replies(conv)[-1])
ev = chat("抓網頁 file:///etc/passwd", conv)
check("抓網頁：不是 http 的網址直接失敗，不會跳出來問", "approval" not in types(ev) and "失敗：url 要是 http" in replies(conv)[-1], ev)

# 26 全文搜尋和讀 PDF：以資料夾為單位允許
docs = os.path.realpath(DATA + "/docs")
os.makedirs(docs + "/.git", exist_ok=True)
open(docs + "/計畫.txt", "w", encoding="utf-8").write("第一行\n獨角獸計畫的預算是三百萬\n")
open(docs + "/.git/config", "w", encoding="utf-8").write("獨角獸 不該被找到\n")
def tiny_pdf(text):
    objs = [b"<< /Type /Catalog /Pages 2 0 R >>", b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 144] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
            None, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    stream = f"BT /F1 18 Tf 20 100 Td ({text}) Tj ET".encode()
    objs[3] = b"<< /Length %d >>\nstream\n" % len(stream) + stream + b"\nendstream"
    out, offs = bytearray(b"%PDF-1.4\n"), []
    for i, o in enumerate(objs):
        offs.append(len(out)); out += b"%d 0 obj\n" % (i + 1) + o + b"\nendobj\n"
    xref = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objs) + 1) + b"".join(b"%010d 00000 n \n" % o for o in offs)
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objs) + 1, xref)
    return bytes(out)
open(docs + "/report.pdf", "wb").write(tiny_pdf("LinkX PDF test"))
conv = j("POST", "/api/conversations")[1]["id"]
ev = chat(f"全文搜尋 {docs} 獨角獸", conv)
ap = [e["approval_id"] for e in ev if e["type"] == "approval"]
check("全文搜尋：沒允許過的資料夾要問", len(ap) == 1 and "tool" not in types(ev), ev)
s, r = j("POST", f"/api/approvals/{ap[0]}/approve_always")
check("全文搜尋：找到那一行，隱藏資料夾裡的不算", r["remembered"] == [docs] and "計畫.txt:2" in r["result"] and "三百萬" in r["result"] and ".git" not in r["result"], r)
wait_reply(conv, 1)
ev = chat(f"讀PDF {docs}/report.pdf", conv)
tool = [e for e in ev if e["type"] == "tool"]
check("讀 PDF：同一個資料夾允許過，不再問", "approval" not in types(ev) and len(tool) == 1, ev)
if tool and not tool[0]["ok"] and "pdftotext" in (tool[0]["detail"] or ""):
    print("略過 讀 PDF 的內容（這台機器沒有 pdftotext）")
else:
    check("讀 PDF：轉出文字", "LinkX PDF test" in replies(conv)[-1], replies(conv)[-1])
ev = chat(f"讀PDF {docs}/計畫.txt", conv)
tool = [e for e in ev if e["type"] == "tool"]
check("讀 PDF：不是 PDF 的檔案直接失敗", len(tool) == 1 and not tool[0]["ok"], ev)
ev = chat(f"全文搜尋 {os.path.dirname(docs)} 獨角獸", conv)
ap = [e["approval_id"] for e in ev if e["type"] == "approval"]
check("全文搜尋：允許子資料夾不等於允許上一層", len(ap) == 1, ev)
j("POST", f"/api/approvals/{ap[0]}/reject"); wait_reply(conv, 4)

# 27 背景任務用工具
j("POST", "/api/tasks", {"title": "找資料", "instructions": f"工具搜尋 {docs} 獨角獸"})
t = wait_task("找資料", "done")
check("任務用工具：允許過的資料夾直接搜尋，成果附上做過的事", t and t["status"] == "done" and "計畫.txt:2" in t["result"] and "過程：" in t["result"] and "✓ 在 " in t["result"], t)

j("POST", "/api/tasks", {"title": "存成果", "instructions": "工具存檔"})
before, ap = len(notes()), []
for _ in range(60):
    ap = [x for x in pending() if x["origin"] == "task"]
    if ap: break
    time.sleep(0.5)
t = wait_task("存成果", "running", 1)
check("任務用工具：要批准的動作會停下來等，視窗看得到是哪個任務", len(ap) == 1 and ap[0]["task_title"] == "存成果" and ap[0]["tool"] == "save_note" and t["status"] == "running" and len(notes()) == before, (ap, t))
j("POST", f"/api/approvals/{ap[0]['id']}/approve")
t = wait_task("存成果", "done")
check("任務用工具：批准後接著做完", t["status"] == "done" and "已存成" in t["result"] and len(notes()) == before + 1, t)

j("POST", "/api/tasks", {"title": "會被取消", "instructions": "工具存檔"})
before, ap = len(notes()), []
for _ in range(60):
    ap = [x for x in pending() if x["origin"] == "task"]
    if ap: break
    time.sleep(0.5)
t = wait_task("會被取消", "running", 1)
j("POST", f"/api/tasks/{t['id']}/cancel")
s, r = j("POST", f"/api/approvals/{ap[0]['id']}/approve")
check("任務用工具：取消任務後，它在等的請求不能再批准", s == 409 and not [x for x in pending() if x["origin"] == "task"] and len(notes()) == before, (s, r))

j("POST", "/api/tasks", {"title": "亂叫工具", "instructions": "工具亂叫"})
t = wait_task("亂叫工具", "done")
check("任務用工具：沒提供給任務的工具不會被執行", t["status"] == "done" and "背景任務不能用這個工具" in t["result"]
      and not [x for x in j("GET", "/api/reminders")[1]["items"] if x["text"] == "不該出現"], t)

print("\n" + ("全部通過" if not fails else f"{len(fails)} 項失敗：" + "、".join(fails)))
sys.exit(1 if fails else 0)
