# Neurox OS

[English](README.md) | **한국어**

AI 코딩 에이전트를 위한 서버 OS입니다. 사람은 SSH로 접속해 일을 맡기고,
에이전트는 격리된 **worktree** 안에서 스크린샷 대신 구조화된 인터페이스(API,
CLI, 접근성 트리)로 컴퓨터를 씁니다.

> **상태: v0.1 개발 중.** 마일스톤 M0~M7이 구현되어 각 NixOS VM 수용 테스트를
> 통과합니다. 설치 ISO(`nix build .#iso`)와 클라우드 이미지(`nix build .#qcow2`)는
> flake에 정의되어 있지만 아직 빌드해서 시험해 보지 않았습니다. 호환성이 깨지는
> 변경이 있을 수 있습니다.

## 왜 만드나

- **OS는 사람을 위해 만들어져 있습니다.** 그래서 에이전트도 스크린샷을 보고
  좌표를 누르는데, 느리고 부정확합니다. Neurox는 API, CLI, 접근성 트리를 먼저
  쓰고 화면은 마지막 수단으로만 씁니다.
- **병렬 에이전트는 서로 부딪힙니다.** 한 컴퓨터에서 포트, DB, 패키지 버전,
  메모리를 같이 씁니다. Neurox는 코드, 네트워크, 의존성, 자원, 파일 시스템을
  worktree마다 따로 둡니다.
- **내 컴퓨터에서 에이전트를 돌리기는 불안합니다.** worktree 안에서는 무엇이든
  해도 되지만, 밖으로 나가는 행동(push, PR, 병합, 새 네트워크 호스트, 새 MCP
  서버)은 사람의 승인을 기다립니다.

## 기능

| 영역 | 내용 |
| --- | --- |
| Worktree | git worktree + 전용 btrfs 서브볼륨, mount/pid/user/net 네임스페이스, 메모리·CPU·태스크 한도가 걸린 cgroup, Landlock, seccomp. SSH를 끊거나 `agentd`를 재시작해도 에이전트는 계속 돕니다. |
| 네트워크 | 모든 통신이 worktree별 프록시를 지나고, 호스트마다 `allow` / `ask` / `deny` 규칙이 적용됩니다. |
| 자율 해결 | 명령이 실패하면 시스템 상태(OOM kill, 디스크, PSI 압력, 커널 오류, GPU)를 자동으로 넣어 주고, 자동 체크포인트, `verify` 명령, 재시도 한도, 롤백을 제공합니다. |
| 승인과 비밀값 | 승인 대기열과 정책. 비밀값은 암호화되어 `agentd`만 보관하고 에이전트의 환경 변수나 파일에는 나타나지 않습니다. 승인 후 GitHub push/PR/병합. |
| 의존성 | `project.toml` / `project.lock`을 Nix로 풀어 worktree마다 읽기 전용으로 붙입니다(예: Python 3.11과 3.13 동시 사용). |
| MCP와 스킬 | 내장 MCP 서버(`neurox mcp serve`)가 시스템 상태, 스냅샷, 하위 worktree를 도구로 제공합니다. MCP 게이트웨이는 외부 MCP 서버를 별도 샌드박스에서 실행하고, 도구별 `allow`/`ask`/`deny`를 적용하고, 비밀값을 그 서버에만 주입하고, 모든 호출을 기록합니다. 스킬은 시스템/사용자/프로젝트 세 층(Agent Skills 형식)입니다. |
| 구조화 UI | worktree별 헤드리스 디스플레이, 접근성 스냅샷 기반 브라우저 도구(CDP), AT-SPI 기반 데스크톱 앱 도구, 사람용 `screen capture`와 `screen view`(SSH 위 VNC). |
| 에이전트 | Claude Code, Codex CLI 어댑터. 수동 작업용 `bash`. |
| 비용 | worktree별 토큰 사용량과 비용, 100%에 도달하면 멈추는 예산. |

## 빠른 시작 (VM)

Nix(flakes 사용)가 설치된 Linux가 필요합니다. KVM을 강력히 권장합니다.

1. `nixos/hosts/neurox.nix`에 SSH 공개키를 넣습니다.

   ```nix
   neurox.sshKeys = [ "ssh-ed25519 AAAA... you@host" ];
   ```

2. VM을 빌드해 띄우고 접속합니다.

   ```sh
   nix build .#vm
   ./result/bin/run-neurox-vm
   ssh -p 2222 neurox@localhost
   ```

3. VM 안에서:

   ```sh
   neurox agent login claude          # API 키 입력 (agentd가 암호화해 보관)
   cd ~/myrepo
   neurox wt create login-fix "로그인 버그 고쳐줘" --agent claude
   neurox wt list
   neurox wt attach login-fix         # Ctrl-b d 로 분리
   neurox review diff login-fix
   neurox approve list
   ```

## NixOS 모듈로 쓰기

```nix
{
  inputs.neurox.url = "github:noobnuby/neurox-os";

  outputs = { nixpkgs, neurox, ... }: {
    nixosConfigurations.myserver = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        neurox.nixosModules.default
        {
          neurox.user = "me";
          neurox.sshKeys = [ "ssh-ed25519 AAAA..." ];
          neurox.agents.codex.enable = false;
          # 루트 파일 시스템은 btrfs여야 합니다.
        }
      ];
    };
  };
}
```

## CLI 요약

모든 명령은 `--json`을 지원합니다. 종료 코드: 0 성공, 1 오류, 2 잘못된 사용,
3 승인 거절, 4 예산 초과, 5 `agentd` 연결 실패.

| 명령 | 기능 |
| --- | --- |
| `wt create/list/attach/send/logs/stop/resume/rm` | worktree와 에이전트 |
| `review diff/comment/pr/merge` | 변경 검토, PR 생성과 병합(승인 대상) |
| `snap list/create/rollback` | 체크포인트 |
| `approve list/show/yes/no/policy` | 승인 대기열과 정책 |
| `project init`, `project deps add/rm/lock` | `project.toml`과 잠긴 의존성 |
| `project network allow/ask/deny` | 네트워크 규칙 |
| `project mcp add/rm/list`, `project skill add/rm/list` | 외부 MCP 서버와 스킬 |
| `agent login/logout/list`, `secret set/rm/list` | 에이전트 인증과 비밀값 |
| `sys status/events/usage` | 자원, 사건, 비용 |
| `mcp serve`, `mcp log` | 내장 MCP 서버, MCP 호출 기록 |
| `screen capture/view` | worktree의 가상 화면 보기 |
| `config get/set` | 사용자 설정 |

## 구조

```
사람 ── ssh ──> neurox (CLI) ──Unix 소켓 위 JSON-RPC──> agentd (root 데몬)
                                                          │
            ┌─────────────────────────────────────────────┤
            ▼                                             ▼
   worktree 샌드박스 (작업마다)                  상태: SQLite, 스냅샷,
   ├─ 에이전트 (Claude Code / Codex / bash)      비밀값, 승인, Nix 프로필
   ├─ neurox mcp serve ── 에이전트 소켓 ──> agentd
   ├─ 네트워크 ── 프록시 ──> allow / ask / deny
   └─ Xvfb + Chromium (필요할 때)
```

- `crates/agentd` – 데몬: worktree, 샌드박스, 프록시, 승인, 비밀값, 스냅샷,
  의존성, MCP 게이트웨이, 화면.
- `crates/neurox` – CLI와 내장 MCP 서버.
- `crates/neurox-core` – CLI와 `agentd`가 공유하는 타입과 API.
- `crates/adapters` – 에이전트별 설정 생성(Claude Code, Codex, shell).
- `crates/screen` – X 스크린샷.
- `nixos/` – NixOS 모듈, `skills/system/` – 시스템 스킬,
  `tests/vm/` – 마일스톤별 NixOS VM 테스트.

## 문서

- [`docs/spec.md`](docs/spec.md) – 기술 명세.
- [`docs/decisions/`](docs/decisions) – 설계 결정 기록(ADR).
- [`CLAUDE.md`](CLAUDE.md) – 사람과 AI 기여자가 따르는 작업 규칙.

## 개발

크레이트는 Linux 전용입니다(PTY, 네임스페이스, Landlock).

```sh
nix develop
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

nix flake check -L                                     # 패키지 + 모든 VM 테스트
nix build -L .#checks.x86_64-linux.vm-m6 --no-link     # VM 테스트 하나
```

규칙(`CLAUDE.md` 참고): 모든 기능에 테스트를 함께 작성하고, 테스트 밖에서
`unwrap()`을 쓰지 않으며, `unsafe`는 격리하고 근거를 남깁니다. 로그에 비밀값을
남기지 않고, 보안 경계(프록시, 승인, 비밀값, Landlock/seccomp 정책)를 건드리는
변경은 사람의 리뷰를 받습니다.

## 로드맵

- [x] M0 저장소와 부팅 이미지
- [x] M1 worktree와 에이전트 실행(격리, 프록시, Claude Code)
- [x] M2 자율 해결 기반(상태 수집, 체크포인트, verify, 예산)
- [x] M3 승인, GitHub, 비밀값
- [x] M4 프로젝트 의존성(`project.toml`, Nix 백엔드)
- [x] M5 MCP와 스킬, Codex 어댑터
- [x] M6 구조화 UI(디스플레이, 브라우저, AT-SPI, 화면)
- [x] M7 설치, cloud-init, `neurox-image`, A/B 업데이트, `sys gc/backup/update/rollback`, GPU 대기열

## 라이선스

[MIT](LICENSE-MIT) 또는 [Apache-2.0](LICENSE-APACHE) 중 선택해 쓸 수 있는
이중 라이선스입니다.
