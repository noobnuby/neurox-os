//! Profiles on disk (ADR 0008 "Profiles"): symlink farms, GC roots and
//! per-project generations. Plain filesystem code; every path comes from
//! the caller, so tests run against a temporary directory.

use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Top-level directories of a package merged into a profile.
pub const MERGED_DIRS: &[&str] = &["bin", "lib", "include", "share", "etc"];

/// A name no other agentd thread or process is using right now.
pub fn unique_suffix() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Points `link` at `target`, replacing whatever `link` was, atomically
/// (a symlink under a temporary name, then `rename`).
pub fn replace_symlink(target: &Path, link: &Path) -> io::Result<()> {
    let name = link
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = link.with_file_name(format!(".{name}.tmp-{}", unique_suffix()));
    symlink(target, &tmp)?;
    if let Err(e) = std::fs::rename(&tmp, link) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Fills `dir` with symlinks to the entries of each package's merged
/// directories. On a name clash the first package wins; the others are
/// returned as warnings (`dir/name` and the path that lost).
pub fn build_farm(dir: &Path, packages: &[PathBuf]) -> io::Result<Vec<String>> {
    let mut clashes = Vec::new();
    for sub in MERGED_DIRS {
        let out = dir.join(sub);
        for pkg in packages {
            let src = pkg.join(sub);
            if !src.is_dir() {
                continue;
            }
            std::fs::create_dir_all(&out)?;
            let mut entries: Vec<_> = std::fs::read_dir(&src)?
                .map(|e| e.map(|e| e.file_name()))
                .collect::<io::Result<_>>()?;
            entries.sort();
            for name in entries {
                let link = out.join(&name);
                if link.symlink_metadata().is_ok() {
                    clashes.push(format!(
                        "{sub}/{}: keeping the first package, ignoring {}",
                        name.to_string_lossy(),
                        src.join(&name).display()
                    ));
                    continue;
                }
                symlink(src.join(&name), &link)?;
            }
        }
    }
    Ok(clashes)
}

/// Builds `<profiles_dir>/<hash>` if it does not exist yet: into a
/// temporary directory, then renamed into place. Returns the directory and
/// the clash warnings (empty when it already existed).
pub fn ensure_profile(
    profiles_dir: &Path,
    hash: &str,
    packages: &[PathBuf],
) -> io::Result<(PathBuf, Vec<String>)> {
    let fin = profiles_dir.join(hash);
    if fin.is_dir() {
        return Ok((fin, Vec::new()));
    }
    std::fs::create_dir_all(profiles_dir)?;
    let tmp = profiles_dir.join(format!(".tmp-{hash}-{}", unique_suffix()));
    std::fs::create_dir(&tmp)?;
    let clashes = match build_farm(&tmp, packages) {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
    };
    if let Err(e) = std::fs::rename(&tmp, &fin) {
        let _ = std::fs::remove_dir_all(&tmp);
        // Someone else built the same profile first: same lock, same bits.
        if fin.is_dir() {
            return Ok((fin, Vec::new()));
        }
        return Err(e);
    }
    Ok((fin, clashes))
}

/// GC roots `<gcroots_dir>/<hash>-<i>` → each store path.
pub fn add_gc_roots(gcroots_dir: &Path, hash: &str, paths: &[PathBuf]) -> io::Result<()> {
    std::fs::create_dir_all(gcroots_dir)?;
    for (i, path) in paths.iter().enumerate() {
        let link = gcroots_dir.join(format!("{hash}-{i}"));
        if std::fs::read_link(&link).ok().as_deref() == Some(path.as_path()) {
            continue;
        }
        replace_symlink(path, &link)?;
    }
    Ok(())
}

/// `gen-<n>` entries of a project directory, sorted by `n`.
fn generations(dir: &Path) -> io::Result<Vec<u64>> {
    let mut out = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let name = entry?.file_name();
        if let Some(n) = name
            .to_str()
            .and_then(|s| s.strip_prefix("gen-"))
            .and_then(|s| s.parse::<u64>().ok())
        {
            out.push(n);
        }
    }
    out.sort_unstable();
    Ok(out)
}

fn gen_name(n: u64) -> String {
    format!("gen-{n}")
}

/// The generation `current` points at, if any.
pub fn current_generation(dir: &Path) -> Option<u64> {
    std::fs::read_link(dir.join("current"))
        .ok()?
        .to_str()?
        .strip_prefix("gen-")?
        .parse()
        .ok()
}

/// Makes `profile` current in the project directory `dir`. Creates
/// `gen-<n+1>` unless `current` already points at `profile`. Returns the
/// current generation number.
pub fn switch(dir: &Path, profile: &Path) -> io::Result<u64> {
    std::fs::create_dir_all(dir)?;
    if let Some(cur) = current_generation(dir) {
        if std::fs::read_link(dir.join(gen_name(cur))).ok().as_deref() == Some(profile) {
            return Ok(cur);
        }
    }
    let mut n = generations(dir)?.last().copied().unwrap_or(0) + 1;
    loop {
        match symlink(profile, dir.join(gen_name(n))) {
            Ok(()) => break,
            // A concurrent switch took this number.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
    replace_symlink(Path::new(&gen_name(n)), &dir.join("current"))?;
    Ok(n)
}

/// Points `current` at the newest generation older than the current one
/// and returns that generation's profile; `Ok(None)` when there is none.
pub fn rollback(dir: &Path) -> io::Result<Option<PathBuf>> {
    let Some(cur) = current_generation(dir) else {
        return Ok(None);
    };
    let Some(prev) = generations(dir)?.into_iter().rev().find(|&n| n < cur) else {
        return Ok(None);
    };
    let profile = std::fs::read_link(dir.join(gen_name(prev)))?;
    replace_symlink(Path::new(&gen_name(prev)), &dir.join("current"))?;
    Ok(Some(profile))
}
