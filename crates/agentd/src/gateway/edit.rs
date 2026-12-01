//! `[mcp.<name>]` edits of project.toml that keep the rest of the file as
//! the human wrote it (`neurox project mcp add|rm`).

use toml_edit::{Array, DocumentMut, Item, Table};

use crate::project::manifest::McpServer;

/// Longest server name.
const MAX_NAME: usize = 32;

/// A server name: `[a-z0-9][a-z0-9_-]*`, at most 32 characters, without
/// `__` (the separator in the tool names agents see) and not ending in `_`.
/// It also becomes part of a systemd unit name.
pub fn validate_server_name(name: &str) -> Result<(), String> {
    let ok = name.len() <= MAX_NAME
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && !name.contains(neurox_core::mcp::TOOL_SEPARATOR)
        && !name.ends_with('_');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid MCP server name {name:?}: use up to {MAX_NAME} lowercase letters, digits, \
             '-' and single '_', starting with a letter or digit"
        ))
    }
}

fn array(items: &[String]) -> Item {
    let mut a = Array::new();
    for s in items {
        a.push(s.as_str());
    }
    toml_edit::value(a)
}

/// Adds or replaces `[mcp.<name>]`. A replaced table keeps its place and
/// the comment above it.
pub fn add_mcp(text: &str, name: &str, server: &McpServer) -> Result<String, String> {
    validate_server_name(name)?;
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("invalid TOML: {e}"))?;
    let root = doc.as_table_mut();
    if !root.contains_key("mcp") {
        let mut t = Table::new();
        t.set_implicit(true);
        root.insert("mcp", Item::Table(t));
    }
    let mcp = root
        .get_mut("mcp")
        .and_then(Item::as_table_mut)
        .ok_or("`mcp` must be a table ([mcp.<name>])")?;
    let mut table = Table::new();
    match mcp.get(name).and_then(Item::as_table) {
        Some(old) => {
            table.decor_mut().clone_from(old.decor());
            if let Some(pos) = old.position() {
                table.set_position(pos);
            }
        }
        None => {
            if !text.trim().is_empty() {
                table.decor_mut().set_prefix("\n");
            }
        }
    }
    table.insert("package", toml_edit::value(server.package.as_str()));
    for (key, list) in [
        ("secrets", &server.secrets),
        ("allow", &server.allow),
        ("ask", &server.ask),
        ("deny", &server.deny),
    ] {
        if !list.is_empty() {
            table.insert(key, array(list));
        }
    }
    mcp.insert(name, Item::Table(table));
    Ok(doc.to_string())
}

/// Removes `[mcp.<name>]` (and `[mcp]` when it becomes empty).
pub fn remove_mcp(text: &str, name: &str) -> Result<String, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("invalid TOML: {e}"))?;
    let root = doc.as_table_mut();
    let mcp = root
        .get_mut("mcp")
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| format!("`{name}` is not in [mcp]"))?;
    if mcp.remove(name).is_none() {
        return Err(format!("`{name}` is not in [mcp]"));
    }
    if mcp.is_empty() {
        root.remove("mcp");
    }
    Ok(doc.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::manifest;

    fn server(package: &str) -> McpServer {
        McpServer {
            package: package.to_owned(),
            secrets: vec!["GITHUB_TOKEN".into()],
            allow: vec!["read_*".into()],
            ask: vec!["create_pr".into(), "push".into()],
            deny: vec![],
        }
    }

    const BASE: &str =
        "# my project\n[project]\nname = \"app\"  # keep me\n\n[deps]\npython = \"3.11\"\n";

    #[test]
    fn add_appends_a_table_and_keeps_the_rest() -> Result<(), Box<dyn std::error::Error>> {
        let out = add_mcp(BASE, "github", &server("github-mcp@1.4"))?;
        assert!(out.starts_with(BASE), "{out}");
        assert!(out.contains(
            "[mcp.github]\npackage = \"github-mcp@1.4\"\nsecrets = [\"GITHUB_TOKEN\"]\n\
             allow = [\"read_*\"]\nask = [\"create_pr\", \"push\"]\n"
        ));
        assert!(!out.contains("[mcp]\n"), "no empty parent header: {out}");
        assert!(!out.contains("deny"));
        let m = manifest::parse(&out)?;
        assert_eq!(m.mcp.get("github"), Some(&server("github-mcp@1.4")));
        Ok(())
    }

    #[test]
    fn replacing_keeps_position_and_comment() -> Result<(), Box<dyn std::error::Error>> {
        let text = format!(
            "{BASE}\n# GitHub tools\n[mcp.github]\npackage = \"github-mcp@1.3\"\n\n[memory]\nfile = \"n.md\"\n"
        );
        let out = add_mcp(&text, "github", &server("github-mcp@1.4"))?;
        let header = out.find("[mcp.github]").ok_or("no table")?;
        let comment = out.find("# GitHub tools").ok_or("comment lost")?;
        let memory = out.find("[memory]").ok_or("memory lost")?;
        assert!(comment < header && header < memory, "{out}");
        assert!(!out.contains("1.3"));
        assert_eq!(manifest::parse(&out)?.mcp.len(), 1);
        // Another server goes next to it.
        let out2 = add_mcp(&out, "nixos", &server("mcp-nixos"))?;
        assert_eq!(manifest::parse(&out2)?.mcp.len(), 2);
        Ok(())
    }

    #[test]
    fn remove_drops_the_table_and_the_empty_parent() -> Result<(), Box<dyn std::error::Error>> {
        let one = add_mcp(BASE, "github", &server("github-mcp@1.4"))?;
        let two = add_mcp(&one, "other", &server("other"))?;
        let back = remove_mcp(&two, "other")?;
        assert_eq!(manifest::parse(&back)?.mcp.len(), 1);
        let none = remove_mcp(&back, "github")?;
        assert!(manifest::parse(&none)?.mcp.is_empty());
        assert_eq!(none.trim_end(), BASE.trim_end());
        assert!(remove_mcp(&none, "github").is_err());
        assert!(remove_mcp(BASE, "x").is_err());
        Ok(())
    }

    #[test]
    fn names() {
        for good in ["github", "a", "my-server", "a_b", "x1"] {
            assert!(validate_server_name(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "GitHub",
            "a__b",
            "a_",
            "-a",
            "_a",
            "a.b",
            "a b",
            &"x".repeat(33),
        ] {
            assert!(validate_server_name(bad).is_err(), "{bad}");
        }
        assert!(add_mcp(BASE, "a__b", &server("x")).is_err());
    }
}
