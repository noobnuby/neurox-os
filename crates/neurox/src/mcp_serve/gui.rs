//! GUI tools of the built-in MCP server (ADR 0010): the virtual display,
//! the browser and the screen. One call at a time (one browser, one
//! display per worktree).

use base64::Engine;
use neurox_core::agent_api::{self, DisplayInfo};
use neurox_core::mcp::{CallToolResult, Content};
use neurox_core::rpc::RpcError;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{AgentLink, CallError};
use crate::browser::{Action, Browser, BrowserError};
use crate::display::{Display, DisplayConfig};

/// Names of the GUI tools.
pub const TOOLS: &[&str] = &[
    "browser_open",
    "browser_snapshot",
    "browser_act",
    "browser_tabs",
    "screen_capture",
];

pub struct Gui {
    cfg: DisplayConfig,
    /// The Xvfb pid last reported to agentd.
    reported: Option<u32>,
    browser: Option<Browser>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenArgs {
    url: String,
    #[serde(default)]
    new_tab: bool,
    #[serde(default)]
    tab: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TabArgs {
    #[serde(default)]
    tab: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActArgs {
    #[serde(default, rename = "ref")]
    reference: Option<String>,
    action: Action,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    tab: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

fn parse<T: serde::de::DeserializeOwned>(a: &Value) -> Result<T, CallToolResult> {
    serde_json::from_value(a.clone())
        .map_err(|e| CallToolResult::error(format!("invalid arguments: {e}")))
}

fn done(r: Result<Value, BrowserError>) -> CallToolResult {
    match r {
        Ok(v) => CallToolResult::structured(v),
        Err(e) => CallToolResult::error(e.to_string()),
    }
}

impl Gui {
    pub fn new(cfg: DisplayConfig) -> Self {
        Self {
            cfg,
            reported: None,
            browser: None,
        }
    }

    /// Starts (or finds) the display and tells agentd where Xvfb is.
    async fn display(&mut self, link: &AgentLink) -> Result<Display, BrowserError> {
        let cfg = self.cfg.clone();
        let display = tokio::task::spawn_blocking(move || cfg.ensure())
            .await
            .map_err(|e| BrowserError::Tool(format!("starting the display: {e}")))??;
        for w in &display.warnings {
            eprintln!("neurox mcp: display: {w}");
        }
        if let Some(pid) = display.xvfb_pid.filter(|p| self.reported != Some(*p)) {
            let info = DisplayInfo {
                pid,
                display: display.number,
            };
            match link.call::<agent_api::DisplayStarted>(info).await {
                Ok(()) => self.reported = Some(pid),
                Err(CallError::Rpc(e)) if e.code == RpcError::METHOD_NOT_FOUND => {
                    self.reported = Some(pid);
                }
                Err(e) => eprintln!("neurox mcp: reporting the display failed: {e}"),
            }
        }
        Ok(display)
    }

    async fn browser(&mut self, link: &AgentLink) -> Result<&mut Browser, BrowserError> {
        let alive = match &self.browser {
            Some(b) => b.alive().await,
            None => false,
        };
        if !alive {
            self.browser = None;
            let display = self.display(link).await?;
            self.browser = Some(Browser::ensure(&self.cfg, &display).await?);
        }
        self.browser
            .as_mut()
            .ok_or_else(|| BrowserError::Tool("the browser is not running".to_owned()))
    }

    /// Runs GUI tool `name`.
    pub async fn call(&mut self, link: &AgentLink, name: &str, a: &Value) -> CallToolResult {
        let r = async {
            Ok::<_, CallToolResult>(match name {
                "browser_open" => {
                    let p: OpenArgs = parse(a)?;
                    match self.browser(link).await {
                        Ok(b) => done(b.open(&p.url, p.new_tab, p.tab.as_deref()).await),
                        Err(e) => done(Err(e)),
                    }
                }
                "browser_snapshot" => {
                    let p: TabArgs = parse(a)?;
                    match self.browser(link).await {
                        Ok(b) => done(b.snapshot(p.tab.as_deref()).await),
                        Err(e) => done(Err(e)),
                    }
                }
                "browser_act" => {
                    let p: ActArgs = parse(a)?;
                    match self.browser(link).await {
                        Ok(b) => done(
                            b.act(
                                p.reference.as_deref(),
                                p.action,
                                p.text.as_deref(),
                                p.tab.as_deref(),
                            )
                            .await,
                        ),
                        Err(e) => done(Err(e)),
                    }
                }
                "browser_tabs" => {
                    let _: NoArgs = parse(a)?;
                    match self.browser(link).await {
                        Ok(b) => done(b.tabs().await),
                        Err(e) => done(Err(e)),
                    }
                }
                "screen_capture" => {
                    let _: NoArgs = parse(a)?;
                    self.screen(link).await
                }
                other => CallToolResult::error(format!("unknown tool: {other}")),
            })
        };
        r.await.unwrap_or_else(|e| e)
    }

    async fn screen(&mut self, link: &AgentLink) -> CallToolResult {
        if let Err(e) = self.display(link).await {
            return CallToolResult::error(e.to_string());
        }
        let socket = self.cfg.x_socket();
        let shot = tokio::task::spawn_blocking(move || neurox_screen::capture_png(&socket)).await;
        match shot {
            Ok(Ok((width, height, png))) => image_result(width, height, &png),
            Ok(Err(e)) => CallToolResult::error(format!("screen capture failed: {e}")),
            Err(e) => CallToolResult::error(format!("screen capture failed: {e}")),
        }
    }
}

/// An MCP image result with the size as structured content.
pub fn image_result(width: u32, height: u32, png: &[u8]) -> CallToolResult {
    let size = json!({"width": width, "height": height});
    CallToolResult {
        content: vec![
            Content::Other(json!({
                "type": "image",
                "data": base64::engine::general_purpose::STANDARD.encode(png),
                "mimeType": "image/png",
            })),
            Content::text(size.to_string()),
        ],
        structured_content: Some(size),
        is_error: false,
    }
}

fn tab_property() -> Value {
    json!({
        "type": "string",
        "description": "Tab id from browser_tabs. Default: the current tab."
    })
}

pub const OPEN: &str = "Open a URL in this worktree's own browser (Chromium on its virtual \
display; cookies and logins persist per worktree) and wait for the page to load. Returns the \
page's accessibility snapshot (see browser_snapshot). Prefer an API or CLI when one exists; use \
the browser for web UIs. Traffic follows the worktree's network policy. localhost reaches \
servers running in this worktree.";

pub fn open_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "url": {"type": "string", "description": "Absolute URL, e.g. \"http://localhost:3000/login\"."},
            "new_tab": {"type": "boolean", "description": "Open in a new tab. Default false."},
            "tab": tab_property()
        },
        "required": ["url"],
        "additionalProperties": false
    })
}

pub const SNAPSHOT: &str = "The current page as a pruned accessibility tree: role, name, value \
and state (focused, checked, disabled, expanded, ...) of each meaningful element, nested. \
Elements you can act on have a ref such as \"e12\" for browser_act; refs are valid until the \
next snapshot. No pixels: use this instead of screenshots.";

pub fn snapshot_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"tab": tab_property()},
        "additionalProperties": false
    })
}

pub const ACT: &str = "Act on an element of the last snapshot by its ref, then return the new \
snapshot. click: click its center. type: focus it and replace its content with text. press: \
press the key in text (Enter, Tab, Escape, Backspace, ArrowDown, a single character...) on the \
element, or on the focused element without a ref. select: choose the option of a <select> whose \
value or label is text. focus: focus it.";

pub fn act_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ref": {"type": "string", "description": "Element ref from the last snapshot, e.g. \"e12\"."},
            "action": {"type": "string", "enum": ["click", "type", "press", "select", "focus"]},
            "text": {"type": "string", "description": "Text to type, key to press or option to select."},
            "tab": tab_property()
        },
        "required": ["action"],
        "additionalProperties": false
    })
}

pub const TABS: &str =
    "Tabs of this worktree's browser: tab id, URL, title and which one is current.";

pub const SCREEN: &str = "Screenshot (PNG) of this worktree's virtual display. Last resort: \
only for content without structure (canvas, charts, images); use browser_snapshot for web \
pages.";
