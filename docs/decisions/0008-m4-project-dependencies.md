# 0008. M4 project dependencies: project.toml, project.lock, Nix backend

- Status: accepted (M4). Items marked **스펙과 다름** need human review.
- Date: 2026-12-01

## project.toml

- Parsed and validated in agentd (`project::manifest`): every section of spec
  §8 (`project`, `deps`, `verify`, `resources`, `budget`, `network`,
  `mcp.*`, `skills`, `memory`). Unknown keys are errors with line numbers, so
  typos do not silently do nothing.
- Edited with `toml_edit` (`project deps add|rm`), keeping the human's
  formatting and comments.
- **Trusted copy**: settings that limit the agent (`verify`, `resources`,
  `budget`) are read from the worktree's **base commit** in the main
  repository (`git show <base>:project.toml`), never from the agent's
  checkout, which the agent can edit. `deps` and the lock come from the
  checkout: the agent may add packages; they are still built only from the
  pinned nixpkgs and reached only through the sandbox.
- `[network]` stays in agentd's database for now (ADR 0007); the file's
  `[network]` is validated but not yet applied. **스펙과 다름 (일시적)**.

## project.lock

```toml
version = 1
backend = "nix"
source = "nixpkgs/<narHash>"      # the exact nixpkgs the packages came from

[[package]]
name = "python"
request = "3.11"
version = "3.11.14"
attr = "python311"
store_path = "/nix/store/<hash>-python3-3.11.14"
```

- The **store path is the hash**: Nix derives it from the exact build inputs,
  so the same lock names the same bits on every server (spec §15 M4).
- The profile hash = SHA-256 of the sorted store paths. Same lock → same
  profile hash.

## Backend (spec: "먼저 Nix flake 생성으로 구현하고, 인터페이스를 분리")

- **스펙과 다름 (경미)**: no generated flake. A flake adds an evaluation per
  worktree; instead `resolve` evaluates nixpkgs once (`project deps lock`) and
  `realize` needs no evaluation at all: `nix-store --realise <store_path>`
  fetches by hash from the binary cache (or finds it locally). This is the
  same reproducibility a flake lock gives, with less work per worktree.
- Interface (`deps::NixBackend`, to become a trait when the own store lands):
  `resolve(deps) -> Lock`, `realize(lock) -> profile dir`, `rollback(project)`.
- Version requests map to nixpkgs attributes by a table (`python 3.11` →
  `python311`, `nodejs 20` → `nodejs_20`, `postgresql 16` → `postgresql_16`,
  `go 1.23` → `go_1_23`, `*` → the default attribute) and are checked against
  the package's real `version`; a request nixpkgs cannot satisfy is an error
  that lists what it has.
- nixpkgs = the system's own nixpkgs (`services.agentd.nixpkgs`, default
  `pkgs.path`), so `project deps lock` works offline and matches the OS.

## Profiles

- A profile is a directory of symlinks (`bin/`, `lib/`, `include/`,
  `share/`) into the locked store paths:
  `/var/lib/neurox/profiles/<profile-hash>/`. GC roots under
  `/nix/var/nix/gcroots/neurox/` keep its store paths alive.
- Each project has generations: `projects/<project-id>/current` →
  `<profile-hash>`; switching renames a symlink atomically; `rollback` points
  `current` back to the previous generation (spec §8 "원자적 전환과 롤백").
- In the sandbox the worktree's profile is bind-mounted read-only at
  `/run/neurox/profile` and its `bin/` comes first in `PATH` (spec §7
  "의존성: … bind mount").
- `sys gc` (M7) deletes profiles and roots no worktree references.
