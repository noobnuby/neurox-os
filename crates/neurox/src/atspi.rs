//! Desktop apps without pixels (spec §10, ADR 0010): the `app_tree` and
//! `app_act` tools of `neurox mcp serve`, over the AT-SPI accessibility bus.
//!
//! The bus address comes from the worktree's session bus
//! (`org.a11y.Bus.GetAddress`); the session bus address from the display
//! state file (`~/.neurox/display/state.json`, field `dbus_address`) or
//! `DBUS_SESSION_BUS_ADDRESS`. The walk starts at the registry root, whose
//! children are the applications, and follows `org.a11y.atspi.Accessible`
//! `GetChildren`, bounded in depth and node count. Layout-only nodes
//! without a name are left out (their children move up). Every node shown
//! gets a ref `a1..aN`, valid until the next `app_tree`.
//!
//! The D-Bus calls sit behind [`Bus`] so the walk and the pruning can be
//! tested with a fake tree.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context};
use neurox_core::mcp::{CallToolResult, Tool};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const DEFAULT_DEPTH: u32 = 30;
const DEFAULT_NODES: u32 = 2000;
const MAX_DEPTH: u32 = 100;
const MAX_NODES: u32 = 10_000;
/// Longest name or description shown.
const MAX_TEXT: usize = 200;
/// A whole tool call.
const TIMEOUT: Duration = Duration::from_secs(30);

/// One accessible object.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ObjRef {
    pub bus: String,
    pub path: String,
}

impl ObjRef {
    fn root() -> Self {
        Self {
            bus: REGISTRY.to_owned(),
            path: ROOT_PATH.to_owned(),
        }
    }
}

/// What the walk asks about one object.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeInfo {
    pub role: String,
    pub name: String,
    pub description: String,
    /// `GetState`: a bit set over two 32-bit words.
    pub states: Vec<u32>,
}

/// An action on one object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Click,
    SetText(String),
    Focus,
}

/// The accessibility bus (a fake in tests).
trait Bus {
    async fn children(&self, obj: &ObjRef) -> anyhow::Result<Vec<ObjRef>>;
    async fn info(&self, obj: &ObjRef) -> anyhow::Result<NodeInfo>;
    async fn act(&self, obj: &ObjRef, act: &Act) -> anyhow::Result<()>;
}

// ------------------------------------------------------------------ states

/// AT-SPI `StateType` names by bit index (at-spi2-core `atspi-constants.h`).
const STATE_NAMES: &[&str] = &[
    "invalid",
    "active",
    "armed",
    "busy",
    "checked",
    "collapsed",
    "defunct",
    "editable",
    "enabled",
    "expandable",
    "expanded",
    "focusable",
    "focused",
    "has_tooltip",
    "horizontal",
    "iconified",
    "modal",
    "multi_line",
    "multiselectable",
    "opaque",
    "pressed",
    "resizable",
    "selectable",
    "selected",
    "sensitive",
    "showing",
    "single_line",
    "stale",
    "transient",
    "vertical",
    "visible",
    "manages_descendants",
    "indeterminate",
    "required",
    "truncated",
    "animated",
    "invalid_entry",
    "supports_autocompletion",
    "selectable_text",
    "is_default",
    "visited",
    "checkable",
    "has_popup",
    "read_only",
];

/// States worth showing an agent; the rest are layout noise.
const SHOWN_STATES: &[&str] = &[
    "busy",
    "checked",
    "collapsed",
    "editable",
    "expanded",
    "focusable",
    "focused",
    "indeterminate",
    "invalid_entry",
    "modal",
    "multi_line",
    "pressed",
    "read_only",
    "required",
    "selected",
    "checkable",
    "has_popup",
];

/// Every state set in `words`.
pub fn decode_states(words: &[u32]) -> Vec<&'static str> {
    let mut out = Vec::new();
    for (w, word) in words.iter().enumerate() {
        for bit in 0..32 {
            if word & (1 << bit) != 0 {
                if let Some(name) = STATE_NAMES.get(w * 32 + bit) {
                    out.push(*name);
                }
            }
        }
    }
    out
}

/// The states shown for a node: the interesting ones, plus `disabled` for
/// an interactive node that is not enabled.
pub fn shown_states(words: &[u32]) -> Vec<&'static str> {
    let all = decode_states(words);
    let has = |s: &str| all.contains(&s);
    let mut out: Vec<&'static str> = all
        .iter()
        .copied()
        .filter(|s| SHOWN_STATES.contains(s))
        .collect();
    let interactive = has("focusable") || has("editable") || has("checkable");
    if interactive && !has("enabled") {
        out.push("disabled");
    }
    out
}

// -------------------------------------------------------------- the walk

/// An object as walked, before pruning.
#[derive(Debug, Clone)]
pub struct Raw {
    pub obj: ObjRef,
    pub info: NodeInfo,
    pub children: Vec<usize>,
}

/// A node as the agent sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Node {
    #[serde(rename = "ref")]
    pub reference: String,
    pub role: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Node>,
}

/// Roles that only arrange other nodes.
const LAYOUT_ROLES: &[&str] = &[
    "filler",
    "panel",
    "section",
    "unknown",
    "invalid",
    "redundant object",
    "layered pane",
    "scroll pane",
    "viewport",
    "split pane",
    "glass pane",
    "root pane",
];

fn short(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= MAX_TEXT {
        return text.to_owned();
    }
    let mut s: String = text.chars().take(MAX_TEXT).collect();
    s.push('…');
    s
}

fn keep(info: &NodeInfo) -> bool {
    !LAYOUT_ROLES.contains(&info.role.as_str())
        || !info.name.trim().is_empty()
        || !info.description.trim().is_empty()
}

/// Pruned nodes for `raw[idx]`, refs assigned in document order.
pub fn prune(raw: &[Raw], idx: usize, refs: &mut Vec<ObjRef>) -> Vec<Node> {
    let Some(r) = raw.get(idx) else {
        return Vec::new();
    };
    if decode_states(&r.info.states).contains(&"defunct") {
        return Vec::new();
    }
    let mut node = if keep(&r.info) {
        refs.push(r.obj.clone());
        Some(Node {
            reference: format!("a{}", refs.len()),
            role: r.info.role.clone(),
            name: short(&r.info.name),
            description: short(&r.info.description),
            states: shown_states(&r.info.states),
            children: Vec::new(),
        })
    } else {
        None
    };
    let children: Vec<Node> = r
        .children
        .iter()
        .flat_map(|c| prune(raw, *c, refs))
        .collect();
    match node.as_mut() {
        Some(n) => {
            n.children = children;
            node.into_iter().collect()
        }
        None => children,
    }
}

/// What a walk found.
#[derive(Debug, Default)]
pub struct Walked {
    pub raw: Vec<Raw>,
    /// Indices of the applications walked.
    pub apps: Vec<usize>,
    pub truncated: bool,
}

/// Walks the applications (those whose name contains `app`, ignoring case)
/// depth first, up to `max_depth` below each application and `max_nodes`
/// objects in all.
async fn walk<B: Bus>(
    bus: &B,
    app: Option<&str>,
    max_depth: u32,
    max_nodes: u32,
) -> anyhow::Result<Walked> {
    let mut out = Walked::default();
    let apps = bus
        .children(&ObjRef::root())
        .await
        .context("listing applications on the accessibility bus")?;
    let wanted = app.map(str::to_lowercase);
    let mut seen: HashSet<ObjRef> = HashSet::new();
    for app_obj in apps {
        // An application that just exited is skipped.
        let Ok(info) = bus.info(&app_obj).await else {
            continue;
        };
        if let Some(w) = &wanted {
            if !info.name.to_lowercase().contains(w.as_str()) {
                continue;
            }
        }
        if out.raw.len() >= max_nodes as usize {
            out.truncated = true;
            break;
        }
        seen.insert(app_obj.clone());
        out.apps.push(out.raw.len());
        out.raw.push(Raw {
            obj: app_obj,
            info,
            children: Vec::new(),
        });
        // (index, depth) of objects whose children are still to fetch.
        let mut stack = vec![(out.raw.len() - 1, 0u32)];
        while let Some((idx, depth)) = stack.pop() {
            if depth >= max_depth {
                out.truncated = true;
                continue;
            }
            let obj = out.raw[idx].obj.clone();
            let Ok(children) = bus.children(&obj).await else {
                continue;
            };
            let mut added = Vec::new();
            for child in children {
                if out.raw.len() >= max_nodes as usize {
                    out.truncated = true;
                    break;
                }
                if !seen.insert(child.clone()) {
                    continue;
                }
                let Ok(info) = bus.info(&child).await else {
                    continue;
                };
                added.push(out.raw.len());
                out.raw.push(Raw {
                    obj: child,
                    info,
                    children: Vec::new(),
                });
            }
            out.raw[idx].children.clone_from(&added);
            // Depth first, in order.
            stack.extend(added.into_iter().rev().map(|c| (c, depth + 1)));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------- ref memory

/// Objects behind `a1..aN` of the last `app_tree`.
static REFS: Mutex<Vec<ObjRef>> = Mutex::new(Vec::new());

fn remember(refs: Vec<ObjRef>) {
    let mut r = REFS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *r = refs;
}

fn resolve(reference: &str) -> anyhow::Result<ObjRef> {
    let n: usize = reference
        .strip_prefix('a')
        .and_then(|n| n.parse().ok())
        .filter(|n| *n > 0)
        .with_context(|| format!("{reference:?} is not a ref from app_tree (a1, a2, ...)"))?;
    let refs = REFS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    refs.get(n - 1)
        .cloned()
        .with_context(|| format!("unknown ref {reference}; call app_tree again"))
}

// ------------------------------------------------------------- arguments

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TreeArgs {
    app: Option<String>,
    max_depth: Option<u32>,
    max_nodes: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActArgs {
    #[serde(rename = "ref")]
    reference: String,
    action: String,
    text: Option<String>,
}

fn parse_act(a: &ActArgs) -> anyhow::Result<Act> {
    Ok(match a.action.as_str() {
        "click" => Act::Click,
        "focus" => Act::Focus,
        "set_text" => Act::SetText(a.text.clone().context("set_text needs \"text\"")?),
        other => bail!("unknown action {other:?} (click, set_text, focus)"),
    })
}

async fn tree<B: Bus>(bus: &B, args: TreeArgs) -> anyhow::Result<Value> {
    let depth = args.max_depth.unwrap_or(DEFAULT_DEPTH).clamp(1, MAX_DEPTH);
    let nodes = args.max_nodes.unwrap_or(DEFAULT_NODES).clamp(1, MAX_NODES);
    let walked = walk(bus, args.app.as_deref(), depth, nodes).await?;
    let mut refs = Vec::new();
    let apps: Vec<Node> = walked
        .apps
        .iter()
        .flat_map(|i| prune(&walked.raw, *i, &mut refs))
        .collect();
    let shown = refs.len();
    remember(refs);
    Ok(json!({
        "apps": apps,
        "nodes": shown,
        "truncated": walked.truncated,
    }))
}

async fn act<B: Bus>(bus: &B, args: ActArgs) -> anyhow::Result<Value> {
    let action = parse_act(&args)?;
    let obj = resolve(&args.reference)?;
    bus.act(&obj, &action).await?;
    Ok(json!({"ok": true, "ref": args.reference, "action": args.action}))
}

// ------------------------------------------------------------- D-Bus

/// Session bus address: the display state file, else the environment.
fn session_address() -> anyhow::Result<String> {
    if let Some(home) = std::env::var_os("HOME") {
        let file = PathBuf::from(home).join(".neurox/display/state.json");
        if let Ok(text) = std::fs::read_to_string(&file) {
            let state: Value = serde_json::from_str(&text)
                .with_context(|| format!("reading {}", file.display()))?;
            if let Some(addr) = state.get("dbus_address").and_then(Value::as_str) {
                return Ok(addr.to_owned());
            }
        }
    }
    match std::env::var("DBUS_SESSION_BUS_ADDRESS") {
        Ok(addr) if !addr.is_empty() => Ok(addr),
        _ => bail!(
            "no display is running in this worktree, so there is no accessibility bus; \
start the app through a GUI tool first"
        ),
    }
}

struct ZBus {
    conn: zbus::Connection,
}

impl ZBus {
    async fn connect() -> anyhow::Result<Self> {
        let session = zbus::connection::Builder::address(session_address()?.as_str())?
            .build()
            .await
            .context("connecting to the session bus")?;
        let reply = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .await
            .context("asking for the accessibility bus (is at-spi2-core running?)")?;
        let address: String = reply.body().deserialize()?;
        let conn = zbus::connection::Builder::address(address.as_str())?
            .build()
            .await
            .context("connecting to the accessibility bus")?;
        Ok(Self { conn })
    }

    async fn call<B, R>(
        &self,
        obj: &ObjRef,
        iface: &str,
        method: &str,
        body: &B,
    ) -> anyhow::Result<R>
    where
        B: Serialize + zbus::zvariant::DynamicType,
        R: for<'d> Deserialize<'d> + zbus::zvariant::Type,
    {
        let reply = self
            .conn
            .call_method(
                Some(obj.bus.as_str()),
                obj.path.as_str(),
                Some(iface),
                method,
                body,
            )
            .await
            .with_context(|| format!("{iface}.{method} on {}{}", obj.bus, obj.path))?;
        Ok(reply.body().deserialize()?)
    }

    async fn property(&self, obj: &ObjRef, name: &str) -> anyhow::Result<String> {
        let value: zbus::zvariant::OwnedValue = self
            .call(
                obj,
                "org.freedesktop.DBus.Properties",
                "Get",
                &(ACCESSIBLE, name),
            )
            .await?;
        Ok(String::try_from(value).unwrap_or_default())
    }
}

impl Bus for ZBus {
    async fn children(&self, obj: &ObjRef) -> anyhow::Result<Vec<ObjRef>> {
        let children: Vec<(String, zbus::zvariant::OwnedObjectPath)> =
            self.call(obj, ACCESSIBLE, "GetChildren", &()).await?;
        Ok(children
            .into_iter()
            .map(|(bus, path)| ObjRef {
                bus,
                path: path.as_str().to_owned(),
            })
            .collect())
    }

    async fn info(&self, obj: &ObjRef) -> anyhow::Result<NodeInfo> {
        let role: String = self.call(obj, ACCESSIBLE, "GetRoleName", &()).await?;
        let states: Vec<u32> = self.call(obj, ACCESSIBLE, "GetState", &()).await?;
        Ok(NodeInfo {
            role,
            name: self.property(obj, "Name").await.unwrap_or_default(),
            description: self.property(obj, "Description").await.unwrap_or_default(),
            states,
        })
    }

    async fn act(&self, obj: &ObjRef, act: &Act) -> anyhow::Result<()> {
        let done: bool = match act {
            Act::Click => self
                .call(obj, "org.a11y.atspi.Action", "DoAction", &(0i32,))
                .await
                .context("this element has no action; try focus")?,
            Act::SetText(text) => self
                .call(
                    obj,
                    "org.a11y.atspi.EditableText",
                    "SetTextContents",
                    &(text.as_str(),),
                )
                .await
                .context("this element is not editable text")?,
            Act::Focus => self
                .call(obj, "org.a11y.atspi.Component", "GrabFocus", &())
                .await
                .context("this element cannot take focus")?,
        };
        if !done {
            bail!("the application refused the action");
        }
        Ok(())
    }
}

// ------------------------------------------------------------ MCP glue

/// Tool definitions, listed with the other built-ins.
pub fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "app_tree".to_owned(),
            description: Some(
                "Accessibility tree (AT-SPI) of the desktop apps running on this worktree's \
virtual display: role, name, description and states (focused, checked, editable, disabled, ...) \
of each meaningful element, with a ref (a1, a2, ...) for app_act. Refs are valid until the next \
app_tree. Prefer this over screen_capture; for web pages use browser_snapshot."
                    .to_owned(),
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "app": {"type": "string", "description": "Only applications whose name contains this (case-insensitive)."},
                    "max_depth": {"type": "integer", "minimum": 1, "maximum": MAX_DEPTH, "description": "Default 30."},
                    "max_nodes": {"type": "integer", "minimum": 1, "maximum": MAX_NODES, "description": "Objects visited at most. Default 2000."}
                },
                "additionalProperties": false
            }),
            output_schema: None,
        },
        Tool {
            name: "app_act".to_owned(),
            description: Some(
                "Act on an element of the last app_tree: click (its first action), set_text \
(replace the contents of editable text) or focus. Call app_tree again to see the result."
                    .to_owned(),
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "ref": {"type": "string", "pattern": "^a[0-9]+$"},
                    "action": {"type": "string", "enum": ["click", "set_text", "focus"]},
                    "text": {"type": "string", "description": "For set_text."}
                },
                "required": ["ref", "action"],
                "additionalProperties": false
            }),
            output_schema: None,
        },
    ]
}

fn result(r: anyhow::Result<Value>) -> CallToolResult {
    match r {
        Ok(v) => CallToolResult::structured(v),
        Err(e) => CallToolResult::error(format!("{e:#}")),
    }
}

/// Runs `app_tree` or `app_act`; `None` for other tools.
pub async fn call(name: &str, arguments: &Value) -> Option<CallToolResult> {
    if name != "app_tree" && name != "app_act" {
        return None;
    }
    let work = async {
        let bus = ZBus::connect().await?;
        if name == "app_tree" {
            let args: TreeArgs =
                serde_json::from_value(arguments.clone()).context("invalid arguments")?;
            tree(&bus, args).await
        } else {
            let args: ActArgs =
                serde_json::from_value(arguments.clone()).context("invalid arguments")?;
            act(&bus, args).await
        }
    };
    Some(result(
        tokio::time::timeout(TIMEOUT, work)
            .await
            .unwrap_or_else(|_| {
                Err(anyhow::anyhow!(
                    "the accessibility bus did not answer within {TIMEOUT:?}"
                ))
            }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A fake accessibility bus: path → (info, children).
    #[derive(Default)]
    struct Fake {
        nodes: HashMap<String, (NodeInfo, Vec<String>)>,
        acts: Mutex<Vec<(String, Act)>>,
    }

    fn obj(path: &str) -> ObjRef {
        ObjRef {
            bus: if path == ROOT_PATH { REGISTRY } else { ":1.5" }.to_owned(),
            path: path.to_owned(),
        }
    }

    impl Fake {
        fn add(&mut self, path: &str, role: &str, name: &str, states: &[u32], children: &[&str]) {
            self.nodes.insert(
                path.to_owned(),
                (
                    NodeInfo {
                        role: role.to_owned(),
                        name: name.to_owned(),
                        description: String::new(),
                        states: states.to_vec(),
                    },
                    children.iter().map(|c| (*c).to_owned()).collect(),
                ),
            );
        }
    }

    impl Bus for Fake {
        async fn children(&self, o: &ObjRef) -> anyhow::Result<Vec<ObjRef>> {
            let (_, c) = self.nodes.get(&o.path).context("no such object")?;
            Ok(c.iter().map(|p| obj(p)).collect())
        }
        async fn info(&self, o: &ObjRef) -> anyhow::Result<NodeInfo> {
            Ok(self.nodes.get(&o.path).context("no such object")?.0.clone())
        }
        async fn act(&self, o: &ObjRef, act: &Act) -> anyhow::Result<()> {
            self.acts
                .lock()
                .map_err(|_| anyhow::anyhow!("poisoned"))?
                .push((o.path.clone(), act.clone()));
            Ok(())
        }
    }

    const ENABLED: u32 = 1 << 8;
    const FOCUSABLE: u32 = 1 << 11;
    const FOCUSED: u32 = 1 << 12;
    const EDITABLE: u32 = 1 << 7;
    const SHOWING: u32 = 1 << 25;
    const DEFUNCT: u32 = 1 << 6;

    /// A login window: frame > filler > panel > [label, entry, button];
    /// a defunct node; a second app.
    fn login() -> Fake {
        let mut f = Fake::default();
        f.add(ROOT_PATH, "desktop frame", "main", &[], &["/app1", "/app2"]);
        f.add("/app1", "application", "gtk-login", &[], &["/frame"]);
        f.add(
            "/frame",
            "frame",
            "Login",
            &[ENABLED | SHOWING],
            &["/filler"],
        );
        f.add("/filler", "filler", "", &[ENABLED], &["/panel", "/gone"]);
        f.add("/panel", "panel", "", &[], &["/label", "/entry", "/button"]);
        f.add("/label", "label", "User name", &[ENABLED | SHOWING], &[]);
        f.add(
            "/entry",
            "text",
            "",
            &[ENABLED | FOCUSABLE | FOCUSED | EDITABLE | SHOWING],
            &[],
        );
        f.add(
            "/button",
            "push button",
            "Sign in",
            &[FOCUSABLE | SHOWING],
            &[],
        );
        f.add("/gone", "label", "old", &[DEFUNCT], &[]);
        f.add("/app2", "application", "xterm", &[], &["/term"]);
        f.add("/term", "terminal", "", &[ENABLED], &[]);
        f
    }

    #[test]
    fn states_decode_both_words() {
        assert_eq!(
            decode_states(&[ENABLED | FOCUSED, 0]),
            ["enabled", "focused"]
        );
        // Bit 32 + 1 = 33: required; 32 + 11 = 43: read_only.
        assert_eq!(
            decode_states(&[0, (1 << 1) | (1 << 11)]),
            ["required", "read_only"]
        );
        // Unknown bits are ignored.
        assert!(decode_states(&[0, 1 << 31]).is_empty());
        assert_eq!(
            shown_states(&[ENABLED | SHOWING | FOCUSABLE]),
            ["focusable"]
        );
        assert_eq!(shown_states(&[FOCUSABLE]), ["focusable", "disabled"]);
        assert!(shown_states(&[SHOWING]).is_empty());
    }

    #[tokio::test]
    async fn tree_prunes_layout_and_assigns_refs() -> anyhow::Result<()> {
        let fake = login();
        let v = tree(&fake, TreeArgs::default()).await?;
        assert_eq!(v["nodes"], 7);
        assert_eq!(v["truncated"], false);
        let app = &v["apps"][0];
        assert_eq!(
            (app["ref"].as_str(), app["name"].as_str()),
            (Some("a1"), Some("gtk-login"))
        );
        let frame = &app["children"][0];
        assert_eq!(frame["ref"], "a2");
        // filler and panel are gone; their children moved up.
        let kids: Vec<(&str, &str)> = frame["children"]
            .as_array()
            .context("children")?
            .iter()
            .map(|n| {
                (
                    n["ref"].as_str().unwrap_or(""),
                    n["role"].as_str().unwrap_or(""),
                )
            })
            .collect();
        assert_eq!(
            kids,
            [("a3", "label"), ("a4", "text"), ("a5", "push button")]
        );
        let entry = &frame["children"][1];
        assert_eq!(entry["states"], json!(["editable", "focusable", "focused"]));
        assert!(entry.get("name").is_none());
        assert_eq!(
            frame["children"][2]["states"],
            json!(["focusable", "disabled"])
        );
        assert_eq!(v["apps"][1]["name"], "xterm");

        // Refs resolve to the objects until the next tree.
        assert_eq!(resolve("a4")?, obj("/entry"));
        assert!(resolve("a99").is_err());
        assert!(resolve("x1").is_err());
        assert!(resolve("a0").is_err());

        act(
            &fake,
            ActArgs {
                reference: "a4".into(),
                action: "set_text".into(),
                text: Some("alice".into()),
            },
        )
        .await?;
        act(
            &fake,
            ActArgs {
                reference: "a5".into(),
                action: "click".into(),
                text: None,
            },
        )
        .await?;
        let acts = fake
            .acts
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))?
            .clone();
        assert_eq!(
            acts,
            [
                ("/entry".to_owned(), Act::SetText("alice".into())),
                ("/button".to_owned(), Act::Click)
            ]
        );
        let bad = act(
            &fake,
            ActArgs {
                reference: "a4".into(),
                action: "set_text".into(),
                text: None,
            },
        )
        .await;
        assert!(bad.is_err());
        let bad = act(
            &fake,
            ActArgs {
                reference: "a4".into(),
                action: "drag".into(),
                text: None,
            },
        )
        .await;
        assert!(bad.is_err());

        // Filtering by application replaces the refs.
        let v = tree(
            &fake,
            TreeArgs {
                app: Some("XTERM".into()),
                ..Default::default()
            },
        )
        .await?;
        assert_eq!(v["nodes"], 2);
        assert_eq!(resolve("a2")?, obj("/term"));
        assert!(resolve("a3").is_err());
        Ok(())
    }

    #[tokio::test]
    async fn walk_is_bounded_and_survives_cycles() -> anyhow::Result<()> {
        let mut fake = login();
        // A cycle from the button back to the frame.
        fake.add("/button", "push button", "Sign in", &[], &["/frame"]);
        let walked = walk(&fake, Some("gtk"), 30, 2000).await?;
        assert!(!walked.truncated);
        // app1, frame, filler, panel, gone, label, entry, button: each once.
        assert_eq!(walked.raw.len(), 8);
        let walked = walk(&fake, None, 1, 2000).await?;
        assert!(walked.truncated);
        // app1 + frame (depth 1), app2 + term.
        assert_eq!(walked.raw.len(), 4);
        let walked = walk(&fake, None, 30, 3).await?;
        assert!(walked.truncated);
        assert_eq!(walked.raw.len(), 3);
        Ok(())
    }
}
