//! SSH `authorized_keys` handling.

use neurox_core::system_config::check_ssh_key;

/// `<type> <base64>` of a key line, ignoring comment and options-free
/// formatting differences. `None` for lines that are not plain keys.
fn identity(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') || check_ssh_key(line).is_err() {
        return None;
    }
    let mut parts = line.split_whitespace();
    Some((parts.next()?, parts.next()?))
}

/// Appends the keys of `new` that `existing` does not hold yet. Existing
/// lines (also ones with options or comments) are kept as they are, so
/// running first boot again changes nothing.
pub fn merge_authorized_keys(existing: &str, new: &[String]) -> String {
    let mut out = existing.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    let mut known: Vec<(String, String)> = existing
        .lines()
        .filter_map(|l| {
            // Lines with options: the key follows them.
            identity(l).or_else(|| {
                let start = l.find(" ssh-").or_else(|| l.find(" ecdsa-"))?;
                identity(&l[start + 1..])
            })
        })
        .map(|(t, b)| (t.to_owned(), b.to_owned()))
        .collect();
    for key in new {
        let Some((kind, body)) = identity(key) else {
            continue;
        };
        if known.iter().any(|(t, b)| t == kind && b == body) {
            continue;
        }
        known.push((kind.to_owned(), body.to_owned()));
        out.push_str(key.trim());
        out.push('\n');
    }
    out
}

/// Keys from `https://github.com/<id>.keys` (one per line); lines that are
/// not valid public keys are dropped.
pub fn parse_github_keys(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| identity(l).is_some())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKbYQ+GiZ4ULW8oS5UZfZcf0shmKlYBXGsU6SZY3V5r8";
    const B: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQDEc";

    #[test]
    fn merge_appends_only_missing_keys() {
        let merged = merge_authorized_keys("", &[A.to_owned(), format!("{A} other-comment")]);
        assert_eq!(merged, format!("{A}\n"));
        let again = merge_authorized_keys(&merged, &[A.to_owned(), B.to_owned()]);
        assert_eq!(again, format!("{A}\n{B}\n"));
        assert_eq!(merge_authorized_keys(&again, &[B.to_owned()]), again);
    }

    #[test]
    fn existing_lines_are_kept_verbatim() {
        let existing = format!("# mine\nrestrict,command=\"x\" {A} laptop");
        let merged = merge_authorized_keys(&existing, &[A.to_owned(), B.to_owned()]);
        assert_eq!(merged, format!("{existing}\n{B}\n"));
    }

    #[test]
    fn invalid_keys_are_skipped() {
        assert_eq!(merge_authorized_keys("", &["junk".to_owned()]), "");
    }

    #[test]
    fn github_keys() {
        let text = format!("{A}\n\n{B}\n<html>not found</html>\n");
        assert_eq!(parse_github_keys(&text), vec![A.to_owned(), B.to_owned()]);
        assert!(parse_github_keys("Not Found").is_empty());
    }
}
