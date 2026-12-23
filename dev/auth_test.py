#!/usr/bin/env python3
"""登入檢查：需要一個設了 LINK_X_TOKEN 的 link_x。用法：python3 dev/auth_test.py <網址> <密語>"""
import json, sys, urllib.request, urllib.error

BASE, TOKEN = sys.argv[1], sys.argv[2]
fails = []

def req(method, path, body=None, cookie=None):
    h = {"Content-Type": "application/json"}
    if cookie: h["Cookie"] = cookie
    r = urllib.request.Request(BASE + path, data=json.dumps(body or {}).encode() if method != "GET" else None, method=method, headers=h)
    try:
        with urllib.request.urlopen(r, timeout=30) as resp: return resp.status, resp.headers.get("Set-Cookie", "")
    except urllib.error.HTTPError as e: return e.code, ""

def check(name, cond, detail=""):
    print(("ok   " if cond else "FAIL ") + name + ("" if cond else f"  → {detail}"))
    if not cond: fails.append(name)

check("沒登入不能用", req("GET", "/api/state")[0] == 401)
check("密語不對不能登入", req("POST", "/api/login", {"token": TOKEN + "x"})[0] == 401)
s, setc = req("POST", "/api/login", {"token": TOKEN})
cookie = setc.split(";")[0]
check("登入成功，cookie 裡不是密語", s == 200 and cookie.startswith("link_x=") and TOKEN not in setc and len(cookie) > 60, setc)
check("登入後可以用", req("GET", "/api/state", cookie=cookie)[0] == 200)
check("拿密語本身當 cookie 不行", req("GET", "/api/state", cookie=f"link_x={TOKEN}")[0] == 401)
s2, setc2 = req("POST", "/api/login", {"token": TOKEN})
check("每次登入的編號都不同", setc2.split(";")[0] != cookie)
req("POST", "/api/logout", cookie=cookie)
check("登出後舊 cookie 失效", req("GET", "/api/state", cookie=cookie)[0] == 401)
check("另一個裝置的登入不受影響", req("GET", "/api/state", cookie=setc2.split(";")[0])[0] == 200)

print("\n" + ("全部通過" if not fails else f"{len(fails)} 項失敗：" + "、".join(fails)))
sys.exit(1 if fails else 0)
