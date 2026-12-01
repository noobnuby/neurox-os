//! Model Context Protocol types shared by the built-in server
//! (`neurox mcp serve`) and the gateway's client of external servers in
//! agentd (docs/decisions/0009). Only the subset Neurox uses: lifecycle,
//! `tools/*` and `ping`. Field names follow the MCP specification
//! (camelCase on the wire).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Protocol versions this implementation speaks, newest first.
pub const PROTOCOL_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// Version to answer an `initialize` with: the client's if supported, else
/// the newest.
pub fn negotiate_version(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|r| PROTOCOL_VERSIONS.iter().copied().find(|v| *v == r))
        .unwrap_or(PROTOCOL_VERSIONS[0])
}

/// Separator between an external server's name and its tool's name in the
/// tools listed to agents (`github__create_pr`).
pub const TOOL_SEPARATOR: &str = "__";

/// Name of the built-in server, as recorded in the call log.
pub const BUILTIN_SERVER: &str = "neurox";

/// Splits `<server>__<tool>`; `None` for built-in tool names.
pub fn split_tool_name(name: &str) -> Option<(&str, &str)> {
    let (server, tool) = name.split_once(TOOL_SEPARATOR)?;
    (!server.is_empty() && !tool.is_empty()).then_some((server, tool))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Implementation {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub protocol_version: String,
    #[serde(default)]
    pub capabilities: Value,
    pub client_info: Option<Implementation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    pub protocol_version: String,
    pub capabilities: Value,
    pub server_info: Implementation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// A tool definition (`tools/list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema of the arguments (`{"type": "object", ...}`).
    pub input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListToolsResult {
    pub tools: Vec<Tool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallToolParams {
    pub name: String,
    #[serde(default)]
    pub arguments: Option<Value>,
}

/// One content block of a tool result. Neurox produces text only; other
/// kinds from external servers are passed through untouched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Content {
    Text {
        #[serde(rename = "type")]
        kind: TextKind,
        text: String,
    },
    Other(Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextKind {
    Text,
}

impl Content {
    pub fn text(text: impl Into<String>) -> Self {
        Content::Text {
            kind: TextKind::Text,
            text: text.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolResult {
    pub content: Vec<Content>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_error: bool,
}

impl CallToolResult {
    /// A structured result, also given as JSON text for older clients
    /// (spec §9: "모든 결과는 구조화된 JSON").
    pub fn structured(value: Value) -> Self {
        Self {
            content: vec![Content::text(value.to_string())],
            structured_content: Some(value),
            is_error: false,
        }
    }

    /// A tool-level error the agent can read and react to.
    pub fn error(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            content: vec![Content::text(message.clone())],
            structured_content: Some(serde_json::json!({ "error": message })),
            is_error: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_negotiation() {
        assert_eq!(negotiate_version(Some("2025-03-26")), "2025-03-26");
        assert_eq!(negotiate_version(Some("1999-01-01")), PROTOCOL_VERSIONS[0]);
        assert_eq!(negotiate_version(None), PROTOCOL_VERSIONS[0]);
    }

    #[test]
    fn tool_names_split_on_first_separator() {
        assert_eq!(
            split_tool_name("github__create_pr"),
            Some(("github", "create_pr"))
        );
        assert_eq!(split_tool_name("a__b__c"), Some(("a", "b__c")));
        assert_eq!(split_tool_name("system_state"), None);
        assert_eq!(split_tool_name("__x"), None);
    }

    #[test]
    fn results_use_mcp_field_names() -> Result<(), serde_json::Error> {
        let r = CallToolResult::structured(serde_json::json!({"ok": true}));
        let v = serde_json::to_value(&r)?;
        assert_eq!(v["content"][0]["type"], "text");
        assert_eq!(v["structuredContent"]["ok"], true);
        assert!(v.get("isError").is_none());
        let e = serde_json::to_value(CallToolResult::error("no"))?;
        assert_eq!(e["isError"], true);
        let image = serde_json::json!({"content": [{"type": "image", "data": "x", "mimeType": "image/png"}]});
        let parsed: CallToolResult = serde_json::from_value(image.clone())?;
        assert_eq!(serde_json::to_value(parsed)?, image);
        Ok(())
    }

    #[test]
    fn tool_definition_round_trips() -> Result<(), serde_json::Error> {
        let t = Tool {
            name: "system_state".into(),
            description: Some("x".into()),
            input_schema: serde_json::json!({"type": "object"}),
            output_schema: None,
        };
        let v = serde_json::to_value(&t)?;
        assert!(v.get("inputSchema").is_some());
        assert_eq!(serde_json::from_value::<Tool>(v)?, t);
        Ok(())
    }
}
