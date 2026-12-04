# Console login screen of an installed system (ADR 0013, "Installed
# system"): the logo, the IP addresses, the `ssh` command to use and the SSH
# host key fingerprints, so a machine without a known address can be reached
# by looking at its screen.
#
# agetty prints /etc/issue and every *.issue file of /etc/issue.d and
# /run/issue.d. It fills in the addresses itself (`\4`, `\6`) and redraws
# them when they change; the user and the fingerprints are only known at
# runtime (first boot may create a user other than `neurox.user`), so
# `neurox-console-issue` writes them to /run/issue.d at every boot.
{ config, lib, pkgs, ... }:

let
  group = config.services.agentd.group;

  # ASCII only: the VT font has no box drawing beyond the basics. agetty
  # reads `\x` as an escape, so a backslash is written `\\`.
  logo = ''
    \e{lightblue}        o-------o
           /  |\\  |  \\
      o---o   | \\ |   o---o     \e{bold}Neurox OS\e{reset}\e{lightblue}
           \\  |  \\|  /
            o-------o\e{reset}
  '';

  issueScript = pkgs.writeShellScript "neurox-console-issue" ''
    set -eu
    export PATH=${lib.makeBinPath [ pkgs.coreutils pkgs.getent pkgs.gawk pkgs.openssh pkgs.util-linux ]}

    # Users who can log in: members of the agentd group with SSH keys.
    users=
    for user in $(getent group ${lib.escapeShellArg group} | cut -d: -f4 | tr , ' '); do
      home=$(getent passwd "$user" | cut -d: -f6)
      if [ -s "/etc/ssh/authorized_keys.d/$user" ] || [ -s "$home/.ssh/authorized_keys" ]; then
        users="$users $user"
      fi
    done
    if [ -z "$users" ]; then users=${lib.escapeShellArg config.neurox.user}; fi

    mkdir -p /run/issue.d
    out=/run/issue.d/50-neurox-ssh.issue
    {
      for user in $users; do
        printf '  Connect:   ssh %s@\\4\n' "$user"
      done
      printf '\n  SSH host key fingerprints (compare at the first connection):\n'
      for key in ${lib.concatMapStringsSep " " (k: lib.escapeShellArg "${k.path}.pub") config.services.openssh.hostKeys}; do
        if [ -e "$key" ]; then
          ssh-keygen -lf "$key" | awk '{ t = $NF; gsub(/[()]/, "", t); printf "    %-8s %s\n", t, $2 }'
        fi
      done
      printf '\n'
    } > "$out.tmp"
    mv "$out.tmp" "$out"

    # Redraw prompts that are already shown.
    agetty --reload || true
  '';
in
{
  environment.etc.issue.text = ''

    ${logo}
    \e{bold}\e{green}${config.services.getty.greetingLine}\e{reset}
    ${config.services.getty.helpLine}

      Address:   \4  \6
  '';

  systemd.services.neurox-console-issue = {
    description = "Console login screen: ssh command and host key fingerprints";
    wantedBy = [ "multi-user.target" ];
    wants = [ "sshd-keygen.service" ];
    # The user may be created by first boot; the gettys start after
    # systemd-user-sessions.
    after = [ "sshd-keygen.service" "neurox-firstboot.service" ];
    before = [ "systemd-user-sessions.service" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = issueScript;
    };
  };
}
