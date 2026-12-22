#!/usr/bin/env python3
"""端到端測試：需要先啟動 dev/mock_gateway.py 和 link_x（GB10_LLM_KEY=sk-test）。"""
import json, sys, time, urllib.request, urllib.error, os, glob
from concurrent.futures import ThreadPoolExecutor

BASE = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:8787"
DATA = sys.argv[2] if len(sys.argv) > 2 else "/tmp/pd-data"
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
    s, r = j("POST", f"/api/approvals/{ap[0]}/approve_always")
    check("檔案：第一次要問，選「以後都允許」後記下資料夾", r["status"] == "approved" and r["allowed_roots"] == [a_dir], r)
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

print("\n" + ("全部通過" if not fails else f"{len(fails)} 項失敗：" + "、".join(fails)))
sys.exit(1 if fails else 0)
