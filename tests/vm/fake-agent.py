"""Stand-in for `claude` and `codex` in the M5 VM test (no model, no network).

It reads the MCP configuration the adapter generated in $HOME, exactly where
the real agent would, starts the built-in server it names, and calls tools:
`system_state` and `snapshot_create` at start, then whatever the test types
into the terminal as `call <tool> <json-arguments>`.

Markers are built at run time so the terminal echo of a typed command never
contains them.
"""

import json
import os
import subprocess
import sys
import tomllib

NAME = os.path.basename(sys.argv[0])
HOME = os.environ["HOME"]


def server_command():
    if NAME == "claude":
        with open(os.path.join(HOME, ".claude.json")) as f:
            cfg = json.load(f)["mcpServers"]["neurox"]
    else:
        with open(os.path.join(HOME, ".codex", "config.toml"), "rb") as f:
            cfg = tomllib.load(f)["mcp_servers"]["neurox"]
    return [cfg["command"], *cfg.get("args", [])]


server = subprocess.Popen(
    server_command(), stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
)
next_id = 0


def rpc(method, params=None):
    global next_id
    next_id += 1
    msg = {"jsonrpc": "2.0", "id": next_id, "method": method}
    if params is not None:
        msg["params"] = params
    server.stdin.write(json.dumps(msg) + "\n")
    server.stdin.flush()
    while True:
        line = server.stdout.readline()
        if not line:
            raise SystemExit("mcp server closed")
        reply = json.loads(line)
        if reply.get("id") == next_id:
            return reply


def call(tool, args):
    reply = rpc("tools/call", {"name": tool, "arguments": args})
    return reply.get("result") or {"isError": True, "error": reply.get("error")}


def mark(kind):
    return kind + "_" + NAME.upper()


init = rpc(
    "initialize",
    {
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": {"name": "fake-" + NAME, "version": "0"},
    },
)
server.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
server.stdin.flush()
print(mark("INIT"), init["result"]["serverInfo"]["name"], flush=True)

tools = [t["name"] for t in rpc("tools/list")["result"]["tools"]]
print(mark("TOOLS"), " ".join(sorted(tools)), flush=True)

state = call("system_state", {})
if not state.get("isError") and state["structuredContent"]["memory_total_bytes"] > 0:
    print(mark("STATE_OK"), flush=True)
else:
    print(mark("STATE_FAIL"), json.dumps(state), flush=True)

snap = call("snapshot_create", {"reason": "fake " + NAME})
if not snap.get("isError"):
    print(mark("SNAP_OK"), snap["structuredContent"]["id"], flush=True)
else:
    print(mark("SNAP_FAIL"), json.dumps(snap), flush=True)

for line in sys.stdin:
    parts = line.strip().split(" ", 2)
    if len(parts) < 2 or parts[0] != "call":
        continue
    args = json.loads(parts[2]) if len(parts) > 2 else {}
    result = call(parts[1], args)
    tag = "ERROR" if result.get("isError") else "RESULT"
    print(tag + ":" + parts[1] + ":" + json.dumps(result.get("structuredContent")), flush=True)
