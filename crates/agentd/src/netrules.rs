//! Per-project network rules and the host decision (ADR 0007).
//!
//! OWNER: M3 subagent "network". The public signatures below are used by the
//! rest of agentd and must not change without updating the callers.
//!
//! A rule's pattern is either an exact host name (`api.example.com`), an
//! IPv4 literal (`140.82.112.3`) or `*.suffix` (`*.example.com`), which
//! matches subdomains only, not the apex. Rejected on purpose:
//!
//! - `*` alone: the catch-all is `services.agentd.network.default`, not a
//!   project rule;
//! - wildcards over a single label (`*.com`, `*.internal`): too broad for a
//!   rule one approval can create, and a typo there opens a whole TLD;
//! - wildcards anywhere but the leading label (`api.*.com`, `*foo.com`);
//! - IPv6 literals: the proxy sees them, but rules for them are rare and the
//!   textual forms are ambiguous; left for later.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use neurox_core::api::{Decision, NetworkRule};
use neurox_core::rpc::RpcError;
use rusqlite::{params, Connection};

use crate::config::Config;
use crate::proxy::Policy;
use crate::util::failed;

/// Tables owned by this module; executed by `Db::open`.
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS network_rules (
    project    TEXT NOT NULL,
    pattern    TEXT NOT NULL,
    decision   TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (project, pattern)
);
";

/// Longest host name (RFC 1035, without the trailing dot).
const MAX_NAME: usize = 253;
/// Longest label.
const MAX_LABEL: usize = 63;

/// Normalizes and checks a pattern: an exact host name, an IPv4 literal or
/// `*.suffix` where the suffix has at least two labels. Returns the
/// normalized form (lowercase, no trailing dot).
pub fn validate_pattern(pattern: &str) -> Result<String, String> {
    let p = pattern.trim().to_ascii_lowercase();
    let p = p.trim_end_matches('.');
    if p.is_empty() {
        return Err("empty network pattern".to_owned());
    }
    if p == "*" {
        return Err(
            "`*` is not a project rule; the default policy (services.agentd.network.default) covers all other hosts"
                .to_owned(),
        );
    }
    if let Some(suffix) = p.strip_prefix("*.") {
        if suffix.contains('*') {
            return Err(format!("{pattern:?}: only one leading `*.` is allowed"));
        }
        if suffix.parse::<Ipv4Addr>().is_ok() {
            return Err(format!(
                "{pattern:?}: wildcards do not apply to IP addresses"
            ));
        }
        check_name(suffix).map_err(|e| format!("{pattern:?}: {e}"))?;
        if !suffix.contains('.') {
            return Err(format!(
                "{pattern:?} is too broad; a wildcard needs a suffix with a dot, e.g. *.example.com"
            ));
        }
        return Ok(format!("*.{suffix}"));
    }
    if p.contains('*') {
        return Err(format!(
            "{pattern:?}: `*` is only allowed as the first label, as in *.example.com"
        ));
    }
    if let Ok(ip) = p.parse::<Ipv4Addr>() {
        return Ok(ip.to_string());
    }
    check_name(p).map_err(|e| format!("{pattern:?}: {e}"))?;
    Ok(p.to_owned())
}

/// A lowercase host name: labels of `a-z0-9-`, 1–63 long, not starting or
/// ending with `-`; at most 253 characters.
fn check_name(name: &str) -> Result<(), String> {
    if name.len() > MAX_NAME {
        return Err(format!("host name longer than {MAX_NAME} characters"));
    }
    for label in name.split('.') {
        if label.is_empty() {
            return Err("empty label in host name".to_owned());
        }
        if label.len() > MAX_LABEL {
            return Err(format!("label longer than {MAX_LABEL} characters"));
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(format!("invalid character in label {label:?}"));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(format!("label {label:?} starts or ends with '-'"));
        }
    }
    Ok(())
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// The project's decision for `host`, if a rule matches: an exact rule wins,
/// else the `*.suffix` rule with the longest suffix (subdomains only).
/// `rules` hold normalized patterns (see [`validate_pattern`]).
pub fn match_rules(rules: &[(String, Decision)], host: &str) -> Option<Decision> {
    let host = normalize_host(host);
    if host.is_empty() {
        return None;
    }
    if let Some((_, d)) = rules.iter().find(|(p, _)| *p == host) {
        return Some(*d);
    }
    rules
        .iter()
        .filter_map(|(p, d)| {
            let suffix = p.strip_prefix("*.")?;
            // `x.suffix` with a non-empty `x`: subdomains only, not the apex.
            let matches = host
                .strip_suffix(suffix)
                .and_then(|rest| rest.strip_suffix('.'))
                .is_some_and(|sub| !sub.is_empty());
            matches.then_some((suffix.len(), *d))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, d)| d)
}

pub struct NetRules {
    db_path: PathBuf,
}

impl NetRules {
    pub fn new(cfg: &Config) -> Self {
        Self {
            db_path: cfg.db_path(),
        }
    }

    fn conn(&self) -> Result<Connection, RpcError> {
        let conn = Connection::open(&self.db_path)
            .map_err(|e| failed(format!("network rules database: {e}")))?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| failed(format!("network rules database: {e}")))?;
        conn.execute_batch(SCHEMA)
            .map_err(|e| failed(format!("network rules schema: {e}")))?;
        Ok(conn)
    }

    /// Adds or replaces the rule for `pattern` in `project`.
    pub fn set(
        &self,
        project: &Path,
        pattern: &str,
        decision: Decision,
    ) -> Result<NetworkRule, RpcError> {
        let pattern =
            validate_pattern(pattern).map_err(|e| RpcError::new(RpcError::INVALID_PARAMS, e))?;
        let key = project.to_string_lossy().into_owned();
        self.conn()?
            .execute(
                "INSERT INTO network_rules (project, pattern, decision, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (project, pattern)
                 DO UPDATE SET decision = excluded.decision, updated_at = excluded.updated_at",
                params![key, pattern, decision.as_str(), crate::util::now()],
            )
            .map_err(|e| failed(format!("network rules: {e}")))?;
        tracing::info!(project = %project.display(), %pattern, decision = decision.as_str(), "network rule set");
        Ok(NetworkRule {
            project: project.to_path_buf(),
            pattern,
            decision,
        })
    }

    pub fn list(&self, project: &Path) -> Result<Vec<NetworkRule>, RpcError> {
        Ok(self
            .rules(project)?
            .into_iter()
            .map(|(pattern, decision)| NetworkRule {
                project: project.to_path_buf(),
                pattern,
                decision,
            })
            .collect())
    }

    /// `(pattern, decision)` of `project`, sorted by pattern. Rows with an
    /// unknown decision are skipped (logged).
    fn rules(&self, project: &Path) -> Result<Vec<(String, Decision)>, RpcError> {
        let db_err = |e: rusqlite::Error| failed(format!("network rules: {e}"));
        let conn = self.conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT pattern, decision FROM network_rules WHERE project = ?1 ORDER BY pattern",
            )
            .map_err(db_err)?;
        let key = project.to_string_lossy().into_owned();
        let rows = stmt
            .query_map(params![key], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (pattern, decision) = row.map_err(db_err)?;
            match Decision::parse(&decision) {
                Some(d) => out.push((pattern, d)),
                None => {
                    tracing::warn!(%pattern, %decision, "ignoring network rule with unknown decision")
                }
            }
        }
        Ok(out)
    }

    /// The decision for `host`: the project's most specific rule (exact,
    /// then the longest `*.suffix`), then `allow` if the global allow list
    /// matches, else `default`.
    ///
    /// If the project's rules cannot be read, they are skipped and a host
    /// outside the allow list is denied (fail closed) instead of `default`.
    pub fn decide(
        &self,
        project: &Path,
        host: &str,
        allow: &Policy,
        default: Decision,
    ) -> Decision {
        let fallback = match self.rules(project) {
            Ok(rules) => {
                if let Some(d) = match_rules(&rules, host) {
                    return d;
                }
                default
            }
            Err(e) => {
                tracing::warn!(project = %project.display(), error = %e.message, "cannot read network rules");
                Decision::Deny
            }
        };
        match allow.check(host) {
            crate::proxy::Decision::Allow(_) => Decision::Allow,
            crate::proxy::Decision::Deny(_) => fallback,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn rules(entries: &[(&str, Decision)]) -> Vec<(String, Decision)> {
        entries.iter().map(|(p, d)| ((*p).to_owned(), *d)).collect()
    }

    #[test]
    fn validates_and_normalizes_patterns() {
        assert_eq!(
            validate_pattern(" API.Example.COM. "),
            Ok("api.example.com".to_owned())
        );
        assert_eq!(
            validate_pattern("*.Example.com"),
            Ok("*.example.com".to_owned())
        );
        assert_eq!(validate_pattern("web"), Ok("web".to_owned()));
        assert_eq!(validate_pattern("a-1.b2.io"), Ok("a-1.b2.io".to_owned()));
        assert_eq!(
            validate_pattern("140.82.112.3"),
            Ok("140.82.112.3".to_owned())
        );
        assert_eq!(validate_pattern("*.co.uk"), Ok("*.co.uk".to_owned()));
    }

    #[test]
    fn rejects_bad_patterns() {
        for bad in [
            "",
            "  ",
            ".",
            "*",
            "*.",
            "*.com",
            "**.example.com",
            "*.*.example.com",
            "api.*.com",
            "*example.com",
            "-a.com",
            "a-.com",
            "a..com",
            ".a.com",
            "a_b.com",
            "exa mple.com",
            "http://example.com",
            "example.com:443",
            "::1",
            "*.1.2.3.4",
            "ünicode.com",
        ] {
            assert!(validate_pattern(bad).is_err(), "{bad:?} should be rejected");
        }
        let long_label = format!("{}.com", "a".repeat(64));
        assert!(validate_pattern(&long_label).is_err());
        let ok_label = format!("{}.com", "a".repeat(63));
        assert!(validate_pattern(&ok_label).is_ok());
        let long_name = vec!["a".repeat(60); 5].join(".");
        assert!(long_name.len() > 253);
        assert!(validate_pattern(&long_name).is_err());
    }

    #[test]
    fn exact_rule_beats_wildcards() {
        let r = rules(&[
            ("*.example.com", Decision::Deny),
            ("api.example.com", Decision::Allow),
        ]);
        assert_eq!(match_rules(&r, "api.example.com"), Some(Decision::Allow));
        assert_eq!(match_rules(&r, "API.Example.com."), Some(Decision::Allow));
        assert_eq!(match_rules(&r, "www.example.com"), Some(Decision::Deny));
        assert_eq!(match_rules(&r, "a.api.example.com"), Some(Decision::Deny));
    }

    #[test]
    fn longest_wildcard_wins_and_apex_is_not_matched() {
        let r = rules(&[
            ("*.example.com", Decision::Deny),
            ("*.cdn.example.com", Decision::Allow),
            ("*.other.org", Decision::Ask),
        ]);
        assert_eq!(match_rules(&r, "x.cdn.example.com"), Some(Decision::Allow));
        assert_eq!(match_rules(&r, "cdn.example.com"), Some(Decision::Deny));
        assert_eq!(match_rules(&r, "example.com"), None);
        assert_eq!(match_rules(&r, "badexample.com"), None);
        assert_eq!(match_rules(&r, "example.com.evil.net"), None);
        assert_eq!(match_rules(&r, "a.other.org"), Some(Decision::Ask));
        assert_eq!(match_rules(&r, ""), None);
        assert_eq!(match_rules(&[], "example.com"), None);
    }

    fn netrules(dir: &Path) -> NetRules {
        NetRules::new(&Config {
            state_dir: dir.to_path_buf(),
            ..Config::default()
        })
    }

    #[test]
    fn set_upserts_and_list_sorts() -> TestResult {
        let dir = tempfile::tempdir()?;
        let n = netrules(dir.path());
        let p = Path::new("/home/u/proj");
        let q = Path::new("/home/u/other");
        let rule = n.set(p, "Zeta.example.com.", Decision::Deny)?;
        assert_eq!(rule.pattern, "zeta.example.com");
        assert_eq!(rule.project, p);
        n.set(p, "*.alpha.io", Decision::Ask)?;
        n.set(p, "zeta.example.com", Decision::Allow)?;
        n.set(q, "only.other", Decision::Deny)?;
        let list = n.list(p)?;
        let got: Vec<_> = list
            .iter()
            .map(|r| (r.pattern.as_str(), r.decision))
            .collect();
        assert_eq!(
            got,
            [
                ("*.alpha.io", Decision::Ask),
                ("zeta.example.com", Decision::Allow)
            ]
        );
        assert!(list.iter().all(|r| r.project == p));
        assert_eq!(n.list(q)?.len(), 1);
        assert!(n.list(Path::new("/nowhere"))?.is_empty());
        let err = n.set(p, "*", Decision::Allow).err().map(|e| e.code);
        assert_eq!(err, Some(RpcError::INVALID_PARAMS));
        // Persisted: a second instance sees the same rules.
        assert_eq!(netrules(dir.path()).list(p)?.len(), 2);
        Ok(())
    }

    #[test]
    fn decide_order_is_project_then_allow_list_then_default() -> TestResult {
        let dir = tempfile::tempdir()?;
        let n = netrules(dir.path());
        let p = Path::new("/proj");
        let allow = Policy::new(&["github.com".to_owned(), "*.npmjs.org".to_owned()]);
        // Nothing for the project: allow list, then the default.
        assert_eq!(
            n.decide(p, "github.com", &allow, Decision::Ask),
            Decision::Allow
        );
        assert_eq!(
            n.decide(p, "example.com", &allow, Decision::Ask),
            Decision::Ask
        );
        assert_eq!(
            n.decide(p, "example.com", &allow, Decision::Deny),
            Decision::Deny
        );
        // A project rule beats the allow list and the default.
        n.set(p, "github.com", Decision::Deny)?;
        n.set(p, "*.example.com", Decision::Allow)?;
        assert_eq!(
            n.decide(p, "github.com", &allow, Decision::Ask),
            Decision::Deny
        );
        assert_eq!(
            n.decide(p, "www.example.com", &allow, Decision::Deny),
            Decision::Allow
        );
        assert_eq!(
            n.decide(p, "example.com", &allow, Decision::Ask),
            Decision::Ask
        );
        assert_eq!(
            n.decide(p, "registry.npmjs.org", &allow, Decision::Deny),
            Decision::Allow
        );
        // Other projects are unaffected.
        assert_eq!(
            n.decide(Path::new("/other"), "github.com", &allow, Decision::Ask),
            Decision::Allow
        );
        Ok(())
    }

    #[test]
    fn shares_the_daemon_database() -> TestResult {
        let dir = tempfile::tempdir()?;
        let cfg = Config {
            state_dir: dir.path().to_path_buf(),
            ..Config::default()
        };
        let _db = crate::db::Db::open(&cfg.db_path())?;
        let n = NetRules::new(&cfg);
        n.set(Path::new("/p"), "a.example.com", Decision::Allow)?;
        assert_eq!(n.list(Path::new("/p"))?.len(), 1);
        Ok(())
    }
}
