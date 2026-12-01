//! `project.toml` parsing, validation and edits (docs/spec.md §8, ADR 0008).

use agentd::project::manifest::{self, ManifestError};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The example from docs/spec.md §8, verbatim.
const SPEC_EXAMPLE: &str = r#"[project]
name = "myapp"
repo = "github.com/me/myapp"

[deps]
rust = "1.83"
postgresql = "16"
chromium = "*"            # GUI 자동화가 필요할 때

[verify]                   # '고쳤다'의 기준
build = "cargo build"
test  = "cargo test"

[resources]
memory = "8G"
cpus   = 4
gpu    = false

[budget]
default = "5usd"           # worktree당 기본 상한

[network]
allow = ["crates.io", "static.crates.io", "github.com"]
ask   = "*"

[mcp.github]
package = "github-mcp@1.4"
secrets = ["GITHUB_TOKEN"]
allow   = ["read_*"]
ask     = ["create_pr", "push"]

[skills]
include = ["system", "user"]
local   = ".agents/skills"

[memory]
file = ".neurox/NOTES.md"   # 프로젝트 메모, worktree마다 주입
"#;

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn spec_example_parses() -> TestResult {
    let m = manifest::parse(SPEC_EXAMPLE)?;
    assert_eq!(m.project.name, "myapp");
    assert_eq!(m.project.repo.as_deref(), Some("github.com/me/myapp"));
    let deps: Vec<(&str, &str)> = m
        .deps
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert_eq!(
        deps,
        [("chromium", "*"), ("postgresql", "16"), ("rust", "1.83")]
    );
    assert_eq!(
        m.verify,
        [
            ("build".to_owned(), "cargo build".to_owned()),
            ("test".to_owned(), "cargo test".to_owned())
        ]
    );
    assert_eq!(m.resources.memory.as_deref(), Some("8G"));
    assert_eq!(m.resources.cpus, Some(4));
    assert!(!m.resources.gpu);
    assert_eq!(m.budget.default.as_deref(), Some("5usd"));
    assert_eq!(
        m.network.allow,
        strings(&["crates.io", "static.crates.io", "github.com"])
    );
    assert_eq!(m.network.ask, strings(&["*"]));
    assert!(m.network.deny.is_empty());
    let gh = m.mcp.get("github").ok_or("no mcp.github")?;
    assert_eq!(gh.package, "github-mcp@1.4");
    assert_eq!(gh.secrets, strings(&["GITHUB_TOKEN"]));
    assert_eq!(gh.allow, strings(&["read_*"]));
    assert_eq!(gh.ask, strings(&["create_pr", "push"]));
    assert!(gh.deny.is_empty());
    assert_eq!(m.skills.include, strings(&["system", "user"]));
    assert_eq!(m.skills.local.as_deref(), Some(".agents/skills"));
    assert_eq!(m.memory.file.as_deref(), Some(".neurox/NOTES.md"));
    Ok(())
}

#[test]
fn minimal_manifest() -> TestResult {
    let m = manifest::parse("[project]\nname = \"x\"\n")?;
    assert_eq!(m.project.name, "x");
    assert_eq!(m.project.repo, None);
    assert!(m.deps.is_empty() && m.verify.is_empty() && m.mcp.is_empty());
    assert_eq!(m.resources, manifest::Resources::default());
    Ok(())
}

#[test]
fn verify_keeps_file_order() -> TestResult {
    let m = manifest::parse(
        "[project]\nname = \"x\"\n[verify]\nzeta = \"a\"\nalpha = \"b\"\nmid = \"c\"\n",
    )?;
    let names: Vec<&str> = m.verify.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["zeta", "alpha", "mid"]);
    Ok(())
}

#[test]
fn network_arrays_and_mcp_deny() -> TestResult {
    let m = manifest::parse(
        "[project]\nname = \"x\"\n[network]\nask = [\"a.com\"]\ndeny = \"*\"\n\
         [mcp.fs]\npackage = \"fs-mcp\"\ndeny = [\"rm\"]\n",
    )?;
    assert_eq!(m.network.ask, strings(&["a.com"]));
    assert_eq!(m.network.deny, strings(&["*"]));
    assert_eq!(
        m.mcp.get("fs").map(|s| s.deny.clone()),
        Some(strings(&["rm"]))
    );
    Ok(())
}

/// Parses `text` and expects an error at `line` whose message contains `needle`.
fn expect_err(text: &str, line: Option<usize>, needle: &str) {
    match manifest::parse(text) {
        Ok(m) => panic!("expected an error for {text:?}, got {m:?}"),
        Err(ManifestError { line: l, message }) => {
            assert_eq!(l, line, "wrong line for {text:?}: {message}");
            assert!(
                message.contains(needle),
                "message {message:?} lacks {needle:?}"
            );
        }
    }
}

const HEAD: &str = "[project]\nname = \"x\"\n";

#[test]
fn errors_carry_lines() {
    // Unknown section and keys.
    expect_err(
        &format!("{HEAD}\n[depz]\nrust = \"1\"\n"),
        Some(4),
        "[depz]",
    );
    expect_err(&format!("{HEAD}nmae = \"y\"\n"), Some(3), "`nmae`");
    expect_err(
        &format!("{HEAD}[resources]\nmemory = \"8G\"\ncpu = 4\n"),
        Some(5),
        "`cpu` in [resources]",
    );
    expect_err(
        &format!("{HEAD}[mcp.gh]\npackage = \"p\"\nsecret = [\"T\"]\n"),
        Some(5),
        "`secret` in [mcp.gh]",
    );
    expect_err("x = 1\n", Some(1), "[x]");
    // Missing things.
    expect_err("[deps]\nrust = \"1\"\n", None, "[project]");
    expect_err("\n[project]\nrepo = \"r\"\n", Some(2), "name");
    expect_err(&format!("{HEAD}name2 = 1\n"), Some(3), "name2");
    expect_err("[project]\nname = \"\"\n", Some(2), "empty");
    expect_err(
        &format!("{HEAD}[mcp.gh]\nallow = [\"x\"]\n"),
        Some(3),
        "needs `package`",
    );
    // Deps syntax.
    expect_err(
        &format!("{HEAD}[deps]\nRust = \"1\"\n"),
        Some(4),
        "package name",
    );
    expect_err(
        &format!("{HEAD}[deps]\n_x = \"1\"\n"),
        Some(4),
        "package name",
    );
    expect_err(
        &format!("{HEAD}[deps]\nrust = \"^1.2\"\n"),
        Some(4),
        "version request",
    );
    expect_err(
        &format!("{HEAD}[deps]\nrust = \">=1\"\n"),
        Some(4),
        "version request",
    );
    expect_err(
        &format!("{HEAD}[deps]\nrust = \"1.\"\n"),
        Some(4),
        "version request",
    );
    expect_err(
        &format!("{HEAD}[deps]\nrust = \"\"\n"),
        Some(4),
        "version request",
    );
    expect_err(&format!("{HEAD}[deps]\nrust = 1\n"), Some(4), "string");
    // Types and ranges.
    expect_err(
        &format!("{HEAD}[resources]\nmemory = \"8GB\"\n"),
        Some(4),
        "resources.memory",
    );
    expect_err(
        &format!("{HEAD}[resources]\ncpus = 0\n"),
        Some(4),
        "between 1 and 1024",
    );
    expect_err(
        &format!("{HEAD}[resources]\ncpus = 1025\n"),
        Some(4),
        "between 1 and 1024",
    );
    expect_err(
        &format!("{HEAD}[resources]\ncpus = \"4\"\n"),
        Some(4),
        "integer",
    );
    expect_err(
        &format!("{HEAD}[resources]\ngpu = \"no\"\n"),
        Some(4),
        "true or false",
    );
    expect_err(&format!("{HEAD}[verify]\ntest = \"\"\n"), Some(4), "empty");
    expect_err(&format!("{HEAD}[verify]\ntest = 1\n"), Some(4), "string");
    expect_err(
        &format!("{HEAD}[network]\nask = \"all\"\n"),
        Some(4),
        "\"*\"",
    );
    expect_err(
        &format!("{HEAD}[network]\nallow = [\n  \"a\",\n  3,\n]\n"),
        Some(6),
        "only strings",
    );
    expect_err(
        &format!("{HEAD}[skills]\ninclude = \"system\"\n"),
        Some(4),
        "array",
    );
    expect_err(&format!("deps = 3\n{HEAD}"), Some(1), "table");
    expect_err(&format!("{HEAD}deps = 3\n"), Some(3), "`deps` in [project]");
    // TOML syntax errors.
    expect_err(&format!("{HEAD}[deps]\nrust = \n"), Some(4), "invalid TOML");
    expect_err(&format!("{HEAD}\n\n[project]\n"), Some(5), "invalid TOML");
}

#[test]
fn accepts_valid_variants() -> TestResult {
    for mem in ["8G", "512M", "1024", "1T", "64K"] {
        manifest::parse(&format!("{HEAD}[resources]\nmemory = \"{mem}\"\n"))?;
    }
    for req in ["*", "3", "3.11", "1.83.0", "16"] {
        manifest::parse(&format!("{HEAD}[deps]\nfoo = \"{req}\"\n"))?;
    }
    for name in ["python3", "gtk+3", "libc.so", "a_b-c", "7zip"] {
        manifest::parse(&format!("{HEAD}[deps]\n\"{name}\" = \"*\"\n"))?;
    }
    manifest::parse(&format!("{HEAD}[resources]\ncpus = 1024\ngpu = true\n"))?;
    Ok(())
}

#[test]
fn error_display_has_line() {
    let e = ManifestError {
        line: Some(7),
        message: "boom".to_owned(),
    };
    assert_eq!(e.to_string(), "project.toml:7: boom");
    let e = ManifestError {
        line: None,
        message: "boom".to_owned(),
    };
    assert_eq!(e.to_string(), "project.toml: boom");
}

const EDIT_BASE: &str = "# my project\n[project]\nname = \"x\"  # the name\n\n[deps]\n# toolchain\nrust = \"1.83\"   # pinned\npython = \"3.11\"\n\n[verify]\ntest = \"cargo test\"\n";

#[test]
fn add_dep_appends_and_keeps_comments() -> TestResult {
    let out = manifest::add_dep(EDIT_BASE, "nodejs", "20")?;
    assert_eq!(
        out,
        "# my project\n[project]\nname = \"x\"  # the name\n\n[deps]\n# toolchain\nrust = \"1.83\"   # pinned\npython = \"3.11\"\nnodejs = \"20\"\n\n[verify]\ntest = \"cargo test\"\n"
    );
    manifest::parse(&out)?;
    Ok(())
}

#[test]
fn add_dep_replaces_existing_value() -> TestResult {
    let out = manifest::add_dep(EDIT_BASE, "rust", "1.84")?;
    assert_eq!(
        out,
        "# my project\n[project]\nname = \"x\"  # the name\n\n[deps]\n# toolchain\nrust = \"1.84\"   # pinned\npython = \"3.11\"\n\n[verify]\ntest = \"cargo test\"\n"
    );
    Ok(())
}

#[test]
fn add_dep_creates_deps_at_end() -> TestResult {
    let text = "[project]\nname = \"x\" # keep\n\n[verify]\ntest = \"t\"\n";
    let out = manifest::add_dep(text, "go", "*")?;
    assert_eq!(
        out,
        "[project]\nname = \"x\" # keep\n\n[verify]\ntest = \"t\"\n\n[deps]\ngo = \"*\"\n"
    );
    let m = manifest::parse(&out)?;
    assert_eq!(m.deps.get("go").map(String::as_str), Some("*"));
    Ok(())
}

#[test]
fn add_dep_validates() {
    assert!(manifest::add_dep(EDIT_BASE, "Bad", "1").is_err());
    assert!(manifest::add_dep(EDIT_BASE, "ok", "~1").is_err());
    assert!(manifest::add_dep(EDIT_BASE, "ok", "").is_err());
    assert!(manifest::add_dep("[project\n", "ok", "1").is_err());
}

#[test]
fn remove_dep_keeps_the_rest() -> TestResult {
    let out = manifest::remove_dep(EDIT_BASE, "python")?;
    assert_eq!(
        out,
        "# my project\n[project]\nname = \"x\"  # the name\n\n[deps]\n# toolchain\nrust = \"1.83\"   # pinned\n\n[verify]\ntest = \"cargo test\"\n"
    );
    Ok(())
}

#[test]
fn remove_dep_missing_is_error() {
    let e = manifest::remove_dep(EDIT_BASE, "nodejs").err();
    assert!(e.is_some_and(|e| e.message.contains("nodejs")));
    let e = manifest::remove_dep("[project]\nname = \"x\"\n", "rust").err();
    assert!(e.is_some());
}

#[test]
fn spec_example_round_trips_through_edits() -> TestResult {
    let added = manifest::add_dep(SPEC_EXAMPLE, "python", "3.11")?;
    let removed = manifest::remove_dep(&added, "python")?;
    assert_eq!(removed, SPEC_EXAMPLE);
    Ok(())
}
