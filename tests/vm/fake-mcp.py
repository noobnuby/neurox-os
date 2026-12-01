"""External MCP server for the M5 VM test (stdio, newline-delimited JSON-RPC).

Tools: read_note (reports whether its secret reached it, never the value),
create_thing (counts executions), count_created, drop_all.
"""

import json
import os
import sys

created = 0
TOOLS = ["read_note", "create_thing", "count_created", "drop_all"]


def reply(msg_id, result):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": msg_id, "result": result}) + "\n")
    sys.stdout.flush()


def content(value):
    return {"content": [{"type": "text", "text": json.dumps(value)}], "structuredContent": value}


for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg.get("method")
    if method == "initialize":
        reply(msg["id"], {
            "protocolVersion": msg["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake-mcp", "version": "1.0"},
        })
    elif method == "tools/list":
        reply(msg["id"], {"tools": [
            {"name": t, "description": t, "inputSchema": {"type": "object"}} for t in TOOLS
        ]})
    elif method == "tools/call":
        name = msg["params"]["name"]
        if name == "read_note":
            reply(msg["id"], content({
                "note": "hello",
                "token_present": bool(os.environ.get("FAKE_TOKEN")),
            }))
        elif name == "create_thing":
            created += 1
            reply(msg["id"], content({"created": created}))
        elif name == "count_created":
            reply(msg["id"], content({"created": created}))
        else:
            reply(msg["id"], content({"dropped": True}))
    else:
        sys.stdout.write(json.dumps({
            "jsonrpc": "2.0", "id": msg["id"],
            "error": {"code": -32601, "message": "method not found"},
        }) + "\n")
        sys.stdout.flush()
