# Builds the Cargo workspace: installs `agentd`, `neurox`, the installation
# tools of crates/provision and the installer screens (`neurox-installer`),
# and the system skills at share/neurox/skills/system.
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
      # System skills (ADR 0009); the agentd tests also check them.
      (root + "/skills")
    ];
  };

  # agentd finds them at <exe>/../share/neurox/skills/system.
  postInstall = ''
    mkdir -p $out/share/neurox/skills
    cp -r skills/system $out/share/neurox/skills/system
  '';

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
