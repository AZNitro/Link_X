#!/usr/bin/env python3
"""用無頭瀏覽器實際操作介面並截圖。需要 mock 閘道和 link_x 都在執行。"""
import sys, time
from playwright.sync_api import sync_playwright

BASE = "http://127.0.0.1:8787"
OUT = sys.argv[1] if len(sys.argv) > 1 else "/tmp/shots"
problems = []

with sync_playwright() as p:
    b = p.chromium.launch(executable_path="/usr/bin/google-chrome", args=["--no-sandbox"])

    def page_for(w, h, scheme="light", scale=1):
        ctx = b.new_context(viewport={"width": w, "height": h}, color_scheme=scheme, device_scale_factor=scale, locale="zh-TW", timezone_id="Asia/Taipei")
        pg = ctx.new_page()
        pg.on("console", lambda m: problems.append(f"console {m.type}: {m.text}") if m.type in ("error", "warning") else None)
        pg.on("pageerror", lambda e: problems.append(f"pageerror: {e}"))
        pg.goto(BASE)
        pg.wait_for_selector("#app:not([hidden])")
        pg.wait_for_timeout(600)
        return pg

    # 桌面
    pg = page_for(1280, 820)
    pg.screenshot(path=f"{OUT}/desktop-1-start.png")
    pg.fill("#input", "幫我設一個提醒")
    pg.keyboard.press("Enter")
    pg.locator('#send', has_text='送出').wait_for(timeout=20000)
    pg.wait_for_timeout(400)
    txt = pg.inner_text("#thread-items")
    if "喝水" not in txt or "好了" not in txt: problems.append("桌面：送出提醒後對話串沒有出現工具結果或回覆")
    pg.fill("#input", "把這個存成筆記")
    pg.keyboard.press("Enter")
    pg.locator('#send', has_text='送出').wait_for(timeout=20000)
    pg.wait_for_timeout(400)
    if pg.locator("#thread-items .note.waiting").count() < 1: problems.append("桌面：對話串沒有出現等你決定")
    pg.click("aside [data-go=tasks]")
    pg.wait_for_timeout(300)
    pg.screenshot(path=f"{OUT}/desktop-2-waiting.png")
    cnt = pg.inner_text("#count-tasks-side")
    if cnt.strip() != "1": problems.append(f"桌面：任務數字應為 1，實際 {cnt!r}")
    pg.click("#approvals-list .btn-primary")
    pg.wait_for_timeout(700)
    if pg.locator("#approvals-block").is_visible(): problems.append("桌面：批准後等你決定區塊沒消失")
    if "你批准了" not in pg.inner_text("#thread-items"): problems.append("桌面：批准後對話串沒有更新")
    # 任務：用表單新增一個，等背景完成後展開
    pg.click("#task-new-toggle")
    pg.fill("#task-title", "整理下週的讀書計畫")
    pg.fill("#task-instructions", "每天兩小時，週末休息")
    pg.click("#task-form button[type=submit]")
    pg.locator("#tasks-list .status.done").first.wait_for(timeout=30000)
    if pg.locator("#task-form").is_visible(): problems.append("桌面：新增任務後表單沒有收起")
    pg.click("#tasks-list button.row-title >> nth=0")
    pg.wait_for_timeout(200)
    pg.screenshot(path=f"{OUT}/desktop-3-task.png")
    pg.click("aside [data-go=plan]")
    pg.fill("#goal-title", "三月前讀完《訊號與系統》")
    pg.fill("#goal-date", "2027-03-01")
    pg.click("#goal-form button")
    pg.wait_for_timeout(500)
    if "訊號與系統" not in pg.inner_text("#goals-list"): problems.append("桌面：新增目標沒有出現")
    pg.screenshot(path=f"{OUT}/desktop-4-plan.png")
    pg.click("aside [data-go=feed]")
    pg.wait_for_timeout(200)
    pg.screenshot(path=f"{OUT}/desktop-5-feed.png")
    pg.click("#open-settings")
    pg.wait_for_timeout(500)
    opts = pg.locator("#set-model option").all_inner_texts()
    if "breeze2-8b" not in opts or "breeze-asr-25" in opts: problems.append(f"設定：模型清單不對 {opts}")
    pg.screenshot(path=f"{OUT}/desktop-6-settings.png")
    pg.keyboard.press("Escape")
    # 鍵盤焦點看得見
    pg.keyboard.press("Tab")
    pg.close()

    # 手機
    pg = page_for(390, 844, scale=2)
    pg.screenshot(path=f"{OUT}/mobile-1-chat.png")
    for tab in ("feed", "tasks", "plan"):
        pg.click(f".tabbar [data-go={tab}]")
        pg.wait_for_timeout(250)
        pg.screenshot(path=f"{OUT}/mobile-2-{tab}.png")
        over = pg.evaluate("document.documentElement.scrollWidth - document.documentElement.clientWidth")
        if over > 0: problems.append(f"手機 {tab}：水平溢出 {over}px")
    pg.click(".tabbar [data-go=chat]")
    over = pg.evaluate("document.documentElement.scrollWidth - document.documentElement.clientWidth")
    if over > 0: problems.append(f"手機 chat：水平溢出 {over}px")
    pg.close()

    # 深色 + 特大字（模擬頭戴裝置瀏覽器）
    pg = page_for(1280, 820, scheme="dark")
    pg.evaluate("document.documentElement.dataset.size='1.3'")
    pg.click("aside [data-go=plan]")
    pg.wait_for_timeout(300)
    pg.screenshot(path=f"{OUT}/dark-large.png")
    pg.close()
    b.close()

print("\n".join(problems) if problems else "介面檢查沒有發現問題")
sys.exit(1 if problems else 0)
