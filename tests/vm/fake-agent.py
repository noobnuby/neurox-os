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

def nodes(tree):
    yield tree
    for child in tree.get("children", []):
        yield from nodes(child)


def find(snapshot, role, name):
    for n in nodes(snapshot["tree"]):
        if n.get("role") == role and name in (n.get("name") or ""):
            return n["ref"]
    raise SystemExit(f"no {role} named {name!r} in {json.dumps(snapshot)[:2000]}")


def texts(snapshot):
    return " | ".join(n.get("name") or "" for n in nodes(snapshot["tree"]))


def browse(tool, args):
    result = call(tool, args)
    if result.get("isError"):
        raise SystemExit(f"{tool} failed: {json.dumps(result)[:2000]}")
    return result["structuredContent"]


def login(base, user):
    """Fill in and submit the form from accessibility snapshots only."""
    snap = browse("browser_open", {"url": base + "/login"})
    snap = browse("browser_act", {"ref": find(snap, "textbox", "Username"), "action": "type", "text": user})
    snap = browse("browser_act", {"ref": find(snap, "textbox", "Password"), "action": "type", "text": "pw-" + user})
    snap = browse("browser_act", {"ref": find(snap, "button", "Log in"), "action": "click"})
    if "Welcome " + user not in texts(snap):
        snap = browse("browser_snapshot", {})
    if "Welcome " + user in texts(snap):
        print(mark("LOGIN_OK") + "_" + user, flush=True)
    else:
        print(mark("LOGIN_FAIL"), texts(snap)[:1000], flush=True)


def whoami(base):
    snap = browse("browser_open", {"url": base + "/whoami"})
    print(mark("WHOAMI"), texts(snap)[:500], flush=True)


for line in sys.stdin:
    parts = line.strip().split(" ", 2)
    try:
        if parts[0] == "login" and len(parts) == 3:
            login(parts[1], parts[2])
            continue
        if parts[0] == "whoami" and len(parts) == 2:
            whoami(parts[1])
            continue
    except SystemExit as e:
        print(mark("STEP_FAIL"), str(e)[:2000], flush=True)
        continue
    if len(parts) < 2 or parts[0] != "call":
        continue
    args = json.loads(parts[2]) if len(parts) > 2 else {}
    result = call(parts[1], args)
    tag = "ERROR" if result.get("isError") else "RESULT"
    print(tag + ":" + parts[1] + ":" + json.dumps(result.get("structuredContent")), flush=True)
