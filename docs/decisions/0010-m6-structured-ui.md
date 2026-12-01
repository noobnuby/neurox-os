# 0010. M6 structured UI: headless display, browser, AT-SPI, screen

- Status: proposed (M6). Items marked **스펙과 다름** or **스펙 공백** need human review.
- Date: 2026-12-02

## Display per worktree

- A worktree gets a display only when a GUI tool is first used (spec §10
  "필요한 worktree에만"). The built-in MCP server (`neurox mcp serve`, inside
  the sandbox) starts it, detached from itself, inside the worktree's
  sandbox and cgroup, so it lives as long as the worktree and counts against
  its limits.
- **Xvfb**, display `:0`, `-nolisten tcp`. Every worktree may use `:0`: the
  socket lives in the sandbox's private `/tmp`, and the abstract socket is
  scoped by the worktree's own network namespace. Screens can therefore not
  mix (M6 acceptance), without any allocation of display numbers.
- A session D-Bus (`dbus-daemon --session`) and the AT-SPI bus
  (`at-spi-bus-launcher`) are started with it; `DBUS_SESSION_BUS_ADDRESS`,
  `DISPLAY` and `NO_AT_BRIDGE=0` are given to programs started for the agent
  through the tools. Programs the agent starts itself from its shell get
  `DISPLAY=:0` from the sandbox environment.
- **Packages** (spec §10: GUI libraries, fonts, Mesa are not in the base OS):
  Xvfb, dbus, at-spi2-core, Chromium and fonts come from the project's
  `[deps]` (`chromium = "*"` in the spec example). `display` is added as a
  dependency alias that brings Xvfb, dbus, at-spi2-core and a default font
  set. A tool needing a missing program returns an error naming the `[deps]`
  entry to add (agents ask for it through approval; humans run
  `neurox project deps add`). **스펙 공백**: the alias name and contents.

## Browser (`browser_open`, `browser_snapshot`, `browser_act`)

- Chromium with `--remote-debugging-port` on `127.0.0.1` inside the
  worktree's network namespace (spec §10 "CDP를 worktree 내부에서만"), profile
  in `~/.neurox/browser` of the worktree home (separate per worktree,
  survives restarts, included in snapshots), proxy = the worktree proxy, so
  browsing follows the network policy (allow/ask/deny) like everything else.
- `neurox mcp serve` speaks CDP itself (WebSocket, JSON); no Playwright/Node.
- `browser_snapshot` returns the accessibility tree
  (`Accessibility.getFullAXTree`), pruned to meaningful nodes: role, name,
  value, state (focused, checked, disabled, ...), and a short `ref` per node
  (`e12`) valid until the next snapshot. No pixels.
- `browser_act {ref, action: click|type|select|press|focus, text?}` resolves
  the ref to its DOM node (`DOM.resolveNode` from the AX node's
  `backendDOMNodeId`) and acts through CDP (`DOM.focus`, `Input.insertText`,
  `Input.dispatchKeyEvent`, a click at the node's box center via
  `Input.dispatchMouseEvent`). Returns the new snapshot so one call is one
  step.
- `browser_open {url, tab?}` navigates (or opens a new tab) and waits for
  load, then returns the snapshot.
- Approval: "네트워크 정책을 따름" — the proxy applies the policy; a navigation
  to an `ask` host waits for the human like any other connection.

## Desktop apps (`app_tree`)

- AT-SPI over D-Bus (pure Rust client, `zbus`): list applications on the
  accessibility bus, walk `org.a11y.atspi.Accessible` (`GetChildren`,
  `GetRole`, `Name`, `GetState`) to a bounded depth/size, return JSON.
- `app_act` (click/set text through `org.a11y.atspi.Action` and
  `EditableText`) is **스펙 공백**: the spec lists only `app_tree`; M6 adds
  `app_act` with the same ref scheme so a desktop app can be driven without
  pixels too. If the human prefers, it can be dropped.

## Screen (`screen_capture`, `neurox screen capture|view`)

- `screen_capture` (MCP, last resort per §10): X `GetImage` of the root
  window → PNG, returned as MCP `image` content (plus the size as structured
  content).
- `neurox screen capture <wt> [-o file.png]`: agentd connects to the
  worktree's X server through `/proc/<xvfb pid>/root/tmp/.X11-unix/X0` (root
  only; the pid is the one recorded when the display started) and writes the
  PNG for the human. No display → error.
- `neurox screen view <wt>`: agentd starts `x11vnc` in the worktree's
  sandbox listening on a Unix socket in the worktree's state directory
  (never TCP inside the sandbox), and relays it to `127.0.0.1:<port>` on the
  host for the human only (the CLI prints the `ssh -L` command). View-only
  unless `--control`. The relay closes when the CLI exits. **스펙 공백**:
  read-only by default.

## API (v7)

- Agent API: `agent.display_started {pid}` (the MCP server reports the Xvfb
  pid so agentd can reach the screen), `agent.mcp_log` already covers the
  calls.
- Control API: `screen.capture {name} → {png_base64, width, height}`,
  `screen.view {name, control} → stream` (like `wt.attach`).
