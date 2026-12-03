# M7 operations (docs/spec.md §14, ADR 0012 "Disk and backups", "GPU queue"):
# - sys gc removes expired snapshots (never the newest) and leftovers of
#   removed worktrees, and --dry-run only lists;
# - sys backup writes the expected files and a MANIFEST, never master.key;
# - the GPU queue with one (fake) GPU: the second GPU worktree waits as
#   `queued` and starts when the first one stops.
{ pkgs, self }:

pkgs.testers.runNixOSTest {
  name = "neurox-m7-ops";

  nodes.server = { pkgs, ... }: {
    imports = [
      self.nixosModules.default
      ../../nixos/modules/vm-btrfs.nix
    ];
    neurox.agents.claude.enable = false;
    neurox.agents.codex.enable = false;
    services.agentd.network.default = "deny";
    services.agentd.gpu.fakeDevices = 1;
    environment.systemPackages = [ pkgs.git pkgs.btrfs-progs ];
    virtualisation.diskSize = 4096;
    virtualisation.memorySize = 2048;
  };

  testScript = ''
    import json, shlex

    def neurox(args):
        return server.succeed(f"runuser -u neurox -- neurox {args}")

    def neurox_json(args):
        return json.loads(neurox(f"{args} --json"))

    def statuses():
        return {w["name"]: w["status"] for w in neurox_json("wt list")}

    def make_repo(path, manifest):
        server.succeed(f"runuser -u neurox -- mkdir -p {path}")
        if manifest:
            server.succeed(f"runuser -u neurox -- sh -c {shlex.quote(f'cat > {path}/project.toml')} <<'EOF'\n{manifest}EOF")
        else:
            server.succeed(f"runuser -u neurox -- sh -c 'echo hi > {path}/README'")
        server.succeed(
            f"runuser -u neurox -- sh -c 'cd {path} && git init -q -b main && git add . "
            f"&& git -c user.email=t@t -c user.name=t commit -qm init'"
        )

    def expect(wt, marker, timeout=120):
        server.wait_until_succeeds(
            f"runuser -u neurox -- neurox wt logs {wt} --transcript | grep -- {shlex.quote(marker)} >/dev/null",
            timeout=timeout,
        )

    start_all()
    server.wait_for_unit("agentd.service")
    server.wait_for_file("/run/agentd/agentd.sock")
    neurox("config set agent.default shell")
    make_repo("/home/neurox/gpu", "[project]\nname = \"gpu\"\n\n[resources]\ngpu = true\n")
    make_repo("/home/neurox/plain", "[project]\nname = \"plain\"\n")

    with subtest("GPU queue: the second GPU worktree waits for the only GPU"):
        first = neurox_json("wt create g1 --repo /home/neurox/gpu")
        assert first["status"] == "running", first
        second = neurox_json("wt create g2 --repo /home/neurox/gpu")
        assert second["status"] == "queued", second
        assert statuses()["g2"] == "queued"
        server.succeed("runuser -u neurox -- neurox wt list | grep -w queued >/dev/null")
        gpus = neurox_json("sys status")["gpus"]
        assert [(g["name"], g["index"], g["worktree"]) for g in gpus] == [("fake0", 0, "g1")], gpus
        neurox("wt send g1 'echo CUDA=$CUDA_VISIBLE_DEVICES'")
        expect("g1", "CUDA=0")
        # Sending to a queued worktree is refused: no agent runs yet.
        server.fail("runuser -u neurox -- neurox wt send g2 'echo nope'")

    with subtest("GPU queue: stopping the first starts the second"):
        neurox("wt stop g1")
        server.wait_until_succeeds(
            "runuser -u neurox -- neurox wt list --json | grep -q '\"name\":\"g2\"[^}]*\"status\":\"running\"'",
            timeout=60,
        )
        gpus = neurox_json("sys status")["gpus"]
        assert gpus[0]["worktree"] == "g2", gpus
        neurox("wt send g2 'echo CUDA=$CUDA_VISIBLE_DEVICES'")
        expect("g2", "CUDA=0")
        # Resuming g1 now queues it behind nobody but the busy GPU.
        assert neurox_json("wt resume g1")["status"] == "queued"
        # Stopping a queued worktree takes it out of the queue.
        assert neurox_json("wt stop g1")["status"] == "paused"
        neurox("wt rm g2 --yes")
        server.sleep(3)
        assert statuses()["g1"] == "paused", statuses()
        neurox("wt rm g1 --yes")

    with subtest("sys gc: expired snapshots and removed worktrees, newest kept"):
        neurox("wt create s1 --repo /home/neurox/plain")
        neurox("snap create s1 --reason one")
        neurox("snap create s1 --reason two")
        snaps = neurox_json("snap list s1")
        assert len(snaps) >= 2, snaps
        newest = snaps[0]["id"]
        older = [s["id"] for s in snaps[1:]]
        # A removed worktree leaves its removed-<ts> snapshot behind ...
        neurox("wt create gone --repo /home/neurox/plain")
        neurox("wt rm gone --yes")
        server.succeed("ls /var/lib/neurox/snapshots/gone | grep -q '^removed-'")
        # ... and a crashed removal leaves directories without a record.
        server.succeed("mkdir -p /var/lib/neurox/worktrees/ghost/src /var/lib/neurox/state/ghost")
        # A directory agentd does not own a name for is never touched.
        server.succeed("mkdir -p /var/lib/neurox/worktrees/Not_Ours")

        # 0 days: every snapshot is past retention, except the newest.
        neurox("config set snap.retention_days 0")
        plan = neurox_json("sys gc --dry-run")
        assert plan["dry_run"], plan
        for snap in older:
            assert f"s1/{snap}" in plan["snapshots"], (snap, plan)
        assert f"s1/{newest}" not in plan["snapshots"], plan
        assert any(s.startswith("gone/removed-") for s in plan["snapshots"]), plan
        for path in ["/var/lib/neurox/worktrees/ghost", "/var/lib/neurox/state/ghost", "/var/lib/neurox/snapshots/gone"]:
            assert path in plan["worktrees"], (path, plan)
        assert not any("Not_Ours" in p for p in plan["worktrees"]), plan
        # A dry run removes nothing.
        server.succeed("test -d /var/lib/neurox/worktrees/ghost -a -d /var/lib/neurox/snapshots/gone")
        server.succeed(f"test -d /var/lib/neurox/snapshots/s1/{older[0]}")

        report = neurox_json("sys gc")
        assert not report["dry_run"] and report["store_bytes_freed"] >= 0, report
        left = [s["id"] for s in neurox_json("snap list s1")]
        assert left == [newest], left
        server.succeed(f"test -d /var/lib/neurox/snapshots/s1/{newest}")
        for snap in older:
            server.fail(f"test -e /var/lib/neurox/snapshots/s1/{snap}")
        for path in ["/var/lib/neurox/worktrees/ghost", "/var/lib/neurox/state/ghost", "/var/lib/neurox/snapshots/gone"]:
            server.fail(f"test -e {path}")
        server.succeed("test -d /var/lib/neurox/worktrees/Not_Ours")
        # The live worktree is untouched.
        server.succeed("test -d /var/lib/neurox/worktrees/s1/src")
        assert statuses()["s1"] == "running"

    with subtest("sys backup: files, MANIFEST and no master key"):
        server.succeed("echo backup-test-value | runuser -u neurox -- neurox secret set BACKUP_TEST")
        report = neurox_json("sys backup --to /home/neurox/bk --snapshots --include-secrets")
        root = report["path"]
        assert root.startswith("/home/neurox/bk/neurox-backup-") and root.endswith("Z"), report
        files = set(report["files"])
        for f in ["MANIFEST.json", "agentd.db", "config/agentd.toml", "secrets/named/BACKUP_TEST.enc"]:
            assert f in files, (f, files)
        assert any(f.startswith("projects/") and f.endswith("/project.toml") for f in files), files
        assert f"snapshots/s1/{newest}.btrfs" in files, files
        server.succeed(f"test \"$(stat -c '%a %U' {root})\" = '700 neurox'")
        server.succeed(f"test -z \"$(find {root} ! -user neurox)\"")
        # The master key is never written, under any name.
        server.succeed(f"test -z \"$(find {root} -name 'master.key*')\"")
        server.succeed("test -s /var/lib/neurox/secrets/master.key")
        copies = server.succeed(
            f"find {root} -type f -exec cmp -s /var/lib/neurox/secrets/master.key '{{}}' ';' -print"
        ).strip()
        assert copies == "", copies
        # Secrets are only there encrypted.
        server.fail(f"grep -rqF backup-test-value {root}")
        manifest = json.loads(server.succeed(f"cat {root}/MANIFEST.json"))
        assert {e["path"] for e in manifest["files"]} == files - {"MANIFEST.json"}, manifest
        for e in manifest["files"]:
            digest = server.succeed(f"sha256sum {root}/{shlex.quote(e['path'])}").split()[0]
            assert digest == e["sha256"], e
        assert manifest["projects"] and manifest["projects"][0]["repo"] == "/home/neurox/plain", manifest
        # The snapshot stream is a valid btrfs send stream.
        server.succeed(f"btrfs receive --dump -f {root}/snapshots/s1/{newest}.btrfs >/dev/null")
        neurox("wt rm s1 --yes")
  '';
}
