# Base system shared by every Neurox image: kernel, SSH, the human user.
{ config, lib, pkgs, ... }:

let
  cfg = config.neurox;
in
{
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
  };

  config = {
    system.stateVersion = "26.05";

    # Latest LTS kernel (docs/spec.md §4). The kernel itself is not modified.
    # STRICT_DEVMEM is on in the NixOS kernel. Lockdown is not: see
    # docs/decisions/0005 (open question).
    boot.kernelPackages = lib.mkDefault pkgs.linuxPackages;
    boot.supportedFilesystems = [ "btrfs" ];
    # Landlock must be an active LSM; agentd refuses to start agents without it.
    security.lsm = [ "landlock" ];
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
  };
}
