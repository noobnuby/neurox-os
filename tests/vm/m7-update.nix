# M7 acceptance, part A (docs/spec.md §15, ADR 0012): A/B updates.
#
# A UEFI VM booted by systemd-boot. Three systems are prepared next to the
# running one (generation 1) and copied into its store:
#   good       the same configuration plus /etc/neurox-update-marker
#   badCheck   agentd never answers: the boot check fails and reboots
#   badPanic   the kernel panics during boot (panic= reboots)
# `sys update` must make `good` the default after its boot check, and the
# two bad ones must boot the previous version (good) again by themselves.
# `sys rollback` then goes back to generation 1.
#
# The root is ext4 here: `useBootLoader` builds the disk with
# make-disk-image, which only makes ext4. The root snapshot is therefore
# skipped (unit tests cover it).
{ pkgs, self }:

pkgs.testers.runNixOSTest {
  name = "neurox-m7-update";

  nodes.machine = { config, lib, pkgs, extendModules, ... }:
    let
      variant = module: (extendModules { modules = [ module ]; }).config.system.build.toplevel;
    in
    {
      imports = [ self.nixosModules.default ];

      options.neuroxTest.systems = lib.mkOption {
        type = lib.types.attrsOf lib.types.package;
        default = { };
      };

      config = {
        neurox.agents.claude.enable = false;
        neurox.agents.codex.enable = false;

        virtualisation.useBootLoader = true;
        virtualisation.useEFIBoot = true;
        virtualisation.memorySize = 2048;
        boot.loader.systemd-boot.enable = true;
        boot.loader.efi.canTouchEfiVariables = true;
        system.switch.enable = true;

        # Keep the failing case short.
        neurox.update.bootCheck.timeout = 60;

        neuroxTest.systems = {
          good = variant {
            environment.etc."neurox-update-marker".text = "good\n";
          };
          badCheck = variant {
            environment.etc."neurox-update-marker".text = "bad-check\n";
            # agentd looks started but never answers.
            systemd.services.agentd.serviceConfig.ExecStart =
              lib.mkForce "${pkgs.coreutils}/bin/sleep infinity";
          };
          badPanic = variant {
            environment.etc."neurox-update-marker".text = "bad-panic\n";
            systemd.services.crash-on-boot = {
              wantedBy = [ "multi-user.target" ];
              serviceConfig.Type = "oneshot";
              script = "echo c > /proc/sysrq-trigger";
            };
          };
        };
        virtualisation.additionalPaths = lib.attrValues config.neuroxTest.systems;
      };
    };

  testScript = { nodes, ... }:
    let
      systems = nodes.machine.neuroxTest.systems;
      base = nodes.machine.system.build.toplevel;
    in
    ''
      import json
      import re
      import time

      BASE = "${base}"
      GOOD = "${systems.good}"
      BAD_CHECK = "${systems.badCheck}"
      BAD_PANIC = "${systems.badPanic}"
      GUID = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f"

      def efi_var(name):
          # 4 bytes of attributes, then NUL-terminated UTF-16LE.
          hexdump = machine.succeed(f"od -An -tx1 -v /sys/firmware/efi/efivars/{name}-{GUID}")
          data = bytes.fromhex("".join(hexdump.split()))[4:]
          return data.decode("utf-16-le").rstrip("\x00")

      def running_system():
          return machine.succeed("readlink -f /run/current-system").strip()

      def update_status():
          return json.loads(machine.succeed("neurox sys update --status --json"))

      def wait_state(state, timeout=300):
          machine.wait_until_succeeds(
              f"neurox sys update --status --json | grep -q '\"state\":\"{state}\"'",
              timeout=timeout,
          )

      def drain_shell():
          sh = machine.shell
          assert sh is not None
          sh.setblocking(False)
          try:
              while True:
                  try:
                      if not sh.recv(65536):
                          break
                  except BlockingIOError:
                      break
          finally:
              sh.setblocking(True)

      def reboot_via(command, boots, timeout=900):
          """Runs a command that reboots the guest, waits for `boots` kernel
          starts (2 when the first boot falls back by itself), then reconnects
          to the backdoor shell of the last one."""
          mark = len(machine.full_console_log)
          out = machine.succeed(command)
          banner = re.compile(r"Linux version \d")
          deadline = time.time() + timeout
          while True:
              seen = sum(1 for line in machine.full_console_log[mark:] if banner.search(line))
              if seen >= boots:
                  break
              if time.time() > deadline:
                  raise Exception(f"saw {seen} of {boots} boots after {command!r}")
              time.sleep(1)
          # The shell of a boot that went down (e.g. the failing trial) may
          # have left its greeting in the socket; the new one has not spoken
          # yet, since its kernel just started.
          drain_shell()
          machine.connected = False
          machine.connect()
          machine.wait_for_unit("multi-user.target")
          machine.wait_for_unit("agentd.service")
          machine.wait_for_file("/run/agentd/agentd.sock")
          return out

      machine.start(allow_reboot=True)
      machine.wait_for_unit("multi-user.target")
      machine.wait_for_unit("agentd.service")
      machine.wait_for_file("/run/agentd/agentd.sock")

      with subtest("generation 1 booted by systemd-boot"):
          assert running_system() == BASE, running_system()
          assert efi_var("LoaderEntrySelected") == "nixos-generation-1.conf"
          status = update_status()
          assert status["state"] == "idle", status
          assert status["current_generation"] == 1, status

      with subtest("bad requests are usage errors"):
          machine.succeed("neurox sys update --system /etc || test $? -eq 2")
          machine.succeed("neurox sys update || test $? -eq 2")
          machine.succeed("neurox sys update --system ${base} --json | grep -q '\"state\":\"idle\"'")

      with subtest("a good update is tried once, then becomes the default"):
          info = json.loads(machine.succeed(f"neurox sys update --system {GOOD} --refuse --json"))
          assert info["state"] == "ready_to_reboot", info
          assert info["target_generation"] == 2, info
          assert efi_var("LoaderEntryDefault") == "nixos-generation-1.conf"
          assert efi_var("LoaderEntryOneShot") == "nixos-generation-2.conf"
          machine.succeed("test -e /var/lib/neurox/update/pending.json")
          reboot_via("systemctl reboot >&2 &", boots=1)
          assert running_system() == GOOD, running_system()
          machine.wait_for_unit("neurox-boot-check.service")
          wait_state("succeeded")
          assert machine.succeed("cat /etc/neurox-update-marker") == "good\n"
          assert efi_var("LoaderEntryDefault") == "nixos-generation-2.conf"
          machine.fail("test -e /var/lib/neurox/update/pending.json")
          assert update_status()["current_generation"] == 2

      with subtest("an update that fails its boot check falls back by itself"):
          info = json.loads(reboot_via(
              f"neurox sys update --system {BAD_CHECK} --reboot --json", boots=2
          ))
          assert info["state"] == "ready_to_reboot", info
          assert info["target_generation"] == 3, info
          assert running_system() == GOOD, running_system()
          wait_state("rolled_back")
          status = update_status()
          assert "boot check" in status["message"], status
          assert status["current_generation"] == 2, status
          assert efi_var("LoaderEntryDefault") == "nixos-generation-2.conf"
          assert machine.succeed("cat /etc/neurox-update-marker") == "good\n"
          # The profile points at the running generation again.
          machine.wait_until_succeeds(
              "test \"$(readlink /nix/var/nix/profiles/system)\" = system-2-link", timeout=60
          )

      with subtest("an update that panics while booting falls back by itself"):
          reboot_via(f"neurox sys update --system {BAD_PANIC} --reboot --json", boots=2)
          assert running_system() == GOOD, running_system()
          wait_state("rolled_back")
          status = update_status()
          assert status["target_generation"] == 4, status
          assert "did not finish booting" in status["message"], status
          assert efi_var("LoaderEntryDefault") == "nixos-generation-2.conf"

      with subtest("sys rollback makes the previous generation the default"):
          machine.succeed("neurox sys rollback --reboot < /dev/null || test $? -eq 2")
          assert running_system() == GOOD
          out = json.loads(reboot_via("neurox sys rollback --yes --reboot --json", boots=1))
          assert out == {"from_generation": 2, "to_generation": 1, "reboot_required": False}, out
          assert running_system() == BASE, running_system()
          assert efi_var("LoaderEntryDefault") == "nixos-generation-1.conf"
          machine.fail("test -e /etc/neurox-update-marker")
          assert update_status()["current_generation"] == 1
    '';
}
