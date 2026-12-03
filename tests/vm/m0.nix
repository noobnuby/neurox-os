# M0 acceptance (docs/spec.md §15): the image boots with a btrfs root, SSH
# works, agentd is running and `neurox --version` works.
{ pkgs, self }:

let
  keys = import "${pkgs.path}/nixos/tests/ssh-keys.nix" pkgs;
  privateKey = keys.snakeOilPrivateKey; # already a store file
  version = self.packages.${pkgs.stdenv.hostPlatform.system}.default.version;
in
pkgs.testers.runNixOSTest {
  name = "neurox-m0";

  nodes.server = { ... }: {
    imports = [
      self.nixosModules.default
      ../../nixos/modules/vm-btrfs.nix
    ];
    neurox.sshKeys = [ keys.snakeOilPublicKey ];
    neurox.agents.claude.enable = false;
    neurox.agents.codex.enable = false;
  };

  nodes.client = { pkgs, ... }: {
    environment.systemPackages = [ pkgs.openssh ];
  };

  testScript = ''
    import json

    VERSION = "${version}"
    API_VERSION = 8

    def version_report(machine, user):
        return json.loads(machine.succeed(f"runuser -u {user} -- neurox --version --json"))

    start_all()

    with subtest("boots with a btrfs root"):
        server.wait_for_unit("multi-user.target")
        server.succeed("test \"$(findmnt -n -o FSTYPE /)\" = btrfs")

    with subtest("kernel modules are locked after boot (ADR 0005, part A)"):
        # The lock runs once the default target is reached.
        server.wait_for_unit("disable-kernel-module-loading.service")
        server.succeed("test \"$(cat /proc/sys/kernel/modules_disabled)\" = 1")
        # Not loaded at boot in this VM; loading it now must be refused.
        server.fail("modprobe dummy")
        server.fail("grep -q '^dummy ' /proc/modules")

    with subtest("kernel lockdown is integrity after boot (ADR 0005, part B)"):
        server.wait_for_unit("neurox-kernel-lockdown.service")
        mode = server.succeed("cat /sys/kernel/security/lockdown").strip()
        assert "[integrity]" in mode, mode
        # /dev/mem exists, but lockdown refuses it even to root (without
        # lockdown, STRICT_DEVMEM still lets root read the first megabyte).
        server.succeed("test -c /dev/mem")
        server.fail("dd if=/dev/mem of=/dev/null bs=1 count=1")
        # Lockdown cannot be lowered again.
        server.fail("echo none > /sys/kernel/security/lockdown")
        assert "[integrity]" in server.succeed("cat /sys/kernel/security/lockdown")

    with subtest("the OS is named Neurox OS and fastfetch uses its logo"):
        server.succeed("grep -qx 'NAME=\"Neurox OS\"' /etc/os-release")
        server.succeed("grep -q '●───────●───────●───────●' /etc/neurox/logo.txt")
        server.succeed("grep -q /etc/neurox/logo.txt /etc/xdg/fastfetch/config.jsonc")
        out = server.succeed("runuser -u neurox -- fastfetch --pipe --logo none --structure OS 2>&1")
        assert "Neurox OS" in out, out

    with subtest("agentd is running and its socket is restricted"):
        server.wait_for_unit("agentd.service")
        server.wait_for_file("/run/agentd/agentd.sock")
        server.succeed("test \"$(stat -c '%a %U %G' /run/agentd/agentd.sock)\" = '660 root neurox'")

    with subtest("neurox --version reaches agentd"):
        out = version_report(server, "neurox")
        assert out["neurox"]["version"] == VERSION, out
        assert out["agentd"] == {"version": VERSION, "api_version": API_VERSION}, out
        server.succeed(f"runuser -u neurox -- neurox --version | grep -x 'agentd {VERSION} (api {API_VERSION})' >/dev/null")

    with subtest("users outside the neurox group cannot reach agentd"):
        out = version_report(server, "nobody")
        assert out["agentd"] is None, out

    with subtest("agentd restarts cleanly"):
        server.systemctl("restart agentd.service")
        server.wait_for_unit("agentd.service")
        server.wait_for_file("/run/agentd/agentd.sock")
        assert version_report(server, "neurox")["agentd"] is not None

    with subtest("SSH login works"):
        server.wait_for_unit("sshd.service")
        client.succeed("install -Dm600 ${privateKey} ~/.ssh/id_snakeoil")
        out = json.loads(client.wait_until_succeeds(
            "ssh -i ~/.ssh/id_snakeoil -o StrictHostKeyChecking=no "
            "-o UserKnownHostsFile=/dev/null neurox@server neurox --version --json",
            timeout=60,
        ))
        assert out["agentd"]["version"] == VERSION, out
  '';
}
