//! `[deps]` requests → nixpkgs attributes, and version matching (ADR 0008
//! "Backend"). Pure functions.
//!
//! One package per dependency: `rust` maps to `rustc` only; `cargo` is a
//! separate dependency (`cargo = "*"`).

/// Whether `attr` is safe to put into a Nix expression (inside quotes).
pub fn is_valid_attr(attr: &str) -> bool {
    !attr.is_empty()
        && attr
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `*` (or empty): any version.
pub fn is_any(request: &str) -> bool {
    let r = request.trim();
    r.is_empty() || r == "*"
}

/// The numeric components of a request such as `3.11`; `None` for `*` or a
/// request that is not dotted numbers.
fn numeric_parts(request: &str) -> Option<Vec<&str>> {
    let r = request.trim();
    if is_any(r) {
        return None;
    }
    let parts: Vec<&str> = r.split('.').collect();
    if parts
        .iter()
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        Some(parts)
    } else {
        None
    }
}

/// Whether a request is understood: `*` or dotted numbers (`3`, `3.11`,
/// `1.23.4`).
pub fn is_valid_request(request: &str) -> bool {
    is_any(request) || numeric_parts(request).is_some()
}

/// Whether `version` satisfies `request`: the request's dot-separated
/// components are a prefix of the version's (`3.11` matches `3.11.14` and
/// `3.11`, not `3.110` or `3.1`).
pub fn version_matches(request: &str, version: &str) -> bool {
    if is_any(request) {
        return true;
    }
    let want: Vec<&str> = request.trim().split('.').collect();
    let have: Vec<&str> = version.trim().split('.').collect();
    want.len() <= have.len() && want.iter().zip(&have).all(|(w, h)| w == h)
}

/// Candidate nixpkgs attributes for `name` at `request`, most specific
/// first. The default attribute comes last so that, for example, a
/// `python3` that already is 3.11 satisfies `python = "3.11"` when there is
/// no `python311`. Attributes that are not [`is_valid_attr`] are dropped.
pub fn candidates(name: &str, request: &str) -> Vec<String> {
    let parts = numeric_parts(request);
    let major = parts.as_ref().and_then(|p| p.first().copied());
    let minor = parts.as_ref().and_then(|p| p.get(1).copied());
    let mut out: Vec<String> = Vec::new();
    match name {
        "python" | "python3" => {
            match (major, minor) {
                (Some(ma), Some(mi)) => out.push(format!("python{ma}{mi}")),
                (Some(ma), None) => out.push(format!("python{ma}")),
                _ => {}
            }
            out.push("python3".to_owned());
        }
        "nodejs" | "node" => {
            if let Some(ma) = major {
                out.push(format!("nodejs_{ma}"));
            }
            out.push("nodejs".to_owned());
        }
        "postgresql" | "postgres" => {
            if let Some(ma) = major {
                out.push(format!("postgresql_{ma}"));
            }
            out.push("postgresql".to_owned());
        }
        "go" | "golang" => {
            if let (Some(ma), Some(mi)) = (major, minor) {
                out.push(format!("go_{ma}_{mi}"));
            }
            out.push("go".to_owned());
        }
        "rust" | "rustc" => out.push("rustc".to_owned()),
        "ruby" => {
            if let (Some(ma), Some(mi)) = (major, minor) {
                out.push(format!("ruby_{ma}_{mi}"));
            }
            out.push("ruby".to_owned());
        }
        "java" | "jdk" => {
            if let Some(ma) = major {
                out.push(format!("jdk{ma}"));
            }
            out.push("jdk".to_owned());
        }
        // The program is `Xvfb`; the package is `xvfb` (ADR 0010).
        "Xvfb" => out.push("xvfb".to_owned()),
        "chrome" => out.push("chromium".to_owned()),
        _ => out.push(name.to_owned()),
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|a| is_valid_attr(a) && seen.insert(a.clone()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, request: &str) -> Vec<String> {
        candidates(name, request)
    }

    #[test]
    fn python() {
        assert_eq!(c("python", "3.11"), ["python311", "python3"]);
        assert_eq!(c("python", "3"), ["python3"]);
        assert_eq!(c("python", "*"), ["python3"]);
        assert_eq!(c("python", "3.11.4"), ["python311", "python3"]);
    }

    #[test]
    fn node_postgres_go() {
        assert_eq!(c("nodejs", "20"), ["nodejs_20", "nodejs"]);
        assert_eq!(c("node", "*"), ["nodejs"]);
        assert_eq!(c("postgresql", "16"), ["postgresql_16", "postgresql"]);
        assert_eq!(c("go", "1.23"), ["go_1_23", "go"]);
        assert_eq!(c("go", "1"), ["go"]);
        assert_eq!(c("go", "*"), ["go"]);
    }

    #[test]
    fn rust_is_rustc_only() {
        assert_eq!(c("rust", "*"), ["rustc"]);
        assert_eq!(c("rust", "1.83"), ["rustc"]);
        assert_eq!(c("rustc", "1.83"), ["rustc"]);
        assert_eq!(c("cargo", "*"), ["cargo"]);
    }

    /// The `[deps]` entries the GUI tools name (ADR 0010): one nixpkgs
    /// package each, top-level attributes of nixos-26.05.
    #[test]
    fn display_and_browser_packages() {
        assert_eq!(c("xvfb", "*"), ["xvfb"]);
        assert_eq!(c("Xvfb", "*"), ["xvfb"]);
        assert_eq!(c("dbus", "*"), ["dbus"]);
        assert_eq!(c("at-spi2-core", "*"), ["at-spi2-core"]);
        assert_eq!(c("dejavu_fonts", "*"), ["dejavu_fonts"]);
        assert_eq!(c("chromium", "*"), ["chromium"]);
        assert_eq!(c("chrome", "*"), ["chromium"]);
    }

    #[test]
    fn generic_and_invalid() {
        assert_eq!(c("ripgrep", "*"), ["ripgrep"]);
        assert_eq!(c("ripgrep", "14"), ["ripgrep"]);
        assert!(c("evil\"; builtins.abort \"x", "*").is_empty());
        assert!(c("a.b", "*").is_empty());
        assert!(c("", "*").is_empty());
    }

    #[test]
    fn attr_validation() {
        assert!(is_valid_attr("go_1_23"));
        assert!(is_valid_attr("tree-sitter"));
        assert!(!is_valid_attr("a b"));
        assert!(!is_valid_attr("${x}"));
        assert!(!is_valid_attr("a\"b"));
        assert!(!is_valid_attr(""));
    }

    #[test]
    fn versions() {
        assert!(version_matches("3.11", "3.11.14"));
        assert!(version_matches("3.11", "3.11"));
        assert!(!version_matches("3.11", "3.110"));
        assert!(!version_matches("3.11", "3.1"));
        assert!(!version_matches("3.11", "3"));
        assert!(version_matches("20", "20.18.1"));
        assert!(!version_matches("20", "2.0"));
        assert!(!version_matches("2", "20.1"));
        assert!(version_matches("*", "anything"));
        assert!(version_matches("1.83", "1.83.0"));
    }

    #[test]
    fn requests() {
        assert!(is_valid_request("*"));
        assert!(is_valid_request("3.11"));
        assert!(is_valid_request("16"));
        assert!(!is_valid_request(">=3.11"));
        assert!(!is_valid_request("3..1"));
        assert!(!is_valid_request("latest"));
    }
}
