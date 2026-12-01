//! Keeps secret values out of logs and away from agents (spec §11 "로그와
//! 상태 주입 내용에서 비밀값 패턴을 가린다").

use neurox_core::api::Secret;
use serde_json::Value;

/// Values shorter than this are not searched for: they would match
/// ordinary text everywhere. Real tokens are much longer.
pub const MIN_SECRET_LEN: usize = 4;

/// Replaces every occurrence of the given secret values.
#[derive(Default)]
pub struct Redactor {
    /// `(value, replacement)`, longest value first.
    values: Vec<(Secret, String)>,
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Redactor({} values)", self.values.len())
    }
}

impl Redactor {
    pub fn new(secrets: &[(String, Secret)]) -> Self {
        let mut values: Vec<(Secret, String)> = secrets
            .iter()
            .filter(|(_, v)| v.expose().len() >= MIN_SECRET_LEN)
            .map(|(name, v)| (v.clone(), format!("[redacted:{name}]")))
            .collect();
        values.sort_by_key(|(v, _)| std::cmp::Reverse(v.expose().len()));
        Self { values }
    }

    pub fn text(&self, s: &str) -> String {
        let mut out = s.to_owned();
        for (v, replacement) in &self.values {
            if out.contains(v.expose()) {
                out = out.replace(v.expose(), replacement);
            }
        }
        out
    }

    /// Whether `s` contains a secret value.
    pub fn leaks(&self, s: &str) -> bool {
        self.values.iter().any(|(v, _)| s.contains(v.expose()))
    }

    /// Redacts every string (and object key) in a JSON value.
    pub fn value(&self, v: &Value) -> Value {
        if self.values.is_empty() {
            return v.clone();
        }
        match v {
            Value::String(s) => Value::String(self.text(s)),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.value(x)).collect()),
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, x)| (self.text(k), self.value(x)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    /// Whether any string in `v` contains a secret value.
    pub fn value_leaks(&self, v: &Value) -> bool {
        match v {
            Value::String(s) => self.leaks(s),
            Value::Array(a) => a.iter().any(|x| self.value_leaks(x)),
            Value::Object(o) => o.iter().any(|(k, x)| self.leaks(k) || self.value_leaks(x)),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_replaced_everywhere() {
        let r = Redactor::new(&[
            ("TOKEN".into(), Secret::new("ghp_abc123")),
            ("SHORT".into(), Secret::new("ab")),
        ]);
        assert_eq!(r.text("x ghp_abc123 y"), "x [redacted:TOKEN] y");
        assert_eq!(r.text("ab is fine"), "ab is fine");
        let v = serde_json::json!({"a": ["ghp_abc123", 1], "ghp_abc123": {"b": "pre-ghp_abc123"}});
        assert!(r.value_leaks(&v));
        let red = r.value(&v);
        assert!(!red.to_string().contains("ghp_abc123"));
        assert!(!r.value_leaks(&red));
        assert_eq!(red["a"][1], 1);
        // A quote in the value: the JSON text escapes it, the walk does not care.
        let q = Redactor::new(&[("Q".into(), Secret::new("a\"b\\c"))]);
        let red = q.value(&serde_json::json!({"x": "1a\"b\\c2"}));
        assert_eq!(red["x"], "1[redacted:Q]2");
    }
}
