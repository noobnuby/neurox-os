# M5 acceptance (docs/spec.md §15):
# - `system_state` and `snapshot_create` work from Claude Code and from Codex
#   (stand-ins that read the MCP configuration the adapters generate)
# - an `ask` tool call does not run before approval
# - every call is logged
# plus system skills in each agent's layout, project skills from the base
# commit, and secrets only in the external MCP server's environment.
{ pkgs, self }:

let
  fakeAgent = name: pkgs.writeScriptBin name ''
    #!${pkgs.python3}/bin/python3
    ${builtins.readFile ./fake-agent.py}
  '';
in
pkgs.testers.runNixOSTest {
  name = "neurox-m5";

  nodes.server = { pkgs, ... }: {
    imports = [
      self.nixosModules.default
      ../../nixos/modules/vm-btrfs.nix
    ];
    neurox.agents.claude.enable = false;
    neurox.agents.codex.enable = false;
    environment.systemPackages = [ (fakeAgent "claude") (fakeAgent "codex") pkgs.jq ];
    virtualisation.memorySize = 2048;
    virtualisation.diskSize = 4096;
  };

  testScript = ''
    import json, shlex

    def neurox(args):
        return server.succeed(f"runuser -u neurox -- neurox {args}")

    def send(wt, text):
        neurox(f"wt send {wt} {shlex.quote(text)}")

    def expect(wt, marker, timeout=120):
        try:
            server.wait_until_succeeds(
                f"runuser -u neurox -- neurox wt logs {wt} --transcript | grep -- {shlex.quote(marker)} >/dev/null",
                timeout=timeout,
            )
        except Exception:
            out = server.execute(f"runuser -u neurox -- neurox wt logs {wt} --transcript | tail -c 4000 | cat -v")[1]
            print(f"===== transcript of {wt} (tail) =====\n{out}\n===== end =====")
            raise

    def calls(wt):
        return json.loads(neurox(f"mcp log --wt {wt} --json"))

    def git(cmd):
        server.succeed(f"runuser -u neurox -- sh -c {shlex.quote('cd ~/proj && ' + cmd)}")

    start_all()
    server.wait_for_unit("agentd.service")
    server.wait_for_file("/run/agentd/agentd.sock")

    with subtest("repository and logins"):
        server.succeed("runuser -u neurox -- sh -c 'mkdir -p ~/proj && cd ~/proj && git init -q -b main && echo hi > README'")
        git("git add -A && git -c user.email=t@t -c user.name=t commit -qm init")
        server.succeed("echo sk-ant-api03-fake-claude-key | runuser -u neurox -- neurox agent login claude")
        server.succeed("echo sk-fake-openai-key | runuser -u neurox -- neurox agent login codex")

    for agent in ["claude", "codex"]:
        up = agent.upper()
        with subtest(f"{agent}: system_state and snapshot_create through the built-in MCP server"):
            neurox(f"wt create {agent}-wt --agent {agent} --repo /home/neurox/proj")
            expect(f"{agent}-wt", f"INIT_{up} neurox")
            expect(f"{agent}-wt", f"STATE_OK_{up}")
            expect(f"{agent}-wt", f"SNAP_OK_{up}")
            snaps = json.loads(neurox(f"snap list {agent}-wt --json"))
            assert any(s["reason"] == f"fake {agent}" for s in snaps), snaps
            log = calls(f"{agent}-wt")
            tools = {c["tool"]: c for c in log}
            assert tools["system_state"]["outcome"] == "ok", log
            assert tools["snapshot_create"]["outcome"] == "ok", log
            assert all(c["server"] == "neurox" for c in log), log

    with subtest("system skills in each agent's own layout"):
        home = "/var/lib/neurox/worktrees/{}/home"
        server.succeed(f"test -f {home.format('claude-wt')}/.claude/skills/neurox-basics/SKILL.md")
        server.succeed(f"test -f {home.format('codex-wt')}/.codex/skills/neurox-basics/SKILL.md")
        server.succeed(f"grep -q 'mcp_servers.neurox' {home.format('codex-wt')}/.codex/config.toml")
        server.succeed(f"grep -q system_state {home.format('codex-wt')}/.codex/AGENTS.md")

    with subtest("project skills come from the committed base, not the checkout"):
        server.succeed(
            "runuser -u neurox -- sh -c 'mkdir -p /home/neurox/sk/deploy-notes && printf "
            + shlex.quote("---\nname: deploy-notes\ndescription: How this project deploys.\n---\nUse make deploy.\n")
            + " > /home/neurox/sk/deploy-notes/SKILL.md'"
        )
        neurox("project skill add /home/neurox/sk/deploy-notes --repo /home/neurox/proj")
        listed = {s["name"]: s for s in json.loads(neurox("project skill list --json --repo /home/neurox/proj"))}
        assert listed["deploy-notes"]["layer"] == "project", listed
        assert listed["neurox-basics"]["layer"] == "system", listed
        git("git add -A && git -c user.email=t@t -c user.name=t commit -qm skill")
        neurox("wt create skilled --agent claude --repo /home/neurox/proj")
        expect("skilled", "STATE_OK_CLAUDE")
        server.succeed("grep -q 'make deploy' /var/lib/neurox/worktrees/skilled/home/.claude/skills/deploy-notes/SKILL.md")

    # @GATEWAY@
  '';
}
