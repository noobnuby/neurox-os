# Name and logo of the OS: `/etc/os-release` says Neurox OS, and fastfetch
# shows the Neurox logo (a hexagonal network in bright blue around a white N).
{ pkgs, ... }:

let
  # $1 network, $2 the N (fastfetch color placeholders).
  logo = ''
    $1      ●───────●───────●───────●
    $1     ╱        │        ╲
    $1    ╱         │         ╲
    $1   ╱     $2███▄     ██$1     ╲
    $1  ╱      $2██▀█▄    ██$1      ╲
    $1 ╱       $2██ ▀█▄   ██$1       ╲
    $1●─────── $2██  ▀█▄  ██$1 ───────●───────●
    $1 ╲       $2██   ▀█▄ ██$1       ╱
    $1  ╲      $2██    ▀█▄██$1      ╱
    $1   ╲     $2██     ▀███$1     ╱
    $1    ╲         │         ╱
    $1     ╲        │        ╱
    $1      ●───────●───────●───────●
  '';
in
{
  # NAME and PRETTY_NAME; ID stays `nixos` so NixOS tooling keeps working.
  system.nixos.distroName = "Neurox OS";

  environment.etc."neurox/logo.txt".text = logo;

  # fastfetch reads $XDG_CONFIG_DIRS/fastfetch/config.jsonc; a user's own
  # ~/.config/fastfetch/config.jsonc still wins.
  environment.etc."xdg/fastfetch/config.jsonc".text = builtins.toJSON {
    logo = {
      type = "file";
      source = "/etc/neurox/logo.txt";
      color = {
        # ANSI 94 is bright blue (fastfetch's `bright_` prefix means bold).
        "1" = "94";
        "2" = "white";
      };
    };
    # A config file replaces fastfetch's defaults, so the list is needed:
    # without it only the logo is shown. A server's view: no desktop items.
    modules = [
      "title"
      "separator"
      "os"
      "host"
      "kernel"
      "uptime"
      "packages"
      "shell"
      "terminal"
      "cpu"
      "gpu"
      "memory"
      "swap"
      "disk"
      "localip"
      "locale"
      "break"
      "colors"
    ];
  };

  environment.systemPackages = [ pkgs.fastfetch ];
}
