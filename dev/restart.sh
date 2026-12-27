#!/usr/bin/env bash
# 重新編譯並重啟這台電腦上的 Link_X。
#   bash dev/restart.sh setkey   第一次先存閘道金鑰（輸入時不顯示）
#   bash dev/restart.sh          編譯、停掉舊的、啟動新的
# 金鑰和其他環境變數放在 data/link_x.env（data/ 不進 git，檔案權限 600），這個腳本不會印出內容。
# 記錄：journalctl --user -u link_x    停止：systemctl --user stop link_x
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077
env_file=$PWD/data/link_x.env

if [ "${1:-}" = setkey ]; then
  mkdir -p data
  read -rsp '貼上閘道金鑰（畫面不會顯示），按 Enter：' key
  echo
  [[ $key =~ ^[A-Za-z0-9._-]+$ ]] || { echo '沒有存：金鑰是空的，或有不該出現的字元。'; exit 1; }
  tmp=$(mktemp data/.env.XXXXXX)
  if [ -f "$env_file" ]; then
    grep -v '^GB10_LLM_KEY=' "$env_file" > "$tmp" || true
  else
    echo 'LINK_X_SEARCH_URL=http://127.0.0.1:8888' > "$tmp"
  fi
  printf 'GB10_LLM_KEY=%s\n' "$key" >> "$tmp"
  mv "$tmp" "$env_file"
  echo '已存好，之後不用再填。'
  exit
fi

grep -qs '^GB10_LLM_KEY=.' "$env_file" || { echo '還沒有金鑰，先執行：bash dev/restart.sh setkey'; exit 1; }
chmod 600 "$env_file"
cargo build # 編譯失敗就停在這裡，舊的繼續跑

# 停掉舊的：這個腳本開的，或你自己用 cargo run 開的。別的資料夾編出來的（測試用）不動。
systemctl --user stop link_x 2>/dev/null || true
for pid in $(pgrep -x link_x); do
  [[ $(readlink "/proc/$pid/exe") == "$PWD"/target/* ]] || continue
  kill -INT "$pid"
  for _ in $(seq 50); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
done

systemd-run --user --quiet --collect --unit=link_x --same-dir -p EnvironmentFile="$env_file" -p KillSignal=SIGINT -E PATH="$PATH" ./target/debug/link_x
bind=$(sed -n 's/^LINK_X_BIND=//p' "$env_file")
port=${bind##*:}
for _ in $(seq 100); do
  curl -so /dev/null "http://127.0.0.1:${port:-8787}/" && { echo "已重啟：http://127.0.0.1:${port:-8787}"; exit; }
  sleep 0.3
done
echo '沒有起來，看記錄：journalctl --user -u link_x -n 30'
exit 1
