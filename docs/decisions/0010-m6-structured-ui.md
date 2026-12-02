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
  `DISPLAY` and `ACCESSIBILITY_ENABLED=1` are given to programs started for the agent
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

## Decisions in implementation (part A: inside the sandbox)

- **No `display` bundle alias** (**스펙과 다름** from the design above). A
  lock has one package per `[deps]` entry (`project.lock`, `lock::covers`),
  and an alias expanding to several packages would change the lock format.
  The GUI tools instead name the plain nixpkgs packages they need, one
  `[deps]` entry each:
  - `xvfb = "*"`: required for every GUI tool (`Xvfb` is also accepted as
    the name).
  - `chromium = "*"`: `browser_*` (`chrome` is also accepted).
  - `dejavu_fonts = "*"` (or any font package): readable text on screen;
    the accessibility tree works without fonts.
  - `dbus = "*"`, `at-spi2-core = "*"`: the session and accessibility buses
    for desktop apps (`app_tree`). Without them the display still starts,
    with a warning.

  A missing program is a tool error naming the entry to add.
- **Display**: `neurox mcp serve` starts `Xvfb :0 -screen 0 1280x800x24
  -nolisten tcp -ac` in its own process group (`process_group(0)`, no
  `unsafe`), output to `~/.neurox/display/xvfb.log`, and records pids in
  `~/.neurox/display/state.json` (under a `flock`). A server answering on
  `/tmp/.X11-unix/X0` is reused; recorded pids are trusted only if
  `/proc/<pid>` is alive and its command line names the program (pids of
  an earlier sandbox are reused in a new pid namespace). Xvfb's pid is
  reported with `agent.display_started` once per MCP server process (again
  if it changes).
- **D-Bus**: our own bus config (`~/.neurox/display/session.conf`) because
  nixpkgs' dbus reads `session.conf` from `/etc`, which the sandbox may
  lack. It listens on `~/.neurox/display/bus` only, and lists the
  profile's `share/dbus-1/services` so services are activatable.
- **AT-SPI**: `at-spi-bus-launcher --launch-immediately`. Profiles merge
  only `bin lib include share etc`, not `libexec`, so the launcher is found
  through the `Exec=` line of the profile's `org.a11y.Bus` D-Bus service
  file. Its own a11y bus uses `/run/current-system/sw/bin/dbus-daemon`
  (nixpkgs build flag).
- **Fonts**: `~/.neurox/display/fonts.conf` lists the `share/fonts` of the
  profiles in `PATH` and includes `/etc/fonts/fonts.conf` if present;
  programs on the display get `FONTCONFIG_FILE`.
- **Browser**: always headed on Xvfb (no headless fallback), so
  `screen_capture` and `neurox screen` show it. Flags:
  `--remote-debugging-address=127.0.0.1 --remote-debugging-port=9222
  --user-data-dir=~/.neurox/browser --no-sandbox
  --proxy-server=http://127.0.0.1:3128 --force-renderer-accessibility
  --no-first-run --no-default-browser-check --disable-gpu
  --disable-dev-shm-usage --password-store=basic`. Stale `Singleton*` lock
  files are removed before a launch (only when nothing answers on the
  port). Loopback hosts bypass the proxy (Chromium's default), so servers
  of the worktree are reachable.
- **CDP**: one WebSocket per page target (`tokio-tungstenite` without TLS
  features), `/json/version`, `/json/list`, `PUT /json/new` over a small
  HTTP/1.1 client. No `--remote-allow-origins`, so web pages cannot open
  the DevTools socket themselves.
- **Tools**: `browser_open {url, new_tab?, tab?}`, `browser_snapshot
  {tab?}`, `browser_act {ref?, action, text?, tab?}` (`press` works without
  a ref, on the focused element), `browser_tabs {}`, `screen_capture {}`.
  `type` replaces the field's content. After an action, a navigation that
  starts within 500 ms is waited for (load event, 30 s), and the new
  snapshot is returned. Snapshots keep role, name, value, `checked
  pressed expanded selected` (also when false), `focused disabled required
  readonly invalid modal` (when true), `level url hasPopup`; they drop
  ignored nodes, nameless `generic/none/presentation`, inline text boxes
  and text repeating its parent's name, and stop at 1500 nodes
  (`truncated`).
- **Screen**: the capture code is the crate `neurox-screen`
  (`capture_png(socket)`), shared with agentd (`neurox screen capture`).
  The call log records `[image image/png, N bytes base64]`, not the pixels.
- **보안 경계 변경**: Chromium's own sandbox is off (`--no-sandbox`); the
  worktree sandbox is the boundary. The DevTools port and the X server are
  reachable only inside the worktree's network namespace and `/tmp`; Xvfb
  runs with `-ac` (no X authorization) for the same reason.
## Decisions in implementation (part B: agentd screen, CLI, AT-SPI)

- **Display record.** `agent.display_started {pid, display}` is answered
  only on the worktree's own agent socket. agentd looks for a process of the
  worktree's cgroup (`neurox-wt-<id>.scope`, sub-cgroups included) whose
  second `NSpid` level (the sandbox's pid namespace, as `processes` reports
  pids) equals `pid`; processes outside that namespace (shim, bwrap
  launcher) never match. Unknown pid or a display other than `:0` →
  `INVALID_PARAMS`. The record (`ns_pid`, `host_pid`, `display`) is kept in
  memory and in `<state_dir>/state/<id>/display.json` (root only) so a
  restarted agentd still finds it; it is cleared when the worktree stops
  (`stop_tasks` and the agent-exit path). Before every use agentd checks
  that the cgroup still holds that process under that pid; otherwise the
  record is dropped and the call fails like "no display".
- **Who may call `screen.*`.** The control socket is the human's (group
  `neurox`, ADR 0002); there is no per-user ownership of worktrees, so any
  caller that reaches it may capture or view any worktree. Agents cannot
  reach it. Errors: unknown worktree `NOT_FOUND`; stopped worktree or no
  (live) display `INVALID_STATE`; x11vnc missing or failing `FAILED` with
  the tail of x11vnc's log.
- **Reaching the X socket (보안 경계 변경).** `/proc/<host pid>/root` is
  the agent's file system, so agentd opens `tmp`, `.X11-unix` and `X0` one
  component at a time with `O_PATH|O_NOFOLLOW` (no symlink anywhere; the
  last one must be a socket) and connects through `/proc/self/fd/<n>`. An
  agent cannot redirect agentd (root) to a host socket. The X server's
  replies are untrusted: `x11rb` (pure safe Rust) parses them, sizes are
  checked before pixels are converted, and screens are limited to 8192 px a
  side.
- **Xvfb must run without X authorization** (no `-auth`), because agentd
  and x11vnc connect as other uids. That is acceptable because the socket
  exists only in the sandbox's private `/tmp` and the abstract socket only
  in its network namespace. *(Part A starts Xvfb this way.)*
- **Capture size vs. frame limit (스펙 공백).** API frames are at most
  1 MiB (ADR 0001) and `ScreenImage` carries the PNG inline as base64.
  agentd encodes with fast compression, then best compression, then halves
  the image until it fits; `width`/`height` are those of the PNG returned.
  Typical headless screens (1280x1024 UI) fit unscaled. If the human wants
  full resolution always: a larger response limit for this method, or
  streaming the PNG on the connection like `screen.view`.
- **`screen.view` sandbox (보안 경계 변경).** Nothing could run a process
  inside an existing worktree sandbox (joining it would mean `setns` into
  the agent's user namespace from root), so x11vnc gets **its own
  sandbox**: `systemd-run --scope neurox-view-<id>-<n>.scope` (MemoryMax
  512M, TasksMax 64, CPUQuota 100%) → `setpriv` to the human uid without
  groups → `bwrap` with new user/pid/net/uts/ipc namespaces (no network at
  all), the system read-only and an empty `/tmp` → `agentd sandbox-exec`
  (Landlock: writes only to `/tmp`, `/dev`, `/run/neurox/vnc`; seccomp as
  for agents) → `x11vnc -display :0 -rfbport 0 -unixsock
  /run/neurox/vnc/vnc.sock -noshm -shared -forever -nopw -quiet
  [-viewonly]`. It sees no worktree file. Its display `:0` is a socket that
  agentd serves in a per-session host directory `<screen_dir>/<id>-<n>`
  (new config key `screen_dir`, default `/run/neurox-screen`; the session
  directory belongs to the human uid, mode 0700) and relays, connection by
  connection, to the worktree's Xvfb (opened as above); it is bind-mounted
  read-only at `/tmp/.X11-unix`. `-noshm` because MIT-SHM does not cross
  IPC namespaces. agentd relays x11vnc's Unix socket to a TCP listener on
  `127.0.0.1:<ephemeral>`. **Known limit:** any local process of the host
  (not agents, which have their own network namespace) can connect to that
  port while the view is open; RFB has no password, view-only by default.
- **Lifetime.** `screen.view` answers with `ScreenViewInfo`; the server then
  keeps the connection (`Outcome::Hold`) until the client closes it or
  x11vnc exits, discarding further input. Dropping the session kills
  x11vnc, stops its scope, aborts both relays and removes the directory.
  The CLI waits for Ctrl-C or for agentd to close the connection.
- **x11vnc** comes from the worktree's profile (`x11vnc` in `[deps]`), else
  from agentd's `PATH` (the system), resolved to its store path. It is not
  part of the `display` alias because agents never need it.
- **CLI.** `neurox screen capture <wt> [-o FILE]` (default
  `<wt id>-<unix seconds>.png` in the current directory; `--json` prints
  `{path, width, height}`); `neurox screen view <wt> [--control]` prints
  `127.0.0.1:<port>` and `ssh -L <port>:127.0.0.1:<port> <user>@<host>`
  (`--json`: `{host, port, control, ssh}`). Exit codes as in §12.
- **AT-SPI tools** (`neurox mcp serve`, module `atspi.rs`): session bus
  address from `~/.neurox/display/state.json` (`dbus_address`), else
  `DBUS_SESSION_BUS_ADDRESS`; the AT-SPI bus from `org.a11y.Bus.GetAddress`.
  `app_tree {app?, max_depth? (30, ≤100), max_nodes? (2000, ≤10000)}` walks
  from `org.a11y.atspi.Registry` `/org/a11y/atspi/accessible/root` depth
  first (`GetChildren`, `GetRoleName`, `GetState`, properties `Name` and
  `Description`), skips cycles and defunct objects, drops unnamed layout
  nodes (filler, panel, section, scroll pane, ...) but keeps their
  children, and returns `{apps: [node], nodes, truncated}` with nodes
  `{ref, role, name?, description?, states?, children?}`. Only meaningful
  states are listed (focused, checked, editable, expanded, selected, ...),
  plus `disabled` for a focusable, editable or checkable node that is not
  enabled. Refs `a1..aN` are valid until the next `app_tree`.
  `app_act {ref, action: click|set_text|focus, text?}` calls
  `Action.DoAction(0)`, `EditableText.SetTextContents` or
  `Component.GrabFocus`; a `false` answer is an error. 30 s per call.
- **Dependencies.** `zbus` 5 (tokio, no async-io) in the CLI; `png` 0.17 and
  `x11rb` 0.13 in agentd. `zbus` 5.19 needs Rust 1.87 while the workspace
  still declares 1.83 (nixos-26.05's rustc is newer). The screenshot code is
  meant to be merged with part A's `neurox-screen`.

## Owner decisions (2026-12-02)

- `neurox screen view` has **no VNC password for now**: while a view is
  open, any local process on the host can connect to the loopback relay.
  A one-time password may be added later.
