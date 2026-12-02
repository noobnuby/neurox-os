//! The worktree's browser (ADR 0010 "Browser"): Chromium on the virtual
//! display, driven over CDP, seen by the agent as a pruned accessibility
//! tree with short refs.
//!
//! Chromium runs with `--no-sandbox`: its own sandbox needs setuid or
//! unprivileged user namespaces, which the worktree sandbox (namespaces,
//! Landlock, seccomp) does not give it; that sandbox is the boundary. The
//! DevTools port listens on `127.0.0.1` of the worktree's own network
//! namespace, and all traffic goes through the worktree proxy, so browsing
//! follows the network policy like everything else.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};
use tokio::sync::broadcast;

use crate::cdp::{self, Cdp, CdpError, Event};
use crate::display::{self, Display, DisplayConfig, DisplayError};

/// DevTools port on the sandbox's loopback.
pub const DEBUG_PORT: u16 = 9222;
/// The worktree proxy (agentd's `sandbox::PROXY_LISTEN`).
pub const PROXY: &str = "http://127.0.0.1:3128";
/// How long a page load may take.
pub const LOAD_TIMEOUT: Duration = Duration::from_secs(90);
/// Without a navigation, how long to wait after an action.
const QUIET: Duration = Duration::from_millis(500);
/// How long Chromium may take to open its DevTools port.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(120);
/// Most nodes in one snapshot.
pub const MAX_NODES: usize = 1500;

#[derive(Debug, thiserror::Error)]
pub enum BrowserError {
    #[error(transparent)]
    Display(#[from] DisplayError),
    #[error(transparent)]
    Cdp(#[from] CdpError),
    #[error("{0}")]
    Tool(String),
}

fn tool(message: impl Into<String>) -> BrowserError {
    BrowserError::Tool(message.into())
}

/// Chromium's command line.
pub fn chromium_args(user_data_dir: &Path, port: u16) -> Vec<String> {
    vec![
        "--remote-debugging-address=127.0.0.1".into(),
        format!("--remote-debugging-port={port}"),
        format!("--user-data-dir={}", user_data_dir.display()),
        // The worktree sandbox is the boundary (module docs).
        "--no-sandbox".into(),
        format!("--proxy-server={PROXY}"),
        "--force-renderer-accessibility".into(),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-gpu".into(),
        "--disable-dev-shm-usage".into(),
        "--password-store=basic".into(),
        "--window-position=0,0".into(),
        "--window-size=1280,800".into(),
        "about:blank".into(),
    ]
}

/// One page target we are connected to.
struct Tab {
    cdp: Cdp,
    /// `eN` → backend DOM node id, from the last snapshot.
    refs: HashMap<String, i64>,
}

/// The browser of this worktree, as this MCP server knows it.
pub struct Browser {
    port: u16,
    tabs: HashMap<String, Tab>,
    current: Option<String>,
}

/// A page as the DevTools HTTP server lists it.
#[derive(Debug, Clone)]
struct Target {
    id: String,
    url: String,
    title: String,
    ws: String,
}

/// Pages of a `/json/list` answer. Chromium may leave out the WebSocket
/// URL of a target a client is attached to; it is derived from the id.
fn targets(list: &Value, port: u16) -> Vec<Target> {
    list.as_array()
        .map(|a| {
            a.iter()
                .filter(|t| t["type"] == "page")
                .filter_map(|t| {
                    let id = t["id"].as_str()?.to_owned();
                    let ws = t["webSocketDebuggerUrl"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("ws://127.0.0.1:{port}/devtools/page/{id}"));
                    Some(Target {
                        url: t["url"].as_str().unwrap_or_default().to_owned(),
                        title: t["title"].as_str().unwrap_or_default().to_owned(),
                        id,
                        ws,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Chromium's single-instance lock files. Only this worktree uses the
/// profile, and no Chromium answers when they are removed, so they are
/// stale (a pid of an earlier sandbox may be reused by another process,
/// which would make Chromium refuse the profile).
const SINGLETON: &[&str] = &["SingletonLock", "SingletonSocket", "SingletonCookie"];

impl Browser {
    /// Connects to the worktree's Chromium, starting it on `display` if it
    /// is not running.
    pub async fn ensure(cfg: &DisplayConfig, display: &Display) -> Result<Self, BrowserError> {
        Self::ensure_on(cfg, display, DEBUG_PORT).await
    }

    async fn ensure_on(
        cfg: &DisplayConfig,
        display: &Display,
        port: u16,
    ) -> Result<Self, BrowserError> {
        if cdp::http_json(port, "GET", "/json/version").await.is_err() {
            let chromium = ["chromium", "chromium-browser"]
                .iter()
                .find_map(|n| cfg.find(n))
                .ok_or(DisplayError::Missing {
                    program: "chromium",
                    dep: "chromium",
                })?;
            let profile = cfg.home.join(".neurox").join("browser");
            std::fs::create_dir_all(&profile)
                .map_err(|e| tool(format!("creating the browser profile: {e}")))?;
            for name in SINGLETON {
                let _ = std::fs::remove_file(profile.join(name));
            }
            let mut cmd = Command::new(chromium);
            cmd.args(chromium_args(&profile, port));
            let env: Vec<(&str, &str)> = display
                .env
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let log = cfg.dir().join("chromium.log");
            let pid = display::spawn_detached(cmd, &log, &env)?;
            eprintln!("neurox mcp: started chromium (pid {pid})");
            let deadline = Instant::now() + LAUNCH_TIMEOUT;
            loop {
                if cdp::http_json(port, "GET", "/json/version").await.is_ok() {
                    break;
                }
                if Instant::now() >= deadline || !display::process_alive(pid, "") {
                    return Err(tool(format!(
                        "chromium did not open its DevTools port; see {}",
                        log.display()
                    )));
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        Ok(Self {
            port,
            tabs: HashMap::new(),
            current: None,
        })
    }

    /// Whether Chromium still answers.
    pub async fn alive(&self) -> bool {
        cdp::http_json(self.port, "GET", "/json/version")
            .await
            .is_ok()
    }

    async fn list(&self) -> Result<Vec<Target>, BrowserError> {
        Ok(targets(
            &cdp::http_json(self.port, "GET", "/json/list").await?,
            self.port,
        ))
    }

    /// Open tabs, the current one marked.
    pub async fn tabs(&mut self) -> Result<Value, BrowserError> {
        let list = self.list().await?;
        self.tabs.retain(|id, _| list.iter().any(|t| &t.id == id));
        let current = self.current.clone();
        Ok(json!({
            "tabs": list.iter().map(|t| json!({
                "tab": t.id, "url": t.url, "title": t.title,
                "current": current.as_deref() == Some(t.id.as_str()),
            })).collect::<Vec<_>>()
        }))
    }

    /// The tab to use: `want`, else the current one, else the first page
    /// (a new one if there is none). Connected.
    async fn select(&mut self, want: Option<&str>, new: bool) -> Result<String, BrowserError> {
        let mut list = self.list().await?;
        self.tabs
            .retain(|id, t| list.iter().any(|x| &x.id == id) && t.cdp.is_open());
        let chosen = if new || list.is_empty() {
            let t = cdp::http_json(self.port, "PUT", "/json/new?about:blank").await?;
            let target = targets(&json!([t]), self.port)
                .into_iter()
                .next()
                .ok_or_else(|| tool("the browser did not open a tab"))?;
            list.push(target.clone());
            target.id
        } else if let Some(want) = want {
            list.iter()
                .find(|t| t.id == want)
                .map(|t| t.id.clone())
                .ok_or_else(|| tool(format!("no tab {want}; see browser_tabs")))?
        } else {
            match &self.current {
                Some(c) if list.iter().any(|t| &t.id == c) => c.clone(),
                _ => list[0].id.clone(),
            }
        };
        if !self.tabs.contains_key(&chosen) {
            let ws = list
                .iter()
                .find(|t| t.id == chosen)
                .map(|t| t.ws.clone())
                .ok_or_else(|| tool("the tab disappeared"))?;
            let cdp = Cdp::connect(&ws).await?;
            cdp.call("Page.enable", json!({})).await?;
            self.tabs.insert(
                chosen.clone(),
                Tab {
                    cdp,
                    refs: HashMap::new(),
                },
            );
        }
        if self.current.as_deref() != Some(chosen.as_str()) {
            if let Some(tab) = self.tabs.get(&chosen) {
                let _ = tab.cdp.call("Page.bringToFront", json!({})).await;
            }
            self.current = Some(chosen.clone());
        }
        Ok(chosen)
    }

    fn tab(&mut self, id: &str) -> Result<&mut Tab, BrowserError> {
        self.tabs
            .get_mut(id)
            .ok_or_else(|| tool("the tab disappeared"))
    }

    /// Navigates (a new tab if `new_tab`) and returns the snapshot.
    pub async fn open(
        &mut self,
        url: &str,
        new_tab: bool,
        tab: Option<&str>,
    ) -> Result<Value, BrowserError> {
        let id = self.select(tab, new_tab).await?;
        let t = self.tab(&id)?;
        let note = navigate(&t.cdp, url).await?;
        let mut snap = snapshot(t).await?;
        if let Some(note) = note {
            snap["note"] = json!(note);
        }
        snap["tab"] = json!(id);
        Ok(snap)
    }

    pub async fn snapshot(&mut self, tab: Option<&str>) -> Result<Value, BrowserError> {
        let id = self.select(tab, false).await?;
        let mut snap = snapshot(self.tab(&id)?).await?;
        snap["tab"] = json!(id);
        Ok(snap)
    }

    /// Acts on a ref of the last snapshot and returns the new snapshot.
    pub async fn act(
        &mut self,
        reference: Option<&str>,
        action: Action,
        text: Option<&str>,
        tab: Option<&str>,
    ) -> Result<Value, BrowserError> {
        let id = self.select(tab, false).await?;
        let t = self.tab(&id)?;
        let node = match reference {
            Some(r) => Some(*t.refs.get(r).ok_or_else(|| {
                tool(format!(
                    "unknown ref {r}: refs are valid until the next snapshot; take a browser_snapshot"
                ))
            })?),
            None => None,
        };
        let mut events = t.cdp.subscribe();
        act(&t.cdp, node, action, text).await?;
        settle(&mut events).await;
        let mut snap = snapshot(t).await?;
        snap["tab"] = json!(id);
        Ok(snap)
    }
}

/// `Page.navigate` and wait for the load event. A note if the page did
/// not finish loading in time.
async fn navigate(cdp: &Cdp, url: &str) -> Result<Option<String>, BrowserError> {
    let mut events = cdp.subscribe();
    let r = cdp.call("Page.navigate", json!({"url": url})).await?;
    if let Some(error) = r["errorText"].as_str().filter(|e| !e.is_empty()) {
        let hint = if error.contains("TUNNEL") || error.contains("PROXY") {
            " (the worktree's network policy may not allow this host; request_approval with kind network)"
        } else {
            ""
        };
        return Err(tool(format!("opening {url} failed: {error}{hint}")));
    }
    if r.get("loaderId").is_none() {
        // Same-document navigation (a fragment): no load event.
        return Ok(None);
    }
    let loaded = cdp::wait_event(&mut events, LOAD_TIMEOUT, |e| {
        e.method == "Page.loadEventFired"
    })
    .await;
    Ok(loaded
        .is_none()
        .then(|| format!("the page did not finish loading within {LOAD_TIMEOUT:?}")))
}

/// After an action: if a navigation starts within [`QUIET`], wait for it
/// to finish (up to [`LOAD_TIMEOUT`]); else return after [`QUIET`].
pub async fn settle(events: &mut broadcast::Receiver<Event>) {
    let start = Instant::now();
    let mut loading: Option<String> = None;
    loop {
        let limit = if loading.is_some() {
            LOAD_TIMEOUT
        } else {
            QUIET
        };
        let Some(left) = limit.checked_sub(start.elapsed()) else {
            return;
        };
        match tokio::time::timeout(left, events.recv()).await {
            Err(_) | Ok(Err(broadcast::error::RecvError::Closed)) => return,
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Ok(ev)) => match ev.method.as_str() {
                "Page.frameStartedLoading" if loading.is_none() => {
                    loading = Some(ev.params["frameId"].as_str().unwrap_or_default().to_owned());
                }
                "Page.loadEventFired" if loading.is_some() => return,
                "Page.frameStoppedLoading"
                    if loading.as_deref() == ev.params["frameId"].as_str() =>
                {
                    return
                }
                _ => {}
            },
        }
    }
}

async fn snapshot(tab: &mut Tab) -> Result<Value, BrowserError> {
    let tree = tab
        .cdp
        .call("Accessibility.getFullAXTree", json!({}))
        .await?;
    let nodes = tree["nodes"].as_array().cloned().unwrap_or_default();
    let pruned = prune(&nodes, MAX_NODES);
    tab.refs = pruned.refs;
    let page = tab
        .cdp
        .call(
            "Runtime.evaluate",
            json!({"expression": "[location.href, document.title]", "returnByValue": true}),
        )
        .await
        .ok();
    let info = page
        .as_ref()
        .map(|p| p["result"]["value"].clone())
        .unwrap_or(Value::Null);
    let mut out = json!({
        "url": info[0],
        "title": info[1],
        "tree": pruned.tree,
    });
    if pruned.truncated {
        out["truncated"] = json!(true);
    }
    Ok(out)
}

// ------------------------------------------------------------- pruning

/// A pruned accessibility tree and its refs.
#[derive(Debug, Clone, PartialEq)]
pub struct Pruned {
    pub tree: Value,
    pub refs: HashMap<String, i64>,
    pub truncated: bool,
}

/// Roles that carry nothing by themselves; their children take their place.
const TRANSPARENT: &[&str] = &["none", "generic", "presentation", "LineBreak"];
/// Roles dropped with their subtree.
const DROPPED: &[&str] = &["InlineTextBox"];
/// States always reported when present (also when false).
const TRISTATE: &[&str] = &["checked", "pressed", "expanded", "selected"];
/// States reported only when true.
const FLAGS: &[&str] = &[
    "focused",
    "disabled",
    "required",
    "readonly",
    "invalid",
    "modal",
    "multiselectable",
];
/// Properties reported with their value.
const VALUES: &[&str] = &[
    "level",
    "url",
    "valuemin",
    "valuemax",
    "autocomplete",
    "hasPopup",
];

fn ax_value(v: &Value) -> Value {
    v.get("value").cloned().unwrap_or(Value::Null)
}

fn text_of(v: &Value) -> String {
    match ax_value(v) {
        Value::String(s) => s.trim().to_owned(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

struct Pruner<'a> {
    by_id: HashMap<&'a str, &'a Value>,
    refs: HashMap<String, i64>,
    count: usize,
    max: usize,
    truncated: bool,
}

impl<'a> Pruner<'a> {
    /// The kept nodes for `id`: itself, or its children's if it is
    /// transparent.
    fn visit(&mut self, id: &str, parent_name: &str, depth: usize) -> Vec<Value> {
        let Some(node) = self.by_id.get(id).copied() else {
            return Vec::new();
        };
        if depth > 200 {
            return Vec::new();
        }
        let role = text_of(&node["role"]);
        if DROPPED.contains(&role.as_str()) {
            return Vec::new();
        }
        let name = text_of(&node["name"]);
        let child_ids: Vec<&str> = node["childIds"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let ignored = node["ignored"].as_bool().unwrap_or(false);
        let transparent =
            ignored || (TRANSPARENT.contains(&role.as_str()) && name.is_empty()) || role.is_empty();
        if transparent {
            return child_ids
                .iter()
                .flat_map(|c| self.visit(c, parent_name, depth + 1))
                .collect();
        }
        if role == "StaticText" && (name.is_empty() || name == parent_name) {
            return Vec::new();
        }
        if self.count >= self.max {
            self.truncated = true;
            return Vec::new();
        }
        self.count += 1;
        let mut out = Map::new();
        if let Some(backend) = node["backendDOMNodeId"].as_i64() {
            let r = format!("e{}", self.refs.len() + 1);
            self.refs.insert(r.clone(), backend);
            out.insert("ref".into(), json!(r));
        }
        out.insert("role".into(), json!(role));
        if !name.is_empty() {
            out.insert("name".into(), json!(name));
        }
        if let Some(value) = node.get("value") {
            let v = ax_value(value);
            if !v.is_null() && v != json!("") {
                out.insert("value".into(), v);
            }
        }
        if let Some(props) = node["properties"].as_array() {
            for p in props {
                let Some(pname) = p["name"].as_str() else {
                    continue;
                };
                let v = ax_value(&p["value"]);
                if TRISTATE.contains(&pname) {
                    let v = match v.as_str() {
                        Some("true") => json!(true),
                        Some("false") => json!(false),
                        _ => v,
                    };
                    out.insert(pname.into(), v);
                } else if FLAGS.contains(&pname) {
                    let on = v.as_bool().unwrap_or(false)
                        || v.as_str().is_some_and(|s| s != "false" && !s.is_empty());
                    if on {
                        out.insert(pname.into(), json!(true));
                    }
                } else if VALUES.contains(&pname) && !v.is_null() && v != json!("") {
                    out.insert(pname.into(), v);
                }
            }
        }
        let children: Vec<Value> = child_ids
            .iter()
            .flat_map(|c| self.visit(c, &name, depth + 1))
            .collect();
        if !children.is_empty() {
            out.insert("children".into(), Value::Array(children));
        }
        vec![Value::Object(out)]
    }
}

/// Prunes `Accessibility.getFullAXTree` nodes to the meaningful ones and
/// assigns refs `e1..eN` (document order) to nodes backed by a DOM node.
pub fn prune(nodes: &[Value], max: usize) -> Pruned {
    let by_id: HashMap<&str, &Value> = nodes
        .iter()
        .filter_map(|n| Some((n["nodeId"].as_str()?, n)))
        .collect();
    let root = nodes
        .iter()
        .find(|n| n.get("parentId").is_none())
        .and_then(|n| n["nodeId"].as_str());
    let mut p = Pruner {
        by_id,
        refs: HashMap::new(),
        count: 0,
        max,
        truncated: false,
    };
    let mut top = root.map(|r| p.visit(r, "", 0)).unwrap_or_default();
    let tree = if top.len() == 1 {
        top.remove(0)
    } else {
        json!({"role": "document", "children": top})
    };
    Pruned {
        tree,
        refs: p.refs,
        truncated: p.truncated,
    }
}

// -------------------------------------------------------------- actions

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Click,
    Type,
    Press,
    Select,
    Focus,
}

/// Selects the field's content (so typing replaces it), or empties it when
/// the new text is empty.
const SELECT_CONTENT: &str = "function(t) {
  if (t === '' && 'value' in this) {
    this.value = '';
    this.dispatchEvent(new Event('input', {bubbles: true}));
    this.dispatchEvent(new Event('change', {bubbles: true}));
    return;
  }
  if (typeof this.select === 'function') { this.select(); return; }
  if (this.isContentEditable) {
    const r = document.createRange();
    r.selectNodeContents(this);
    const s = window.getSelection();
    s.removeAllRanges();
    s.addRange(r);
  }
}";

/// Picks an option of a `<select>` by value, label or text.
const SELECT_OPTION: &str = "function(v) {
  if (!this.options) return 'not a select element';
  const o = Array.from(this.options).find(o => o.value === v || o.label === v || o.text.trim() === v);
  if (!o) return 'no option ' + JSON.stringify(v) + '; options: ' +
    JSON.stringify(Array.from(this.options).map(o => o.label || o.value));
  this.value = o.value;
  this.dispatchEvent(new Event('input', {bubbles: true}));
  this.dispatchEvent(new Event('change', {bubbles: true}));
  return '';
}";

/// A key for `Input.dispatchKeyEvent`: key, code, key code, text.
pub fn key(name: &str) -> Option<(String, String, i64, Option<String>)> {
    let fixed = |k: &str, c: &str, n: i64, t: Option<&str>| {
        Some((k.to_owned(), c.to_owned(), n, t.map(str::to_owned)))
    };
    match name {
        "Enter" | "Return" => fixed("Enter", "Enter", 13, Some("\r")),
        "Tab" => fixed("Tab", "Tab", 9, None),
        "Escape" | "Esc" => fixed("Escape", "Escape", 27, None),
        "Backspace" => fixed("Backspace", "Backspace", 8, None),
        "Delete" => fixed("Delete", "Delete", 46, None),
        "Space" | " " => fixed(" ", "Space", 32, Some(" ")),
        "ArrowUp" => fixed("ArrowUp", "ArrowUp", 38, None),
        "ArrowDown" => fixed("ArrowDown", "ArrowDown", 40, None),
        "ArrowLeft" => fixed("ArrowLeft", "ArrowLeft", 37, None),
        "ArrowRight" => fixed("ArrowRight", "ArrowRight", 39, None),
        "Home" => fixed("Home", "Home", 36, None),
        "End" => fixed("End", "End", 35, None),
        "PageUp" => fixed("PageUp", "PageUp", 33, None),
        "PageDown" => fixed("PageDown", "PageDown", 34, None),
        _ => {
            let mut chars = name.chars();
            let c = chars.next()?;
            if chars.next().is_some() || c.is_control() {
                return None;
            }
            let upper = c.to_ascii_uppercase();
            let (code, n) = if c.is_ascii_alphabetic() {
                (format!("Key{upper}"), i64::from(upper as u8))
            } else if c.is_ascii_digit() {
                (format!("Digit{c}"), i64::from(c as u8))
            } else {
                (String::new(), 0)
            };
            Some((c.to_string(), code, n, Some(c.to_string())))
        }
    }
}

const KEYS_HELP: &str = "Enter, Tab, Escape, Backspace, Delete, Space, ArrowUp, ArrowDown, \
ArrowLeft, ArrowRight, Home, End, PageUp, PageDown or a single character";

async fn object_id(cdp: &Cdp, node: i64) -> Result<String, BrowserError> {
    let r = cdp
        .call("DOM.resolveNode", json!({"backendNodeId": node}))
        .await?;
    r["object"]["objectId"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| tool("the element is gone; take a new browser_snapshot"))
}

/// Performs one action through CDP. `node` is the backend DOM node id of
/// the ref (only `press` works without one).
pub async fn act(
    cdp: &Cdp,
    node: Option<i64>,
    action: Action,
    text: Option<&str>,
) -> Result<(), BrowserError> {
    let need = |n: Option<i64>| n.ok_or_else(|| tool(format!("{action:?} needs a ref")));
    match action {
        Action::Focus => {
            cdp.call("DOM.focus", json!({"backendNodeId": need(node)?}))
                .await?;
        }
        Action::Click => {
            let node = need(node)?;
            let _ = cdp
                .call("DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": node}))
                .await;
            let model = cdp
                .call("DOM.getBoxModel", json!({"backendNodeId": node}))
                .await
                .map_err(|_| tool("the element has no box (hidden?); it cannot be clicked"))?;
            let quad: Vec<f64> = model["model"]["content"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_f64).collect())
                .unwrap_or_default();
            if quad.len() != 8 {
                return Err(tool("the element has no box; it cannot be clicked"));
            }
            let x = (quad[0] + quad[2] + quad[4] + quad[6]) / 4.0;
            let y = (quad[1] + quad[3] + quad[5] + quad[7]) / 4.0;
            cdp.call(
                "Input.dispatchMouseEvent",
                json!({"type": "mouseMoved", "x": x, "y": y}),
            )
            .await?;
            for kind in ["mousePressed", "mouseReleased"] {
                cdp.call(
                    "Input.dispatchMouseEvent",
                    json!({"type": kind, "x": x, "y": y, "button": "left",
                           "buttons": 1, "clickCount": 1}),
                )
                .await?;
            }
        }
        Action::Type => {
            let node = need(node)?;
            let text = text.ok_or_else(|| tool("type needs text"))?;
            cdp.call("DOM.focus", json!({"backendNodeId": node}))
                .await?;
            let object = object_id(cdp, node).await?;
            cdp.call(
                "Runtime.callFunctionOn",
                json!({"objectId": object, "functionDeclaration": SELECT_CONTENT,
                       "arguments": [{"value": text}]}),
            )
            .await?;
            if !text.is_empty() {
                cdp.call("Input.insertText", json!({"text": text})).await?;
            }
        }
        Action::Select => {
            let node = need(node)?;
            let text = text.ok_or_else(|| tool("select needs text (the option)"))?;
            let object = object_id(cdp, node).await?;
            let r = cdp
                .call(
                    "Runtime.callFunctionOn",
                    json!({"objectId": object, "functionDeclaration": SELECT_OPTION,
                           "arguments": [{"value": text}], "returnByValue": true}),
                )
                .await?;
            if let Some(problem) = r["result"]["value"].as_str().filter(|p| !p.is_empty()) {
                return Err(tool(problem.to_owned()));
            }
        }
        Action::Press => {
            let name = text.ok_or_else(|| tool(format!("press needs text: {KEYS_HELP}")))?;
            let (k, code, n, typed) =
                key(name).ok_or_else(|| tool(format!("unknown key {name:?}: {KEYS_HELP}")))?;
            if let Some(node) = node {
                cdp.call("DOM.focus", json!({"backendNodeId": node}))
                    .await?;
            }
            let mut down = json!({"type": "keyDown", "key": k, "code": code,
                                  "windowsVirtualKeyCode": n, "nativeVirtualKeyCode": n});
            if let Some(t) = &typed {
                down["text"] = json!(t);
                down["unmodifiedText"] = json!(t);
            } else {
                down["type"] = json!("rawKeyDown");
            }
            cdp.call("Input.dispatchKeyEvent", down).await?;
            cdp.call(
                "Input.dispatchKeyEvent",
                json!({"type": "keyUp", "key": k, "code": code,
                       "windowsVirtualKeyCode": n, "nativeVirtualKeyCode": n}),
            )
            .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp::fake::FakeCdp;
    use std::sync::Arc;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const LOGIN: &str = include_str!("testdata/ax_login.json");

    fn login_nodes() -> Result<Vec<Value>, serde_json::Error> {
        let v: Value = serde_json::from_str(LOGIN)?;
        Ok(v["nodes"].as_array().cloned().unwrap_or_default())
    }

    fn find<'a>(tree: &'a Value, role: &str, name: &str) -> Option<&'a Value> {
        if tree["role"] == role && tree["name"] == name {
            return Some(tree);
        }
        tree["children"]
            .as_array()?
            .iter()
            .find_map(|c| find(c, role, name))
    }

    fn count(tree: &Value) -> usize {
        1 + tree["children"]
            .as_array()
            .map(|c| c.iter().map(count).sum())
            .unwrap_or(0)
    }

    #[test]
    fn pruning_keeps_the_form() -> TestResult {
        let nodes = login_nodes()?;
        let p = prune(&nodes, MAX_NODES);
        let t = &p.tree;
        assert_eq!(t["role"], "RootWebArea");
        assert_eq!(t["name"], "Sign in - Example");
        assert_eq!(t["ref"], "e1");
        let heading = find(t, "heading", "Sign in").ok_or("no heading")?;
        assert_eq!(heading["level"], 1);
        // The heading's own text node duplicates its name: dropped.
        assert!(heading.get("children").is_none(), "{heading}");
        let user = find(t, "textbox", "Username").ok_or("no username")?;
        assert_eq!(user["focused"], true);
        assert_eq!(user["required"], true);
        assert_eq!(user["value"], "ann");
        let password = find(t, "textbox", "Password").ok_or("no password")?;
        assert!(password.get("focused").is_none());
        let remember = find(t, "checkbox", "Remember me").ok_or("no checkbox")?;
        assert_eq!(remember["checked"], false);
        let submit = find(t, "button", "Sign in").ok_or("no button")?;
        assert_eq!(submit["disabled"], Value::Null);
        let disabled = find(t, "button", "Reset").ok_or("no reset")?;
        assert_eq!(disabled["disabled"], true);
        let link = find(t, "link", "Forgot password?").ok_or("no link")?;
        assert_eq!(link["url"], "https://example.com/forgot");
        // Ignored nodes, nameless generics and inline text boxes are gone;
        // the text of a paragraph stays.
        let text = serde_json::to_string(t)?;
        assert!(!text.contains("InlineTextBox"));
        // The nameless generic wrapper is lifted: the form is the root's child.
        assert_eq!(t["children"][0]["role"], "form");
        assert_eq!(t["children"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            find(t, "combobox", "Country").map(|c| c["hasPopup"].clone()),
            Some(json!("menu"))
        );
        assert!(!text.contains("hidden-tracker"));
        assert!(find(t, "StaticText", "Use your company account.").is_some());
        // A named generic stays.
        assert!(find(t, "generic", "Status").is_some());
        // Refs map to backend DOM nodes, in document order.
        let r = |v: &Value| v["ref"].as_str().map(str::to_owned).unwrap_or_default();
        assert_eq!(p.refs.get(&r(user)), Some(&21));
        assert_eq!(p.refs.get(&r(submit)), Some(&41));
        assert_eq!(p.refs.len(), count(t));
        assert!(!p.truncated);
        Ok(())
    }

    #[test]
    fn pruning_is_bounded() -> TestResult {
        let p = prune(&login_nodes()?, 3);
        assert!(p.truncated);
        assert_eq!(count(&p.tree), 3);
        // Empty input.
        let p = prune(&[], 10);
        assert_eq!(p.tree["role"], "document");
        Ok(())
    }

    #[test]
    fn keys() {
        assert_eq!(
            key("Enter"),
            Some(("Enter".into(), "Enter".into(), 13, Some("\r".into())))
        );
        assert_eq!(key("Tab").map(|k| k.2), Some(9));
        assert_eq!(key("a").map(|k| (k.1, k.2)), Some(("KeyA".into(), 65)));
        assert!(key("F13x").is_none());
        assert!(key("").is_none());
    }

    #[test]
    fn launch_flags() {
        let args = chromium_args(Path::new("/h/.neurox/browser"), 9222);
        for want in [
            "--remote-debugging-address=127.0.0.1",
            "--remote-debugging-port=9222",
            "--user-data-dir=/h/.neurox/browser",
            "--proxy-server=http://127.0.0.1:3128",
            "--force-renderer-accessibility",
            "--no-sandbox",
        ] {
            assert!(args.iter().any(|a| a == want), "{want}");
        }
        assert!(!args.iter().any(|a| a.contains("headless")));
    }

    fn page_responder() -> crate::cdp::fake::Responder {
        Arc::new(|method, params| match method {
            "DOM.getBoxModel" => {
                Ok(json!({"model": {"content": [10, 20, 30, 20, 30, 40, 10, 40]}}))
            }
            "DOM.resolveNode" => {
                Ok(json!({"object": {"objectId": format!("obj-{}", params["backendNodeId"])}}))
            }
            "Runtime.callFunctionOn" => {
                if params["functionDeclaration"]
                    .as_str()
                    .is_some_and(|f| f.contains("options"))
                {
                    if params["arguments"][0]["value"] == "Germany" {
                        Ok(json!({"result": {"type": "string", "value": ""}}))
                    } else {
                        Ok(json!({"result": {"type": "string", "value": "no option \"Mars\""}}))
                    }
                } else {
                    Ok(json!({"result": {"type": "undefined"}}))
                }
            }
            _ => Ok(json!({})),
        })
    }

    #[tokio::test]
    async fn click_presses_at_the_box_center() -> TestResult {
        let fake = FakeCdp::start(page_responder()).await?;
        let cdp = Cdp::connect(&fake.url).await?;
        act(&cdp, Some(41), Action::Click, None).await?;
        assert_eq!(
            fake.methods(),
            [
                "DOM.scrollIntoViewIfNeeded",
                "DOM.getBoxModel",
                "Input.dispatchMouseEvent",
                "Input.dispatchMouseEvent",
                "Input.dispatchMouseEvent"
            ]
        );
        let mouse = fake.params("Input.dispatchMouseEvent");
        assert_eq!(mouse[1]["type"], "mousePressed");
        assert_eq!(mouse[2]["type"], "mouseReleased");
        assert_eq!(
            (mouse[1]["x"].clone(), mouse[1]["y"].clone()),
            (json!(20.0), json!(30.0))
        );
        assert_eq!(fake.params("DOM.getBoxModel")[0]["backendNodeId"], 41);
        Ok(())
    }

    #[tokio::test]
    async fn type_replaces_the_content() -> TestResult {
        let fake = FakeCdp::start(page_responder()).await?;
        let cdp = Cdp::connect(&fake.url).await?;
        act(&cdp, Some(21), Action::Type, Some("bob")).await?;
        assert_eq!(
            fake.methods(),
            [
                "DOM.focus",
                "DOM.resolveNode",
                "Runtime.callFunctionOn",
                "Input.insertText"
            ]
        );
        assert_eq!(
            fake.params("Runtime.callFunctionOn")[0]["objectId"],
            "obj-21"
        );
        assert_eq!(fake.params("Input.insertText")[0]["text"], "bob");
        // Empty text clears without inserting.
        let fake = FakeCdp::start(page_responder()).await?;
        let cdp = Cdp::connect(&fake.url).await?;
        act(&cdp, Some(21), Action::Type, Some("")).await?;
        assert!(!fake.methods().contains(&"Input.insertText".to_owned()));
        Ok(())
    }

    #[tokio::test]
    async fn press_and_select_and_focus() -> TestResult {
        let fake = FakeCdp::start(page_responder()).await?;
        let cdp = Cdp::connect(&fake.url).await?;
        act(&cdp, Some(22), Action::Press, Some("Enter")).await?;
        let keys = fake.params("Input.dispatchKeyEvent");
        assert_eq!(fake.methods()[0], "DOM.focus");
        assert_eq!(keys[0]["type"], "keyDown");
        assert_eq!(keys[0]["text"], "\r");
        assert_eq!(keys[1]["type"], "keyUp");
        // Without a ref, press goes to whatever has focus.
        let fake = FakeCdp::start(page_responder()).await?;
        let cdp = Cdp::connect(&fake.url).await?;
        act(&cdp, None, Action::Press, Some("Tab")).await?;
        assert_eq!(
            fake.methods(),
            ["Input.dispatchKeyEvent", "Input.dispatchKeyEvent"]
        );
        assert_eq!(
            fake.params("Input.dispatchKeyEvent")[0]["type"],
            "rawKeyDown"
        );
        assert!(act(&cdp, None, Action::Press, Some("NoSuchKey"))
            .await
            .is_err());
        assert!(act(&cdp, None, Action::Click, None).await.is_err());

        act(&cdp, Some(30), Action::Select, Some("Germany")).await?;
        let err = act(&cdp, Some(30), Action::Select, Some("Mars")).await;
        assert!(matches!(err, Err(BrowserError::Tool(m)) if m.contains("no option")));
        act(&cdp, Some(30), Action::Focus, None).await?;
        assert_eq!(
            fake.params("DOM.focus")
                .last()
                .map(|p| p["backendNodeId"].clone()),
            Some(json!(30))
        );
        Ok(())
    }

    #[tokio::test]
    async fn settle_waits_for_a_started_navigation() -> TestResult {
        let (tx, mut rx) = broadcast::channel(16);
        // No navigation: returns after the quiet period.
        let t = Instant::now();
        settle(&mut rx).await;
        assert!(t.elapsed() >= QUIET);
        // A navigation that finishes later than QUIET is waited for.
        let sender = tx.clone();
        tokio::spawn(async move {
            let _ = sender.send(Event {
                method: "Page.frameStartedLoading".into(),
                params: json!({"frameId": "F"}),
            });
            tokio::time::sleep(Duration::from_millis(800)).await;
            let _ = sender.send(Event {
                method: "Page.loadEventFired".into(),
                params: json!({}),
            });
        });
        let t = Instant::now();
        settle(&mut rx).await;
        assert!(t.elapsed() >= Duration::from_millis(800));
        assert!(t.elapsed() < LOAD_TIMEOUT);
        drop(tx);
        Ok(())
    }

    /// A fake DevTools HTTP server listing one page whose WebSocket is
    /// `ws`. Returns its port.
    async fn fake_devtools(ws: String) -> std::io::Result<u16> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = if head.starts_with("GET /json/version ") {
                    json!({"Browser": "Fake/1.0"})
                } else if head.starts_with("GET /json/list ") {
                    json!([{"id": "T1", "type": "page", "url": "about:blank", "title": "",
                            "webSocketDebuggerUrl": ws}])
                } else {
                    json!(null)
                };
                let body = body.to_string();
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(answer.as_bytes()).await;
            }
        });
        Ok(port)
    }

    #[tokio::test]
    async fn open_snapshot_and_act_through_a_fake_browser() -> TestResult {
        use crate::cdp::fake::THEN;
        let ax: Value = serde_json::from_str(LOGIN)?;
        let fake = FakeCdp::start(Arc::new(move |method, params| match method {
            "Page.navigate" if params["url"] == "http://bad.example/" => {
                Ok(json!({"frameId": "F1", "errorText": "net::ERR_TUNNEL_CONNECTION_FAILED"}))
            }
            "Page.navigate" => Ok(json!({
                "frameId": "F1", "loaderId": "L1",
                THEN: [{"method": "Page.loadEventFired", "params": {"timestamp": 1.0}}]
            })),
            "Accessibility.getFullAXTree" => Ok(ax.clone()),
            "Runtime.evaluate" => Ok(json!({"result": {"type": "object",
                "value": ["http://localhost:3000/login", "Sign in - Example"]}})),
            "DOM.getBoxModel" => Ok(json!({"model": {"content": [0, 0, 10, 0, 10, 10, 0, 10]}})),
            "DOM.resolveNode" => Ok(json!({"object": {"objectId": "o"}})),
            "Runtime.callFunctionOn" => Ok(json!({"result": {"type": "undefined"}})),
            _ => Ok(json!({})),
        }))
        .await?;
        let port = fake_devtools(fake.url.clone()).await?;
        let cfg = DisplayConfig {
            home: std::env::temp_dir(),
            x11_dir: std::env::temp_dir(),
            path: Vec::new(),
        };
        let display = Display {
            number: 0,
            xvfb_pid: None,
            started: false,
            env: Vec::new(),
            warnings: Vec::new(),
        };
        // Chromium "already runs": nothing is launched (no chromium in PATH).
        let mut b = Browser::ensure_on(&cfg, &display, port).await?;
        let snap = b.open("http://localhost:3000/login", false, None).await?;
        assert_eq!(snap["tab"], "T1");
        assert_eq!(snap["url"], "http://localhost:3000/login");
        assert_eq!(snap["tree"]["name"], "Sign in - Example");
        assert!(snap.get("note").is_none(), "{snap}");
        let methods = fake.methods();
        assert_eq!(
            &methods[..3],
            ["Page.enable", "Page.bringToFront", "Page.navigate"]
        );

        // Refs of that snapshot drive act.
        let user = find(&snap["tree"], "textbox", "Username").ok_or("no username")?;
        let r = user["ref"].as_str().ok_or("no ref")?.to_owned();
        let after = b.act(Some(&r), Action::Type, Some("bob"), None).await?;
        assert_eq!(after["tab"], "T1");
        assert_eq!(fake.params("DOM.focus")[0]["backendNodeId"], 21);
        assert_eq!(fake.params("Input.insertText")[0]["text"], "bob");
        // Unknown refs are the agent's to fix.
        let err = b.act(Some("e999"), Action::Click, None, None).await;
        assert!(matches!(err, Err(BrowserError::Tool(m)) if m.contains("browser_snapshot")));

        // A blocked host explains the network policy.
        let err = b.open("http://bad.example/", false, None).await;
        assert!(
            matches!(&err, Err(BrowserError::Tool(m)) if m.contains("network")),
            "{err:?}"
        );
        let tabs = b.tabs().await?;
        assert_eq!(tabs["tabs"][0]["current"], true);
        Ok(())
    }

    #[test]
    fn target_listing() {
        let list = json!([
            {"id": "A", "type": "page", "url": "about:blank", "title": "", "webSocketDebuggerUrl": "ws://x/A"},
            {"id": "B", "type": "service_worker", "url": "", "webSocketDebuggerUrl": "ws://x/B"},
            {"id": "C", "type": "page", "url": "u"},
            {"type": "page", "url": "no id"}
        ]);
        let t = targets(&list, 9222);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].id, "A");
        assert_eq!(t[0].ws, "ws://x/A");
        assert_eq!(t[1].ws, "ws://127.0.0.1:9222/devtools/page/C");
    }
}
