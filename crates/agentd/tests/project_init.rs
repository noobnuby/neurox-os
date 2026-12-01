//! `project init` drafts (docs/spec.md §8): one temporary repository per
//! stack; every draft must be valid TOML with the expected values.

use std::path::Path;

use agentd::project::init::{draft, Draft};

type R = Result<(), Box<dyn std::error::Error>>;

fn write(dir: &Path, name: &str, text: &str) -> Result<(), std::io::Error> {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)
}

fn repo(name: &str) -> Result<(tempfile::TempDir, std::path::PathBuf), std::io::Error> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join(name);
    std::fs::create_dir(&dir)?;
    Ok((tmp, dir))
}

fn parse(d: &Draft) -> Result<toml::Table, toml::de::Error> {
    d.text.parse::<toml::Table>()
}

fn get<'a>(t: &'a toml::Table, path: &str) -> Option<&'a toml::Value> {
    let mut parts = path.split('.');
    let mut v = t.get(parts.next()?)?;
    for p in parts {
        v = v.get(p)?;
    }
    Some(v)
}

fn s<'a>(t: &'a toml::Table, path: &str) -> Option<&'a str> {
    get(t, path).and_then(|v| v.as_str())
}

fn allow(t: &toml::Table) -> Vec<String> {
    get(t, "network.allow")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn table_len(t: &toml::Table, name: &str) -> usize {
    get(t, name)
        .and_then(|v| v.as_table())
        .map_or(0, |t| t.len())
}

#[test]
fn empty_repo_has_every_section() -> R {
    let (_tmp, dir) = repo("My Repo")?;
    let d = draft(&dir);
    let t = parse(&d)?;
    assert_eq!(s(&t, "project.name"), Some("My-Repo"));
    assert!(get(&t, "project.repo").is_none());
    assert_eq!(table_len(&t, "deps"), 0);
    assert_eq!(table_len(&t, "verify"), 0);
    assert_eq!(s(&t, "resources.memory"), Some("8G"));
    assert_eq!(
        get(&t, "resources.cpus").and_then(|v| v.as_integer()),
        Some(4)
    );
    assert_eq!(
        get(&t, "resources.gpu").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(s(&t, "budget.default"), Some("5usd"));
    assert_eq!(allow(&t), ["github.com"]);
    assert_eq!(s(&t, "network.ask"), Some("*"));
    let include: Vec<_> = get(&t, "skills.include")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    assert_eq!(include, ["system", "user"]);
    assert_eq!(s(&t, "skills.local"), Some(".agents/skills"));
    assert_eq!(s(&t, "memory.file"), Some(".neurox/NOTES.md"));
    assert!(d.detected.is_empty());
    Ok(())
}

#[test]
fn rust_with_pinned_toolchain() -> R {
    let (_tmp, dir) = repo("app")?;
    write(&dir, "Cargo.toml", "[package]\nname = \"app\"\n")?;
    write(
        &dir,
        "rust-toolchain.toml",
        "[toolchain]\nchannel = \"1.83.0\"\n",
    )?;
    let d = draft(&dir);
    let t = parse(&d)?;
    assert_eq!(s(&t, "deps.rust"), Some("1.83"));
    assert_eq!(s(&t, "deps.cargo"), Some("*"));
    assert_eq!(s(&t, "verify.build"), Some("cargo build"));
    assert_eq!(s(&t, "verify.test"), Some("cargo test"));
    assert_eq!(
        allow(&t),
        [
            "crates.io",
            "static.crates.io",
            "index.crates.io",
            "github.com"
        ]
    );
    assert_eq!(d.detected.len(), 1);
    assert!(d.detected[0].starts_with("Cargo.toml, rust-toolchain.toml → rust 1.83"));
    assert!(d.text.contains("# detected from Cargo.toml"));
    Ok(())
}

#[test]
fn rust_legacy_toolchain_file_and_unpinned() -> R {
    let (_tmp, dir) = repo("app")?;
    write(&dir, "Cargo.toml", "[workspace]\n")?;
    write(&dir, "rust-toolchain", "1.80\n")?;
    assert_eq!(s(&parse(&draft(&dir))?, "deps.rust"), Some("1.80"));
    write(&dir, "rust-toolchain", "stable\n")?;
    assert_eq!(s(&parse(&draft(&dir))?, "deps.rust"), Some("*"));
    Ok(())
}

#[test]
fn node_engines_and_scripts() -> R {
    let (_tmp, dir) = repo("web")?;
    write(
        &dir,
        "package.json",
        r#"{"name":"web","engines":{"node":">=20.5"},"scripts":{"test":"vitest","build":"vite build"}}"#,
    )?;
    let d = draft(&dir);
    let t = parse(&d)?;
    assert_eq!(s(&t, "deps.nodejs"), Some("20"));
    assert_eq!(s(&t, "verify.test"), Some("npm test"));
    assert_eq!(s(&t, "verify.build"), Some("npm run build"));
    assert_eq!(allow(&t), ["registry.npmjs.org", "github.com"]);
    Ok(())
}

#[test]
fn node_without_scripts_or_engines() -> R {
    let (_tmp, dir) = repo("web")?;
    write(&dir, "package.json", r#"{"name":"web"}"#)?;
    let t = parse(&draft(&dir))?;
    assert_eq!(s(&t, "deps.nodejs"), Some("*"));
    assert_eq!(table_len(&t, "verify"), 0);
    // Broken JSON is still a Node project, just without details.
    write(&dir, "package.json", "{ not json")?;
    let t = parse(&draft(&dir))?;
    assert_eq!(s(&t, "deps.nodejs"), Some("*"));
    Ok(())
}

#[test]
fn python_pyproject() -> R {
    let (_tmp, dir) = repo("svc")?;
    write(
        &dir,
        "pyproject.toml",
        "[project]\nname = \"svc\"\nrequires-python = \">=3.11\"\n\
         [project.optional-dependencies]\ndev = [\"pytest\"]\n",
    )?;
    let t = parse(&draft(&dir))?;
    assert_eq!(s(&t, "deps.python"), Some("3.11"));
    assert_eq!(s(&t, "verify.test"), Some("pytest"));
    assert_eq!(
        allow(&t),
        ["pypi.org", "files.pythonhosted.org", "github.com"]
    );
    Ok(())
}

#[test]
fn python_requirements_and_tests_dir() -> R {
    let (_tmp, dir) = repo("svc")?;
    write(&dir, "requirements.txt", "requests==2.32\n")?;
    let t = parse(&draft(&dir))?;
    assert_eq!(s(&t, "deps.python"), Some("3"));
    assert_eq!(table_len(&t, "verify"), 0);
    std::fs::create_dir(dir.join("tests"))?;
    let t = parse(&draft(&dir))?;
    assert_eq!(s(&t, "verify.test"), Some("pytest"));
    Ok(())
}

#[test]
fn go_module() -> R {
    let (_tmp, dir) = repo("tool")?;
    write(
        &dir,
        "go.mod",
        "module example.com/tool\n\ngo 1.23.4\n\nrequire x v1\n",
    )?;
    let t = parse(&draft(&dir))?;
    assert_eq!(s(&t, "deps.go"), Some("1.23"));
    assert_eq!(s(&t, "verify.build"), Some("go build ./..."));
    assert_eq!(s(&t, "verify.test"), Some("go test ./..."));
    assert_eq!(
        allow(&t),
        ["proxy.golang.org", "sum.golang.org", "github.com"]
    );
    Ok(())
}

#[test]
fn makefile_only_when_nothing_else() -> R {
    let (_tmp, dir) = repo("c")?;
    write(
        &dir,
        "Makefile",
        "all:\n\tcc main.c\n\ntest: all\n\t./run\n",
    )?;
    let t = parse(&draft(&dir))?;
    assert_eq!(s(&t, "verify.test"), Some("make test"));
    write(&dir, "go.mod", "module m\n\ngo 1.22\n")?;
    let t = parse(&draft(&dir))?;
    assert_eq!(s(&t, "verify.test"), Some("go test ./..."));
    assert!(!draft(&dir).text.contains("make test"));
    // A Makefile without a test target adds nothing.
    let (_tmp2, dir2) = repo("c")?;
    write(&dir2, "Makefile", "testing:\n\ttrue\n")?;
    assert_eq!(table_len(&parse(&draft(&dir2))?, "verify"), 0);
    Ok(())
}

#[test]
fn compose_postgres() -> R {
    let (_tmp, dir) = repo("app")?;
    write(
        &dir,
        "docker-compose.yml",
        "services:\n  db:\n    image: postgres:16-alpine\n",
    )?;
    let d = draft(&dir);
    let t = parse(&d)?;
    assert_eq!(s(&t, "deps.postgresql"), Some("16"));
    assert!(d.detected.iter().any(|f| f.contains("postgresql 16")));
    Ok(())
}

#[test]
fn several_stacks_keep_verify_keys_unique() -> R {
    let (_tmp, dir) = repo("mono")?;
    write(&dir, "Cargo.toml", "[workspace]\n")?;
    write(
        &dir,
        "package.json",
        r#"{"scripts":{"test":"jest"},"engines":{"node":"18.x"}}"#,
    )?;
    write(
        &dir,
        "compose.yaml",
        "services:\n  db:\n    image: postgres:15\n",
    )?;
    let d = draft(&dir);
    let t = parse(&d)?;
    assert_eq!(s(&t, "verify.test"), Some("cargo test"));
    assert_eq!(s(&t, "verify.node-test"), Some("npm test"));
    assert_eq!(s(&t, "deps.nodejs"), Some("18"));
    assert_eq!(s(&t, "deps.postgresql"), Some("15"));
    assert_eq!(
        allow(&t),
        [
            "crates.io",
            "static.crates.io",
            "index.crates.io",
            "registry.npmjs.org",
            "github.com"
        ]
    );
    assert_eq!(d.detected.len(), 3);
    // Deterministic.
    assert_eq!(draft(&dir), d);
    Ok(())
}

#[test]
fn origin_from_git_config() -> R {
    let (_tmp, dir) = repo("myapp")?;
    write(
        &dir,
        ".git/config",
        "[core]\n\tbare = false\n[remote \"upstream\"]\n\turl = https://example.com/x/y\n\
         [remote \"origin\"]\n\turl = https://me:token@github.com/me/myapp.git\n",
    )?;
    let d = draft(&dir);
    let t = parse(&d)?;
    assert_eq!(s(&t, "project.repo"), Some("github.com/me/myapp"));
    assert!(!d.text.contains("token"));

    write(
        &dir,
        ".git/config",
        "[remote \"origin\"]\n\turl = git@gitlab.com:team/myapp.git\n",
    )?;
    let t = parse(&draft(&dir))?;
    assert_eq!(s(&t, "project.repo"), Some("gitlab.com/team/myapp"));
    Ok(())
}

#[test]
fn origin_from_linked_worktree() -> R {
    let (tmp, dir) = repo("wt")?;
    let main_git = tmp.path().join("main.git");
    write(
        &main_git,
        "config",
        "[remote \"origin\"]\n\turl = git@github.com:me/wt.git\n",
    )?;
    write(&main_git, "worktrees/wt/commondir", "../..\n")?;
    write(
        &dir,
        ".git",
        &format!("gitdir: {}\n", main_git.join("worktrees/wt").display()),
    )?;
    let t = parse(&draft(&dir))?;
    assert_eq!(s(&t, "project.repo"), Some("github.com/me/wt"));
    Ok(())
}

#[test]
fn workflows_are_reported() -> R {
    let (_tmp, dir) = repo("app")?;
    write(&dir, ".github/workflows/release.yml", "on: push\n")?;
    write(&dir, ".github/workflows/ci.yaml", "on: push\n")?;
    let d = draft(&dir);
    parse(&d)?;
    assert_eq!(d.detected.len(), 1);
    assert!(d.detected[0].contains("ci.yaml, release.yml"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlinks_out_of_the_repo_are_not_read() -> R {
    let (tmp, dir) = repo("app")?;
    write(tmp.path(), "outside.json", r#"{"engines":{"node":"22"}}"#)?;
    std::os::unix::fs::symlink(tmp.path().join("outside.json"), dir.join("package.json"))?;
    let t = parse(&draft(&dir))?;
    assert!(get(&t, "deps.nodejs").is_none());
    Ok(())
}
