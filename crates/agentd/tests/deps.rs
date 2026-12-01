//! `deps::NixBackend` with a fake `nix`: resolve, realize, switch, rollback.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agentd::config::Config;
use agentd::deps::{self, NixBackend, RunFuture, Runner};
use agentd::project::lock::Lock;
use neurox_core::api::{error_code, LockedPackage};
use neurox_core::rpc::RpcError;

type Respond = dyn Fn(&str, &[String]) -> Result<String, RpcError> + Send + Sync;

struct Fake {
    calls: Mutex<Vec<(String, Vec<String>)>>,
    respond: Box<Respond>,
}

impl Fake {
    fn new(
        respond: impl Fn(&str, &[String]) -> Result<String, RpcError> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            respond: Box::new(respond),
        })
    }

    fn calls(&self) -> Vec<(String, Vec<String>)> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }
}

impl Runner for Fake {
    fn run(&self, program: &str, args: &[String]) -> RunFuture {
        if let Ok(mut c) = self.calls.lock() {
            c.push((program.to_owned(), args.to_vec()));
        }
        let r = (self.respond)(program, args);
        Box::pin(async move { r })
    }
}

const EVAL: &str = r#"{
  "python311": {"status":"ok","version":"3.11.14","out":"/nix/store/aaa-python3-3.11.14"},
  "python3":   {"status":"ok","version":"3.12.8","out":"/nix/store/bbb-python3-3.12.8"},
  "python312": {"status":"missing"},
  "python39":  {"status":"missing"},
  "nodejs_20": {"status":"ok","version":"20.18.1","out":"/nix/store/ccc-nodejs-20.18.1"},
  "nodejs":    {"status":"ok","version":"22.11.0","out":"/nix/store/ddd-nodejs-22.11.0"},
  "rustc":     {"status":"ok","version":"1.83.0","out":"/nix/store/eee-rustc-1.83.0"},
  "broken":    {"status":"error"}
}"#;

/// `nix hash path` → a hash, `nix eval` → [`EVAL`], anything else → "".
fn nix_ok(program: &str, args: &[String]) -> Result<String, RpcError> {
    if program == "nix" && args.iter().any(|a| a == "hash") {
        return Ok("sha256-NIXPKGSHASH=\n".to_owned());
    }
    if program == "nix" && args.iter().any(|a| a == "eval") {
        return Ok(EVAL.to_owned());
    }
    Ok(String::new())
}

fn config(root: &Path) -> Config {
    Config {
        state_dir: root.join("state"),
        gcroots_dir: root.join("gcroots"),
        nixpkgs: root.join("nixpkgs"),
        ..Config::default()
    }
}

fn deps_of(items: &[(&str, &str)]) -> BTreeMap<String, String> {
    items
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn rpc(e: RpcError) -> Box<dyn std::error::Error> {
    format!("rpc error {}: {}", e.code, e.message).into()
}

#[tokio::test]
async fn resolve_picks_matching_attrs() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let fake = Fake::new(nix_ok);
    let backend = NixBackend::with_runner(&config(tmp.path()), fake.clone());
    let lock = backend
        .resolve(&deps_of(&[
            ("python", "3.11"),
            ("nodejs", "20"),
            ("rust", "*"),
            ("node", "*"),
        ]))
        .await
        .map_err(rpc)?;
    assert_eq!(lock.version, 1);
    assert_eq!(lock.backend, "nix");
    assert_eq!(lock.source, "nixpkgs/sha256-NIXPKGSHASH=");
    let got: Vec<(&str, &str, &str, &str)> = lock
        .packages
        .iter()
        .map(|p| {
            (
                p.name.as_str(),
                p.attr.as_str(),
                p.version.as_str(),
                p.store_path.as_str(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("node", "nodejs", "22.11.0", "/nix/store/ddd-nodejs-22.11.0"),
            (
                "nodejs",
                "nodejs_20",
                "20.18.1",
                "/nix/store/ccc-nodejs-20.18.1"
            ),
            (
                "python",
                "python311",
                "3.11.14",
                "/nix/store/aaa-python3-3.11.14"
            ),
            ("rust", "rustc", "1.83.0", "/nix/store/eee-rustc-1.83.0"),
        ]
    );
    assert_eq!(lock.packages[2].request, "3.11");
    // One evaluation of nixpkgs for all dependencies.
    let calls = fake.calls();
    let evals: Vec<_> = calls
        .iter()
        .filter(|(p, a)| p == "nix" && a.iter().any(|x| x == "eval"))
        .collect();
    assert_eq!(evals.len(), 1);
    let expr = evals[0].1.last().cloned().unwrap_or_default();
    for attr in ["\"python311\"", "\"nodejs_20\"", "\"rustc\"", "\"nodejs\""] {
        assert!(expr.contains(attr), "{attr} missing in {expr}");
    }
    assert!(expr.contains(&format!(
        "import \"{}\"",
        tmp.path().join("nixpkgs").display()
    )));
    Ok(())
}

#[tokio::test]
async fn resolve_falls_back_to_default_attr() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let backend = NixBackend::with_runner(&config(tmp.path()), Fake::new(nix_ok));
    let lock = backend
        .resolve(&deps_of(&[("python", "3.12")]))
        .await
        .map_err(rpc)?;
    assert_eq!(lock.packages[0].attr, "python3");
    assert_eq!(lock.packages[0].version, "3.12.8");
    Ok(())
}

#[tokio::test]
async fn resolve_unsatisfiable_lists_what_exists() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let backend = NixBackend::with_runner(&config(tmp.path()), Fake::new(nix_ok));
    let Err(e) = backend.resolve(&deps_of(&[("python", "3.9")])).await else {
        return Err("python 3.9 resolved".into());
    };
    assert_eq!(e.code, RpcError::INVALID_PARAMS);
    assert!(
        e.message.contains("python39 does not exist"),
        "{}",
        e.message
    );
    assert!(e.message.contains("python3 is 3.12.8"), "{}", e.message);

    let Err(e) = backend.resolve(&deps_of(&[("broken", "*")])).await else {
        return Err("broken resolved".into());
    };
    assert!(
        e.message.contains("broken failed to evaluate"),
        "{}",
        e.message
    );
    Ok(())
}

#[tokio::test]
async fn resolve_refuses_bad_names_and_requests_without_running_nix() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let fake = Fake::new(nix_ok);
    let backend = NixBackend::with_runner(&config(tmp.path()), fake.clone());
    for (name, request) in [
        ("x\"; builtins.abort \"y", "*"),
        ("${builtins.currentTime}", "*"),
        ("a.b", "*"),
        ("python", ">=3.11"),
        ("python", "latest"),
    ] {
        let Err(e) = backend.resolve(&deps_of(&[(name, request)])).await else {
            return Err(format!("{name} {request} resolved").into());
        };
        assert_eq!(e.code, RpcError::INVALID_PARAMS, "{name}: {}", e.message);
    }
    assert!(fake.calls().is_empty());
    Ok(())
}

#[tokio::test]
async fn resolve_reports_nix_failure() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let backend = NixBackend::with_runner(
        &config(tmp.path()),
        Fake::new(|program, args| {
            if args.iter().any(|a| a == "eval") {
                Err(agentd::util::failed(format!("{program} eval failed: boom")))
            } else {
                Ok("sha256-x".to_owned())
            }
        }),
    );
    let Err(e) = backend.resolve(&deps_of(&[("python", "3")])).await else {
        return Err("resolved".into());
    };
    assert_eq!(e.code, error_code::FAILED);
    assert!(e.message.contains("boom"));
    Ok(())
}

// ---------------------------------------------------------------- realize

fn write(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(path, text)
}

struct Store {
    dir: PathBuf,
    a: PathBuf,
    b: PathBuf,
}

/// Two fake packages; both have `bin/common`.
fn fake_store(root: &Path) -> std::io::Result<Store> {
    let dir = root.join("store");
    let a = dir.join("aaa-pkga-1.0");
    let b = dir.join("bbb-pkgb-2.0");
    write(&a.join("bin/foo"), "a")?;
    write(&a.join("bin/common"), "a")?;
    write(&a.join("lib/liba.so"), "a")?;
    write(&a.join("share/man/man1/foo.1"), "a")?;
    write(&a.join("nix-support/setup-hook"), "a")?;
    write(&b.join("bin/bar"), "b")?;
    write(&b.join("bin/common"), "b")?;
    write(&b.join("include/b.h"), "b")?;
    write(&b.join("etc/b.conf"), "b")?;
    Ok(Store { dir, a, b })
}

fn pkg(name: &str, path: &Path) -> LockedPackage {
    LockedPackage {
        name: name.to_owned(),
        request: "*".to_owned(),
        version: "1".to_owned(),
        attr: name.to_owned(),
        store_path: path.to_string_lossy().into_owned(),
    }
}

fn lock_of(packages: Vec<LockedPackage>) -> Lock {
    Lock {
        version: 1,
        backend: "nix".to_owned(),
        source: "nixpkgs/sha256-x".to_owned(),
        packages,
        mcp: Vec::new(),
    }
}

fn names(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut v: Vec<String> = std::fs::read_dir(dir)?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<_>>()?;
    v.sort();
    Ok(v)
}

#[tokio::test]
async fn realize_builds_symlink_farm_and_gc_roots() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let store = fake_store(tmp.path())?;
    let cfg = config(tmp.path());
    let fake = Fake::new(nix_ok);
    let backend = NixBackend::with_runner(&cfg, fake.clone()).with_store_dir(&store.dir);
    let lock = lock_of(vec![pkg("a", &store.a), pkg("b", &store.b)]);

    let dir = backend.realize(&lock).await.map_err(rpc)?;
    let hash = deps::profile_hash(&lock).map_err(rpc)?;
    assert_eq!(hash.len(), 64);
    assert_eq!(dir, cfg.profiles_dir().join(&hash));

    // nix-store --realise with every store path.
    let calls = fake.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "nix-store");
    assert_eq!(
        calls[0].1,
        [
            "--realise".to_owned(),
            store.a.to_string_lossy().into_owned(),
            store.b.to_string_lossy().into_owned()
        ]
    );

    assert_eq!(names(&dir)?, ["bin", "etc", "include", "lib", "share"]);
    assert_eq!(names(&dir.join("bin"))?, ["bar", "common", "foo"]);
    assert_eq!(
        std::fs::read_link(dir.join("bin/foo"))?,
        store.a.join("bin/foo")
    );
    assert_eq!(
        std::fs::read_link(dir.join("bin/bar"))?,
        store.b.join("bin/bar")
    );
    // Clash: the first package in lock order wins.
    assert_eq!(
        std::fs::read_link(dir.join("bin/common"))?,
        store.a.join("bin/common")
    );
    assert_eq!(
        std::fs::read_link(dir.join("share/man"))?,
        store.a.join("share/man")
    );
    assert_eq!(
        std::fs::read_link(dir.join("include/b.h"))?,
        store.b.join("include/b.h")
    );
    assert_eq!(std::fs::read_to_string(dir.join("bin/bar"))?, "b");
    assert!(!dir.join("nix-support").exists());

    // GC roots.
    assert_eq!(
        std::fs::read_link(cfg.gcroots_dir.join(format!("{hash}-0")))?,
        store.a
    );
    assert_eq!(
        std::fs::read_link(cfg.gcroots_dir.join(format!("{hash}-1")))?,
        store.b
    );

    // Idempotent: same directory, nothing left over.
    let again = backend.realize(&lock).await.map_err(rpc)?;
    assert_eq!(again, dir);
    assert_eq!(names(&cfg.profiles_dir())?, [hash.as_str()]);
    assert_eq!(
        names(&cfg.gcroots_dir)?,
        [format!("{hash}-0"), format!("{hash}-1")]
    );

    // A different lock is a different profile.
    let other = backend
        .realize(&lock_of(vec![pkg("b", &store.b)]))
        .await
        .map_err(rpc)?;
    assert_ne!(other, dir);
    assert_eq!(names(&other.join("bin"))?, ["bar", "common"]);
    assert_eq!(
        std::fs::read_link(other.join("bin/common"))?,
        store.b.join("bin/common")
    );
    Ok(())
}

#[tokio::test]
async fn realize_refuses_paths_outside_the_store() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let store = fake_store(tmp.path())?;
    let fake = Fake::new(nix_ok);
    let backend =
        NixBackend::with_runner(&config(tmp.path()), fake.clone()).with_store_dir(&store.dir);
    for bad in [
        PathBuf::from("/etc"),
        store.dir.join(".."),
        store.dir.join("aaa-pkga-1.0/bin"),
        store.dir.clone(),
        PathBuf::from("relative"),
    ] {
        let lock = lock_of(vec![pkg("a", &store.a), pkg("evil", &bad)]);
        let Err(e) = backend.realize(&lock).await else {
            return Err(format!("{} accepted", bad.display()).into());
        };
        assert_eq!(e.code, RpcError::INVALID_PARAMS, "{}", e.message);
    }
    let mut lock = lock_of(vec![pkg("a", &store.a)]);
    lock.backend = "apt".to_owned();
    assert!(backend.realize(&lock).await.is_err());
    assert!(fake.calls().is_empty());
    assert!(!config(tmp.path()).profiles_dir().exists());
    Ok(())
}

#[tokio::test]
async fn realize_fails_when_store_paths_cannot_be_realised() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let store = fake_store(tmp.path())?;
    let cfg = config(tmp.path());

    let failing = Fake::new(|_, _| Err(agentd::util::failed("nix-store failed: no substituter")));
    let backend = NixBackend::with_runner(&cfg, failing).with_store_dir(&store.dir);
    let Err(e) = backend.realize(&lock_of(vec![pkg("a", &store.a)])).await else {
        return Err("realized".into());
    };
    assert!(e.message.contains("no substituter"));

    // "Succeeds" but the path is still not there.
    let backend = NixBackend::with_runner(&cfg, Fake::new(nix_ok)).with_store_dir(&store.dir);
    let missing = store.dir.join("zzz-missing-1.0");
    let Err(e) = backend.realize(&lock_of(vec![pkg("m", &missing)])).await else {
        return Err("realized a missing path".into());
    };
    assert!(e.message.contains("missing"), "{}", e.message);
    assert!(!cfg.profiles_dir().exists());
    Ok(())
}

// ------------------------------------------------------ switch / rollback

fn project_dir(cfg: &Config, project: &Path) -> PathBuf {
    cfg.profiles_dir()
        .join("projects")
        .join(deps::project_id(project))
}

#[test]
fn switch_and_rollback_generations() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let cfg = config(tmp.path());
    let backend = NixBackend::with_runner(&cfg, Fake::new(nix_ok));
    let p1 = cfg.profiles_dir().join("1111");
    let p2 = cfg.profiles_dir().join("2222");
    std::fs::create_dir_all(&p1)?;
    std::fs::create_dir_all(&p2)?;
    let project = Path::new("/home/user/repo");
    let dir = project_dir(&cfg, project);
    let current = || std::fs::read_link(dir.join("current"));

    // No generations yet.
    let Err(e) = backend.rollback(project) else {
        return Err("rolled back with no generations".into());
    };
    assert_eq!(e.code, error_code::NOT_FOUND);

    backend.switch(project, &p1).map_err(rpc)?;
    assert_eq!(current()?, Path::new("gen-1"));
    assert_eq!(std::fs::read_link(dir.join("gen-1"))?, p1);
    assert_eq!(
        std::fs::canonicalize(dir.join("current"))?,
        std::fs::canonicalize(&p1)?
    );

    // Same profile again: no new generation.
    backend.switch(project, &p1).map_err(rpc)?;
    assert_eq!(names(&dir)?, ["current", "gen-1"]);

    backend.switch(project, &p2).map_err(rpc)?;
    assert_eq!(current()?, Path::new("gen-2"));
    assert_eq!(std::fs::read_link(dir.join("gen-2"))?, p2);
    // Atomic replacement leaves no temporary links behind.
    assert_eq!(names(&dir)?, ["current", "gen-1", "gen-2"]);

    assert_eq!(backend.rollback(project).map_err(rpc)?, p1);
    assert_eq!(current()?, Path::new("gen-1"));
    let Err(e) = backend.rollback(project) else {
        return Err("rolled back past the first generation".into());
    };
    assert_eq!(e.code, error_code::NOT_FOUND);
    assert_eq!(current()?, Path::new("gen-1"));

    // Switching after a rollback makes a new generation.
    backend.switch(project, &p2).map_err(rpc)?;
    assert_eq!(current()?, Path::new("gen-3"));
    assert_eq!(names(&dir)?, ["current", "gen-1", "gen-2", "gen-3"]);
    assert_eq!(backend.rollback(project).map_err(rpc)?, p2);
    assert_eq!(current()?, Path::new("gen-2"));

    // Projects are independent.
    let other = Path::new("/home/user/other");
    backend.switch(other, &p2).map_err(rpc)?;
    assert_eq!(
        std::fs::read_link(project_dir(&cfg, other).join("current"))?,
        Path::new("gen-1")
    );
    assert_eq!(current()?, Path::new("gen-2"));
    Ok(())
}

#[tokio::test]
async fn realize_then_switch() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let store = fake_store(tmp.path())?;
    let cfg = config(tmp.path());
    let backend = NixBackend::with_runner(&cfg, Fake::new(nix_ok)).with_store_dir(&store.dir);
    let profile = backend
        .realize(&lock_of(vec![pkg("a", &store.a)]))
        .await
        .map_err(rpc)?;
    let project = Path::new("/srv/repo");
    backend.switch(project, &profile).map_err(rpc)?;
    let cur = project_dir(&cfg, project).join("current");
    assert_eq!(
        std::fs::read_link(cur.join("bin/foo"))?,
        store.a.join("bin/foo")
    );
    Ok(())
}

// ------------------------------------------------------- mcp servers (M5)

#[tokio::test]
async fn mcp_servers_resolve_realize_and_find_their_binary() -> TestResult {
    use agentd::project::manifest::McpServer;
    let tmp = tempfile::tempdir()?;
    let store = tmp.path().join("store");
    let gh = store.join("ggg-github-mcp-server-1.4.2");
    write(&gh.join("bin/github-mcp-server"), "x")?;
    let other = store.join("hhh-mcp-nixos-1.0");
    write(&other.join("bin/mcp-nixos"), "x")?;
    let eval = format!(
        r#"{{"github-mcp-server": {{"status":"ok","version":"1.4.2","out":"{}"}},
            "mcp-nixos": {{"status":"ok","version":"1.0","out":"{}"}}}}"#,
        gh.display(),
        other.display()
    );
    let fake = Fake::new(move |program, args| {
        if program == "nix" && args.iter().any(|a| a == "eval") {
            return Ok(eval.clone());
        }
        Ok(String::new())
    });
    let cfg = config(tmp.path());
    let backend = NixBackend::with_runner(&cfg, fake.clone()).with_store_dir(&store);
    let server = |p: &str| McpServer {
        package: p.to_owned(),
        ..Default::default()
    };
    let servers: BTreeMap<String, McpServer> = BTreeMap::from([
        ("github".to_owned(), server("github-mcp@1.4")),
        ("nixos".to_owned(), server("mcp-nixos")),
    ]);
    let locked = backend.resolve_mcp(&servers).await.map_err(rpc)?;
    assert_eq!(locked.len(), 2);
    assert_eq!(locked[0].name, "github");
    assert_eq!(locked[0].attr, "github-mcp-server");
    assert_eq!(locked[0].version, "1.4.2");
    assert_eq!(
        PathBuf::from(&locked[0].bin),
        gh.join("bin/github-mcp-server")
    );
    assert_eq!(PathBuf::from(&locked[1].bin), other.join("bin/mcp-nixos"));
    // One evaluation; each store path realised and kept by a GC root.
    let calls = fake.calls();
    let evals = calls
        .iter()
        .filter(|c| c.1.iter().any(|a| a == "eval"))
        .count();
    assert_eq!(evals, 1);
    assert_eq!(calls.iter().filter(|c| c.0 == "nix-store").count(), 2);
    assert_eq!(std::fs::read_link(cfg.gcroots_dir.join("mcp-ggg-0"))?, gh);
    // Realizing a locked entry checks it again.
    assert!(backend.realize_mcp(&locked[0]).await.is_ok());
    let mut outside = locked[0].clone();
    outside.bin = "/bin/sh".to_owned();
    assert!(backend.realize_mcp(&outside).await.is_err());

    // A version nixpkgs does not have is an error.
    let wrong = BTreeMap::from([("github".to_owned(), server("github-mcp@2"))]);
    let Err(e) = backend.resolve_mcp(&wrong).await else {
        return Err("resolved".into());
    };
    assert!(
        e.message.contains("github-mcp-server is 1.4.2"),
        "{}",
        e.message
    );
    Ok(())
}
