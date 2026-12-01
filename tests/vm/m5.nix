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

  # A nixpkgs for agentd that also has `fake-mcp` (version 1.0), so the
  # external server is resolved, locked and realized like any package. The
  # VM evaluates the same expression, so the store path is the same.
  fakeNixpkgs = builtins.toFile "fake-nixpkgs.nix" ''
    args:
    let pkgs = import ${pkgs.path} args; in
    pkgs // {
      fake-mcp = (pkgs.writeTextFile {
        name = "fake-mcp-1.0";
        executable = true;
        destination = "/bin/fake-mcp";
        text = "#!''${pkgs.python3}/bin/python3\n" + builtins.readFile ${./fake-mcp.py};
      }) // { version = "1.0"; };
    }
  '';
  fakeMcp = (import fakeNixpkgs { system = "x86_64-linux"; config = { }; overlays = [ ]; }).fake-mcp;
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
    services.agentd.nixpkgs = fakeNixpkgs;
    # Offline VM: everything the gateway resolves must already be there.
    virtualisation.additionalPaths = [ fakeMcp pkgs.path ];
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
            "mkdir -p /home/neurox/sk/deploy-notes && cat > /home/neurox/sk/deploy-notes/SKILL.md <<'EOF'\n"
            "---\nname: deploy-notes\ndescription: How this project deploys.\n---\nUse make deploy.\n"
            "EOF\n"
            "chown -R neurox: /home/neurox/sk"
        )
        neurox("project skill add /home/neurox/sk/deploy-notes --repo /home/neurox/proj")
        listed = {s["name"]: s for s in json.loads(neurox("project skill list --json --repo /home/neurox/proj"))}
        assert listed["deploy-notes"]["layer"] == "project", listed
        assert listed["neurox-basics"]["layer"] == "system", listed
        git("git add -A && git -c user.email=t@t -c user.name=t commit -qm skill")
        neurox("wt create skilled --agent claude --repo /home/neurox/proj")
        expect("skilled", "STATE_OK_CLAUDE")
        server.succeed("grep -q 'make deploy' /var/lib/neurox/worktrees/skilled/home/.claude/skills/deploy-notes/SKILL.md")

    def pending(kind, timeout=120):
        server.wait_until_succeeds(
            f"runuser -u neurox -- neurox approve list --json | grep '\"kind\":\"{kind}\"' >/dev/null",
            timeout=timeout,
        )
        return [a for a in json.loads(neurox("approve list --json")) if a["kind"] == kind][0]

    SECRET = "fake-secret-value-4711"

    with subtest("external server: added by the human, locked, secret stored"):
        server.succeed(f"echo {SECRET} | runuser -u neurox -- neurox secret set FAKE_TOKEN")
        neurox("project init --yes /home/neurox/proj")
        neurox(
            "project mcp add fake fake-mcp@1.0 --secret FAKE_TOKEN"
            " --allow 'read_*' --allow 'count_*' --ask 'create_*' --deny 'drop_*'"
            " --repo /home/neurox/proj"
        )
        servers = {s["name"]: s for s in json.loads(neurox("project mcp list --json --repo /home/neurox/proj"))}
        assert servers["fake"]["locked"]["store_path"] == "${fakeMcp}", servers
        server.succeed("grep -q '\\[\\[mcp\\]\\]' /home/neurox/proj/project.lock")
        git("git add -A && git -c user.email=t@t -c user.name=t commit -qm mcp")

    with subtest("gateway: tools by policy; allow runs, secret reaches only the server"):
        neurox("wt create gw --agent claude --repo /home/neurox/proj")
        expect("gw", "STATE_OK_CLAUDE")
        send("gw", "call fake__read_note {}")
        expect("gw", 'RESULT:fake__read_note:{"note": "hello", "token_present": true}')
        tools_line = server.succeed("runuser -u neurox -- neurox wt logs gw --transcript | grep -a TOOLS_CLAUDE | tail -1")
        assert "fake__read_note" in tools_line and "fake__create_thing" in tools_line, tools_line
        assert "fake__drop_all" not in tools_line, tools_line
        # Not in the agent's environment or files.
        agent_pid = server.succeed("pgrep -n -f 'bin/claude'").strip()
        server.fail(f"tr '\\0' '\\n' < /proc/{agent_pid}/environ | grep -q {SECRET}")
        server.fail(f"grep -r -q {SECRET} /var/lib/neurox/worktrees/gw")
        server.fail(f"grep -q {SECRET} /var/lib/neurox/agentd.db")

    with subtest("gateway: an ask tool runs only after approval; deny never runs"):
        send("gw", 'call fake__create_thing {"title": "x"}')
        req = pending("mcp_call")
        assert "fake.create_thing" in req["summary"], req
        assert "FAKE_TOKEN" in req["permissions"], req
        log = calls("gw")
        assert any(c["tool"] == "create_thing" and c["outcome"] == "pending" for c in log), log
        server.fail("runuser -u neurox -- neurox wt logs gw --transcript | grep -a 'RESULT:fake__create_thing'")
        neurox(f"approve yes {req['id']}")
        expect("gw", 'RESULT:fake__create_thing:{"created": 1}')

        send("gw", 'call fake__create_thing {"title": "y"}')
        req = pending("mcp_call")
        neurox(f"approve no {req['id']} --note 'not now'")
        expect("gw", "ERROR:fake__create_thing")
        send("gw", "call fake__count_created {}")
        expect("gw", 'RESULT:fake__count_created:{"created": 1}')

        send("gw", "call fake__drop_all {}")
        expect("gw", "ERROR:fake__drop_all")

    with subtest("every call is logged, built-in and external"):
        log = calls("gw")
        seen = {(c["server"], c["tool"], c["outcome"]) for c in log}
        for row in [
            ("neurox", "system_state", "ok"),
            ("neurox", "snapshot_create", "ok"),
            ("fake", "read_note", "ok"),
            ("fake", "create_thing", "ok"),
            ("fake", "create_thing", "denied"),
            ("fake", "count_created", "ok"),
            ("fake", "drop_all", "denied"),
        ]:
            assert row in seen, (row, log)
        approved = [c for c in log if c["tool"] == "create_thing" and c["outcome"] == "ok"][0]
        assert approved["decision"] == "ask" and approved["approval_id"], approved
        assert all(SECRET not in json.dumps(c) for c in log), log

    with subtest("wt_create from an agent starts a child worktree"):
        send("gw", 'call wt_create {"name": "kid", "prompt": "help"}')
        expect("gw", "RESULT:wt_create:")
        names = [w["name"] for w in json.loads(neurox("wt list --json"))]
        assert "gw/kid" in names, names
  '';
}
