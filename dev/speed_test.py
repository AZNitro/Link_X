"""量每一輪對話的速度（用真的閘道）。
用法：python3 dev/speed_test.py <Link_X 網址> <Link_X 的記錄檔> [每句之間等幾秒，預設 61]
句子之間等超過一分鐘，才量得到「時間變了」對快取的影響。會新增目標和提醒，請用測試用的資料夾跑。"""
import json, re, sys, time, urllib.request
BASE, LOG = sys.argv[1], sys.argv[2]
GAP = float(sys.argv[3]) if len(sys.argv) > 3 else 61
TURNS = ["用一句話說明什麼是快取", "再用一句話舉個生活中的例子", "新增一個目標「讀完一本書」，然後把它的進度更新到 10%，最後提醒我明天早上 9 點看書。一件做完再做下一件。",
         "我剛才設了什麼目標？", "用一句話鼓勵我"]

def post(path, body):
    r = urllib.request.Request(BASE + path, json.dumps(body).encode(), {"Content-Type": "application/json"})
    return urllib.request.urlopen(r, timeout=600)

conv = json.load(post("/api/conversations", {}))["id"]
seen = len(open(LOG, encoding="utf-8").read())
calls = []
for i, text in enumerate(TURNS):
    if i: time.sleep(GAP)
    t0 = time.time()
    events = [json.loads(l[5:]) for l in post("/api/chat", {"text": text, "conversation_id": conv}).read().decode().splitlines() if l.startswith("data:")]
    log = open(LOG, encoding="utf-8").read()
    lines = [l for l in log[seen:].splitlines() if l.startswith("LLM ")]
    seen = len(log)
    print(f"── 第 {i + 1} 句，共 {time.time() - t0:.1f} 秒：{text[:20]}", [e["message"] for e in events if e["type"] == "error"] or "")
    for l in lines:
        print("   ", l[4:])
        calls.append([float(x) if x != "?" else 0 for x in re.search(r"輸入(\S+) 快取(\S+) 輸出(\S+) 第一個字([\d.]+)秒 全部([\d.]+)秒", l).groups()])
n = len(calls)
avg = [sum(c[k] for c in calls) / n for k in range(5)]
print(f"平均 {n} 次呼叫：輸入 {avg[0]:.0f}、快取 {avg[1]:.0f}、輸出 {avg[2]:.0f}、第一個字 {avg[3]:.2f} 秒、全部 {avg[4]:.2f} 秒")
