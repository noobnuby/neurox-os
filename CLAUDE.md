# CLAUDE.md

이 파일은 `docs/spec.md` 16장을 그대로 옮긴 것이다. 스펙이 바뀌면 같이 고친다.

## Claude Code 작업 규칙

이 장은 이 저장소에서 일하는 에이전트가 항상 따르는 규칙이다. 저장소 루트의 `CLAUDE.md`(또는 `AGENTS.md`)에 그대로 옮겨 적는다.

**진행 방식**

- 한 번에 하나의 마일스톤만 작업한다. 시작 전에 이 문서의 해당 장과 수용 기준을 다시 읽고, 작업 계획을 짧게 적어 사람에게 확인받는다.
- 마일스톤을 더 작은 단위(하루 안에 끝나는 크기)로 나눠 커밋한다.
- 이 문서와 다르게 구현해야 하거나 문서가 비어 있는 결정을 만나면, 추측해서 진행하지 말고 선택지와 추천을 적어 사람에게 묻는다. 결정된 내용은 `docs/decisions/`에 ADR로 남긴다.

**검증**

- 모든 기능에는 테스트를 같이 작성한다. 단위 테스트(`cargo test`) + 마일스톤 수용 기준은 NixOS VM 테스트로.
- "고쳤다", "동작한다"는 테스트나 명령 결과로만 판단한다. 실행하지 않은 코드를 완료라고 보고하지 않는다.
- 커밋 전 `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test`, 해당 VM 테스트를 통과시킨다.
- 이전 마일스톤의 VM 테스트가 깨지면 새 기능보다 먼저 고친다.

**코드 규칙**

- `unsafe`는 쓰지 않는다. 불가피하면 별도 모듈에 격리하고 `// SAFETY:` 주석과 테스트를 단다.
- 라이브러리는 `thiserror`, 바이너리는 `anyhow`로 오류를 다룬다. `unwrap()`은 테스트 밖에서 금지.
- 로그는 `tracing`으로 구조화해서 남기고, 비밀값은 로그에 남기지 않는다.
- CLI와 `agentd`가 주고받는 타입은 `neurox-core`에만 정의한다. API를 바꾸면 버전을 올리고 문서를 같이 고친다.
- 보안 경계(네트워크 프록시, 승인, 비밀값, Landlock/seccomp 정책)를 건드리는 변경은 PR 설명에 "보안 경계 변경"을 명시하고 사람의 리뷰를 받는다.

**하지 않는 것**

- 개발용 호스트 시스템의 설정을 바꾸지 않는다. 시스템 수준의 실험은 VM 안에서만 한다.
- 2장의 비목표에 해당하는 기능을 임의로 추가하지 않는다.
- 테스트를 통과시키려고 테스트를 약하게 고치거나 건너뛰지 않는다.

**제안하는 저장소 구조**

```
neurox/
├── CLAUDE.md               # 16장 내용
├── docs/spec.md            # 이 문서
├── docs/decisions/         # ADR
├── flake.nix               # OS 이미지, 개발 환경, VM 테스트
├── crates/
│   ├── neurox-core/        # 공유 타입, API
│   ├── agentd/             # 데몬
│   ├── neurox/             # CLI
│   └── adapters/           # claude-code, codex
├── nixos/                  # 시스템 모듈, 커널 설정
├── skills/system/          # 시스템 스킬
└── tests/vm/               # 마일스톤별 VM 테스트
```

## 개발 환경 메모

- 크레이트는 Linux 전용이다 (PTY, namespace, Landlock). Windows 호스트에서는 Docker로 돌린다:
  `docker run --rm -v "<repo>:/src" -v neurox-cargo:/usr/local/cargo/registry -v neurox-target:/tmp/target -w /src -e CARGO_TARGET_DIR=/tmp/target rust:1 sh -c 'cargo test --workspace'`
- Rust 검증: `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
- Nix 검증 (Linux, KVM 권장): `nix flake check -L` (패키지 빌드와 cargo test, `tests/vm/` 전체 실행), `nix build .#vm`
- flake는 git이 추적하는 파일만 본다. 새 파일은 `git add` 후 Nix를 돌린다.
