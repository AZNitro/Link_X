#!/usr/bin/env python3
"""用無頭瀏覽器實際操作介面並截圖。需要 mock 閘道和 link_x 都在執行，資料庫要是空的。
用法：python3 dev/ui_check.py [截圖資料夾] [網址，預設 http://127.0.0.1:8787]
"""
import sys, time
from playwright.sync_api import sync_playwright

OUT = sys.argv[1] if len(sys.argv) > 1 else "/tmp/shots"
BASE = sys.argv[2] if len(sys.argv) > 2 else "http://127.0.0.1:8787"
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

    # 桌面（寬到看得到左欄對話清單）
    pg = page_for(1440, 900)
    pg.screenshot(path=f"{OUT}/desktop-1-start.png")
    if not pg.locator("#conv-list .conv-item").first.is_visible(): problems.append("桌面：左欄沒有對話清單")
    if pg.locator("#conv-select").is_visible(): problems.append("桌面：寬螢幕不該再出現下拉選單")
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
    # 批准視窗：不管在哪一頁都會自己跳出來，看得到要寫進去的內容
    dlg = pg.locator("#approval")
    if not dlg.is_visible(): problems.append("桌面：要批准的動作沒有跳出視窗")
    detail = pg.inner_text("#approval-detail")
    if "save_note" not in detail or "內容第一行" not in detail: problems.append(f"批准視窗：看不到工具名稱或要寫的內容 {detail!r}")
    if "以後都允許這個動作" not in pg.inner_text("#approval-acts"): problems.append("批准視窗：沒有「以後都允許」")
    pg.screenshot(path=f"{OUT}/desktop-2-approval.png")
    pg.click("#approval-later")
    pg.wait_for_timeout(300)
    if dlg.is_visible(): problems.append("批准視窗：按稍後再說沒有關掉")
    pg.click("aside [data-go=tasks]")
    pg.wait_for_timeout(300)
    pg.screenshot(path=f"{OUT}/desktop-2-waiting.png")
    cnt = pg.inner_text("#count-tasks-side")
    if cnt.strip() != "1": problems.append(f"桌面：任務數字應為 1，實際 {cnt!r}")
    if dlg.is_visible(): problems.append("批准視窗：按過稍後再說的不該自己再跳出來")
    pg.click("#approvals-list .btn-primary")  # 「查看」
    pg.wait_for_timeout(300)
    if not dlg.is_visible(): problems.append("批准視窗：從清單按查看沒有打開")
    pg.click("#approval-acts .btn-primary")  # 批准一次
    pg.wait_for_timeout(900)
    if dlg.is_visible(): problems.append("批准視窗：決定後沒有關掉")
    if pg.locator("#approvals-block").is_visible(): problems.append("桌面：批准後等你決定區塊沒消失")
    if "你批准了" not in pg.inner_text("#thread-items"): problems.append("桌面：批准後對話串沒有更新")
    # 以後都允許 → 權限頁看得到 → 撤銷
    pg.click("aside [data-go=chat]") if pg.locator("aside [data-go=chat]").count() else None
    pg.fill("#input", "把這個存成筆記")
    pg.keyboard.press("Enter")
    dlg.wait_for(state="visible", timeout=20000)
    pg.click("#approval-acts button:has-text('以後都允許')")
    pg.wait_for_timeout(900)
    pg.click("#open-perms")
    pg.wait_for_timeout(300)
    if "存筆記檔" not in pg.inner_text("#perms-list"): problems.append("權限頁：以後都允許的動作沒有出現")
    pg.select_option("#perm-kind", "web")
    pg.fill("#perm-scope", "https://Example.com/a/b")
    pg.click("#perm-form button")
    pg.wait_for_timeout(400)
    if "example.com" not in pg.inner_text("#perms-list"): problems.append("權限頁：手動加的網站沒有出現")
    pg.fill("#perm-scope", "a b")
    pg.click("#perm-form button")
    pg.wait_for_timeout(300)
    if not pg.inner_text("#perm-error").strip(): problems.append("權限頁：填錯沒有顯示原因")
    problems[:] = [x for x in problems if "400 (Bad Request)" not in x]  # 上面故意填錯，瀏覽器會記一筆 400
    pg.screenshot(path=f"{OUT}/desktop-2-perms.png")
    for _ in range(2):
        pg.click("#perms-list button >> nth=0")
        pg.wait_for_timeout(300)
    if "還沒有允許過" not in pg.inner_text("#perms-list"): problems.append("權限頁：撤銷後清單沒有清空")
    pg.keyboard.press("Escape")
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
    pg.fill("#memory-text", "我習慣早上七點運動")
    pg.click("#memory-form button")
    pg.wait_for_timeout(400)
    if "七點運動" not in pg.inner_text("#memories-list"): problems.append("設定：新增的記憶沒有出現")
    if not pg.locator("#mcp-form").is_visible(): problems.append("設定：本機連線應該看得到新增 MCP 的表單")
    pg.locator("#mcp-form").scroll_into_view_if_needed()
    pg.screenshot(path=f"{OUT}/desktop-7-settings-more.png")
    pg.keyboard.press("Escape")
    # 重複提醒：表單選每天，清單上看得到週期
    pg.click("aside [data-go=plan]")
    pg.fill("#reminder-text", "每天喝水")
    pg.select_option("#reminder-repeat", "daily")
    pg.click("#reminder-form button")
    pg.wait_for_timeout(500)
    if "每天" not in pg.inner_text("#reminders-list"): problems.append("桌面：重複提醒沒有顯示週期")
    # 深淺色開關
    pg.click("#theme-switch")
    if pg.evaluate("document.documentElement.dataset.theme") != "light": problems.append("桌面：深淺色開關沒有作用")
    pg.click("aside [data-go=tasks]")
    pg.wait_for_timeout(200)
    pg.screenshot(path=f"{OUT}/desktop-8-light.png")
    pg.click("#theme-switch")
    over = pg.evaluate("document.documentElement.scrollWidth - document.documentElement.clientWidth")
    if over > 0: problems.append(f"桌面：水平溢出 {over}px")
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
    pg.fill("#input", "把這個存成筆記")
    pg.click("#send")
    pg.locator("#approval").wait_for(state="visible", timeout=20000)
    pg.wait_for_timeout(300)
    pg.screenshot(path=f"{OUT}/mobile-3-approval.png")
    box = pg.locator("#approval").bounding_box()
    if box["x"] < 0 or box["x"] + box["width"] > 390: problems.append(f"手機：批准視窗超出畫面 {box}")
    pg.click("#approval-acts button:has-text('拒絕')")
    pg.wait_for_timeout(600)
    pg.close()

    # 中等寬度：兩欄，對話用下拉選單切換
    pg = page_for(1100, 800)
    if not pg.locator("#conv-select").is_visible(): problems.append("中等寬度：應該用下拉選單切換對話")
    pg.screenshot(path=f"{OUT}/medium.png")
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
