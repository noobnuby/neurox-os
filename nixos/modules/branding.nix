# Name and logo of the OS: `/etc/os-release` says Neurox OS, and fastfetch
# shows the Neurox logo (network in cyan, the N in white).
{ lib, pkgs, ... }:

let
  # $1 network, $2 the N (fastfetch color placeholders).
  logo = ''
    $1               ●─────●─────●
    $1       ╱       │       ╲
    $1     ●         │         ●
    $1    ╱     $2███     ██$1      ╲
    $1   ╱      $2████    ██$1       ╲
    $1  ╱       $2██ ██   ██$1        ╲
    $1 ●───── $2██  ██  ██$1 ────────●
    $1  ╲       $2██   ██ ██$1        ╱
    $1   ╲      $2██    ████$1       ╱
    $1    ╲     $2██     ███$1      ╱
    $1     ●         │         ●
    $1       ╲       │       ╱
    $1         ●─────●─────●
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
        "1" = "cyan";
        "2" = "white";
      };
    };
  };

  environment.systemPackages = [ pkgs.fastfetch ];
}
