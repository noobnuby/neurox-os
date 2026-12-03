# Base system shared by every Neurox image: kernel, SSH, the human user.
{ config, lib, pkgs, ... }:

let
  cfg = config.neurox;
in
{
  imports = [ ./update.nix ./branding.nix ./console.nix ];

  options.neurox = {
    user = lib.mkOption {
      type = lib.types.str;
      default = "neurox";
      description = "Login name of the (single) human user.";
    };

    sshKeys = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "SSH public keys allowed to log in as the human user.";
    };

    agents.claude.enable = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Install Claude Code (unfree) for the `claude` adapter.";
    };

    agents.codex.enable = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Install the Codex CLI for the `codex` adapter.";
    };

    kernel.lockModules = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Refuse to load kernel modules once boot has finished
        (docs/decisions/0005, part A). Hardware whose driver is not loaded by
        then stays unusable until the next boot; add its module to
        `boot.kernelModules` to load it at boot.
      '';
    };

    kernel.lockdown = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Kernel lockdown in `integrity` mode, switched on after boot next to
        the module lock (docs/decisions/0005 part B, ADR 0012). Needs a
        kernel built with `SECURITY_LOCKDOWN_LSM`, which the NixOS kernel is
        not, so every image builds its own kernel (no binary cache).
        Lockdown then refuses /dev/mem, /dev/kmem, /proc/kcore writes,
        kexec, unsigned modules, iopl/ioperm, MSR writes and similar, even
        for root.
      '';
    };
  };

  config = {
    system.stateVersion = "26.05";

    # Latest LTS kernel (docs/spec.md §4). STRICT_DEVMEM is on in the NixOS
    # kernel. Lockdown (docs/decisions/0005): module loading is locked after
    # boot (part A); with `neurox.kernel.lockdown` the kernel is rebuilt
    # with the lockdown LSM, which starts as `none` (so boot can load its
    # modules) and is raised to `integrity` after the module lock (part B).
    boot.kernelPackages = lib.mkDefault pkgs.linuxPackages;
    boot.kernelPatches = lib.mkIf cfg.kernel.lockdown [
      {
        name = "neurox-lockdown";
        patch = null;
        # nixpkgs' common config sets SECURITY_LOCKDOWN_LSM = no.
        structuredExtraConfig = with lib.kernel; {
          SECURITY_LOCKDOWN_LSM = lib.mkForce yes;
          SECURITY_LOCKDOWN_LSM_EARLY = no;
          LOCK_DOWN_KERNEL_FORCE_NONE = yes;
          # The lockdown LSM selects MODULE_SIG (nixpkgs turns it off for
          # reproducibility: the build makes a random signing key). Allow it,
          # but neither sign nor require signatures: modules load at boot,
          # before lockdown, and the module lock forbids any later ones.
          MODULE_SIG = lib.mkForce yes;
          MODULE_SIG_FORCE = no;
          MODULE_SIG_ALL = no;
          # No debug info: the build tree shrinks from about 20 GB to a few.
          # BTF is only needed by eBPF tooling, which is stage 2 (spec §5).
          DEBUG_INFO = lib.mkForce (option no);
          DEBUG_INFO_NONE = yes;
          # Need BTF; unavailable without debug info.
          NET_SCH_BPF = lib.mkForce (option no);
          SCHED_CLASS_EXT = lib.mkForce (option no);
          DEBUG_INFO_DWARF_TOOLCHAIN_DEFAULT = lib.mkForce (option no);
          DEBUG_INFO_BTF = lib.mkForce (option no);
          MODULE_ALLOW_BTF_MISMATCH = lib.mkForce (option no);
        };
      }
    ];
    security.lockKernelModules = cfg.kernel.lockModules;
    boot.supportedFilesystems = [ "btrfs" ];
    # Landlock must be an active LSM; agentd refuses to start agents without it.
    # Lockdown first, as in the kernel's default CONFIG_LSM order.
    security.lsm = lib.mkMerge [
      [ "landlock" ]
      (lib.mkIf cfg.kernel.lockdown (lib.mkBefore [ "lockdown" ]))
    ];

    systemd.services.neurox-kernel-lockdown = lib.mkIf cfg.kernel.lockdown {
      description = "Kernel lockdown (integrity)";
      wantedBy = [ config.systemd.defaultUnit ];
      # After the module lock (part A) and everything the default target
      # starts, like that lock.
      after = [ "disable-kernel-module-loading.service" config.systemd.defaultUnit ];
      # No condition on /sys/kernel/security/lockdown: a kernel without the
      # LSM must fail this unit visibly, not skip it.
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
      };
      # Lockdown can only be raised, never lowered, until the next boot.
      script = ''
        echo integrity > /sys/kernel/security/lockdown
        grep -q '\[integrity\]' /sys/kernel/security/lockdown
      '';
    };
    # No kexec or hibernation images (docs/spec.md §5).
    security.protectKernelImage = true;
    # bwrap creates user namespaces as the unprivileged user.
    security.allowUserNamespaces = true;
    # An OOM inside one worktree's cgroup must kill a process there, never
    # panic the host (NixOS test VMs default to panic_on_oom = 2).
    boot.kernel.sysctl."vm.panic_on_oom" = lib.mkForce 0;

    services.openssh = {
      enable = true;
      settings = {
        PasswordAuthentication = false;
        KbdInteractiveAuthentication = false;
        PermitRootLogin = "no";
        # Keep long sessions (attach) alive; work continues if they drop.
        ClientAliveInterval = 60;
      };
    };

    users.users.${cfg.user} = {
      isNormalUser = true;
      extraGroups = [ config.services.agentd.group "wheel" ];
      openssh.authorizedKeys.keys = cfg.sshKeys;
    };
    security.sudo.wheelNeedsPassword = false;

    services.agentd = {
      enable = true;
      user = cfg.user;
    };

    environment.systemPackages =
      lib.optional cfg.agents.claude.enable pkgs.claude-code
      ++ lib.optional cfg.agents.codex.enable pkgs.codex;
    # Conditional: NixOS tests use a read-only pkgs and disable Claude Code.
    nixpkgs.config = lib.mkIf cfg.agents.claude.enable {
      allowUnfreePredicate = pkg: builtins.elem (lib.getName pkg) [ "claude-code" ];
    };

    nix.settings.experimental-features = [ "nix-command" "flakes" ];

    # In a VM (Proxmox, libvirt) the hypervisor sees the address and can shut
    # the machine down cleanly. The unit is started by udev only where the
    # agent's virtio port exists, so it costs nothing elsewhere.
    services.qemuGuest.enable = true;
    # The ACPI power button (and a hypervisor's "Shutdown" without the
    # agent) powers off; the systemd default, kept explicit.
    services.logind.settings.Login.HandlePowerKey = "poweroff";
  };
}
