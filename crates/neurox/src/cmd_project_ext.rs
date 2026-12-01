//! `neurox project mcp add|rm|list` and `neurox project skill add|rm|list`
//! (docs/spec.md §9, §12; ADR 0009).

use std::path::PathBuf;

use neurox_core::api::{
    DepsRepoParams, McpAddParams, McpRmParams, McpServerInfo, ProjectMcpAdd, ProjectMcpList,
    ProjectMcpRm, ProjectSkillAdd, ProjectSkillList, ProjectSkillRm, SkillAddParams, SkillInfo,
    SkillLayer, SkillRmParams,
};

use crate::cmd_deps::table;
use crate::Client;

// --------------------------------------------------------------------- mcp

pub async fn mcp_add(json: bool, c: &mut Client, params: McpAddParams) -> anyhow::Result<()> {
    let servers = c.call::<ProjectMcpAdd>(params).await?;
    print_servers(json, &servers)
}

pub async fn mcp_rm(json: bool, c: &mut Client, repo: PathBuf, name: &str) -> anyhow::Result<()> {
    let servers = c
        .call::<ProjectMcpRm>(McpRmParams {
            repo,
            name: name.to_owned(),
        })
        .await?;
    print_servers(json, &servers)
}

pub async fn mcp_list(json: bool, c: &mut Client, repo: PathBuf) -> anyhow::Result<()> {
    let servers = c.call::<ProjectMcpList>(DepsRepoParams { repo }).await?;
    print_servers(json, &servers)
}

fn print_servers(json: bool, servers: &[McpServerInfo]) -> anyhow::Result<()> {
    if json {
        crate::print_json(&servers)
    } else {
        print!("{}", servers_text(servers));
        Ok(())
    }
}

fn list_or_dash(items: &[String]) -> String {
    if items.is_empty() {
        "-".to_owned()
    } else {
        items.join(",")
    }
}

/// `NAME  PACKAGE  LOCKED  SECRETS  ALLOW  ASK  DENY`.
fn servers_text(servers: &[McpServerInfo]) -> String {
    if servers.is_empty() {
        return "no MCP servers in project.toml; add one with \
                `neurox project mcp add <name> <package>`\n"
            .to_owned();
    }
    let rows: Vec<[String; 7]> = servers
        .iter()
        .map(|s| {
            [
                s.name.clone(),
                s.package.clone(),
                s.locked
                    .as_ref()
                    .map_or_else(|| "not locked".to_owned(), |p| p.version.clone()),
                list_or_dash(&s.secrets),
                list_or_dash(&s.allow),
                list_or_dash(&s.ask),
                list_or_dash(&s.deny),
            ]
        })
        .collect();
    let mut out = table(
        [
            "NAME", "PACKAGE", "LOCKED", "SECRETS", "ALLOW", "ASK", "DENY",
        ],
        &rows,
    );
    out.push_str("\ntools matching no pattern are `ask`; deny > ask > allow\n");
    out
}

// ------------------------------------------------------------------ skills

pub async fn skill_add(
    json: bool,
    c: &mut Client,
    repo: PathBuf,
    source: PathBuf,
) -> anyhow::Result<()> {
    let skills = c
        .call::<ProjectSkillAdd>(SkillAddParams { repo, source })
        .await?;
    print_skills(json, &skills)
}

pub async fn skill_rm(json: bool, c: &mut Client, repo: PathBuf, name: &str) -> anyhow::Result<()> {
    let skills = c
        .call::<ProjectSkillRm>(SkillRmParams {
            repo,
            name: name.to_owned(),
        })
        .await?;
    print_skills(json, &skills)
}

pub async fn skill_list(json: bool, c: &mut Client, repo: PathBuf) -> anyhow::Result<()> {
    let skills = c.call::<ProjectSkillList>(DepsRepoParams { repo }).await?;
    print_skills(json, &skills)
}

fn print_skills(json: bool, skills: &[SkillInfo]) -> anyhow::Result<()> {
    if json {
        crate::print_json(&skills)
    } else {
        print!("{}", skills_text(skills));
        Ok(())
    }
}

fn layer_name(layer: SkillLayer) -> &'static str {
    match layer {
        SkillLayer::System => "system",
        SkillLayer::User => "user",
        SkillLayer::Project => "project",
    }
}

/// First line of a description, at most `max` characters.
fn short(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or("");
    if line.chars().count() <= max && !text.contains('\n') {
        return line.to_owned();
    }
    let cut: String = line.chars().take(max.saturating_sub(1)).collect();
    format!("{cut}…")
}

/// `NAME  LAYER  STATUS  DESCRIPTION`; a shadowed skill names the layer
/// that hides it.
fn skills_text(skills: &[SkillInfo]) -> String {
    if skills.is_empty() {
        return "no skills; add one with `neurox project skill add <dir>`\n".to_owned();
    }
    let rows: Vec<[String; 4]> = skills
        .iter()
        .map(|s| {
            let status = if s.shadowed {
                let by = skills
                    .iter()
                    .filter(|o| o.name == s.name && !o.shadowed)
                    .map(|o| layer_name(o.layer))
                    .next()
                    .unwrap_or("a later layer");
                format!("hidden by {by}")
            } else {
                "active".to_owned()
            };
            [
                s.name.clone(),
                layer_name(s.layer).to_owned(),
                status,
                short(&s.description, 60),
            ]
        })
        .collect();
    let mut out = table(["NAME", "LAYER", "STATUS", "DESCRIPTION"], &rows);
    if skills.iter().any(|s| s.layer == SkillLayer::Project) {
        out.push_str("\nworktrees get project skills from the commit they start from\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use neurox_core::api::LockedPackage;

    fn server(name: &str, locked: bool) -> McpServerInfo {
        McpServerInfo {
            name: name.to_owned(),
            package: "github-mcp@1.4".to_owned(),
            secrets: vec!["GITHUB_TOKEN".to_owned()],
            allow: vec!["read_*".to_owned(), "list_*".to_owned()],
            ask: vec!["create_pr".to_owned()],
            deny: Vec::new(),
            locked: locked.then(|| LockedPackage {
                name: "github-mcp".to_owned(),
                request: "1.4".to_owned(),
                version: "1.4.2".to_owned(),
                attr: "github-mcp-server".to_owned(),
                store_path: "/nix/store/x-github-mcp-1.4.2".to_owned(),
            }),
        }
    }

    #[test]
    fn servers_table() {
        assert_eq!(
            servers_text(&[server("github", true), server("gh2", false)]),
            "NAME     PACKAGE          LOCKED       SECRETS        ALLOW           ASK         DENY\n\
             github   github-mcp@1.4   1.4.2        GITHUB_TOKEN   read_*,list_*   create_pr   -\n\
             gh2      github-mcp@1.4   not locked   GITHUB_TOKEN   read_*,list_*   create_pr   -\n\
             \n\
             tools matching no pattern are `ask`; deny > ask > allow\n"
        );
        assert!(servers_text(&[]).starts_with("no MCP servers"));
    }

    fn skill(name: &str, layer: SkillLayer, shadowed: bool, description: &str) -> SkillInfo {
        SkillInfo {
            name: name.to_owned(),
            description: description.to_owned(),
            layer,
            path: PathBuf::from(format!("/s/{name}")),
            shadowed,
        }
    }

    #[test]
    fn skills_table_marks_shadowed_skills() {
        let skills = [
            skill("neurox-basics", SkillLayer::System, true, "How to work."),
            skill("deploy", SkillLayer::User, false, &"x".repeat(80)),
            skill("neurox-basics", SkillLayer::Project, false, "Ours.\nMore."),
        ];
        let text = skills_text(&skills);
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(
            lines[0],
            "NAME            LAYER     STATUS              DESCRIPTION"
        );
        assert_eq!(
            lines[1],
            "neurox-basics   system    hidden by project   How to work."
        );
        assert!(lines[2].ends_with(&format!("{}…", "x".repeat(59))));
        assert_eq!(
            lines[3],
            "neurox-basics   project   active              Ours.…"
        );
        assert!(text.ends_with("worktrees get project skills from the commit they start from\n"));
        assert!(skills_text(&[]).starts_with("no skills"));
    }
}
