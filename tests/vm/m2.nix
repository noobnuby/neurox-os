# M2 acceptance (docs/spec.md §15):
# - a build killed by OOM at the memory limit: the agent's context contains the OOM event
# - after rollback, files and build outputs equal the snapshot
# - over budget: the worktree stops as budget_exceeded
# plus verify-based `done`, the retry limit, review diff/comment and sys status/events/usage.
{ pkgs, self }:

let
  # Stand-in for Claude Code: the claude adapter starts it, it writes no
  # usage itself; the test writes a usage record the way Claude Code does.
  fakeClaude = pkgs.writeShellScriptBin "claude" ''
    exec bash -i
  '';
  usageRecord = builtins.toJSON {
    type = "assistant";
    timestamp = "2026-11-30T00:00:00Z";
    message = {
      id = "msg_test_1";
      model = "claude-opus-5-5";
      usage = {
        input_tokens = 0;
        output_tokens = 100000; # 0.1 MTok x $20 = $2.00
        cache_creation_input_tokens = 0;
        cache_read_input_tokens = 0;
      };
    };
  };
in
pkgs.testers.runNixOSTest {
  name = "neurox-m2";

  nodes.server = { pkgs, ... }: {
    imports = [
      self.nixosModules.default
      ../../nixos/modules/vm-btrfs.nix
    ];
    neurox.agents.claude.enable = false;
    neurox.agents.codex.enable = false;
    services.agentd.resources.memory = "256M";
    environment.systemPackages = [ pkgs.python3 pkgs.curl pkgs.sqlite fakeClaude ];
    virtualisation.memorySize = 2048;
    virtualisation.diskSize = 6144;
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

    def expect(wt, marker, timeout=180):
        try:
            server.wait_until_succeeds(
                f"runuser -u neurox -- neurox wt logs {wt} --transcript | grep -- {shlex.quote(marker)} >/dev/null",
                timeout=timeout,
            )
        except Exception:
            out = server.execute(f"runuser -u neurox -- neurox wt logs {wt} --transcript | tail -c 4000 | cat -v")[1]
            print(f"===== transcript of {wt} (tail) =====\n{out}\n===== end =====")
            raise

    def run_in(wt, cmd, marker, timeout=180):
        send(wt, cmd)
        expect(wt, marker, timeout)

    def wait_status(name, wanted, timeout=180):
        server.wait_until_succeeds(
            f"runuser -u neurox -- neurox wt list --json | python3 -c "
            f"'import json,sys; s={{w[\"name\"]: w[\"status\"] for w in json.load(sys.stdin)}}; sys.exit(0 if s.get(\"{name}\") == \"{wanted}\" else 1)'",
            timeout=timeout,
        )

    def git(args):
        return server.succeed(f"runuser -u neurox -- git -C /var/lib/neurox/worktrees/a/src {args}").strip()

    SRC = "/var/lib/neurox/worktrees/a/src"

    start_all()
    server.wait_for_unit("agentd.service")
    server.wait_for_file("/run/agentd/agentd.sock")

    with subtest("repository with [verify]"):
        server.succeed(
            "runuser -u neurox -- sh -c 'mkdir -p ~/proj && cd ~/proj && git init -q -b main"
            " && printf \"[project]\\nname = \\\"proj\\\"\\n\\n[verify]\\ntest = \\\"test -f ok\\\"\\n\" > project.toml"
            " && echo hi > README && git add . "
            " && git -c user.email=t@t -c user.name=t commit -qm init'"
        )
        neurox("config set agent.default shell")
        neurox("wt create a --repo /home/neurox/proj")
        run_in("a", "echo READY_$((1+1))", "READY_2")

    with subtest("sys status reports resources"):
        st = json.loads(neurox("sys status --json"))
        assert st["memory_total_bytes"] > 0, st
        assert any(d["mount"] == "/" for d in st["disks"]), st

    with subtest("OOM kill at the memory limit reaches the agent's context"):
        # The command fails with 137; the shell hook asks agentd for context.
        run_in("a", "python3 -c 'x = bytearray(1024 * 1024 * 1024)'", "OOM kill")
        events = json.loads(neurox("sys events --json --worktree a"))
        assert any(e["kind"] == "oom_kill" for e in events), events
        server.succeed("runuser -u neurox -- neurox wt logs a --transcript | grep 'OOM kill: python3' >/dev/null")
        assert status("a") == "running", wts()["a"]

    with subtest("rollback restores files, build outputs, HEAD and index"):
        run_in(
            "a",
            "mkdir -p build && head -c 200000 /dev/urandom > build/out.bin && echo v1 > file.txt"
            " && git add file.txt && git -c user.email=a@a -c user.name=a commit -qm v1"
            " && echo staged > staged.txt && git add staged.txt && echo SNAP_READY_$((2+3))",
            "SNAP_READY_5",
        )
        sums = server.succeed(f"cd {SRC} && sha256sum build/out.bin file.txt staged.txt")
        head = git("rev-parse HEAD")
        snap = json.loads(neurox("snap create a --reason acceptance --json"))
        assert snap["head"] == head, (snap, head)
        listed = json.loads(neurox("snap list a --json"))
        assert any(s["id"] == snap["id"] for s in listed), listed

        run_in(
            "a",
            "rm -rf build && echo v2 > file.txt && git -c user.email=a@a -c user.name=a commit -qam v2"
            " && git rm -q --cached staged.txt && echo CHANGED_$((3+4))",
            "CHANGED_7",
        )
        assert git("rev-parse HEAD") != head
        neurox(f"snap rollback a {snap['id']} --yes")
        assert server.succeed(f"cd {SRC} && sha256sum build/out.bin file.txt staged.txt") == sums
        assert git("rev-parse HEAD") == head
        assert "staged.txt" in git("diff --cached --name-only")
        server.succeed(f"test \"$(cat {SRC}/file.txt)\" = v1")
        # The agent keeps working in the restored tree.
        run_in("a", "cat file.txt && echo AFTER_ROLLBACK_$((4+4))", "AFTER_ROLLBACK_8")

    with subtest("review diff and comment"):
        diff = json.loads(neurox("review diff a --json"))
        assert "file.txt" in diff["diff"], diff["changes"]
        assert "file.txt" in diff["changes"]["files"]
        neurox("review comment a file.txt:1 please explain this line")
        expect("a", "Review comment on file.txt:1")

    with subtest("over budget: the worktree stops as budget_exceeded"):
        server.succeed("echo sk-ant-api03-test | runuser -u neurox -- neurox agent login claude")
        neurox("wt create cl --agent claude --budget 1usd --repo /home/neurox/proj")
        home = "/var/lib/neurox/worktrees/cl/home"
        server.succeed(f"install -d -o neurox -g users {home}/.claude/projects/p")
        server.succeed(f"echo {shlex.quote('${usageRecord}')} > {home}/.claude/projects/p/session.jsonl")
        server.succeed(f"chown neurox {home}/.claude/projects/p/session.jsonl")
        usage = json.loads(neurox("sys usage --json"))
        row = next(r for r in usage["rows"] if r["worktree"] == "cl")
        assert row["known"] and abs(row["usage"]["cost_usd"] - 2.0) < 1e-6, row
        wait_status("cl", "budget_exceeded", timeout=180)
        server.fail("systemctl is-active neurox-wt-cl.scope")
        # Leaving budget_exceeded needs a higher budget.
        assert server.execute("runuser -u neurox -- neurox wt resume cl >/dev/null 2>&1")[0] != 0
        neurox("wt resume cl --budget 5usd")
        assert status("cl") == "running"

    with subtest("done only when verify passes"):
        neurox("wt create good --repo /home/neurox/proj")
        send("good", "touch ok && exit 0")
        wait_status("good", "done")
        neurox("wt create bad --repo /home/neurox/proj")
        send("bad", "exit 0")
        wait_status("bad", "failed")
        assert "verification failed" in (wts()["bad"]["error"] or ""), wts()["bad"]

    with subtest("the same failure 5 times stops the worktree"):
        neurox("wt create r --repo /home/neurox/proj")
        run_in("r", "echo R_READY_$((5+5))", "R_READY_10")
        for _ in range(5):
            send("r", "ls /does-not-exist")
        wait_status("r", "failed", timeout=120)
        events = json.loads(neurox("sys events --json --worktree r"))
        assert any(e["kind"] == "retry_limit" for e in events), events

    with subtest("automatic checkpoints"):
        neurox("wt stop a")
        neurox("wt resume a")
        snaps = json.loads(neurox("snap list a --json"))
        assert any(s["auto"] for s in snaps), snaps
  '';
}
