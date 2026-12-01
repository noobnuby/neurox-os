//! Cross-check of two M4 modules: every `project init` draft must be a valid
//! manifest (ops4 refuses to save a draft that does not parse).

use agentd::project::{init, manifest};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn draft_with(files: &[(&str, &str)]) -> Result<manifest::Manifest, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    for (name, contents) in files {
        let path = dir.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, contents)?;
    }
    let draft = init::draft(dir.path());
    Ok(manifest::parse(&draft.text).map_err(|e| format!("{e}\n---\n{}", draft.text))?)
}

#[test]
fn empty_repository_draft_parses() -> TestResult {
    let m = draft_with(&[])?;
    assert!(m.deps.is_empty());
    Ok(())
}

#[test]
fn every_stack_draft_parses() -> TestResult {
    let m = draft_with(&[
        ("Cargo.toml", "[package]\nname = \"x\"\n"),
        ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.83.0\"\n"),
        (
            "package.json",
            r#"{"engines":{"node":">=20"},"scripts":{"test":"jest","build":"tsc"}}"#,
        ),
        (
            "pyproject.toml",
            "[project]\nrequires-python = \">=3.11\"\ndependencies = [\"pytest\"]\n",
        ),
        ("go.mod", "module x\n\ngo 1.23\n"),
        ("compose.yaml", "services:\n  db:\n    image: postgres:16\n"),
    ])?;
    assert_eq!(m.deps.get("rust").map(String::as_str), Some("1.83"));
    assert_eq!(m.deps.get("nodejs").map(String::as_str), Some("20"));
    assert_eq!(m.deps.get("python").map(String::as_str), Some("3.11"));
    assert_eq!(m.deps.get("go").map(String::as_str), Some("1.23"));
    assert_eq!(m.deps.get("postgresql").map(String::as_str), Some("16"));
    assert!(m.verify.iter().any(|(_, cmd)| cmd == "cargo test"));
    Ok(())
}

#[test]
fn makefile_only_draft_parses() -> TestResult {
    let m = draft_with(&[("Makefile", "test:\n\techo ok\n")])?;
    assert!(m.verify.iter().any(|(_, cmd)| cmd == "make test"));
    Ok(())
}
