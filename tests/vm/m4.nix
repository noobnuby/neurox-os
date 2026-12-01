# M4 acceptance (docs/spec.md §15):
# - two worktrees using different Python versions (3.11, 3.13) work at once
# - the same project.lock on another server gives an environment with the
#   same hash
# plus project init and deps add/rm.
{ pkgs, self }:

let
  # Both servers have these in their store, so no network is needed: the
  # lock names them by store path (their hash), exactly as on a real server
  # that would fetch them from the binary cache.
  pythons = [ pkgs.python311 pkgs.python313 ];

  common = { pkgs, ... }: {
    imports = [
      self.nixosModules.default
      ../../nixos/modules/vm-btrfs.nix
    ];
    neurox.agents.claude.enable = false;
    neurox.agents.codex.enable = false;
    services.agentd.network.default = "deny";
    environment.systemPackages = [ pkgs.git ];
    virtualisation.additionalPaths = pythons;
    virtualisation.diskSize = 6144;
  };
in
pkgs.testers.runNixOSTest {
  name = "neurox-m4";

  nodes.server = { ... }: {
    imports = [ common ];
    # `deps lock` evaluates nixpkgs; it has to be in the store offline.
    virtualisation.additionalPaths = [ pkgs.path ];
    virtualisation.memorySize = 3072;
  };

  nodes.other = { ... }: {
    imports = [ common ];
    virtualisation.memorySize = 1536;
  };

  testScript = ''
    import json, shlex

    PY311 = "${pkgs.python311}"
    PY313 = "${pkgs.python313}"

    def neurox(machine, args):
        return machine.succeed(f"runuser -u neurox -- neurox {args}")

    def make_repo(machine, path, deps):
        toml = "[project]\nname = \"demo\"\n\n# pinned by the test\n[deps]\n" + "".join(
            f"{k} = \"{v}\"\n" for k, v in deps.items()
        )
        machine.succeed(f"runuser -u neurox -- mkdir -p {path}")
        machine.succeed(f"runuser -u neurox -- sh -c {shlex.quote(f'cat > {path}/project.toml')} <<'EOF'\n{toml}EOF")
        machine.succeed(
            f"runuser -u neurox -- sh -c 'cd {path} && git init -q -b main && git add . "
            f"&& git -c user.email=t@t -c user.name=t commit -qm init'"
        )

    def commit(machine, path, msg):
        machine.succeed(
            f"runuser -u neurox -- sh -c 'cd {path} && git add -A && git -c user.email=t@t -c user.name=t commit -qm {shlex.quote(msg)}'"
        )

    def send(machine, wt, cmd):
        neurox(machine, f"wt send {wt} {shlex.quote(cmd)}")

    def expect(machine, wt, marker, timeout=180):
        try:
            machine.wait_until_succeeds(
                f"runuser -u neurox -- neurox wt logs {wt} --transcript | grep -- {shlex.quote(marker)} >/dev/null",
                timeout=timeout,
            )
        except Exception:
            out = machine.execute(f"runuser -u neurox -- neurox wt logs {wt} --transcript | tail -c 3000 | cat -v")[1]
            print(f"===== transcript of {wt} (tail) =====\n{out}\n===== end =====")
            diag = machine.execute(
                "ls -la /var/lib/neurox/profiles/ /var/lib/neurox/profiles/*/bin 2>&1 | head -40; "
                "head -12 /var/lib/neurox/worktrees/" + wt + "/home/.bashrc 2>&1; "
                "for p in $(pgrep -x bash); do echo pid $p; tr '\\0' '\\n' < /proc/$p/environ | grep -E '^(PATH|HOME)='; done"
            )[1]
            print(f"===== host diagnostics for {wt} =====\n{diag}\n===== end =====")
            raise

    start_all()
    for m in [server, other]:
        m.wait_for_unit("agentd.service")
        m.wait_for_file("/run/agentd/agentd.sock")
        neurox(m, "config set agent.default shell")

    with subtest("project init drafts a manifest and saves only when asked"):
        server.succeed("runuser -u neurox -- sh -c 'mkdir -p ~/rusty && cd ~/rusty && git init -q && printf \"[package]\\nname = \\\"x\\\"\\n\" > Cargo.toml'")
        draft = json.loads(neurox(server, "project init --json /home/neurox/rusty"))
        assert "rust" in draft["content"] and "cargo test" in draft["content"], draft
        assert not draft["written"]
        server.fail("test -e /home/neurox/rusty/project.toml")
        neurox(server, "project init --yes /home/neurox/rusty")
        server.succeed("test -e /home/neurox/rusty/project.toml")

    with subtest("deps add/rm keep the rest of the file"):
        make_repo(server, "/home/neurox/p311", {"python": "3.11"})
        neurox(server, "project deps add jq --repo /home/neurox/p311")
        text = server.succeed("cat /home/neurox/p311/project.toml")
        assert "# pinned by the test" in text and 'jq = "*"' in text, text
        neurox(server, "project deps rm jq --repo /home/neurox/p311")
        assert "jq" not in server.succeed("cat /home/neurox/p311/project.toml")

    with subtest("lock pins exact versions by store path"):
        lock = json.loads(neurox(server, "project deps lock --json --repo /home/neurox/p311"))
        assert lock["packages"][0]["store_path"] == PY311, lock
        assert lock["packages"][0]["version"].startswith("3.11"), lock
        commit(server, "/home/neurox/p311", "lock")
        make_repo(server, "/home/neurox/p313", {"python": "3.13"})
        lock313 = json.loads(neurox(server, "project deps lock --json --repo /home/neurox/p313"))
        assert lock313["packages"][0]["store_path"] == PY313, lock313
        commit(server, "/home/neurox/p313", "lock")
        hash311 = lock["profile_hash"]

    with subtest("two worktrees use Python 3.11 and 3.13 at the same time"):
        neurox(server, "wt create a --repo /home/neurox/p311")
        neurox(server, "wt create b --repo /home/neurox/p313")
        send(server, "a", "python3 -c 'import sys; print(\"PYV_%d_%d\" % sys.version_info[:2])'")
        send(server, "b", "python3 -c 'import sys; print(\"PYV_%d_%d\" % sys.version_info[:2])'")
        # Shown in the transcript dump if the check below fails.
        send(server, "a", "echo \"DIAG PATH=$PATH\"; ls /run/neurox/profile/bin 2>&1 | head -5")
        expect(server, "a", "PYV_3_11")
        expect(server, "b", "PYV_3_13")
        wts = {w["name"]: w for w in json.loads(neurox(server, "wt list --json"))}
        assert wts["a"]["status"] == "running" and wts["b"]["status"] == "running", wts
        server.succeed(f"test -d /var/lib/neurox/profiles/{hash311}")

    with subtest("the same lock on another server gives the same environment hash"):
        lock_text = server.succeed("cat /home/neurox/p311/project.lock")
        make_repo(other, "/home/neurox/p311", {"python": "3.11"})
        other.succeed(f"runuser -u neurox -- sh -c 'cat > /home/neurox/p311/project.lock' <<'EOF'\n{lock_text}EOF")
        commit(other, "/home/neurox/p311", "lock from server")
        neurox(other, "wt create a --repo /home/neurox/p311")
        send(other, "a", "python3 -c 'import sys; print(\"PYV_%d_%d\" % sys.version_info[:2])'")
        expect(other, "a", "PYV_3_11")
        other.succeed(f"test -d /var/lib/neurox/profiles/{hash311}")
        same = other.succeed(f"readlink -f /var/lib/neurox/profiles/{hash311}/bin/python3")
        assert same.startswith(PY311), same
  '';
}
