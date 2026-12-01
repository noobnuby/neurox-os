use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn skill_md(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n\n# {name}\n")
}

fn write_skill(layer_dir: &Path, name: &str, description: &str) -> std::io::Result<PathBuf> {
    let dir = layer_dir.join(name);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(SKILL_FILE), skill_md(name, description))?;
    Ok(dir)
}

/// The repository's own `skills/system`.
fn repo_system_skills() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/system")
}

// ------------------------------------------------------------ front matter

#[test]
fn front_matter_plain_and_quoted() -> TestResult {
    let fm = parse_front_matter(&skill_md("pdf-tools", "Fill PDF forms."))?;
    assert_eq!(fm.name, "pdf-tools");
    assert_eq!(fm.description, "Fill PDF forms.");

    let text = "---\r\nname: \"a-b\"\r\ndescription: 'It''s here: use it' # note\r\nlicense: MIT\r\n---\r\nbody";
    let fm = parse_front_matter(text)?;
    assert_eq!(
        (fm.name.as_str(), fm.description.as_str()),
        ("a-b", "It's here: use it")
    );

    let text = "\u{feff}---\nname: x\ndescription: \"say \\\"hi\\\"\" \n---\n";
    assert_eq!(parse_front_matter(text)?.description, "say \"hi\"");
    let text = "---\nname: x # the name\ndescription: plain # comment\n---\n";
    let fm = parse_front_matter(text)?;
    assert_eq!((fm.name.as_str(), fm.description.as_str()), ("x", "plain"));
    Ok(())
}

#[test]
fn front_matter_multi_line_values_and_nested_keys() -> TestResult {
    let text = "---\n\
                name: deploy\n\
                description: >-\n  Deploys the app.\n  Use for releases.\n\n\
                metadata:\n  author: me\n  tags:\n    - a\n\
                allowed-tools: Bash Read\n\
                ---\n";
    let fm = parse_front_matter(text)?;
    assert_eq!(fm.name, "deploy");
    assert_eq!(fm.description, "Deploys the app. Use for releases.");

    let text = "---\nname: lit\ndescription: |\n  line one\n  line two\n---\n";
    assert_eq!(parse_front_matter(text)?.description, "line one\nline two");

    let text = "---\nname: cont\ndescription: starts here\n  and goes on\n---\n";
    assert_eq!(
        parse_front_matter(text)?.description,
        "starts here and goes on"
    );
    let text = "---\nname: below\ndescription:\n  on the next line\n---\n";
    assert_eq!(parse_front_matter(text)?.description, "on the next line");
    Ok(())
}

#[test]
fn front_matter_errors() {
    let invalid = |text: &str| matches!(parse_front_matter(text), Err(SkillError::Invalid(_)));
    assert!(invalid("# no front matter\n"));
    assert!(invalid("---\nname: x\ndescription: y\n"), "unclosed");
    assert!(invalid("---\ndescription: y\n---\n"), "no name");
    assert!(invalid("---\nname: x\n---\n"), "no description");
    assert!(
        invalid("---\nname: x\ndescription: \"\"\n---\n"),
        "empty description"
    );
    assert!(invalid("---\nname: Bad_Name\ndescription: y\n---\n"));
    assert!(invalid("---\nname: x\ndescription: \"open\n---\n"));
    assert!(invalid("---\nname: x\njust text\n---\n"));
    let long = "d".repeat(MAX_DESCRIPTION + 1);
    assert!(invalid(&skill_md("x", &long)));
    assert!(parse_front_matter(&skill_md("x", &"d".repeat(MAX_DESCRIPTION))).is_ok());
}

#[test]
fn names_follow_agent_skills_rules() {
    for ok in ["a", "pdf", "pdf-tools2", "0x", &"a".repeat(MAX_NAME)] {
        assert!(validate_name(ok).is_ok(), "{ok}");
    }
    for bad in [
        "",
        "-a",
        "a-",
        "a--b",
        "A",
        "a_b",
        "a.b",
        "a/b",
        "..",
        &"a".repeat(MAX_NAME + 1),
    ] {
        assert!(validate_name(bad).is_err(), "{bad}");
    }
}

#[test]
fn name_must_match_folder() {
    assert!(parse_skill("tools", &skill_md("tools", "d")).is_ok());
    let err = parse_skill("other", &skill_md("tools", "d"));
    assert!(matches!(err, Err(SkillError::Invalid(m)) if m.contains("must match")));
}

#[test]
fn include_and_local_are_checked() -> TestResult {
    assert_eq!(included_layers(&[])?, (true, true));
    assert_eq!(included_layers(&["user".into()])?, (false, true));
    assert_eq!(
        included_layers(&["system".into(), "project".into()])?,
        (true, false)
    );
    assert!(included_layers(&["global".into()]).is_err());
    assert!(validate_local(".agents/skills").is_ok());
    assert!(validate_local("./skills").is_ok());
    for bad in ["", "/etc", "../x", "a/../../b"] {
        assert!(validate_local(bad).is_err(), "{bad}");
    }
    Ok(())
}

// ------------------------------------------------------------------ layers

#[test]
fn system_skills_of_the_repository_are_valid() -> TestResult {
    let mut warnings = Vec::new();
    let sources = Sources {
        system: Some(repo_system_skills()),
        ..Default::default()
    };
    let skills = list(&sources, &mut warnings)?;
    assert_eq!(warnings, Vec::<String>::new());
    let names: Vec<_> = skills.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["neurox-basics", "neurox-recovery"]);
    let basics = std::fs::read_to_string(repo_system_skills().join("neurox-basics/SKILL.md"))?;
    for tool in [
        "system_state",
        "system_events",
        "processes",
        "snapshot_create",
        "snapshot_list",
        "snapshot_rollback",
        "wt_create",
        "wt_status",
        "request_approval",
        "$NEUROX_HOOK hook verify",
        "<server>__<tool>",
    ] {
        assert!(basics.contains(tool), "neurox-basics mentions {tool}");
    }
    Ok(())
}

#[test]
fn later_layers_shadow_earlier_ones() -> TestResult {
    let dir = tempfile::tempdir()?;
    let system = dir.path().join("system");
    let user = dir.path().join("user");
    let project = dir.path().join("project");
    write_skill(&system, "alpha", "system alpha")?;
    write_skill(&system, "beta", "system beta")?;
    write_skill(&user, "beta", "user beta")?;
    write_skill(&user, "gamma", "user gamma")?;
    write_skill(&project, "gamma", "project gamma")?;
    // Not skills: a broken one, a folder without SKILL.md, a symlink, a file.
    std::fs::create_dir_all(project.join("broken"))?;
    std::fs::write(project.join("broken/SKILL.md"), "no front matter")?;
    std::fs::create_dir_all(project.join("notes"))?;
    std::os::unix::fs::symlink(system.join("alpha"), project.join("linked"))?;
    std::fs::write(project.join("README.md"), "x")?;

    let sources = Sources {
        system: Some(system),
        user: Some(user),
        project: Some(ProjectSource::Dir(project.clone())),
    };
    let mut warnings = Vec::new();
    let skills = list(&sources, &mut warnings)?;
    let view: Vec<_> = skills
        .iter()
        .map(|s| (s.layer, s.name.as_str(), s.description.as_str(), s.shadowed))
        .collect();
    assert_eq!(
        view,
        [
            (SkillLayer::System, "alpha", "system alpha", false),
            (SkillLayer::System, "beta", "system beta", true),
            (SkillLayer::User, "beta", "user beta", false),
            (SkillLayer::User, "gamma", "user gamma", true),
            (SkillLayer::Project, "gamma", "project gamma", false),
        ]
    );
    assert_eq!(skills[4].path, project.join("gamma"));
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("broken"));

    // A missing layer directory is an empty layer.
    let none = Sources {
        system: Some(dir.path().join("missing")),
        ..Default::default()
    };
    assert!(list(&none, &mut warnings)?.is_empty());
    Ok(())
}

// --------------------------------------------------------------------- git

fn run_git(repo: &Path, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@neurox.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@neurox.invalid")
        .output()?;
    if !out.status.success() {
        return Err(format!("git {args:?}: {}", String::from_utf8_lossy(&out.stderr)).into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// A repository whose base commit has project skill `deploy` (with an
/// executable script and a nested file) and a symlink, and whose checkout
/// was changed afterwards.
fn trusted_repo(dir: &Path) -> Result<(PathBuf, String), Box<dyn std::error::Error>> {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo)?;
    run_git(&repo, &["init", "-q", "-b", "main"])?;
    let skills = repo.join(".agents/skills");
    let deploy = write_skill(&skills, "deploy", "trusted deploy")?;
    std::fs::create_dir_all(deploy.join("scripts"))?;
    std::fs::write(deploy.join("scripts/run.sh"), "#!/bin/sh\necho ok\n")?;
    std::fs::set_permissions(
        deploy.join("scripts/run.sh"),
        std::fs::Permissions::from_mode(0o755),
    )?;
    std::fs::write(deploy.join("reference.md"), "details")?;
    std::os::unix::fs::symlink("/etc/passwd", deploy.join("passwd"))?;
    write_skill(&skills, "neurox-basics", "project override")?;
    run_git(&repo, &["add", "-A"])?;
    run_git(&repo, &["commit", "-q", "-m", "skills"])?;
    let base = run_git(&repo, &["rev-parse", "HEAD"])?;
    // The checkout changes after the base commit (as an agent would).
    std::fs::write(
        deploy.join(SKILL_FILE),
        skill_md("deploy", "UNTRUSTED deploy"),
    )?;
    write_skill(&skills, "injected", "UNTRUSTED skill")?;
    Ok((repo, base))
}

#[test]
fn project_layer_comes_from_the_base_commit() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (repo, base) = trusted_repo(dir.path())?;
    let sources = Sources {
        system: Some(repo_system_skills()),
        user: None,
        project: Some(ProjectSource::Git {
            repo: repo.clone(),
            commit: base.clone(),
            dir: ".agents/skills".into(),
        }),
    };
    let mut warnings = Vec::new();
    let skills = list(&sources, &mut warnings)?;
    let view: Vec<_> = skills
        .iter()
        .map(|s| (s.layer, s.name.as_str(), s.description.as_str(), s.shadowed))
        .collect();
    assert_eq!(
        view,
        [
            (
                SkillLayer::System,
                "neurox-basics",
                skills[0].description.as_str(),
                true
            ),
            (
                SkillLayer::System,
                "neurox-recovery",
                skills[1].description.as_str(),
                false
            ),
            (SkillLayer::Project, "deploy", "trusted deploy", false),
            (
                SkillLayer::Project,
                "neurox-basics",
                "project override",
                false
            ),
        ]
    );

    // Installed copy: trusted contents, script still executable, no symlink.
    let home = dir.path().join("home");
    let dest = home.join(".claude/skills");
    let installed = install(&sources, &dest, &mut warnings)?;
    assert_eq!(installed.len(), 3);
    let deploy = dest.join("deploy");
    assert!(std::fs::read_to_string(deploy.join(SKILL_FILE))?.contains("trusted deploy"));
    assert_eq!(
        std::fs::read_to_string(deploy.join("reference.md"))?,
        "details"
    );
    let mode = std::fs::metadata(deploy.join("scripts/run.sh"))?
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111);
    assert!(std::fs::symlink_metadata(deploy.join("passwd")).is_err());
    assert!(
        warnings.iter().any(|w| w.contains("passwd")),
        "{warnings:?}"
    );
    assert!(!dest.join("injected").exists());
    assert!(
        std::fs::read_to_string(dest.join("neurox-basics").join(SKILL_FILE))?
            .contains("project override")
    );
    assert!(dest.join("neurox-recovery").join(SKILL_FILE).is_file());

    // An unknown commit is an error, a missing directory an empty layer.
    let bad = Sources {
        project: Some(ProjectSource::Git {
            repo: repo.clone(),
            commit: "0".repeat(40),
            dir: ".agents/skills".into(),
        }),
        ..Default::default()
    };
    assert!(list(&bad, &mut warnings).is_err());
    let empty = Sources {
        project: Some(ProjectSource::Git {
            repo,
            commit: base,
            dir: "nothing/here".into(),
        }),
        ..Default::default()
    };
    assert!(list(&empty, &mut warnings)?.is_empty());
    Ok(())
}

// ------------------------------------------------------------------ copying

#[test]
fn install_uses_each_agent_layout_and_replaces_old_files() -> TestResult {
    let dir = tempfile::tempdir()?;
    let user = dir.path().join("user");
    write_skill(&user, "mine", "user skill")?;
    let sources = Sources {
        system: Some(repo_system_skills()),
        user: Some(user.clone()),
        project: None,
    };
    for adapter in neurox_adapters::all() {
        let home = dir.path().join(format!("home-{}", adapter.name()));
        let dest = home.join(adapter.skills_dir());
        // Something left over (or planted) from an earlier start.
        std::fs::create_dir_all(dest.join("stale"))?;
        std::fs::write(dest.join("stale/SKILL.md"), skill_md("stale", "old"))?;
        let mut warnings = Vec::new();
        let installed = install(&sources, &dest, &mut warnings)?;
        assert_eq!(installed.len(), 3, "{}", adapter.name());
        assert!(dest.join("neurox-basics/SKILL.md").is_file());
        assert!(dest.join("mine/SKILL.md").is_file());
        assert!(!dest.join("stale").exists());
        let leftovers: Vec<_> = std::fs::read_dir(dest.parent().ok_or("no parent")?)?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("neurox-new") || n.contains("neurox-old"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
    let expected = [
        ("claude", ".claude/skills"),
        ("codex", ".codex/skills"),
        ("shell", ".neurox/skills"),
    ];
    for (name, layout) in expected {
        assert_eq!(
            neurox_adapters::get(name).map(|a| a.skills_dir()),
            Some(layout)
        );
    }

    // A symlink planted where the skills go is replaced, not followed.
    let target = dir.path().join("elsewhere");
    std::fs::create_dir_all(&target)?;
    let home = dir.path().join("home-link");
    std::fs::create_dir_all(home.join(".claude"))?;
    std::os::unix::fs::symlink(&target, home.join(".claude/skills"))?;
    install(&sources, &home.join(".claude/skills"), &mut Vec::new())?;
    assert!(std::fs::symlink_metadata(home.join(".claude/skills"))?.is_dir());
    assert_eq!(std::fs::read_dir(&target)?.count(), 0);
    Ok(())
}

#[test]
fn add_and_remove_project_skills() -> TestResult {
    let dir = tempfile::tempdir()?;
    let project_dir = dir.path().join("repo/.agents/skills");
    let src = write_skill(&dir.path().join("incoming"), "lint", "v1")?;
    std::fs::write(src.join("extra.txt"), "x")?;
    let mut warnings = Vec::new();
    assert_eq!(add(&src, &project_dir, &mut warnings)?, "lint");
    assert!(project_dir.join("lint/extra.txt").is_file());

    // Adding again replaces the old version.
    std::fs::remove_file(src.join("extra.txt"))?;
    std::fs::write(src.join(SKILL_FILE), skill_md("lint", "v2"))?;
    add(&src, &project_dir, &mut warnings)?;
    assert!(!project_dir.join("lint/extra.txt").exists());
    assert!(std::fs::read_to_string(project_dir.join("lint/SKILL.md"))?.contains("v2"));

    // Invalid sources.
    let wrong = write_skill(&dir.path().join("incoming"), "other", "d")?;
    std::fs::write(wrong.join(SKILL_FILE), skill_md("lint", "d"))?;
    assert!(matches!(
        add(&wrong, &project_dir, &mut warnings),
        Err(SkillError::Invalid(_))
    ));
    let empty = dir.path().join("incoming/empty");
    std::fs::create_dir_all(&empty)?;
    assert!(matches!(
        add(&empty, &project_dir, &mut warnings),
        Err(SkillError::Invalid(_))
    ));
    assert!(matches!(
        add(&dir.path().join("nope"), &project_dir, &mut warnings),
        Err(SkillError::NotFound(_))
    ));

    remove("lint", &project_dir)?;
    assert!(!project_dir.join("lint").exists());
    assert!(matches!(
        remove("lint", &project_dir),
        Err(SkillError::NotFound(_))
    ));
    assert!(matches!(
        remove("../x", &project_dir),
        Err(SkillError::Invalid(_))
    ));
    Ok(())
}

#[test]
fn requests_round_trip_and_report_error_codes() -> TestResult {
    let dir = tempfile::tempdir()?;
    let project_dir = dir.path().join("skills");
    let src = write_skill(&dir.path().join("in"), "fmt", "formats")?;
    let sources = Sources {
        project: Some(ProjectSource::Dir(project_dir.clone())),
        ..Default::default()
    };
    let request = Request::Add {
        source: src,
        project_dir: project_dir.clone(),
        sources: sources.clone(),
    };
    let json = serde_json::to_string(&request)?;
    assert!(json.contains("\"op\":\"add\""));
    let reply = handle(&serde_json::from_str(&json)?);
    assert_eq!(reply.error, None);
    assert_eq!(reply.skills.len(), 1);
    assert_eq!(reply.skills[0].layer, SkillLayer::Project);

    let reply = handle(&Request::Rm {
        name: "missing".into(),
        project_dir,
        sources,
    });
    assert_eq!(
        reply.error.as_ref().map(|e| e.0),
        Some(error_code::NOT_FOUND)
    );
    let reply: Reply = serde_json::from_str(&serde_json::to_string(&reply)?)?;
    assert!(reply.skills.is_empty());
    Ok(())
}
