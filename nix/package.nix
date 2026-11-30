# Builds the Cargo workspace: installs `agentd` and `neurox`.
{ lib, rustPlatform }:

let
  root = ../.;
in
rustPlatform.buildRustPackage {
  pname = "neurox";
  version = (lib.importTOML (root + "/Cargo.toml")).workspace.package.version;

  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      (root + "/Cargo.toml")
      (root + "/Cargo.lock")
      (root + "/crates")
    ];
  };

  cargoLock.lockFile = root + "/Cargo.lock";

  # Unit and integration tests (including the Unix socket tests) run here.
  doCheck = true;

  meta = {
    description = "Neurox OS daemon (agentd) and CLI (neurox)";
    mainProgram = "neurox";
    platforms = lib.platforms.linux;
  };
}
