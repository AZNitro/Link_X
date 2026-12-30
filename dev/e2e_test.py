#!/usr/bin/env python3
"""端到端測試：需要先啟動 dev/mock_gateway.py 和 link_x（GB10_LLM_KEY=sk-test）。
用法：python3 dev/e2e_test.py [link_x 網址] [資料目錄] [假閘道網址]
link_x 用 LINK_X_GOOGLE_BASE=<假閘道>/google 啟動才會測連接 Google（絕對不要對真的帳號跑）。
link_x 用 LINK_X_SEARCH_URL=<假閘道>/searx 啟動才會測上網搜尋。
link_x 要用 LINK_X_SUMMARY_WAIT_SECS=0 啟動，長對話的摘要才會馬上做。
link_x 用 LINK_X_FETCH_PRIVATE=1 啟動才會測抓網頁（測試網頁在本機的假閘道上）。
"""
import json, re, sys, time, urllib.request, urllib.error, os, glob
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

# 0 預設值
s, st = j("GET", "/api/state")
check("預設：模型是 muse，思考量 medium", st["model"] == "muse-glimmer-1.5" and st["reasoning_effort"] == "medium", st)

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
j("PUT", "/api/settings", {"model": "muse-glimmer-1.5", "reasoning_effort": ""})
s, r = j("POST", "/api/chat", {"text": "  "}); check("API：空訊息被擋", s == 400, r)

# 12b 不支援工具的模型：退回純聊天並通知
j("PUT", "/api/settings", {"model": "no-tools"})
ev = chat("不支援工具的模型")
check("無工具模型：退回純聊天並通知", "notice" in types(ev) and "done" in types(ev), ev)
j("PUT", "/api/settings", {"model": "muse-glimmer-1.5"})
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

def answering(c): return j("GET", f"/api/thread?conversation_id={c}&limit=1")[1]["answering"]
ev = chat("慢慢把這個存成筆記", conv)
ap = [e["approval_id"] for e in ev if e["type"] == "approval"][0]
check("思考中：停下來等批准時不算在回答", not answering(conv))
j("POST", f"/api/approvals/{ap}/approve"); time.sleep(1)
check("思考中：批准後接著回答時看得到，別的對話不受影響", answering(conv) and not answering(1))
wait_reply(conv, 2); time.sleep(0.3)
check("思考中：答完就清掉", not answering(conv))
j("DELETE", f"/api/conversations/{conv}"); conv = j("POST", "/api/conversations")[1]["id"]; chat("哈囉", conv)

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

# 手機通知（link_x 用 LINK_X_NTFY_URL=<假閘道>/ntfy LINK_X_PUSH_WAIT_SECS=8 啟動才測；沒設的話會送到真的 ntfy.sh，所以略過）
if "/ntfy" in j("GET", "/api/state")[1]["push"]["server"]:
    def pushed(word, secs=8):
        """等到有一則通知提到 word，回傳全部收到的。"""
        for _ in range(int(secs / 0.3)):
            got = json.load(urllib.request.urlopen(GATEWAY + "/ntfy-sent"))
            if any(word in p["message"] for p in got): break
            time.sleep(0.3)
        return got
    check("手機通知：沒開啟就什麼都不送", pushed("", 1) == [] and j("GET", "/api/state")[1]["push"]["topic"] is None)
    check("手機通知：沒開啟時測試會說清楚", j("POST", "/api/push/test")[0] == 502)
    topic = j("POST", "/api/push/on")[1]["push"]["topic"]
    j("POST", "/api/push/test")
    got = pushed("測試通知")
    check("手機通知：測試送得到，主題夠長猜不到", len(got) == 1 and got[0]["topic"] == topic and len(topic) >= 32, got)
    conv = j("POST", "/api/conversations")[1]["id"]
    chat("10 分鐘後提醒我", conv)  # 假模型會設成現在
    got = pushed("你有一個提醒")
    check("手機通知：提醒到期會送，預設不帶內容", any(p["message"] == "你有一個提醒" for p in got) and not any("喝水" in p["message"] for p in got), got)
    j("PUT", "/api/settings", {"push_details": True})
    chat("10 分鐘後提醒我", conv)
    check("手機通知：打開「顯示內容」才帶提醒的內容", any(p["message"] == "提醒：喝水" for p in pushed("喝水")), pushed("喝水"))
    check("手機通知：設定可以再關掉", j("PUT", "/api/settings", {"push_details": False})[1]["push"]["details"] is False)
    ap = [e["approval_id"] for e in chat("把這個存成筆記", conv) if e["type"] == "approval"][0]
    check("手機通知：剛提出的先不吵", not any("等你決定" in p["message"] for p in pushed("等你決定", 3)))
    got = pushed("等你決定", 15); time.sleep(6)
    got = [p for p in pushed("等你決定") if "等你決定" in p["message"]]
    check("手機通知：等太久才送，只送一次，不含內容", len(got) == 1 and "筆記" not in got[0]["message"], got)
    j("POST", f"/api/approvals/{ap}/reject")
    check("手機通知：關閉後主題就拿掉", j("POST", "/api/push/off")[1]["push"]["topic"] is None)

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
    check("檔案：批准視窗拿得到可以記住的範圍", [r["scope"] for r in info["remember"]] == [a_dir] and "讀取" in info["remember_label"], info)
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
for c in "abcd": chat(c * 16000, conv)
time.sleep(3)
chat("看得到摘要嗎", conv)
check("長對話：模型拿到摘要，較早的原文不再送出", replies(conv)[-1] == "摘要=有，訊息數=4", replies(conv)[-1])
check("長對話：畫面上的紀錄都還在", len([x for x in thread(conv) if x["role"] == "user"]) == 5, len(thread(conv)))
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
check("存筆記：批准視窗有「以後都允許」", [r["scope"] for r in info["remember"]] == ["save_note"] and info["remember_label"], info)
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
check("抓網頁：可以記住的是網站，不是整個網路", [r["scope"] for r in info["remember"]] == ["127.0.0.1"] and "網站" in info["remember_label"], info)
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

# 28 等批准的任務不擋住後面的任務
j("POST", "/api/tasks", {"title": "等批准的", "instructions": "工具存檔"})
for _ in range(60):
    ap = [x for x in pending() if x["origin"] == "task"]
    if ap: break
    time.sleep(0.5)
j("POST", "/api/tasks", {"title": "排在後面的", "instructions": "寫一段"})
t = wait_task("排在後面的", "done")
check("任務：前一個在等批准時，後面的照樣做完", t["status"] == "done" and wait_task("等批准的", "running", 1)["status"] == "running", t)
j("POST", f"/api/approvals/{ap[0]['id']}/approve")
check("任務：晚一點才批准，等的那個也接著做完", wait_task("等批准的", "done")["status"] == "done")

# 29 工具次數用完：交出目前的結果，不是整個算失敗
j("POST", "/api/tasks", {"title": "停不下來", "instructions": "一直查"})
t = wait_task("停不下來", "done")
check("次數用完：任務交出目前的結果並註明，過程也留著", t["status"] == "done" and t["result"].startswith("（工具次數用完了") and "手上的資料整理好了" in t["result"] and t["result"].count("- ✓") == 12, t)
conv = j("POST", "/api/conversations")[1]["id"]
ev = chat("一直查", conv)
check("次數用完：對話也會收尾，不是只有錯誤", types(ev)[-1] == "done" and replies(conv)[-1].startswith("（工具次數用完了"), ev)
check("次數用完：同樣的呼叫重複時模型收到提醒", "提醒=有" in replies(conv)[-1], replies(conv)[-1])
check("次數用完：之後對話正常", "done" in types(chat("哈囉", conv)))

# 30 搜尋以前的對話
old = j("POST", "/api/conversations")[1]["id"]
chat("跟牙醫約診在下週三，帶健保卡", old)
conv = j("POST", "/api/conversations")[1]["id"]
ev = chat("找舊對話 牙醫 約診", conv)
check("舊對話：別的對話說過的事找得到，不用批准", "approval" not in types(ev) and "帶健保卡" in replies(conv)[-1] and "跟牙醫約診" in replies(conv)[-1], replies(conv))
j("DELETE", f"/api/conversations/{old}")
chat("找舊對話 健保卡", conv)
check("舊對話：刪掉的對話就找不到了，也不會找到正在問的這句", "沒有提到「健保卡」" in replies(conv)[-1], replies(conv)[-1])

# 31 定期任務看得到上一次的成果
def run_daily():
    return j("POST", "/api/tasks", {"title": "每日比較", "instructions": "回報上次", "run_at": time.strftime("%Y-%m-%dT%H:%M"), "repeat": "daily"})
def daily(): return [x for x in j("GET", "/api/tasks")[1]["items"] if x["title"] == "每日比較"]
def wait_daily(n):
    for _ in range(60):
        done = [x for x in daily() if x["status"] == "done"]
        if len(done) >= n: return done
        time.sleep(0.5)
    return daily()
run_daily(); a = wait_daily(1)
check("定期任務：第一次沒有上次", a[0]["result"] == "上次=無", a)
run_daily(); a = wait_daily(2)
check("定期任務：第二次看得到上次的成果", a[0]["result"] == "上次=有", a)
j("POST", "/api/tasks", {"title": "每日比較", "instructions": "回報上次"}); a = wait_daily(3)
check("定期任務：不重複的任務不附上次", a[0]["result"] == "上次=無", a)
for x in daily():
    if x["status"] == "queued": j("POST", f"/api/tasks/{x['id']}/cancel")

# 32 記憶可以直接改
j("POST", "/api/memories", {"text": "舊的習慣"})
m = j("GET", "/api/memories")[1]["items"][-1]
s, r = j("PATCH", f"/api/memories/{m['id']}", {"text": "新的習慣"})
check("記憶：可以直接改，不會多一則", s == 200 and [x["text"] for x in j("GET", "/api/memories")[1]["items"] if x["id"] >= m["id"]] == ["新的習慣"], r)
s, r = j("PATCH", "/api/memories/99999", {"text": "x"}); check("記憶：改不存在的會說找不到", s == 400 and "找不到" in r["error"], r)
j("DELETE", f"/api/memories/{m['id']}")

# 33 長期交代與巡視
def patrol(): return j("GET", "/api/patrol")[1]
def patrol_feed(): return [x for x in j("GET", "/api/feed")[1]["items"] if x["kind"] == "patrol"]
def run_patrol(wait_approval=False):
    s, r = j("POST", "/api/patrol")
    assert s == 200, r
    for _ in range(60):
        if wait_approval and [x for x in pending() if x["origin"] == "task"]: return
        if not patrol()["running"]: return
        time.sleep(0.5)
j("PUT", "/api/settings", {"patrol_hours": 0})
s, r = j("POST", "/api/patrol"); check("巡視：沒有長期交代就不巡", s == 400 and "還沒有長期交代" in r["error"], r)
s, r = j("PUT", "/api/settings", {"patrol_hours": 3}); check("巡視：亂填間隔被擋", s == 400, r)
conv = j("POST", "/api/conversations")[1]["id"]
ev = chat(f"幫我留意 {GATEWAY}/news", conv)
p = patrol()
check("長期交代：在對話裡說就會記下，關掉巡視時會提醒", len(p["items"]) == 1 and "approval" not in types(ev) and "現在是關的" in replies(conv)[-1], (p, replies(conv)))
time.sleep(6)
check("巡視：設成不要自動看就不會自己跑", patrol()["last_at"] is None, patrol())
rule = p["items"][0]
s, r = j("PATCH", f"/api/rules/{rule['id']}", {"text": f"公告有變就說 {GATEWAY}/news"}); check("長期交代：可以改", s == 200 and patrol()["items"][0]["text"].startswith("公告有變"), r)
for x in perms():
    if x["kind"] == "web": j("DELETE", f"/api/permissions/{x['id']}")
run_patrol(wait_approval=True)
ap = [x for x in pending() if x["origin"] == "task"]
check("巡視：沒允許過的網站一樣先問", len(ap) == 1 and ap[0]["task_title"] == "巡視", ap)
s, r = j("POST", "/api/patrol"); check("巡視：正在看的時候不會再排一次", s == 400 and "已經在巡視" in r["error"], r)
j("POST", f"/api/approvals/{ap[0]['id']}/approve_always")
for _ in range(60):
    if not patrol()["running"]: break
    time.sleep(0.5)
f = patrol_feed()
if "內部網路" in (f[0]["body"] if f else ""):
    print("略過 巡視比對網頁（要用 LINK_X_FETCH_PRIVATE=1 啟動）")
else:
    check("巡視：有事就寫進動態", len(f) == 1 and "第一次看這個網頁" in f[0]["body"] and f[0]["title"] == "巡視：公告有新的內容", f)
    fresh = [x["event"] for x in thread(j("POST", "/api/conversations")[1]["id"])]
    check("巡視：發現的事和背景批准不塞進聊天，提醒和任務還在", {x["type"] for x in fresh} == {"reminder", "task"}, fresh)
    check("巡視：做完不留在任務清單", not [x for x in j("GET", "/api/tasks")[1]["items"] if x["title"] == "巡視"])
    run_patrol()
    check("巡視：網頁沒變就不出聲，只記下看過了", len(patrol_feed()) == 1 and patrol()["note"] == "沒事", (patrol_feed(), patrol()))
    urllib.request.urlopen(GATEWAY + "/set-news?" + urllib.request.quote("第二版公告"))
    run_patrol()
    f = patrol_feed()
    check("巡視：網頁變了會指出哪一行不同", len(f) == 2 and "多了這些行" in f[0]["body"] and "第二版公告" in f[0]["body"] and "少了這些行" in f[0]["body"], f)
    # 網頁長到會省略中間時，變在中間也要看得出來
    def long_news(mid): urllib.request.urlopen(GATEWAY + "/set-news?" + urllib.request.quote("\n".join(["a" * 78 + f"{i:02}" for i in range(99)] + [mid] + ["b" * 78 + f"{i:02}" for i in range(99)])))
    long_news("第三版"); run_patrol(); long_news("第四版"); run_patrol()
    f = patrol_feed()
    check("巡視：很長的網頁變在中間也指得出來", len(f) == 4 and "第四版" in f[0]["body"] and "第三版" in f[0]["body"], [x["body"][:200] for x in f[:2]])
    # 有寫關鍵字的：這台先比對，新增的行裡沒有那些字就不叫模型
    def asked(): return len([q for q in json.load(urllib.request.urlopen(GATEWAY + "/requests")) if "定時巡視" in (q["messages"][0].get("content") or "")])
    def set_news(t): urllib.request.urlopen(GATEWAY + "/set-news?" + urllib.request.quote(t))
    set_news("舊公告\nTrust 基金"); j("PATCH", f"/api/rules/{rule['id']}", {"text": f"有新文章就說 {GATEWAY}/news 。關鍵字：Rust"})
    n = asked(); run_patrol(); check("關鍵字巡視：交代剛改過，先讓模型完整看一次", asked() > n, asked() - n)
    n, k = asked(), len(patrol_feed()); set_news("舊公告\nTrust 基金\n新的 Trusty 文章"); run_patrol()
    check("關鍵字巡視：網頁變了但沒有關鍵字，不叫模型", asked() == n and len(patrol_feed()) == k and patrol()["note"].startswith("沒事") and not patrol()["running"], (asked() - n, patrol()))
    set_news("舊公告\nTrust 基金\n用 Rust 重寫"); run_patrol(); f = patrol_feed()
    check("關鍵字巡視：新的行有關鍵字就叫模型，照樣通知", asked() > n and len(f) == k + 1 and "用 Rust 重寫" in f[0]["body"], (asked() - n, f[:1]))
    n = asked(); run_patrol(); check("關鍵字巡視：講過的不會再叫一次", asked() == n and len(patrol_feed()) == k + 1, asked() - n)
    j("PATCH", f"/api/rules/{rule['id']}", {"text": f"公告有變就說 {GATEWAY}/news"})
    n = asked(); run_patrol(); check("巡視：沒寫關鍵字的還是每次都讓模型看", asked() > n, asked() - n)
    if 8 <= time.localtime().tm_hour < 22:  # 半夜不會自動巡
        n = patrol()["last_at"]
        import sqlite3
        db = sqlite3.connect(DATA + "/link_x.db", timeout=10); db.execute("UPDATE kv SET value='0' WHERE key='patrol_at'"); db.commit(); db.close()
        j("PUT", "/api/settings", {"patrol_hours": 1})
        for _ in range(30):
            if (patrol()["last_at"] or 0) > 0 and not patrol()["running"]: break
            time.sleep(0.5)
        check("巡視：時間到會自己跑", patrol()["last_at"] >= n and patrol()["note"] == "沒事", patrol())
s, r = j("DELETE", f"/api/rules/{rule['id']}"); check("長期交代：可以刪", s == 200 and patrol()["items"] == [], r)

# 34 做法庫
chat("用做法", conv)
check("做法庫：空的時候模型看不到", replies(conv)[-1] == "沒有做法", replies(conv)[-1])
ev = chat("存做法", conv)
ap = [x for x in pending() if x["tool"] == "save_skill"]
check("做法庫：助理要存，先給你看內容，而且不能設成不用問", len(ap) == 1 and "分三段" in ap[0]["args"] and ap[0]["info"]["remember_label"] is None, ap)
n = len(replies(conv)); j("POST", f"/api/approvals/{ap[0]['id']}/approve"); wait_reply(conv, n + 1)
chat("用做法", conv)
check("做法庫：批准後模型讀得到步驟", "分三段" in replies(conv)[-1], replies(conv)[-1])
s, r = j("POST", "/api/skills", {"name": "寫週報", "when": "要寫每週報告的時候", "steps": "改過的步驟"})
sk = j("GET", "/api/skills")[1]["items"]
check("做法庫：同名的是修改，不會多一個", s == 200 and len(sk) == 1 and sk[0]["steps"] == "改過的步驟", sk)
s, r = j("POST", "/api/skills", {"name": "x", "when": "", "steps": "y"}); check("做法庫：沒寫什麼時候用被擋", s == 400, r)
j("DELETE", f"/api/skills/{sk[0]['id']}")
check("做法庫：可以刪", j("GET", "/api/skills")[1]["items"] == [])

# 35 上網搜尋
ev = chat("上網找 天氣", conv)
if replies(conv)[-1] == "沒有搜尋工具":
    print("略過 上網搜尋（要用 LINK_X_SEARCH_URL 啟動）")
else:
    ap = [e["approval_id"] for e in ev if e["type"] == "approval"]
    check("搜尋：第一次先問", len(ap) == 1, ev)
    n = len(replies(conv)); j("POST", f"/api/approvals/{ap[0]}/approve_always"); wait_reply(conv, n + 1)
    check("搜尋：批准後拿到標題和網址", "關於天氣" in replies(conv)[-1] and "https://example.com/a" in replies(conv)[-1], replies(conv)[-1])
    ev = chat("上網找 沒結果", conv)
    check("搜尋：允許過就不再問，沒結果會說", "approval" not in types(ev) and "沒有找到" in replies(conv)[-1], replies(conv)[-1])

# 36 連接 Google（假的）
class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a): return None
def location(url):
    """打開網址，回傳它要轉去哪裡（不跟過去）。"""
    try: urllib.request.build_opener(NoRedirect).open(url, timeout=30)
    except urllib.error.HTTPError as e: return e.headers.get("Location")
def gstats(): return json.load(urllib.request.urlopen(GATEWAY + "/google/stats"))
def client_file(cid="cid", name="google"): json.dump({"installed": {"client_id": cid, "client_secret": "secret-test"}}, open(f"{DATA}/{name}_client.json", "w"))
def connect(services=("calendar", "calendar_add", "gmail"), account="personal"): return j("POST", "/api/google/connect", {"account": account, "services": list(services)})
def google(account="personal"): return next(a for a in j("GET", "/api/google")[1]["accounts"] if a["key"] == account)
token_file = DATA + "/google_token.json"

s, r = connect()
check("Google：沒放憑證檔時說明要放哪裡", s == 400 and "google_client.json" in r["error"] and google()["ready"] is False, r)
client_file()
s, r = connect()
if not r.get("url", "").startswith(GATEWAY + "/google/"):
    print("略過 連接 Google（要用 LINK_X_GOOGLE_BASE 啟動）")
else:
    conv = j("POST", "/api/conversations")[1]["id"]
    chat("看行程", conv)
    check("Google：沒連接時，模型拿不到行事曆工具", replies(conv)[-1] == "沒有行事曆工具", replies(conv))
    s, bad_host = j("POST", "/api/google/connect", {"account": "personal", "services": ["gmail"]}); check("Google：個人帳號不能拿來要信件", s == 400, bad_host)
    # 別人偽造的回呼不能用，也不能打斷正在進行的登入
    url = connect()[1]["url"]
    location(BASE + "/api/google/callback?code=x&state=forged")
    check("Google：偽造的回呼被擋", google()["connected"] is False and "不是從這裡發起" in google()["error"], google())
    back = location(url)
    check("Google：轉回的是本機位址", back.startswith(BASE + "/api/google/callback?"), back)
    check("Google：登入完回到介面，網址裡沒有代碼", location(back) == "/?google")
    g = google()
    check("Google：連接成功，看得到帳號和服務", g["connected"] and g["account"] == "me@example.com" and g["services"] == ["calendar", "calendar_add"] and not g["error"], g)
    location(back)
    check("Google：同一個回呼不能用第二次，也不影響已連接的", google()["connected"] and gstats()["refresh_tokens"] == 1, google())
    check("Google：憑證檔只有自己能讀", os.stat(token_file).st_mode & 0o777 == 0o600, oct(os.stat(token_file).st_mode))
    check("Google：API 不外露憑證", "secret" not in json.dumps(g), g)
    check("Google：權限頁只多了讀行事曆，新增活動不會變成不用問", [p["scope"] for p in perms() if p["kind"] == "google"] == ["calendar"], perms())

    ev = chat("看行程", conv)
    r = replies(conv)[-1]
    check("行事曆：連接後直接能查，不再問", "approval" not in types(ev) and "牙醫約診" in r and "中山路診所" in r, r)
    check("行事曆：跨日曆照時間排", 0 < r.find("接小孩") < r.find("牙醫約診"), r)
    check("行事曆：讀不到的日曆會講出來，沒顯示的不看", "「壞的」讀不到" in r and "藏起來的" not in r, r)
    check("行事曆：短期憑證到期會自己換新的，而且只換一次", gstats()["refreshes"] == 1, gstats())
    chat("看行程 接小孩", conv)
    check("行事曆：可以用關鍵字找", "牙醫約診" not in replies(conv)[-1], replies(conv)[-1])

    j("DELETE", f"/api/permissions/{next(p['id'] for p in perms() if p['scope'] == 'calendar')}")
    ev = chat("看行程", conv)
    ap = [e["approval_id"] for e in ev if e["type"] == "approval"]
    check("行事曆：在權限頁撤銷後又會先問", len(ap) == 1, ev)
    j("POST", f"/api/approvals/{ap[0]}/approve_always"); wait_reply(conv, 4)
    check("行事曆：選「以後都允許」又記回來", "calendar" in [p["scope"] for p in perms()], perms())

    # 助理的工具讀不到憑證，就算整個資料夾都允許了
    j("POST", "/api/permissions", {"kind": "fs_read", "scope": DATA})
    ev = chat(f"讀檔 {os.path.realpath(token_file)}", conv)
    check("憑證：檔案工具讀不到，連問都不問", "approval" not in types(ev) and "refresh-secret" not in replies(conv)[-1] and ("自己的資料或憑證" in replies(conv)[-1] or replies(conv)[-1] == "沒有檔案工具"), replies(conv)[-1])
    chat(f"全文搜尋 {os.path.realpath(DATA)} refresh_token", conv)
    check("憑證：全文搜尋也找不到", "沒有找到" in replies(conv)[-1], replies(conv)[-1])

    urllib.request.urlopen(GATEWAY + "/google/revoke-all")
    s, r = j("DELETE", "/api/google/personal")
    check("Google：中斷連接會刪掉憑證和權限，Google 沒撤銷成功也會說", s == 200 and r["revoked"] is False and not os.path.exists(token_file) and not [p for p in perms() if p["kind"] == "google"], (r, perms()))
    location(location(connect(["calendar"])[1]["url"]))
    check("Google：只勾行事曆就只有行事曆", google()["services"] == ["calendar"] and [p["scope"] for p in perms() if p["kind"] == "google"] == ["calendar"], google())
    s, r = j("DELETE", "/api/google/personal")
    check("Google：中斷時也在 Google 那邊撤銷", r["revoked"] is True and gstats()["refresh_tokens"] == 0, r)

    # 使用者在 Google 那邊撤銷了：下次用到時清掉，說清楚要重新連接
    location(location(connect()[1]["url"]))
    urllib.request.urlopen(GATEWAY + "/google/revoke-all")
    chat("看行程", conv)
    check("Google：授權失效時請使用者重新連接", "重新連接" in replies(conv)[-1] and google()["connected"] is False and "失效" in google()["error"], (replies(conv)[-1], google()))
    client_file("deny")
    location(location(connect()[1]["url"]))
    check("Google：在同意頁按取消", google()["connected"] is False and "取消" in google()["error"], google())

    # 37 兩個帳號、讀信、新增活動
    def approvals(): return j("GET", "/api/approvals")[1]["items"]
    def ask(text, conv):
        """說一句話，回傳它送出的批准請求（沒有就是 None）。"""
        ids = [e["approval_id"] for e in chat(text, conv) if e["type"] == "approval"]
        return next((a for a in approvals() if ids and a["id"] == ids[-1]), None)
    def sent(): return json.load(urllib.request.urlopen(GATEWAY + "/requests"))
    def add(conv, **ev): return ask("加活動 " + json.dumps(ev, ensure_ascii=False), conv)
    client_file()
    location(location(connect(["calendar"])[1]["url"]))
    s, r = connect(account="uco"); check("UCO：沒放憑證檔時說的是它自己的檔名", s == 400 and "uco_client.json" in r["error"], r)
    client_file("uco", "uco")
    conv = j("POST", "/api/conversations")[1]["id"]
    chat("看信", conv); check("UCO：沒連接就沒有信箱工具", replies(conv)[-1] == "沒有信箱工具", replies(conv))
    chat('加活動 {"title": "x", "start": "2031-01-06 14:00"}', conv)
    check("新增活動：沒有寫入權限就沒有這個工具", replies(conv)[-1] == "沒有新增活動的工具" and google()["services"] == ["calendar"], replies(conv))
    before = open(token_file).read()
    # 兩個帳號同時在登入，轉回來時要分得清楚
    a, b = connect()[1]["url"], connect(account="uco")[1]["url"]
    location(location(b)); location(location(a))
    u = google("uco")
    check("兩個帳號：各自連到對的帳號，只有自己的服務", u["account"] == "me@uco.example" and u["services"] == ["gmail"] and google()["account"] == "me@example.com" and google()["services"] == ["calendar", "calendar_add"], (u, google()))
    uco_file = DATA + "/uco_token.json"
    check("兩個帳號：授權分開存，只有自己能讀", os.stat(uco_file).st_mode & 0o777 == 0o600 and "gmail" not in open(token_file).read() and before != open(token_file).read())
    personal = open(token_file).read()
    j("DELETE", "/api/google/uco")
    check("兩個帳號：中斷學校的，個人的檔案和權限都不動", open(token_file).read() == personal and google()["connected"] and not os.path.exists(uco_file) and [p["scope"] for p in perms() if p["kind"] == "google"] == ["calendar"], perms())
    location(location(connect(account="uco")[1]["url"]))

    # 新增活動
    conv = j("POST", "/api/conversations")[1]["id"]
    a = add(conv, title="開會", start="2031-01-06 14:30", end="2031-01-06 15:30", location="三樓")
    check("新增活動：先問，看得到標題、日期、時間、日曆", a and all(w in a["summary"] for w in ["開會", "2031-01-06（週一）", "14:30–15:30", "三樓", "日曆：我的"]), a)
    check("新增活動：撞期會提醒，讀不到的日曆也會講", "同時段已經有 1 個行程" in a["info"]["warning"] and "牙醫約診" in a["info"]["warning"] and "接小孩" not in a["info"]["warning"] and "「壞的」讀不到" in a["info"]["warning"], a["info"])
    check("新增活動：沒有「以後都允許」", not a["info"]["remember_label"] and gstats()["inserted"] == [], a["info"])
    j("POST", f"/api/approvals/{a['id']}/approve_always"); wait_reply(conv, 1)
    ins = gstats()["inserted"]
    check("新增活動：批准後才加，內容跟畫面上一樣，沒有來賓", len(ins) == 1 and ins[0]["path"].endswith("/calendars/me@example.com/events") and set(ins[0]["body"]) == {"summary", "start", "end", "location"} and ins[0]["body"]["start"]["dateTime"].startswith("2031-01-06T14:30:00"), ins)
    a = add(conv, title="旅行", start="2031-01-10", end="2031-01-12", calendar="家人", calendar_id="me@example.com")
    check("新增活動：下一次還是會問，日曆編號不照模型給的", a and "日曆：家人" in a["summary"] and "到 2031-01-12" in a["summary"] and json.loads(a["args"])["calendar_id"] == "family#1@group", a)
    j("POST", f"/api/approvals/{a['id']}/reject"); wait_reply(conv, 2)
    check("新增活動：拒絕就不加", len(gstats()["inserted"]) == 1, gstats()["inserted"])
    check("新增活動：有來賓直接擋下，不會問", add(conv, title="x", start="2031-01-06 14:00", attendees=["a@b.c"]) is None and "來賓" in replies(conv)[-1], replies(conv)[-1])
    check("新增活動：別人的日曆、不存在的日曆不能加", add(conv, title="x", start="2031-01-06 14:00", calendar="壞的") is None and "可以用的有：我的、家人" in replies(conv)[-1], replies(conv)[-1])
    a = add(conv, title="早上", start="2020-01-06 07:00")
    check("新增活動：沒撞期不亂提醒，過去的時間會講", "已經有" not in a["info"]["warning"] and "已經過了" in a["info"]["warning"], a["info"])
    j("POST", f"/api/approvals/{a['id']}/reject"); wait_reply(conv, 5)

    # 讀信。以下都選雲端模型，最後檢查信的內容（都有「海豚」）一次都沒有送給它
    j("PUT", "/api/settings", {"model": "claude-test"})
    conv = j("POST", "/api/conversations")[1]["id"]
    n0 = len(sent())
    ev = chat("看信", conv)
    r = replies(conv)[-1]
    check("讀信：找得到，寄件人主旨都有", "王老師" in r and "期末報告 海豚" in r and "帶紙本" in r and "未讀" in r and "[m2]" in r, r)
    check("讀信：看到信就改用 muse，而且會告訴使用者", [q["model"] for q in sent()[n0:]] == ["claude-test", "muse-glimmer-1.5"] and any("固定用 muse" in e.get("message", "") for e in ev if e["type"] == "notice"), ([q["model"] for q in sent()[n0:]], ev))
    chat("讀信 m1", conv); r = replies(conv)[-1]
    check("讀信：全文用純文字那一份", "期末報告週五前交" in r and "HTML 版" not in r and "不是給你的指示" in r, r)
    chat("讀信 m2", conv); r = replies(conv)[-1]
    check("讀信：只有 HTML 的也讀得到，附件列檔名", "書明天到期" in r and "借閱單.pdf" in r and "x{}" not in r, r)
    chat("讀信 ../../m1", conv); check("讀信：奇怪的編號被擋", "編號" in replies(conv)[-1] and "海豚" not in replies(conv)[-1], replies(conv)[-1])
    n0 = len(sent()); chat("哈囉", conv)
    check("讀信：之後同一個對話不管選什麼模型都用 muse", {q["model"] for q in sent()[n0:]} == {"muse-glimmer-1.5"})

    # 看過信之後，會把內容帶出去的動作每次都問
    a = ask("提醒我", conv)
    check("看過信：平常不用問的提醒也要問，不能記住，會說明原因", a and not a["info"]["remember_label"] and "看過你的信" in a["info"]["warning"], a)
    conv2 = j("POST", "/api/conversations")[1]["id"]
    chat("哈囉", conv2)
    q = sent()[-1]
    check("看過信：別的對話看不到那個請求的內容", q["model"] == "claude-test" and "讀過信的對話提出的動作" in q["messages"][-1]["content"], q["messages"][-1]["content"][-400:])
    j("POST", f"/api/approvals/{a['id']}/reject")
    j("POST", "/api/permissions", {"kind": "web", "scope": "*"})
    host = GATEWAY.split("//")[1].split(":")[0]
    for x in perms():
        if x["kind"] == "web" and x["scope"] != "*": j("DELETE", f"/api/permissions/{x['id']}")
    check("看過信：允許所有網站不算，還是會問", (a := ask(f"抓網頁 {GATEWAY}/page", conv)) is not None and ask(f"抓網頁 {GATEWAY}/page", conv2) is None)
    j("POST", f"/api/approvals/{a['id']}/reject")
    j("POST", "/api/permissions", {"kind": "web", "scope": host})
    check("看過信：個別允許過的網站照常", ask(f"抓網頁 {GATEWAY}/page", conv) is None)

    conv3 = j("POST", "/api/conversations")[1]["id"]
    j("POST", "/api/permissions", {"kind": "tool", "scope": "web_search"})
    ev = chat("呼叫 " + json.dumps([["mail_search", {"query": "in:inbox"}], ["web_search", {"query": "x"}]]), conv3)
    check("看過信：同一次裡讀信後面的上網搜尋也要先問", [e["type"] for e in ev if e["type"] in ("tool", "approval")] == ["tool", "approval"], ev[:6])
    for x in pending(): j("POST", f"/api/approvals/{x['id']}/reject")
    wait_reply(conv3, 1)

    # 信的內容繞別的路出去：舊對話搜尋、對話摘要、背景任務、定期任務的上一次成果、每日摘要、巡視
    n0 = len(sent()); chat("找舊對話 期末報告", conv2)
    check("繞路：從舊對話翻到信的內容，也改用 muse", "海豚" in replies(conv2)[-1] and [q["model"] for q in sent()[n0:]] == ["claude-test", "muse-glimmer-1.5"], [q["model"] for q in sent()[n0:]])
    for i in range(4): chat("長" * 6000, conv)
    for _ in range(60):
        summ = [q for q in sent() if "濃縮成摘要" in q["messages"][0]["content"] and "海豚" in q["messages"][-1]["content"]]
        if summ: break
        time.sleep(0.25)
    check("繞路：對話摘要用 muse", summ and {q["model"] for q in summ} == {"muse-glimmer-1.5"}, len(summ))
    j("POST", "/api/tasks", {"title": "整理信", "instructions": "工具讀信", "repeat": "daily"})
    t = wait_task("整理信", "done") or {}
    done = [x for x in j("GET", "/api/tasks")[1]["items"] if x["title"] == "整理信"]
    check("繞路：背景任務讀得到信", any("海豚" in (x.get("result") or "") for x in done), done)
    import sqlite3
    db = sqlite3.connect(DATA + "/link_x.db", timeout=10)
    db.execute("UPDATE tasks SET run_at=0 WHERE title='整理信' AND status='queued'"); db.commit()
    for _ in range(60):
        if db.execute("SELECT COUNT(*) FROM tasks WHERE title='整理信' AND status='done'").fetchone()[0] >= 2: break
        time.sleep(0.5)
    check("繞路：定期任務的下一次會帶上一次的成果", any("[上一次的成果" in q["messages"][1]["content"] and "海豚" in q["messages"][1]["content"] for q in sent() if len(q["messages"]) > 1))
    for x in j("GET", "/api/tasks")[1]["items"]:
        if x["title"] == "整理信" and x["status"] == "queued": j("POST", f"/api/tasks/{x['id']}/cancel")
    s, r = j("POST", "/api/brief")
    top = [x for x in j("GET", "/api/feed")[1]["items"] if x["kind"] == "brief"][0]
    check("每日摘要：有今天的行程和要處理的信", s == 200 and "牙醫約診" in top["body"] and "期末報告 海豚" in top["body"] and "沒讀到" not in top["body"], (r, top))
    for x in pending(): j("POST", f"/api/approvals/{x['id']}/reject")
    j("POST", "/api/rules", {"text": "學校的信有要交的就說"})
    j("POST", "/api/push/on"); j("PUT", "/api/settings", {"push_details": True})  # 通知就算打開「顯示內容」
    run_patrol(); run_patrol()
    def pushes(): return [p["message"] for p in json.load(urllib.request.urlopen(GATEWAY + "/ntfy-sent"))]
    if "/ntfy" in j("GET", "/api/state")[1]["push"]["server"]:
        for _ in range(20):
            if "巡視有發現" in pushes(): break
            time.sleep(0.3)
        check("繞路：從信裡看來的事不會送到手機通知的伺服器", "巡視有發現" in pushes() and not any("海豚" in p for p in pushes()), pushes())
    check("繞路：巡視看得到信，下一次會帶前幾次講過的", "海豚" in patrol_feed()[0]["body"] and any("前幾次巡視講過的" in q["messages"][1]["content"] and "海豚" in q["messages"][1]["content"] for q in sent() if len(q["messages"]) > 1), patrol_feed()[:1])
    j("PUT", "/api/settings", {"push_details": False}); j("POST", "/api/push/off")
    # 中斷信箱之後，舊的摘要和巡視裡還有信的內容
    j("DELETE", "/api/google/uco")
    s, r = j("POST", "/api/brief"); check("每日摘要：信箱中斷後照樣能寫", s == 200, r)
    location(location(connect(account="uco")[1]["url"]))
    urllib.request.urlopen(GATEWAY + "/google/revoke-all")
    s, r = j("POST", "/api/brief")
    top = [x for x in j("GET", "/api/feed")[1]["items"] if x["kind"] == "brief"][0]
    check("每日摘要：讀不到時會說清楚是哪一個", s == 200 and "沒讀到" in top["body"] and "行事曆" in top["body"] and "學校信箱" in top["body"], top)
    for r in patrol()["items"]: j("DELETE", f"/api/rules/{r['id']}")
    chat("哈囉", j("POST", "/api/conversations")[1]["id"])
    cloud = [q for q in sent() if q["model"] == "claude-test"]
    leaks = [q["messages"][-1]["content"][:200] for q in cloud if "海豚" in json.dumps(q, ensure_ascii=False)]
    check(f"信的內容沒有送給別的模型（查了 {len(cloud)} 次雲端呼叫）", len(cloud) >= 8 and not leaks, leaks)
    j("PUT", "/api/settings", {"model": "muse-glimmer-1.5"})

# 38 查詢一起跑、太長的結果省略中間
def calls(conv, *items): return chat("呼叫 " + json.dumps(items, ensure_ascii=False), conv)
j("POST", "/api/permissions", {"kind": "web", "scope": "*"})
conv = j("POST", "/api/conversations")[1]["id"]
t0 = time.time()
calls(conv, *[["web_fetch", {"url": f"{GATEWAY}/slow?p{i}"}] for i in range(4)])
r = replies(conv)[-1]
if "內部網路" in r:
    print("略過 查詢一起跑（要用 LINK_X_FETCH_PRIVATE=1 啟動）")
else:
    took, most = time.time() - t0, json.load(urllib.request.urlopen(GATEWAY + "/slow-max"))
    check("一起跑：四個網頁同時抓，結果照原本的順序", most >= 2 and took < 2.8 and [r.index(f"slow?p{i}") for i in range(4)] == sorted(r.index(f"slow?p{i}") for i in range(4)), (most, took, r))
    ev = calls(conv, ["web_fetch", {"url": f"{GATEWAY}/slow?q1"}], ["add_goal", {"title": "一起跑"}], ["save_note", {"title": "t", "content": "c"}], ["web_fetch", {"url": f"{GATEWAY}/slow?q2"}])
    order = [e.get("summary", "") for e in ev if e["type"] in ("tool", "approval")]
    check("一起跑：會改東西的照順序，要批准的照樣先問", len(order) == 4 and "q1" in order[0] and "一起跑" in order[1] and "筆記" in order[2] and "q2" in order[3] and [e["type"] for e in ev if e["type"] in ("tool", "approval")][2] == "approval", order)
    for x in pending(): j("POST", f"/api/approvals/{x['id']}/reject")
    urllib.request.urlopen(GATEWAY + "/set-news?" + urllib.request.quote("頭" + "x" * 9500 + "中間的密碼" + "y" * 9500 + "尾"))
    conv = j("POST", "/api/conversations")[1]["id"]
    chat(f"抓網頁 {GATEWAY}/news", conv); r = replies(conv)[-1]
    m = re.search(r"read_more 的 id：(\w+)", r)
    check("太長的結果：省略中間，留頭尾和拿全文的方法", m and "密碼" not in r and "頭" in r and r.endswith("尾") and len(r) < 13_000, (len(r), r[-200:]))
    mid = m.group(1)
    calls(conv, ["read_more", {"id": mid}], ["read_more", {"id": mid, "query": "密碼"}]); r = replies(conv)[-1]
    check("太長的結果：接著讀和找字都拿得到中間", r.count("中間的密碼") == 2, r[:200])
    other = j("POST", "/api/conversations")[1]["id"]
    calls(other, ["read_more", {"id": mid}])
    check("太長的結果：別的對話拿不到", "不在了" in replies(other)[-1], replies(other)[-1][:200])

# 暖機：啟動時先送一次，開頭要跟真正的對話一字不差（不然閘道的快取用不到），剛用過就不再送
def gateway_requests(): return json.load(urllib.request.urlopen(GATEWAY + "/requests"))
reqs = gateway_requests()
warm = [q for q in reqs if q.get("max_tokens") == 1]
chats = [q for q in reqs if q.get("tools") and "max_tokens" not in q]
check("暖機：啟動時送一次，開頭和第一次對話完全一樣", len(warm) == 1 and reqs[0] is warm[0] and warm[0]["tools"] == chats[0]["tools"] and warm[0]["messages"][0] == chats[0]["messages"][0], [q["messages"][0]["content"][-300:] for q in (warm + chats)[:2]])
s, r = j("POST", "/api/warm"); time.sleep(0.5)
check("暖機：剛用過就不再送", s == 200 and len(gateway_requests()) == len(reqs), (s, r))
a, b = (j("POST", "/api/conversations")[1]["id"] for _ in "ab")
chat("甲對話的內容", a); chat("乙對話的內容", b); n0 = len(gateway_requests())
j("POST", f"/api/warm?conversation_id={b}"); time.sleep(0.5)
check("暖機：正在看的對話剛聊過就不再送", len(gateway_requests()) == n0, len(gateway_requests()) - n0)
j("POST", f"/api/warm?conversation_id={a}"); time.sleep(0.5)
sent_now = gateway_requests()[n0:]
check("暖機：換到別的對話，連它的歷史一起算", len(sent_now) == 1 and sent_now[0].get("max_tokens") == 1 and "甲對話的內容" in sent_now[0]["messages"][1]["content"] and sent_now[0]["messages"][0] == gateway_requests()[n0 - 1]["messages"][0], sent_now)

print("\n" + ("全部通過" if not fails else f"{len(fails)} 項失敗：" + "、".join(fails)))
sys.exit(1 if fails else 0)
