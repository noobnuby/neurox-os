# Builds the Cargo workspace: installs `agentd` and `neurox`.
{ lib, rustPlatform, git }:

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
  # Tests that create temporary repositories (review, github, snapshot).
  nativeCheckInputs = [ git ];
  # git refuses to commit without an identity; the build has no HOME config.
  preCheck = ''
    export HOME=$TMPDIR
    git config --global user.email test@neurox.invalid
    git config --global user.name neurox-test
  '';

  meta = {
    description = "Neurox OS daemon (agentd) and CLI (neurox)";
    mainProgram = "neurox";
    platforms = lib.platforms.linux;
  };
}
