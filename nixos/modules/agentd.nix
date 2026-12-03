# agentd system service (docs/spec.md §6, ADR 0002, ADR 0004).
#
# agentd runs as root: it creates btrfs subvolumes, transient scopes and
# sandboxes. Its API socket is reachable only by the `neurox` group, which
# humans join and agent processes never belong to.
{ config, lib, pkgs, ... }:

let
  cfg = config.services.agentd;
  toml = pkgs.formats.toml { };
  agentdConfig = toml.generate "agentd.toml" {
    user = cfg.user;
    network = {
      allow = cfg.network.allow;
      default = cfg.network.default;
      ask_timeout_secs = cfg.network.askTimeout;
    };
    github = { inherit (cfg.github) host api; };
    nixpkgs = "${cfg.nixpkgs}";
    gcroots_dir = "/nix/var/nix/gcroots/neurox";
    # System skills layer (ADR 0009), installed by the package.
    skills_dir = "${cfg.package}/share/neurox/skills/system";
    resources = {
      memory = cfg.resources.memory;
      tasks = cfg.resources.tasks;
      cpu_quota = cfg.resources.cpuQuota;
    };
    # GPU queue (ADR 0012).
    gpu.fake_devices = cfg.gpu.fakeDevices;
    # A/B updates (ADR 0012), set from `neurox.update` (update.nix).
    update = cfg.update;
  };
  # nvidia-smi for the GPU inventory, when the NVIDIA driver is configured.
  nvidiaTools = lib.optional
    (lib.elem "nvidia" (config.services.xserver.videoDrivers or [ ]))
    config.hardware.nvidia.package.bin;
in
{
  options.services.agentd = {
    enable = lib.mkEnableOption "agentd, the Neurox OS daemon";

    package = lib.mkOption {
      type = lib.types.package;
      description = "Package providing the `agentd` and `neurox` binaries.";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "neurox";
      description = "Group allowed to talk to agentd. Only humans belong here.";
    };

    user = lib.mkOption {
      type = lib.types.str;
      description = "The human user; agents and git run with this uid (ADR 0004).";
    };

    logLevel = lib.mkOption {
      type = lib.types.str;
      default = "info";
      description = "`RUST_LOG` filter for agentd.";
    };

    network.default = lib.mkOption {
      type = lib.types.enum [ "allow" "ask" "deny" ];
      default = "ask";
      description = "Hosts in no project rule and not in the allow list: ask a human (spec §8), allow or deny.";
    };

    network.askTimeout = lib.mkOption {
      type = lib.types.ints.positive;
      default = 300;
      description = "Seconds a held connection waits for a human decision.";
    };

    nixpkgs = lib.mkOption {
      type = lib.types.path;
      default = pkgs.path;
      defaultText = lib.literalExpression "pkgs.path";
      description = "nixpkgs used to resolve project `[deps]` (ADR 0008): by default the system's own.";
    };

    github = {
      host = lib.mkOption {
        type = lib.types.str;
        default = "github.com";
        description = "Host name in GitHub remote URLs.";
      };
      api = lib.mkOption {
        type = lib.types.str;
        default = "https://api.github.com";
        description = "GitHub REST API base URL (pull requests).";
      };
    };

    network.allow = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [
        "api.anthropic.com"
        "statsig.anthropic.com"
        "console.anthropic.com"
        "claude.ai"
        "api.openai.com"
        "github.com"
        "api.github.com"
        "codeload.github.com"
        "*.githubusercontent.com"
        "gitlab.com"
        "crates.io"
        "index.crates.io"
        "static.crates.io"
        "registry.npmjs.org"
        "pypi.org"
        "files.pythonhosted.org"
        "cache.nixos.org"
      ];
      description = ''
        Host names worktrees may reach through the proxy: exact names or
        `*.suffix`. Everything else is refused (the `ask` flow is M3).
      '';
    };

    update = lib.mkOption {
      type = toml.type;
      default = { };
      description = "`[update]` of agentd.toml (A/B updates); set by `neurox.update`.";
    };

    resources = {
      memory = lib.mkOption {
        type = lib.types.str;
        default = "8G";
        description = "systemd MemoryMax per worktree.";
      };
      tasks = lib.mkOption {
        type = lib.types.ints.positive;
        default = 4096;
        description = "systemd TasksMax per worktree.";
      };
      cpuQuota = lib.mkOption {
        type = lib.types.str;
        default = "";
        example = "400%";
        description = "systemd CPUQuota per worktree; empty for no limit.";
      };
    };

    gpu.fakeDevices = lib.mkOption {
      type = lib.types.ints.unsigned;
      default = 0;
      description = ''
        For tests: make agentd believe this many GPUs (`fake0`, …) exist
        instead of asking `nvidia-smi` (ADR 0012). No device nodes are
        created; worktrees only get `CUDA_VISIBLE_DEVICES`.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    # bwrap and setsid are looked up on the sandbox PATH by the shim.
    environment.systemPackages = [ cfg.package pkgs.git pkgs.bubblewrap pkgs.util-linux ];
    environment.etc."neurox/agentd.toml".source = agentdConfig;

    users.groups.${cfg.group} = { };

    systemd.services.agentd = {
      description = "Neurox agentd";
      wantedBy = [ "multi-user.target" ];
      after = [ "local-fs.target" ];
      restartTriggers = [ agentdConfig ];
      environment.RUST_LOG = cfg.logLevel;
      # Tools agentd runs: git (as the user), btrfs, bwrap, setsid, rsync, systemd-run.
      # nix-collect-garbage (sys gc) comes with config.nix.package.
      path = [ pkgs.git pkgs.btrfs-progs pkgs.bubblewrap pkgs.util-linux pkgs.rsync pkgs.curl config.nix.package config.systemd.package ] ++ nvidiaTools;
      serviceConfig = {
        Type = "simple";
        ExecStart = "${cfg.package}/bin/agentd --socket /run/agentd/agentd.sock --config /etc/neurox/agentd.toml";
        User = "root";
        Group = cfg.group;
        StateDirectory = "neurox";
        StateDirectoryMode = "0755";
        RuntimeDirectory = "agentd";
        RuntimeDirectoryMode = "0750";
        # Shim sockets live here; they must survive agentd restarts.
        RuntimeDirectoryPreserve = "yes";
        UMask = "0007";
        Restart = "on-failure";
        RestartSec = "1s";
        # Agents run in their own transient scopes; stopping agentd only
        # stops agentd.
        KillMode = "mixed";
      };
    };
  };
}
