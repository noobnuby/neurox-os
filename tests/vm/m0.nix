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
    # The QEMU guest agent port that Proxmox adds, on a socket the test
    # script talks to (as Proxmox does).
    virtualisation.qemu.options = [
      "-device virtio-serial-pci,id=qga-serial"
      "-chardev socket,id=qga0,path=/tmp/neurox-m0-qga.sock,server=on,wait=off"
      "-device virtserialport,bus=qga-serial.0,chardev=qga0,name=org.qemu.guest_agent.0"
    ];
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
        # The system config lists the modules; without them only the logo shows.
        out = server.succeed("runuser -u neurox -- fastfetch --pipe 2>&1")
        for item in ["OS:", "Kernel:", "CPU:", "Memory:", "Disk"]:
            assert item in out, (item, out)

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

    with subtest("the console shows the address, the ssh command and the host keys (ADR 0013)"):
        server.wait_for_unit("neurox-console-issue.service")
        issue = server.succeed("cat /etc/issue /run/issue.d/50-neurox-ssh.issue")
        assert "Address:   \\4  \\6" in issue, issue
        assert "ssh neurox@\\4" in issue, issue
        for key in ["ed25519", "rsa"]:
            fp = server.succeed(f"ssh-keygen -lf /etc/ssh/ssh_host_{key}_key.pub").split()[1]
            assert fp in issue, (fp, issue)
        # agetty fills in the address (whichever it picks) on tty1. The test
        # driver raises the console log level, so late kernel messages can
        # scroll the issue off tty1 on a slow boot; quiet them (as the
        # shipped log level does) and let agetty draw the screen again.
        server.succeed("dmesg -n 1")
        server.systemctl("restart getty@tty1.service")
        server.wait_until_tty_matches("1", r"ssh neurox@\d+\.\d+\.\d+\.\d+")
        server.wait_until_tty_matches("1", fp.replace("+", r"\+"))

    with subtest("the ACPI power button powers off"):
        server.succeed("systemd-analyze cat-config systemd/logind.conf | grep -x HandlePowerKey=poweroff")

    with subtest("the QEMU guest agent reports the address and shuts down (Proxmox)"):
        import socket
        import time

        server.wait_for_unit("qemu-guest-agent.service")

        def qga(command):
            # Like Proxmox: one JSON request per line on the virtio port.
            deadline = time.time() + 60
            while True:
                try:
                    with socket.socket(socket.AF_UNIX) as s:
                        s.settimeout(10)
                        s.connect("/tmp/neurox-m0-qga.sock")
                        s.sendall((json.dumps({"execute": command}) + "\n").encode())
                        buf = b""
                        while not buf.endswith(b"\n"):
                            chunk = s.recv(65536)
                            if not chunk:
                                raise OSError("closed")
                            buf += chunk
                        return json.loads(buf)
                except (OSError, ValueError):
                    if time.time() > deadline:
                        raise
                    time.sleep(1)

        assert qga("guest-ping") == {"return": {}}
        ifaces = qga("guest-network-get-interfaces")["return"]
        addrs = [a["ip-address"] for i in ifaces for a in i.get("ip-addresses", [])]
        assert any(a.startswith("192.168.1.") for a in addrs), ifaces
        # Shutdown from the hypervisor (qemu-ga runs shutdown itself; no reply).
        with socket.socket(socket.AF_UNIX) as s:
            s.connect("/tmp/neurox-m0-qga.sock")
            s.sendall(b'{"execute": "guest-shutdown"}\n')
        server.wait_for_shutdown()
  '';
}
