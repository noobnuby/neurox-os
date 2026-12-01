//! Change detection for automatic checkpoints (ADR 0006: skip when nothing
//! changed or the last checkpoint is younger than 30 s).
//!
//! The fingerprint of a checkout hashes:
//! - the HEAD commit,
//! - `git status --porcelain=v1 -z --untracked-files=all` (staged, unstaged
//!   and untracked paths — catches index changes git status can see),
//! - a stat walk of the checkout without the top-level `.git`: number of
//!   entries, total size and the newest *ctime*. ctime changes on every
//!   content or metadata change and cannot be set back by `touch`, so edits
//!   to already-modified files and to ignored build outputs (which git status
//!   does not show) change the fingerprint too. Directory ctimes cover
//!   deletions and renames.
//!
//! Only `lstat` is used (no file contents are read, symlinks are not
//! followed), so the walk is cheap; it gives up after [`MAX_WALK_ENTRIES`]
//! entries, and then no fingerprint is produced and nothing is deduplicated.
//! The agent home (`home/`) is deliberately not part of it: agents write
//! session logs there constantly, which is not work worth a checkpoint.
//!
//! The hash is FNV-1a (64 bit), stable across builds. A collision only means
//! one skipped automatic checkpoint.

use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

/// Automatic checkpoints are skipped when the last one is younger than this.
pub const MIN_INTERVAL_SECS: i64 = 30;

/// Walks larger than this produce no fingerprint (no deduplication).
pub const MAX_WALK_ENTRIES: u64 = 500_000;

/// Why an automatic checkpoint was skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    TooRecent,
    Unchanged,
}

/// Whether a snapshot taken at `last_at` is too recent at `now`. A snapshot
/// "from the future" (clock set back) does not block new ones.
pub fn too_recent(now: i64, last_at: i64) -> bool {
    let age = now.saturating_sub(last_at);
    (0..MIN_INTERVAL_SECS).contains(&age)
}

/// The deduplication decision: `last` is the newest snapshot's time and
/// fingerprint, `current` the fingerprint of the checkout now. `None`
/// fingerprints never compare equal.
pub fn decide(now: i64, last: Option<(i64, Option<&str>)>, current: Option<&str>) -> Option<Skip> {
    let (last_at, last_fp) = last?;
    if too_recent(now, last_at) {
        return Some(Skip::TooRecent);
    }
    match (last_fp, current) {
        (Some(a), Some(b)) if a == b => Some(Skip::Unchanged),
        _ => None,
    }
}

/// Summary of a stat walk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TreeStat {
    pub entries: u64,
    pub bytes: u64,
    /// Newest ctime in nanoseconds since the epoch.
    pub newest_ctime_ns: i128,
}

fn ctime_ns(meta: &std::fs::Metadata) -> i128 {
    i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec())
}

/// Stat walk of `root` (itself included), skipping `root/.git`. Entries that
/// vanish during the walk are ignored. `Ok(None)` when more than
/// `max_entries` entries exist.
pub fn tree_stat(root: &Path, max_entries: u64) -> io::Result<Option<TreeStat>> {
    fn account(stat: &mut TreeStat, meta: &std::fs::Metadata) {
        stat.entries += 1;
        stat.bytes = stat.bytes.saturating_add(meta.len());
        stat.newest_ctime_ns = stat.newest_ctime_ns.max(ctime_ns(meta));
    }
    let mut stat = TreeStat::default();
    let meta = std::fs::symlink_metadata(root)?;
    account(&mut stat, &meta);
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if dir == root && entry.file_name() == ".git" {
                continue;
            }
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            account(&mut stat, &meta);
            if stat.entries > max_entries {
                return Ok(None);
            }
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(Some(stat))
}

struct Fnv64(u64);

impl Fnv64 {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    /// Length-prefixed, so field boundaries are unambiguous.
    fn field(&mut self, bytes: &[u8]) {
        self.write(&(bytes.len() as u64).to_le_bytes());
        self.write(bytes);
    }
}

/// Hex fingerprint of the checkout state.
pub fn fingerprint(head: &str, status: &[u8], tree: &TreeStat) -> String {
    let mut h = Fnv64::new();
    h.field(b"neurox-fp-v1");
    h.field(head.as_bytes());
    h.field(status);
    h.field(&tree.entries.to_le_bytes());
    h.field(&tree.bytes.to_le_bytes());
    h.field(&tree.newest_ctime_ns.to_le_bytes());
    format!("{:016x}", h.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_window() {
        assert!(too_recent(100, 100));
        assert!(too_recent(129, 100));
        assert!(!too_recent(130, 100));
        assert!(!too_recent(90, 100), "future snapshots do not block");
    }

    #[test]
    fn decisions() {
        assert_eq!(decide(1000, None, Some("a")), None);
        assert_eq!(decide(1000, None, None), None);
        assert_eq!(
            decide(1000, Some((990, Some("a"))), Some("b")),
            Some(Skip::TooRecent)
        );
        assert_eq!(
            decide(1000, Some((900, Some("a"))), Some("a")),
            Some(Skip::Unchanged)
        );
        assert_eq!(decide(1000, Some((900, Some("a"))), Some("b")), None);
        assert_eq!(decide(1000, Some((900, None)), Some("a")), None);
        assert_eq!(decide(1000, Some((900, Some("a"))), None), None);
        assert_eq!(decide(1000, Some((900, None)), None), None);
    }

    #[test]
    fn fingerprint_is_stable_and_sensitive() {
        let t = TreeStat {
            entries: 3,
            bytes: 10,
            newest_ctime_ns: 5,
        };
        let base = fingerprint("abc", b" M a\0", &t);
        assert_eq!(base, fingerprint("abc", b" M a\0", &t));
        assert_eq!(base.len(), 16);
        assert_ne!(base, fingerprint("abd", b" M a\0", &t));
        assert_ne!(base, fingerprint("abc", b"M  a\0", &t));
        assert_ne!(
            base,
            fingerprint(
                "abc",
                b" M a\0",
                &TreeStat {
                    newest_ctime_ns: 6,
                    ..t
                }
            )
        );
        assert_ne!(
            base,
            fingerprint("abc", b" M a\0", &TreeStat { entries: 4, ..t })
        );
        assert_ne!(
            base,
            fingerprint("abc", b" M a\0", &TreeStat { bytes: 11, ..t })
        );
        // Field boundaries matter.
        assert_ne!(fingerprint("ab", b"c", &t), fingerprint("a", b"bc", &t));
    }

    #[test]
    fn tree_stat_tracks_changes_and_skips_git() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        std::fs::create_dir(root.join(".git"))?;
        std::fs::write(root.join(".git/HEAD"), "ref: x\n")?;
        std::fs::create_dir(root.join("target"))?;
        std::fs::write(root.join("a.txt"), "hello")?;
        std::fs::write(root.join("target/out"), "bin")?;

        let s1 = tree_stat(root, 100)?.ok_or("no stat")?;
        // root, a.txt, target, target/out
        assert_eq!(s1.entries, 4);
        assert_eq!(tree_stat(root, 100)?, Some(s1), "deterministic");

        // Changes inside .git are ignored.
        std::fs::write(root.join(".git/index"), "lots of bytes here")?;
        assert_eq!(tree_stat(root, 100)?, Some(s1));

        // Ignored build output changes are seen (size here; ctime too).
        std::fs::write(root.join("target/out"), "binary!")?;
        let s2 = tree_stat(root, 100)?.ok_or("no stat")?;
        assert_ne!(s1, s2);

        // Deletions are seen.
        std::fs::remove_file(root.join("a.txt"))?;
        let s3 = tree_stat(root, 100)?.ok_or("no stat")?;
        assert_eq!(s3.entries, 3);

        // Too many entries: no fingerprint.
        assert_eq!(tree_stat(root, 2)?, None);
        Ok(())
    }

    #[test]
    fn tree_stat_does_not_follow_symlinks() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("wt");
        std::fs::create_dir(&root)?;
        std::os::unix::fs::symlink("/", root.join("loop"))?;
        let s = tree_stat(&root, 100)?.ok_or("no stat")?;
        assert_eq!(s.entries, 2);
        Ok(())
    }
}
