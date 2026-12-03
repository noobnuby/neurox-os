# M7 acceptance (docs/spec.md §15): "neurox.toml만으로 새 VM이 설정 완료 상태로
# 올라옴". A generic system (no user keys, no host name baked in) boots with a
# cloud-init NoCloud volume labelled CIDATA whose user-data is a neurox.toml;
# first boot applies it (ADR 0012) and the user logs in with the key from it.
# A neurox.toml holding a secret is refused by unit tests
# (neurox-core system_config, neurox-provision tests/firstboot.rs).
{ pkgs, self }:

let
  keys = import "${pkgs.path}/nixos/tests/ssh-keys.nix" pkgs;
  privateKey = keys.snakeOilPrivateKey;
  userData = pkgs.writeText "user-data" ''
    #neurox-config
    [user]
    name = "alice"
    ssh_keys = ["${keys.snakeOilPublicKey}"]

    [agent]
    default = "codex"

    [network]
    allow = ["example.org"]

    [resources]
    memory = "2G"
    cpus = 2

    [system]
    hostname = "neurox-m7"
    timezone = "Asia/Seoul"
  '';
  # What cloud-localds makes, as vfat: a CIDATA volume with user-data and
  # meta-data.
  cidata = pkgs.runCommand "cidata.img"
    { nativeBuildInputs = [ pkgs.dosfstools pkgs.mtools ]; }
    ''
      echo 'instance-id: neurox-m7' > meta-data
      mkfs.vfat -C -n CIDATA $out 2048
      mcopy -i $out ${userData} ::user-data
      mcopy -i $out meta-data ::meta-data
    '';
in
pkgs.testers.runNixOSTest {
  name = "neurox-m7-firstboot";

  nodes.server = { lib, ... }: {
    imports = [
      self.nixosModules.default
      ../../nixos/modules/vm-btrfs.nix
    ];
    # The generic image: first boot on, nothing about the user baked in.
    neurox.firstboot.enable = true;
    neurox.agents.claude.enable = false;
    neurox.agents.codex.enable = false;
    virtualisation.memorySize = 2048;
    # After the root disk, which must stay /dev/vda (vm-btrfs.nix).
    virtualisation.qemu.drives = lib.mkAfter [{
      name = "cidata";
      file = "${cidata}";
      driveExtraOpts = {
        format = "raw";
        readonly = "on";
      };
    }];
  };

  nodes.client = { pkgs, ... }: {
    environment.systemPackages = [ pkgs.openssh ];
  };

  testScript = { nodes, ... }: ''
    import json

    SERVER = "${nodes.server.networking.primaryIPAddress}"
    # -n: ssh must not read the test driver's stdin; BatchMode and a connect
    # timeout so a problem fails instead of hanging.
    SSH = ("ssh -n -o BatchMode=yes -o ConnectTimeout=20 -i ~/.ssh/id_snakeoil "
           "-o StrictHostKeyChecking=no "
           f"-o UserKnownHostsFile=/dev/null alice@{SERVER} ")

    def as_alice(command, **kwargs):
        kwargs.setdefault("timeout", 60)
        return client.succeed(SSH + "'" + command + "'", **kwargs)

    start_all()

    with subtest("first boot applies neurox.toml from the cidata volume"):
        server.wait_for_unit("neurox-firstboot.service")
        server.succeed("test -e /var/lib/neurox/firstboot.done")
        server.succeed("grep -q 'cloud-init NoCloud' /var/lib/neurox/firstboot.done")
        # The applied file is kept for backups and updates.
        server.succeed("grep -q 'hostname = \"neurox-m7\"' /etc/neurox/neurox.toml")

    with subtest("the user from neurox.toml exists and may use agentd"):
        server.succeed("id alice")
        groups = server.succeed("id -nG alice").split()
        assert "neurox" in groups and "wheel" in groups, groups
        server.succeed("test \"$(stat -c '%a %U' /home/alice/.ssh/authorized_keys)\" = '600 alice'")

    with subtest("host name and time zone are applied"):
        assert server.succeed("cat /etc/hostname").strip() == "neurox-m7"
        assert server.succeed("hostname").strip() == "neurox-m7"
        assert server.succeed("timedatectl show -p Timezone --value").strip() == "Asia/Seoul"

    with subtest("agentd runs with the settings from neurox.toml"):
        local = server.succeed("cat /var/lib/neurox/agentd.local.toml")
        for needle in ['user = "alice"', '"example.org"', 'memory = "2G"', 'cpu_quota = "200%"']:
            assert needle in local, local
        server.wait_for_unit("agentd.service")

    with subtest("SSH login with the key from neurox.toml; agent.default applied"):
        server.wait_for_unit("sshd.service")
        client.succeed("install -Dm600 ${privateKey} ~/.ssh/id_snakeoil")
        out = json.loads(client.wait_until_succeeds(
            SSH + "neurox --json config get agent.default", timeout=90))
        assert out[0]["key"] == "agent.default" and out[0]["value"] == "codex", out
        assert as_alice("whoami").strip() == "alice"

    with subtest("missing credential: a hint at the first interactive login only"):
        first = as_alice("bash -ic true 2>&1")
        assert "neurox agent login codex" in first, first
        second = as_alice("bash -ic true 2>&1")
        assert "neurox agent login" not in second, second

    with subtest("first boot runs once and is idempotent"):
        before = server.succeed("sha256sum /home/alice/.ssh/authorized_keys /var/lib/neurox/agentd.local.toml")
        pid = server.succeed("systemctl show -p MainPID --value agentd.service").strip()
        # The unit is skipped once done …
        server.systemctl("restart neurox-firstboot.service")
        # … and a forced run changes nothing (no agentd restart either).
        server.succeed("neurox-firstboot --force --no-metadata")
        after = server.succeed("sha256sum /home/alice/.ssh/authorized_keys /var/lib/neurox/agentd.local.toml")
        assert before == after, (before, after)
        assert server.succeed("systemctl show -p MainPID --value agentd.service").strip() == pid
        assert server.succeed("grep -c . /home/alice/.ssh/authorized_keys").strip() == "1"

    with subtest("the configuration survives a reboot"):
        server.shutdown()
        server.start()
        server.wait_for_unit("multi-user.target")
        assert server.succeed("hostname").strip() == "neurox-m7"
        out = json.loads(client.wait_until_succeeds(
            SSH + "neurox --json config get agent.default", timeout=120))
        assert out[0]["value"] == "codex", out
  '';
}
