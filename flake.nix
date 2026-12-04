{
  description = "Neurox OS: a server OS for AI agents";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      neurox = pkgs.callPackage ./nix/package.nix { };
      # The cloud / VM image, optionally with a neurox.toml baked in.
      imageSystem = neuroxToml: nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [
          self.nixosModules.default
          ./nixos/hosts/neurox.nix
          ./nixos/modules/image.nix
          { neurox.image.neuroxToml = neuroxToml; }
        ];
      };
    in
    {
      packages.${system} = {
        default = neurox;
        inherit neurox;
        # Bootable QEMU VM with a btrfs root: `nix build .#vm`.
        vm = self.nixosConfigurations.neurox.config.system.build.vm;
        # Generic cloud / VM image; first boot reads neurox.toml from
        # cloud-init user data (ADR 0012): `nix build .#qcow2`.
        qcow2 = self.lib.mkImage { };
        # Installer ISO with the system closure for offline installs.
        iso = self.nixosConfigurations.neurox-installer.config.system.build.isoImage;
      };

      # `neurox-image create` builds `lib.mkImage { config = ./neurox.toml; }`.
      lib.mkImage = { config ? null }:
        (imageSystem config).config.system.build.qcow2;

      # Everything a Neurox system needs; the package defaults to this flake's.
      nixosModules.default = { pkgs, lib, ... }: {
        imports = [
          ./nixos/modules/agentd.nix
          ./nixos/modules/base.nix
          ./nixos/modules/firstboot.nix
        ];
        services.agentd.package =
          lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      };

      nixosConfigurations.neurox = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [
          self.nixosModules.default
          ./nixos/hosts/neurox.nix
        ];
      };

      # The same system for legacy BIOS machines (GRUB, no A/B updates).
      nixosConfigurations.neurox-bios = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [
          self.nixosModules.default
          ./nixos/hosts/neurox-bios.nix
        ];
      };

      nixosConfigurations.neurox-image = imageSystem null;

      nixosConfigurations.neurox-installer = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [
          ./nixos/modules/installer-iso.nix
          {
            neurox.installer.system = self.nixosConfigurations.neurox.config.system.build.toplevel;
            neurox.installer.biosSystem = self.nixosConfigurations.neurox-bios.config.system.build.toplevel;
            neurox.installer.package = neurox;
          }
        ];
      };

      # `nix flake check` builds the package (running cargo tests) and runs
      # every milestone VM test.
      checks.${system} = {
        package = neurox;
        vm-m0 = import ./tests/vm/m0.nix { inherit pkgs self; };
        vm-m1 = import ./tests/vm/m1.nix { inherit pkgs self; };
        vm-m2 = import ./tests/vm/m2.nix { inherit pkgs self; };
        vm-m3 = import ./tests/vm/m3.nix { inherit pkgs self; };
        vm-m4 = import ./tests/vm/m4.nix { inherit pkgs self; };
        vm-m5 = import ./tests/vm/m5.nix { inherit pkgs self; };
        vm-m6 = import ./tests/vm/m6.nix { inherit pkgs self; };
        vm-m7-ops = import ./tests/vm/m7-ops.nix { inherit pkgs self; };
        vm-m7-update = import ./tests/vm/m7-update.nix { inherit pkgs self; };
        vm-m7-firstboot = import ./tests/vm/m7-firstboot.nix { inherit pkgs self; };
        # ADR 0013 step A: the ISO installs by itself on an empty disk and
        # the installed system boots; once per firmware.
        vm-install-uefi = import ./tests/vm/install.nix { inherit pkgs self; firmware = "uefi"; };
        vm-install-bios = import ./tests/vm/install.nix { inherit pkgs self; firmware = "bios"; };
      };

      devShells.${system}.default = pkgs.mkShell {
        inputsFrom = [ neurox ];
        packages = with pkgs; [ cargo rustc clippy rustfmt rust-analyzer ];
      };

      formatter.${system} = pkgs.nixpkgs-fmt;
    };
}
