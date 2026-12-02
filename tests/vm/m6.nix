# M6 acceptance (docs/spec.md §15):
# - a login form is filled in and submitted from accessibility snapshots
#   only, without screenshots
# - three worktrees use browsers at the same time without mixing profiles
#   or screens
# plus `neurox screen capture|view` for humans and `app_tree` over AT-SPI.
{ pkgs, self }:

let
  fakeAgent = name: pkgs.writeScriptBin name ''
    #!${pkgs.python3}/bin/python3
    ${builtins.readFile ./fake-agent.py}
  '';
  # Packages the project's [deps] resolve to; the VM is offline.
  guiPackages = with pkgs; [ xvfb chromium dejavu_fonts dbus at-spi2-core x11vnc ];
in
pkgs.testers.runNixOSTest {
  name = "neurox-m6";

  nodes.server = { pkgs, ... }: {
    imports = [
      self.nixosModules.default
      ../../nixos/modules/vm-btrfs.nix
    ];
    neurox.agents.claude.enable = false;
    neurox.agents.codex.enable = false;
    environment.systemPackages = [ (fakeAgent "claude") pkgs.netcat ];
    services.agentd.network.allow = [ "web" ];
    services.agentd.network.default = "deny";
    services.agentd.resources.memory = "1G";
    virtualisation.additionalPaths = guiPackages ++ [ pkgs.path ];
    virtualisation.memorySize = 4096;
    virtualisation.cores = 2;
    virtualisation.diskSize = 6144;
  };

  nodes.web = { pkgs, ... }: {
    systemd.services.login-site = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig.ExecStart = "${pkgs.python3}/bin/python3 ${./login-site.py}";
    };
    networking.firewall.allowedTCPPorts = [ 80 ];
  };

  testScript = ''
    import json, shlex

    def neurox(args):
        return server.succeed(f"runuser -u neurox -- neurox {args}")

    def send(wt, text):
        neurox(f"wt send {wt} {shlex.quote(text)}")

    def transcript(wt):
        return server.succeed(f"runuser -u neurox -- neurox wt logs {wt} --transcript | cat -v")

    def expect(wt, marker, timeout=300):
        try:
            server.wait_until_succeeds(
                f"runuser -u neurox -- neurox wt logs {wt} --transcript | grep -a -- {shlex.quote(marker)} >/dev/null",
                timeout=timeout,
            )
        except Exception:
            print(f"===== transcript of {wt} (tail) =====\n{transcript(wt)[-6000:]}\n===== end =====")
            print(server.execute(f"tail -n 50 /var/lib/neurox/worktrees/{wt}/home/.neurox/display/*.log 2>&1")[1])
            raise

    def git(cmd):
        server.succeed(f"runuser -u neurox -- sh -c {shlex.quote('cd ~/proj && ' + cmd)}")

    WORKTREES = {"w1": "alice", "w2": "bob", "w3": "carol"}

    start_all()
    web.wait_for_unit("login-site.service")
    web.wait_for_open_port(80)
    server.wait_for_unit("agentd.service")
    server.wait_for_file("/run/agentd/agentd.sock")

    with subtest("project with GUI dependencies"):
        server.succeed("runuser -u neurox -- sh -c 'mkdir -p ~/proj && cd ~/proj && git init -q -b main'")
        server.succeed(
            "cat > /home/neurox/proj/project.toml <<'EOF'\n"
            "[project]\nname = \"gui\"\n\n"
            "[deps]\nxvfb = \"*\"\nchromium = \"*\"\ndejavu_fonts = \"*\"\ndbus = \"*\"\n"
            "at-spi2-core = \"*\"\nx11vnc = \"*\"\n"
            "EOF\nchown neurox: /home/neurox/proj/project.toml"
        )
        lock = json.loads(neurox("project deps lock --json --repo /home/neurox/proj"))
        assert len(lock["packages"]) == 6, lock
        git("git add -A && git -c user.email=t@t -c user.name=t commit -qm init")
        server.succeed("echo sk-ant-api03-fake | runuser -u neurox -- neurox agent login claude")

    with subtest("three worktrees log in at the same time from snapshots only"):
        for wt in WORKTREES:
            neurox(f"wt create {wt} --agent claude --repo /home/neurox/proj")
        for wt in WORKTREES:
            expect(wt, "STATE_OK_CLAUDE")
        for wt, user in WORKTREES.items():
            send(wt, f"login http://web {user}")
        for wt, user in WORKTREES.items():
            expect(wt, f"LOGIN_OK_CLAUDE_{user}", timeout=600)
        for wt in WORKTREES:
            tools = {c["tool"] for c in json.loads(neurox(f"mcp log --wt {wt} --json"))}
            assert {"browser_open", "browser_act"} <= tools, tools
            assert "screen_capture" not in tools, tools

    with subtest("browser profiles stay separate"):
        for wt in WORKTREES:
            send(wt, "whoami http://web")
        for wt, user in WORKTREES.items():
            expect(wt, f"cookie user {user}")
            for other in WORKTREES.values():
                if other != user:
                    assert f"cookie user {other}" not in transcript(wt), (wt, other)
            server.succeed(f"test -d /var/lib/neurox/worktrees/{wt}/home/.neurox/browser")

    with subtest("screens stay separate; humans can capture them"):
        digests = {}
        for wt in WORKTREES:
            out = json.loads(neurox(f"screen capture {wt} -o /tmp/{wt}.png --json"))
            assert out["width"] > 0 and out["height"] > 0, out
            server.succeed(f"head -c 8 /tmp/{wt}.png | od -c | grep -q 'P   N   G'")
            digests[wt] = server.succeed(f"sha256sum /tmp/{wt}.png").split()[0]
        assert len(set(digests.values())) == 3, digests

    with subtest("screen_capture tool returns an image"):
        send("w1", "call screen_capture {}")
        expect("w1", "RESULT:screen_capture:")

    with subtest("app_tree lists the browser over AT-SPI"):
        send("w1", "call app_tree {}")
        expect("w1", "RESULT:app_tree:")
        tree = transcript("w1").split("RESULT:app_tree:")[-1][:20000]
        assert "hromium" in tree, "no Chromium in app_tree: " + tree[:3000]

    with subtest("screen view: a VNC relay for the human on loopback"):
        server.succeed("runuser -u neurox -- sh -c 'neurox screen view w1 --json > /tmp/view.json 2>/tmp/view.err &'")
        server.wait_until_succeeds("grep -q port /tmp/view.json", timeout=120)
        port = json.loads(server.succeed("cat /tmp/view.json"))["port"]
        server.wait_until_succeeds(f"timeout 5 nc 127.0.0.1 {port} </dev/null | head -c 12 | grep -q '^RFB '", timeout=60)
        # Anchored, so the pattern does not match this shell command itself.
        server.succeed("pkill -f '^neurox screen view'")
        # The relay closes with the CLI.
        server.wait_until_fails(f"timeout 5 nc -z 127.0.0.1 {port}", timeout=60)
  '';
}
