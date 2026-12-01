//! Per-tool policy of an external MCP server (spec §9, ADR 0009):
//! `deny` > `ask` > `allow`; a tool matching no pattern is `ask`.

use neurox_core::api::Decision;

/// Glob match: `*` is any run of characters (also empty), `?` exactly one
/// character; everything else matches itself. Case-sensitive.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    // Iterative matcher with backtracking to the last `*`.
    let (mut pi, mut ni) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, ni));
                pi += 1;
            }
            Some(&c) if c == '?' || c == n[ni] => {
                pi += 1;
                ni += 1;
            }
            _ => match star {
                Some((sp, sn)) => {
                    pi = sp + 1;
                    ni = sn + 1;
                    star = Some((sp, sn + 1));
                }
                None => return false,
            },
        }
    }
    p[pi.min(p.len())..].iter().all(|c| *c == '*')
}

/// The `allow`/`ask`/`deny` lists of one `[mcp.<name>]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolPolicy {
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
}

impl ToolPolicy {
    pub fn decide(&self, tool: &str) -> Decision {
        let any = |list: &[String]| list.iter().any(|p| glob_match(p, tool));
        if any(&self.deny) {
            Decision::Deny
        } else if any(&self.ask) {
            Decision::Ask
        } else if any(&self.allow) {
            Decision::Allow
        } else {
            Decision::Ask
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        let cases = [
            ("read_*", "read_file", true),
            ("read_*", "read_", true),
            ("read_*", "rea", false),
            ("read_*", "xread_file", false),
            ("*", "", true),
            ("*", "anything", true),
            ("", "", true),
            ("", "a", false),
            ("a?c", "abc", true),
            ("a?c", "ac", false),
            ("a?c", "abbc", false),
            ("*_pr", "create_pr", true),
            ("*_pr", "create_pr_x", false),
            ("a*b*c", "aXbYc", true),
            ("a*b*c", "aXbY", false),
            ("a*b*c", "abcbc", true),
            ("**", "x", true),
            ("create_pr", "create_pr", true),
            ("create_pr", "Create_pr", false),
            ("?", "é", true),
        ];
        for (pattern, name, want) in cases {
            assert_eq!(glob_match(pattern, name), want, "{pattern:?} vs {name:?}");
        }
    }

    fn policy(allow: &[&str], ask: &[&str], deny: &[&str]) -> ToolPolicy {
        let v = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect();
        ToolPolicy {
            allow: v(allow),
            ask: v(ask),
            deny: v(deny),
        }
    }

    #[test]
    fn deny_beats_ask_beats_allow_and_default_is_ask() {
        let p = policy(&["read_*", "*"], &["create_pr", "push"], &["delete_*"]);
        let table = [
            ("read_file", Decision::Allow),
            ("list_issues", Decision::Allow),
            ("create_pr", Decision::Ask),
            ("push", Decision::Ask),
            ("delete_repo", Decision::Deny),
        ];
        for (tool, want) in table {
            assert_eq!(p.decide(tool), want, "{tool}");
        }
        let spec = policy(&["read_*"], &["create_pr", "push"], &[]);
        assert_eq!(spec.decide("read_issue"), Decision::Allow);
        assert_eq!(spec.decide("merge_pr"), Decision::Ask, "unlisted tools ask");
        let strict = policy(&["read_*"], &["read_secret*"], &["read_secret_key"]);
        assert_eq!(strict.decide("read_secret_key"), Decision::Deny);
        assert_eq!(strict.decide("read_secret_x"), Decision::Ask);
        assert_eq!(strict.decide("read_x"), Decision::Allow);
        assert_eq!(ToolPolicy::default().decide("x"), Decision::Ask);
    }
}
