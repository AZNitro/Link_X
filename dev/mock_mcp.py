#!/usr/bin/env python3
"""開發用的假 MCP filesystem server（stdio）：只有 read_multiple_files，真的去讀檔。
在 <資料目錄>/mcp.json 登記成 "filesystem"，端到端測試就會多跑檔案批准的情境。
"""
import json, sys

TOOL = {"name": "read_multiple_files", "description": "讀取多個檔案",
        "inputSchema": {"type": "object", "properties": {"paths": {"type": "array", "items": {"type": "string"}}}, "required": ["paths"]}}

for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg: continue  # 通知不用回
    if msg["method"] == "initialize":
        result = {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "mock", "version": "0"}}
    elif msg["method"] == "tools/list":
        result = {"tools": [TOOL]}
    else:
        text = "\n".join(open(p, encoding="utf-8").read() for p in msg["params"]["arguments"]["paths"])
        result = {"content": [{"type": "text", "text": text}]}
    print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)
