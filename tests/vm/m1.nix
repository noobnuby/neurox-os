# M1 acceptance (docs/spec.md §15):
# - two worktrees serve on port 3000 at the same time
# - curl to a domain outside the allow list fails (and nothing bypasses the proxy)
# - writing outside the worktree fails
# - restarting agentd keeps agent processes alive and listed
# - work continues after the SSH session ends
# plus login, stop/resume, exit status, child worktrees, rm and reboot.
{ pkgs, self }:

let
  keys = import "${pkgs.path}/nixos/tests/ssh-keys.nix" pkgs;
in
pkgs.testers.runNixOSTest {
  name = "neurox-m1";

  nodes.server = { pkgs, ... }: {
    imports = [
      self.nixosModules.default
      ../../nixos/modules/vm-btrfs.nix
    ];
    neurox.sshKeys = [ keys.snakeOilPublicKey ];
    neurox.agents.claude.enable = false;
    neurox.agents.codex.enable = false;
    services.agentd.network.allow = [ "web" ];
    # M1 semantics: a fixed allow list, everything else refused (no ask flow).
    services.agentd.network.default = "deny";
    services.agentd.resources.memory = "512M";
    environment.systemPackages = [ pkgs.python3 pkgs.curl pkgs.sqlite ];
    virtualisation.memorySize = 2048;
    virtualisation.diskSize = 4096;
  };

  nodes.web = { ... }: {
    services.nginx = {
      enable = true;
      virtualHosts.web = {
        default = true;
        locations."/".return = "200 'hello-neurox'";
      };
    };
    networking.firewall.allowedTCPPorts = [ 80 ];
  };

  nodes.client = { pkgs, ... }: {
    environment.systemPackages = [ pkgs.openssh ];
  };

  testScript = ''
    import json, shlex

    def neurox(args, user="neurox"):
        return server.succeed(f"runuser -u {user} -- neurox {args}")

    def wts():
        return {w["name"]: w for w in json.loads(neurox("wt list --json"))}

    def status(name):
        return wts()[name]["status"]

    def send(wt, cmd):
        neurox(f"wt send {wt} {shlex.quote(cmd)}")

    def expect(wt, marker, timeout=120):
        # Markers are computed by the shell ($((..))), so the echoed command
        # line never matches; only real output does.
        try:
            server.wait_until_succeeds(
                f"runuser -u neurox -- neurox wt logs {wt} --transcript | grep -- {shlex.quote(marker)} >/dev/null",
                timeout=timeout,
            )
        except Exception:
            out = server.execute(f"runuser -u neurox -- neurox wt logs {wt} --transcript | tail -c 4000 | cat -v")[1]
            print(f"===== transcript of {wt} (tail) =====\n{out}\n===== end =====")
            raise

    def run_in(wt, cmd, marker, timeout=120):
        send(wt, cmd)
        expect(wt, marker, timeout)

    def exit_code(cmd):
        # The driver runs commands with errexit, so read the status directly.
        return server.execute(f"{cmd} >/dev/null 2>&1")[0]

    start_all()
    server.wait_for_unit("agentd.service")
    server.wait_for_file("/run/agentd/agentd.sock")
    web.wait_for_unit("nginx.service")

    with subtest("kernel features"):
        server.succeed("test \"$(findmnt -n -o FSTYPE /)\" = btrfs")
        server.succeed("grep -q landlock /sys/kernel/security/lsm")

    with subtest("repository"):
        server.succeed(
            "runuser -u neurox -- sh -c 'mkdir -p ~/proj && cd ~/proj && git init -q -b main"
            " && echo hi > README && git add README"
            " && git -c user.email=t@t -c user.name=t commit -qm init'"
        )

    with subtest("agent login: only agentd holds the credential"):
        server.succeed("echo sk-ant-api03-neurox-test-secret | runuser -u neurox -- neurox agent login claude")
        agents = {a["name"]: a for a in json.loads(neurox("agent list --json"))}
        assert agents["claude"]["logged_in"], agents
        # Encrypted since M3 (ADR 0007): agents/<agent>.enc, root-only.
        server.succeed("test \"$(stat -c '%a %U' /var/lib/neurox/secrets/agents/claude.enc)\" = '600 root'")
        server.fail("grep -r neurox-test-secret /var/lib/neurox/secrets")
        server.fail("runuser -u neurox -- cat /var/lib/neurox/secrets/agents/claude.enc")
        server.fail("journalctl -u agentd | grep neurox-test-secret >/dev/null")
        neurox("agent logout claude")

    with subtest("create over SSH; work continues after the session ends"):
        server.wait_for_unit("sshd.service")
        client.succeed("install -Dm600 ${keys.snakeOilPrivateKey} ~/.ssh/id_snakeoil")
        client.wait_until_succeeds(
            "ssh -i ~/.ssh/id_snakeoil -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null "
            "neurox@server 'cd proj && neurox wt create a --agent shell && neurox wt create b --agent shell'",
            timeout=180,
        )
        w = wts()
        assert w["a"]["status"] == "running" and w["b"]["status"] == "running", w
        assert w["a"]["branch"] == "neurox/a", w["a"]
        server.succeed("runuser -u neurox -- git -C /home/neurox/proj rev-parse --verify neurox/a")
        server.succeed("systemctl is-active neurox-wt-a.scope")
        run_in("a", "echo READY_$((1+1))", "READY_2")

    with subtest("user namespace: root inside, the unprivileged user outside"):
        run_in("a", "echo UID_$(id -u)_x", "UID_0_x")

    with subtest("two worktrees serve on port 3000 at the same time"):
        for wt in ["a", "b"]:
            send(wt, "python3 -m http.server 3000 --bind 127.0.0.1 >/tmp/srv.log 2>&1 &")
        # Python starts slowly without KVM; poll instead of sleeping.
        for wt in ["a", "b"]:
            run_in(
                wt,
                "for i in $(seq 90); do c=$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:3000/);"
                " [ \"$c\" = 200 ] && break; sleep 1; done;"
                f" echo HTTP_''${{c}}_{wt}_$((6*7)); tail -n 3 /tmp/srv.log",
                f"HTTP_200_{wt}_42",
            )
        assert int(server.succeed("pgrep -c -u neurox -f 'http.server 3000'").strip()) == 2
        server.fail("pgrep -u root -f 'http.server 3000'")
        server.fail("curl -s -m 3 http://127.0.0.1:3000/")

    with subtest("network: allow list only, through the proxy only"):
        run_in("a", "curl -fsS http://web/ | grep hello-neurox >/dev/null && echo NET_OK_$((2+3))", "NET_OK_5")
        run_in("a", "curl -fsS -m 10 https://blocked.example/ >/dev/null 2>&1 || echo NET_DENIED_$((3+4))", "NET_DENIED_7")
        run_in("a", "curl -fsS -m 5 --noproxy '*' http://web/ >/dev/null 2>&1 || echo NO_DIRECT_$((4+4))", "NO_DIRECT_8")
        run_in("a", "getent ahosts example.com >/dev/null 2>&1 || echo NO_DNS_$((5+4))", "NO_DNS_9")
        server.succeed(
            "test \"$(sqlite3 /var/lib/neurox/agentd.db "
            "\"select count(*) from net_log where worktree='a' and host='blocked.example' and allowed=0\")\" -ge 1"
        )
        server.succeed(
            "test \"$(sqlite3 /var/lib/neurox/agentd.db "
            "\"select count(*) from net_log where worktree='a' and host='web' and allowed=1\")\" -ge 1"
        )

    with subtest("writes outside the worktree fail"):
        run_in("a", "touch /home/neurox/escape 2>/dev/null || echo FS_HOME_$((5+5))", "FS_HOME_10")
        run_in("a", "touch /etc/escape 2>/dev/null || echo FS_ETC_$((5+6))", "FS_ETC_11")
        run_in("a", "touch /home/neurox/proj/.git/hooks/pre-commit 2>/dev/null || echo FS_HOOK_$((6+6))", "FS_HOOK_12")
        run_in("a", "ls /var/lib/neurox/worktrees/b >/dev/null 2>&1 || echo FS_OTHER_$((6+7))", "FS_OTHER_13")
        run_in("a", "ls /run/agentd >/dev/null 2>&1 || echo NO_AGENTD_$((7+6))", "NO_AGENTD_13")
        run_in(
            "a",
            "touch inside && git add inside && git -c user.email=a@a -c user.name=a commit -qm inside && echo FS_IN_$((7+7))",
            "FS_IN_14",
        )
        server.fail("test -e /home/neurox/escape")
        server.fail("test -e /etc/escape")
        server.fail("test -e /home/neurox/proj/.git/hooks/pre-commit")
        server.succeed("runuser -u neurox -- git -C /home/neurox/proj log --format=%s neurox/a | grep -x inside >/dev/null")

    with subtest("seccomp blocks mount"):
        run_in("a", "unshare -rm mount -t tmpfs none /mnt 2>/dev/null || echo NO_MOUNT_$((8+8))", "NO_MOUNT_16")

    with subtest("restarting agentd keeps agents alive and listed"):
        cg = server.succeed("systemctl show -P ControlGroup neurox-wt-a.scope").strip()
        before = server.succeed(f"sort /sys/fs/cgroup{cg}/cgroup.procs")
        server.systemctl("restart agentd.service")
        server.wait_for_unit("agentd.service")
        server.wait_until_succeeds("runuser -u neurox -- neurox wt list >/dev/null")
        after = server.succeed(f"sort /sys/fs/cgroup{cg}/cgroup.procs")
        assert before == after, (before, after)
        assert status("a") == "running" and status("b") == "running", wts()
        run_in("a", "echo AFTER_RESTART_$((9+9))", "AFTER_RESTART_18")
        run_in("a", "curl -fsS http://web/ >/dev/null && echo PROXY_BACK_$((10+9))", "PROXY_BACK_19")
        server.succeed("journalctl -u agentd | grep reattached >/dev/null")

    with subtest("stop and resume"):
        neurox("wt stop b")
        assert status("b") == "paused"
        server.fail("systemctl is-active neurox-wt-b.scope")
        neurox("wt resume b")
        assert status("b") == "running"
        run_in("b", "echo RESUMED_$((10+10))", "RESUMED_20")

    with subtest("agent exit is recorded"):
        send("b", "exit 3")
        server.wait_until_succeeds(
            "runuser -u neurox -- neurox wt list --json | grep '\"name\":\"b\"[^}]*\"status\":\"failed\"' >/dev/null",
            timeout=60,
        )
        assert wts()["b"]["exit_code"] == 3, wts()["b"]

    with subtest("child worktrees, default agent and conflict warnings"):
        neurox("config set agent.default shell")
        neurox("wt create a/tests --repo /home/neurox/proj")
        w = wts()
        assert w["a/tests"]["branch"] == "neurox/a_tests", w["a/tests"]
        assert w["a/tests"]["agent"] == "shell"
        run_in("a", "echo x >> README && echo EDIT_A_$((11+11))", "EDIT_A_22")
        run_in("a/tests", "echo y >> README && echo EDIT_T_$((11+12))", "EDIT_T_23")
        w = wts()
        assert any(c["path"] == "README" for c in w["a"]["conflicts"]), w["a"]
        assert "⚠ README" in neurox("wt list")

    with subtest("errors and exit codes"):
        assert exit_code("runuser -u neurox -- sh -c 'cd ~/proj && neurox wt create a --agent shell'") == 1
        assert exit_code("runuser -u neurox -- neurox wt create Bad_Name") == 2
        assert exit_code("runuser -u neurox -- neurox wt rm a --yes") == 1  # child exists
        assert exit_code("runuser -u nobody -- neurox wt list") == 5

    with subtest("rm keeps a snapshot and the branch"):
        neurox("wt rm a/tests --yes")
        neurox("wt rm b --yes")
        w = wts()
        assert "b" not in w and "a/tests" not in w, w
        server.succeed("ls /var/lib/neurox/snapshots/b | grep removed- >/dev/null")
        server.succeed("runuser -u neurox -- git -C /home/neurox/proj rev-parse --verify neurox/b")
        server.fail("test -e /var/lib/neurox/worktrees/b")

    with subtest("reboot pauses running worktrees; resume continues"):
        server.shutdown()
        server.start()
        server.wait_for_unit("agentd.service")
        server.wait_until_succeeds("runuser -u neurox -- neurox wt list >/dev/null", timeout=120)
        assert status("a") == "paused", wts()
        neurox("wt resume a")
        run_in("a", "echo REBOOT_OK_$((12+12))", "REBOOT_OK_24")
  '';
}
