//! Change summaries and cross-worktree file conflicts for `wt list`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use neurox_core::api::{Changes, Conflict};
use neurox_core::names::WtName;

/// Parses `git diff --numstat` plus `git ls-files --others` output.
pub fn parse(numstat: &str, untracked: &str) -> Changes {
    let mut changes = Changes::default();
    for line in numstat.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        // Binary files show "-".
        changes.added += added.parse::<u64>().unwrap_or(0);
        changes.removed += removed.parse::<u64>().unwrap_or(0);
        changes.files.push(path.to_owned());
    }
    changes.files.extend(
        untracked
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_owned),
    );
    changes.files.sort();
    changes.files.dedup();
    changes
}

/// For each worktree, files it shares with other worktrees of the same repo.
pub fn conflicts(worktrees: &[(WtName, PathBuf, &Changes)]) -> BTreeMap<WtName, Vec<Conflict>> {
    let mut by_file: BTreeMap<(&PathBuf, &str), Vec<&WtName>> = BTreeMap::new();
    for (name, repo, changes) in worktrees {
        for file in &changes.files {
            by_file.entry((repo, file.as_str())).or_default().push(name);
        }
    }
    let mut out: BTreeMap<WtName, Vec<Conflict>> = BTreeMap::new();
    for ((_, file), names) in by_file.iter().filter(|(_, n)| n.len() > 1) {
        for name in names {
            out.entry((*name).clone()).or_default().push(Conflict {
                path: (*file).to_owned(),
                others: names
                    .iter()
                    .filter(|n| *n != name)
                    .map(|n| (*n).clone())
                    .collect(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_numstat_and_untracked() {
        let c = parse("3\t1\tsrc/a.rs\n-\t-\timg.png\n", "new.txt\n");
        assert_eq!(c.added, 3);
        assert_eq!(c.removed, 1);
        assert_eq!(c.files, ["img.png", "new.txt", "src/a.rs"]);
    }

    #[test]
    fn conflicts_only_within_the_same_repo() -> Result<(), Box<dyn std::error::Error>> {
        let a = parse("1\t0\tsrc/auth.rs\n1\t0\tonly-a\n", "");
        let b = parse("2\t0\tsrc/auth.rs\n", "");
        let c = parse("2\t0\tsrc/auth.rs\n", "");
        let (na, nb, nc) = (
            WtName::parse("a")?,
            WtName::parse("b")?,
            WtName::parse("c")?,
        );
        let repo1 = PathBuf::from("/r1");
        let repo2 = PathBuf::from("/r2");
        let result = conflicts(&[
            (na.clone(), repo1.clone(), &a),
            (nb.clone(), repo1, &b),
            (nc.clone(), repo2, &c),
        ]);
        assert_eq!(
            result.get(&na),
            Some(&vec![Conflict {
                path: "src/auth.rs".into(),
                others: vec![nb.clone()]
            }])
        );
        assert_eq!(result.get(&nb).map(Vec::len), Some(1));
        assert!(!result.contains_key(&nc));
        Ok(())
    }
}
