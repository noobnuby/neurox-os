{
  description = "Neurox OS: a server OS for AI agents";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      neurox = pkgs.callPackage ./nix/package.nix { };
    in
    {
      packages.${system} = {
        default = neurox;
        inherit neurox;
        # Bootable QEMU VM with a btrfs root: `nix build .#vm`.
        vm = self.nixosConfigurations.neurox.config.system.build.vm;
      };

      # Everything a Neurox system needs; the package defaults to this flake's.
      nixosModules.default = { pkgs, lib, ... }: {
        imports = [
          ./nixos/modules/agentd.nix
          ./nixos/modules/base.nix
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
      };

      devShells.${system}.default = pkgs.mkShell {
        inputsFrom = [ neurox ];
        packages = with pkgs; [ cargo rustc clippy rustfmt rust-analyzer ];
      };

      formatter.${system} = pkgs.nixpkgs-fmt;
    };
}
