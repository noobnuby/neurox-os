//! `project.lock` format, profile hash and coverage (ADR 0008).

use std::collections::BTreeMap;

use agentd::project::lock::{self, Lock, LockedMcp, LOCK_VERSION};
use neurox_core::api::LockedPackage;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const H1: &str = "0123456789abcdfghijklmnpqrsvwxyz";
const H2: &str = "zyxwvsrqpnmlkjihgfdcba9876543210";

fn pkg(name: &str, request: &str, version: &str, hash: &str) -> LockedPackage {
    LockedPackage {
        name: name.to_owned(),
        request: request.to_owned(),
        version: version.to_owned(),
        attr: format!("{name}-attr"),
        store_path: format!("/nix/store/{hash}-{name}-{version}"),
    }
}

fn sample() -> Lock {
    Lock {
        version: LOCK_VERSION,
        backend: "nix".to_owned(),
        source: "nixpkgs/sha256-abc=".to_owned(),
        packages: vec![
            pkg("python", "3.11", "3.11.14", H1),
            pkg("nodejs", "20", "20.19.0", H2),
        ],
        mcp: Vec::new(),
    }
}

fn server(name: &str, hash: &str) -> LockedMcp {
    let store_path = format!("/nix/store/{hash}-github-mcp-server-1.4.2");
    LockedMcp {
        name: name.to_owned(),
        package: "github-mcp@1.4".to_owned(),
        version: "1.4.2".to_owned(),
        attr: "github-mcp-server".to_owned(),
        bin: format!("{store_path}/bin/github-mcp-server"),
        store_path,
    }
}

#[test]
fn mcp_entries_round_trip_after_the_packages() -> TestResult {
    let mut l = sample();
    l.mcp = vec![server("zeta", H2), server("github", H1)];
    let text = lock::render(&l);
    let without = lock::render(&sample());
    assert!(
        text.starts_with(&without),
        "packages render as before:\n{text}"
    );
    assert!(text.contains(&format!(
        "\n[[mcp]]\nname = \"github\"\npackage = \"github-mcp@1.4\"\nversion = \"1.4.2\"\n\
         attr = \"github-mcp-server\"\nstore_path = \"/nix/store/{H1}-github-mcp-server-1.4.2\"\n\
         bin = \"/nix/store/{H1}-github-mcp-server-1.4.2/bin/github-mcp-server\"\n"
    )));
    let parsed = lock::parse(&text)?;
    let names: Vec<&str> = parsed.mcp.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["github", "zeta"]);
    assert_eq!(lock::render(&parsed), text);
    // Servers are not in the agent's profile, so not in its hash.
    assert_eq!(lock::profile_hash(&parsed), lock::profile_hash(&sample()));
    assert_eq!(
        lock::mcp_entry(&parsed, "github", "github-mcp@1.4").map(|m| m.version.as_str()),
        Some("1.4.2")
    );
    assert!(lock::mcp_entry(&parsed, "github", "github-mcp@2").is_none());
    Ok(())
}

#[test]
fn old_locks_without_mcp_still_parse() -> TestResult {
    let parsed = lock::parse(&lock::render(&sample()))?;
    assert!(parsed.mcp.is_empty());
    Ok(())
}

#[test]
fn mcp_entries_are_validated() {
    let mut l = sample();
    l.mcp = vec![server("github", H1)];
    let good = lock::render(&l);
    let bin = format!("/nix/store/{H1}-github-mcp-server-1.4.2/bin/github-mcp-server");
    let cases = [
        good.replace(&bin, "/bin/sh"),
        good.replace(
            &bin,
            &format!("/nix/store/{H1}-github-mcp-server-1.4.2/../x/bin/sh"),
        ),
        good.replace(&bin, &format!("/nix/store/{H1}-github-mcp-server-1.4.2")),
        good.replace(&bin, &format!("/nix/store/{H1}-github-mcp-server-1.4.2x/bin/a")),
        good.replace("bin = ", "extra = 1\nbin = "),
        format!("{good}\n[[mcp]]\nname = \"github\"\npackage = \"x\"\nversion = \"1\"\nattr = \"x\"\nstore_path = \"/nix/store/{H2}-x\"\nbin = \"/nix/store/{H2}-x/bin/x\"\n"),
    ];
    for case in cases {
        assert!(lock::parse(&case).is_err(), "accepted:\n{case}");
    }
}

#[test]
fn render_is_the_adr_format() {
    let text = lock::render(&sample());
    let expected = format!(
        "version = 1\nbackend = \"nix\"\nsource = \"nixpkgs/sha256-abc=\"\n\
         \n[[package]]\nname = \"nodejs\"\nrequest = \"20\"\nversion = \"20.19.0\"\n\
         attr = \"nodejs-attr\"\nstore_path = \"/nix/store/{H2}-nodejs-20.19.0\"\n\
         \n[[package]]\nname = \"python\"\nrequest = \"3.11\"\nversion = \"3.11.14\"\n\
         attr = \"python-attr\"\nstore_path = \"/nix/store/{H1}-python-3.11.14\"\n"
    );
    assert_eq!(text, expected);
}

#[test]
fn parse_render_round_trip() -> TestResult {
    let text = lock::render(&sample());
    let parsed = lock::parse(&text)?;
    assert_eq!(lock::render(&parsed), text);
    // Parsing sorts packages by name.
    let names: Vec<&str> = parsed.packages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["nodejs", "python"]);
    assert_eq!(parsed.backend, "nix");
    assert_eq!(parsed.source, "nixpkgs/sha256-abc=");
    Ok(())
}

#[test]
fn render_escapes_strings() -> TestResult {
    let mut l = sample();
    l.source = "a \"quoted\" \\ path\n".to_owned();
    let parsed = lock::parse(&lock::render(&l))?;
    assert_eq!(parsed.source, l.source);
    Ok(())
}

#[test]
fn empty_lock() -> TestResult {
    let l = Lock {
        packages: Vec::new(),
        ..sample()
    };
    let text = lock::render(&l);
    assert_eq!(lock::parse(&text)?, l);
    assert!(lock::covers(&l, &BTreeMap::new()));
    Ok(())
}

#[test]
fn parse_rejects_bad_locks() {
    let good = lock::render(&sample());
    let cases = [
        good.replace("version = 1\n", "version = 2\n"),
        good.replace("/nix/store/", "/store/"),
        good.replace(H1, "0123456789abcdefghijklmnpqrsvwxy"), // 'e' is not nix-base32
        good.replace(H1, "0123456789abcd"),
        good.replace(&format!("{H1}-python-3.11.14"), H1),
        good.replace("name = \"nodejs\"", "name = \"python\""),
        good.replace("attr = \"nodejs-attr\"\n", ""),
        good.replace("attr = \"nodejs-attr\"\n", "attr = \"x\"\nextra = 1\n"),
        good.replace("backend = \"nix\"\n", ""),
        "not toml [".to_owned(),
    ];
    for case in cases {
        assert!(lock::parse(&case).is_err(), "accepted:\n{case}");
    }
}

#[test]
fn store_path_validation() {
    assert!(lock::validate_store_path(&format!("/nix/store/{H1}-python3-3.11.14")).is_ok());
    assert!(lock::validate_store_path(&format!("/nix/store/{H1}-a/bin")).is_err());
    assert!(lock::validate_store_path(&format!("/nix/store/{H1}-")).is_err());
}

#[test]
fn profile_hash_is_stable_and_order_independent() {
    let a = sample();
    let mut b = sample();
    b.packages.reverse();
    let ha = lock::profile_hash(&a);
    assert_eq!(ha, lock::profile_hash(&b));
    assert_eq!(ha.len(), 64);
    assert!(ha
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    // Sorted store paths, each followed by "\n".
    let mut paths: Vec<String> = a.packages.iter().map(|p| p.store_path.clone()).collect();
    paths.sort();
    let mut text = paths.join("\n");
    text.push('\n');
    use sha2::Digest;
    let expected: String = sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(ha, expected);
    // Empty lock: SHA-256 of nothing.
    let empty = Lock {
        packages: Vec::new(),
        ..sample()
    };
    assert_eq!(
        lock::profile_hash(&empty),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    // A different store path changes it.
    let mut c = sample();
    c.packages[0].store_path = format!("/nix/store/{H2}-python-3.11.14");
    assert_ne!(lock::profile_hash(&c), ha);
}

fn deps(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn covers_needs_an_exact_match() {
    let l = sample();
    assert!(lock::covers(
        &l,
        &deps(&[("python", "3.11"), ("nodejs", "20")])
    ));
    assert!(!lock::covers(&l, &deps(&[("python", "3.11")])));
    assert!(!lock::covers(
        &l,
        &deps(&[("python", "3.12"), ("nodejs", "20")])
    ));
    assert!(!lock::covers(
        &l,
        &deps(&[("python", "3.11"), ("nodejs", "20"), ("go", "*")])
    ));
    assert!(!lock::covers(
        &l,
        &deps(&[("python", "3.11"), ("node", "20")])
    ));
    // A lock with a duplicate name does not cover anything.
    let mut dup = sample();
    dup.packages.push(pkg("python", "3.11", "3.11.14", H1));
    assert!(!lock::covers(
        &dup,
        &deps(&[("python", "3.11"), ("nodejs", "20")])
    ));
}
