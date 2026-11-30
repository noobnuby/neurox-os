# Neurox OS 기술 명세 (v0.1)

Nov 30, 2026 · @재민

## 1. 개요

Neurox(가칭)는 AI 에이전트가 화면을 보지 않고도 컴퓨터를 쓸 수 있게 만든 서버용 OS다. 사람은 SSH로 접속해 작업을 맡기고, AI는 worktree별로 격리된 환경에서 스스로 문제를 해결한다.

**문제의식**

- 사람을 위한 OS는 있지만 AI를 위한 OS는 없다. 기존 OS는 화면 중심이라 AI도 스크린샷과 좌표 클릭(computer use)에 의존하고, 이는 느리고 부정확하다.
- 기존 OS는 한 컴퓨터의 의존성을 모두가 공유한다. 병렬로 일하는 에이전트끼리 포트, DB, 패키지 버전, 메모리가 충돌한다.
- 사용자의 OS에서 AI를 돌리면 실험적인 작업을 하기 어렵다.

**핵심 가치**

1. 구조화 우선: API, CLI, 접근성 트리를 먼저 쓰고, 화면은 마지막 수단으로만 쓴다.
2. worktree 단위 격리: 코드뿐 아니라 네트워크, 의존성, 자원, 파일 시스템까지 worktree마다 따로 둔다.
3. 자율 해결: 실패 감지, 체크포인트, 검증, 롤백을 OS가 기본으로 제공한다.
4. 안전한 경계: 격리 환경 안은 자유롭게, 밖으로 나가는 행동은 사람의 승인을 받는다.

**이 문서를 읽는 법 (Claude Code용)**

- 이 문서는 구현의 기준이다. 문서와 다르게 구현해야 할 이유가 생기면 구현 전에 사람에게 묻는다.
- 15장의 마일스톤 순서대로 진행하고, 각 마일스톤의 수용 기준을 통과해야 다음으로 넘어간다.
- 16장의 작업 규칙을 항상 따른다.

## 2. 범위와 비목표

v0.1은 단일 사용자가 자기 서버 한 대에서 기존 CLI 에이전트(Claude Code, Codex 등)를 병렬로 돌리는 것까지를 범위로 한다.

**범위에 포함**

- Linux 커널 기반 서버용 OS 이미지 (물리 서버, VM, 클라우드)
- `agentd` 데몬과 `neurox` CLI (Rust)
- worktree 단위 격리, 체크포인트, 승인, 네트워크 통제
- 내장 MCP 서버와 시스템 스킬
- 헤드리스 가상 디스플레이에서의 GUI 앱 실행

**비목표 (v0.1에서 하지 않는다)**

- 자체 커널 개발 또는 Linux 커널 소스 수정. 기존 기능은 커널 설정으로만 켜다.
- 자체 AI 에이전트 루프 개발. 기존 CLI 에이전트를 붙여 쓴다.
- 사람용 데스크톱 환경(GNOME, KDE 등).
- AI에게 커널 메모리나 물리 메모리에 대한 직접 쓰기 권한 부여 (`/dev/mem`, 임의 커널 모듈). 저수준 실험은 2단계의 실험용 VM에서만 허용한다.
- 여러 사용자나 팀 단위 권한 관리.
- 자체 패키지 레시피 저장소 운영. 패키지는 기존 바이너리 소스에서 가져온다.
- 웹 UI, 모바일 앱. 필요하면 사용자 요청에 따라 나중에 붙인다.

## 3. 전체 아키텍처

사람은 SSH로 `agentd`에만 명령하고, 에이전트는 worktree 안에서만 실행된다. worktree에서 외부로 나가는 길은 `agentd`의 네트워크 프록시와 MCP 게이트웨이뿐이다.

&#91;embedded content: Neurox 아키텍처 · 4개 계층과 외부 서비스\]

강조된 두 상자가 외부로 통하는 유일한 출구다. CLI와 내장 MCP 서버는 같은 `agentd` API를 부른다.

## 4. 기술 스택과 베이스 OS

초기 베이스는 NixOS로 하고, 자체 구현은 전부 Rust로 작성한다. 베이스는 마일스톤이 진행되면서 하나씩 자체 구현으로 교체한다.

| 영역 | 선택 | 이유 |
| --- | --- | --- |
| 언어 | Rust (stable) | AI가 작성한 코드의 메모리 오류를 컴파일 단계에서 막는다. C급 성능. |
| 커널 | Linux 최신 LTS (6.x) | Landlock, cgroups v2, PSI, pidfd 등 필요한 기능이 모두 있다. GPU 드라이버(NVIDIA) 지원. |
| 초기 베이스 | NixOS | 시스템 전체가 설정 파일이라 AI가 수정하기 쉽고, diff로 검토되며, VM 테스트(`nixos-rebuild build-vm`, NixOS 테스트 프레임워크)로 스스로 검증할 수 있다. |
| 파일 시스템 | btrfs | 즉시 스냅샷과 롤백. worktree마다 subvolume. |
| 비동기 런타임 | tokio | 데몬의 동시 작업 관리. |
| 상태 저장 | SQLite | 단일 파일, 크래시 후 복구. |
| 내부 API | Unix 소켓 위 JSON-RPC (또는 gRPC) | CLI, MCP, 알림 연동이 같은 API를 부른다. |
| 에이전트 확장 표준 | MCP, Agent Skills (`SKILL.md`) | 어떤 에이전트를 붙여도 같은 도구와 스킬이 동작한다. |

**주요 Rust 크레이트 후보**: `sysinfo`, `procfs`, `nvml-wrapper`, `rustix`, `nix`, `landlock`, `seccompiler`, `aya`(eBPF, 2단계), `zbus`, `rusqlite`, `clap`, `serde`, `tracing`.

**베이스 교체 계획**: NixOS 위에서 `agentd`를 먼저 만들고, 이후 자체 경량 패키지 매니저 → init, 셸, 기본 도구 순서로 교체한다. 단계마다 항상 부팅 가능한 상태를 유지한다.

## 5. 사용할 커널 기능

커널은 수정하지 않는다. 아래 기능을 커널 설정에서 켜고, `agentd`가 AI용으로 묶어 쓴다.

**1단계 (처음부터 필수)**

| 기능 | 용도 | 비고 |
| --- | --- | --- |
| cgroups v2 | worktree별 CPU, 메모리, I/O 제한과 측정 | `memory.events`의 `oom_kill`로 OOM을 worktree 단위로 정확히 감지 |
| PSI | CPU, 메모리, I/O 압박 감지 | cgroup별로도 읽는다 |
| namespaces (mount, pid, net, user, uts, ipc) | worktree별 격리 | net namespace로 포트 충돌 제거, 네트워크 통제의 기반 |
| btrfs subvolume / 스냅샷 | 체크포인트와 롤백 | git이 못 잡는 빌드 산출물, 설치 파일까지 되돌린다 |
| Landlock | worktree 프로세스의 파일 경로 접근 제한 | root 없이 적용 가능 |
| seccomp | 시스템 호출 제한 | 예: `mount`, `kexec_load`, `init_module` 차단 |
| pidfd | 프로세스 추적 | PID 재사용으로 엉뚱한 프로세스를 건드리는 사고 방지 |
| `/proc`, `/sys`, `/dev/kmsg` | 상태 조회, 커널 메시지 | 하드웨어 오류, 드라이버 문제 감지 |

**2단계 (필요해지면 추가)**

| 기능 | 추가 조건 |
| --- | --- |
| eBPF (`aya`) | 에러 메시지만으로 원인을 못 찾는 경우가 반복될 때. 짧게 살다 죽는 프로세스, 시스템 호출, 파일 접근 추적 |
| fanotify / inotify | 파일 변경에 즉시 반응해야 할 때 |
| KVM | 커널이나 메모리를 직접 다루는 실험용 일회용 VM이 필요할 때 |
| Rust 커널 모듈 | 위 기능으로 불가능한 요구가 생겼을 때만. 사람의 승인 필수 |

**금지**: AI 프로세스에 `/dev/mem`, `/proc/kcore`, 임의 `ptrace`, 커널 모듈 로드 권한을 주지 않는다. 커널 lockdown과 `CONFIG_STRICT_DEVMEM`은 켜둔다.

## 6. agentd

`agentd`는 이 OS의 본체다. 항상 도는 데몬으로, 사람과 에이전트와 커널 사이에서 모든 규칙을 강제한다. 에이전트가 규칙을 지키길 기대하지 않고, 모든 외부 영향이 `agentd`를 거치게 만든다.

**책임**

1. worktree 생명주기: 생성, 격리 환경 구성, 에이전트 실행, 중지, 재개, 삭제
2. 체크포인트: 에이전트가 파일을 바꾸기 전과 위험 행동 전에 btrfs 스냅샷 + git 상태 저장
3. 상태 수집과 주입: 시스템 상태와 사건을 모아두고, 명령 실패 시 에러 출력에 관련 사건을 붙여 에이전트에게 전달
4. 승인 정책: 외부 영향 행동을 대기열에 넣고 사람의 결정을 기다림
5. MCP 게이트웨이: 모든 MCP 호출의 권한 검사, 비밀값 주입, 기록
6. 네트워크 프록시: worktree의 모든 나가는 트래픽을 허용 목록으로 통제
7. 자원과 비용: cgroup 한도, GPU 대기열, worktree별 비용 상한
8. 기록: 실행한 명령, 도구 호출, 변경 파일, 승인 이력을 worktree별로 저장
9. 알림: 완료, 실패, 승인 대기를 설정된 채널로 전송

**프로세스 모델**

- `agentd`는 systemd 서비스로 실행한다. 각 worktree의 에이전트는 별도 systemd 유닛(transient scope)과 cgroup에서 실행해, `agentd`가 재시작해도 작업이 끊기지 않게 한다.
- 에이전트는 PTY 안에서 실행한다. `neurox wt attach`는 이 PTY에 붙고 떼는 것이다 (tmux와 같은 방식).
- `agentd`와 에이전트는 같은 권한으로 돌지 않는다. 에이전트는 `agentd`를 종료하거나 설정을 바꿀 수 없어야 한다.

**상태 저장과 복구**

- 모든 worktree와 승인, 스냅샷, 비용 상태를 SQLite에 기록한다. 상태 변경은 트랜잭션 단위로 쓴다.
- 재시작 시 SQLite와 실제 cgroup, 프로세스 상태를 대조해 살아 있는 에이전트에 다시 붙고, 죽은 것은 `failed`로 표시한다.
- 서버 재부팅 후에는 진행 중이던 worktree를 `paused`로 두고 사용자가 `resume`하게 한다 (설정으로 자동 재개 가능).

**worktree 상태**

| 상태 | 의미 | 다음 상태 |
| --- | --- | --- |
| `creating` | 격리 환경, 의존성 준비 중 | `running`, `failed` |
| `running` | 에이전트 작업 중 | `waiting_approval`, `paused`, `done`, `failed`, `budget_exceeded` |
| `waiting_approval` | 사람의 승인 대기 | `running`, `paused` |
| `paused` | 사용자가 멈춤 또는 재부팅 | `running` |
| `budget_exceeded` | 비용 상한 도달 | `running` (상한 상향 시), `paused` |
| `failed` | 재시도 한도 초과 또는 복구 불가 | `running` (사람이 재개 시) |
| `done` | 검증 기준 통과 | (종료) |

**자율 해결 루프**

1. 에이전트가 명령을 실행하고 실패하면, `agentd`가 종료 코드, 출력 일부, 그 시점 전후의 시스템 사건(OOM, 디스크, 포트 충돌)을 묶어 에이전트에게 전달한다.
2. 에이전트는 수정 전에 체크포인트를 요청한다 (시스템 스킬이 이를 강제하고, `agentd`도 자동으로 찍는다).
3. 검증은 명령 결과(빌드, 테스트)로만 판단한다. `project.toml`의 `verify` 명령이 기준이다.
4. 같은 오류로 N번(기본 5) 실패하면 멈추고 사람에게 보고한다.

## 7. Worktree 격리 모델

worktree는 작업의 기본 단위다. git worktree 하나에 에이전트 하나가 붙고, 코드뿐 아니라 실행 환경 전체가 따로 있다. 일반 git worktree 도구가 공유하는 포트, DB, 패키지, 자원을 여기서는 공유하지 않는다.

| 구성 요소 | 구현 |
| --- | --- |
| 코드 | git worktree (브랜치 `neurox/<이름>`) |
| 파일 시스템 | btrfs subvolume 1개. 스냅샷 단위 |
| 의존성 | `project.toml` + `project.lock`로 구성한 패키지 프로필을 mount namespace에 bind mount |
| 프로세스 | pid namespace |
| 네트워크 | net namespace + veth. 나가는 트래픽은 `agentd` 프록시로만 |
| 사용자 | user namespace (안에서는 root처럼 보이지만 밖에서는 비특권) |
| 자원 | cgroup 1개. CPU, 메모리, PID 수 한도 |
| 권한 | Landlock(worktree 밖 경로 접근 금지) + seccomp |
| 화면 | 필요할 때만 헤드리스 디스플레이 1개 (10장) |
| 비밀값 | 없음. 필요한 값은 `agentd`가 호출 시점에만 주입 |

**규칙**

- worktree 이름은 `[a-z0-9-]`와 상하 구분자 `/`만 허용한다. `login-fix/tests`는 `login-fix`의 하위 worktree다.
- 하위 worktree는 상위의 브랜치에서 시작하고, 상위의 예산과 네트워크 정책을 넘을 수 없다.
- 여러 worktree가 같은 파일을 수정하면 `wt list`에서 경고한다.
- worktree 삭제 시 스냅샷은 보관 기간(기본 7일) 동안 남긴다.

## 8. 패키지 관리와 project.toml

패키지는 두 층으로 관리한다. 시스템 층은 NixOS 설정, 프로젝트 층은 자체 경량 패키지 매니저(초기에는 Nix flake로 대체 가능)다. 설정 언어는 Nix 언어가 아니라 TOML을 쓴다.

**경량 패키지 매니저가 갖출 것**

- 해시 기반 저장소: `/store/<해시>-<이름>-<버전>/`
- 잠금 파일: `project.lock`에 모든 패키지의 정확한 버전과 해시
- 프로젝트별 프로필: 필요한 패키지만 worktree에 bind mount
- 원자적 전환과 롤백: 프로필 심볼릭 링크 교체 + btrfs 스냅샷
- 가비지 컬렉션: 어떤 프로필도 참조하지 않는 저장소 항목 삭제

**패키지 출처**: 레시피를 직접 유지하지 않는다. 이미 빌드된 바이너리(Nix 바이너리 캐시, 공식 배포 파일 등)를 해시로 받아 저장소에 푼다. 언어별 패키지 매니저(cargo, pip, npm)는 그 안에서 그대로 쓴다.

**AI 모델 가중치**는 이 저장소에 넣지 않는다. 별도 캐시(예: Hugging Face 캐시)에 두고, `project.toml`에는 모델 이름과 리비전만 기록한다.

**project.toml 형식**

```toml
[project]
name = "myapp"
repo = "github.com/me/myapp"

[deps]
rust = "1.83"
postgresql = "16"
chromium = "*"            # GUI 자동화가 필요할 때

[verify]                   # '고쳤다'의 기준
build = "cargo build"
test  = "cargo test"

[resources]
memory = "8G"
cpus   = 4
gpu    = false

[budget]
default = "5usd"           # worktree당 기본 상한

[network]
allow = ["crates.io", "static.crates.io", "github.com"]
ask   = "*"

[mcp.github]
package = "github-mcp@1.4"
secrets = ["GITHUB_TOKEN"]
allow   = ["read_*"]
ask     = ["create_pr", "push"]

[skills]
include = ["system", "user"]
local   = ".agents/skills"

[memory]
file = ".neurox/NOTES.md"   # 프로젝트 메모, worktree마다 주입
```

`neurox project init`은 저장소를 분석해 이 파일의 초안을 만들고, 사람이 확인한 뒤 저장한다.

## 9. MCP와 스킬

MCP 서버와 스킬은 의존성의 한 종류로 다룬다. `project.toml`에 선언하고, worktree마다 격리하며, 형식은 업계 표준(MCP, Agent Skills)을 그대로 쓴다.

**내장 MCP 서버 (`neurox mcp serve`)**

모든 worktree에 기본으로 붙는다. CLI와 같은 기능을 도구로 노출한다.

| 도구 | 기능 | 승인 |
| --- | --- | --- |
| `system_state` | 자원, GPU, 최근 사건 요약 (JSON) | 자동 |
| `system_events` | 기간별 사건 목록 | 자동 |
| `processes` | 프로세스 목록 (worktree 범위) | 자동 |
| `snapshot_create` / `snapshot_rollback` | 체크포인트 | 자동 |
| `wt_create` / `wt_status` | 하위 worktree로 일 나누기 | 자동 (상위 예산 내) |
| `request_approval` | 사람에게 승인 요청 | - |
| `browser_open` / `browser_snapshot` / `browser_act` | 접근성 트리 기반 브라우저 조작 | 네트워크 정책을 따름 |
| `app_tree` | 데스크톱 앱의 접근성 트리 (AT-SPI) | 자동 |
| `screen_capture` | 가상 화면 스크린샷 (마지막 수단) | 자동 |

모든 결과는 구조화된 JSON으로 돌려준다. 텍스트 출력을 파싱하게 만들지 않는다.

**외부 MCP 서버**

- `project.toml`의 `[mcp.<이름>]`에 선언하고 경량 패키지 매니저로 설치한다. 버전은 `project.lock`에 고정한다.
- worktree의 격리 환경 안에서 실행한다.
- 새 외부 MCP 서버 추가는 항상 승인 대상이다.

**MCP 게이트웨이**

- 에이전트는 MCP 서버에 직접 연결하지 않는다. `agentd`가 중간에서 모든 호출을 받는다.
- 도구별 `allow` / `ask` / `deny` 정책을 적용한다. 글로브 패턴(`read_*`) 허용.
- 비밀값(토큰)은 `agentd`만 보관하고 MCP 서버 실행 시에만 주입한다. 에이전트 프로세스의 환경 변수와 파일 시스템에는 나타나지 않는다.
- 모든 호출(도구, 인자, 결과 요약, 승인 여부)을 기록한다.

**스킬**

형식은 Agent Skills 표준(폴더 + `SKILL.md`, `name`과 `description` 필수)을 따른다. 세 층으로 쌓는다.

| 층 | 위치 | 내용 |
| --- | --- | --- |
| 시스템 | OS 이미지에 포함 | 이 OS에서 일하는 법: 수정 전 체크포인트, 실패 시 `system_state` 먼저 확인, 검증은 `verify` 명령으로, 외부 행동은 승인 요청, 구조화 인터페이스 우선 |
| 사용자 | `~/.neurox/skills` | 사용자가 모든 프로젝트에 쓰는 규칙 |
| 프로젝트 | 저장소의 `.agents/skills` | 프로젝트 고유 절차 |

**에이전트별 설정 생성**

에이전트마다 MCP 설정 파일과 스킬 폴더 위치가 다르다. worktree를 만들 때 `agentd`가 `project.toml` 하나로 붙는 에이전트의 형식에 맞는 파일을 생성한다. 에이전트 어댑터는 플러그인 구조로 만들어 새 에이전트를 추가하기 쉽게 한다. v0.1 대상은 Claude Code와 Codex CLI다.

**AI가 스스로 늘리기**: 에이전트는 문제를 해결한 방법을 프로젝트 스킬이나 메모 파일로 제안할 수 있다. 스킬 추가와 수정은 에이전트 행동을 바꾸므로 승인 대상이다.

## 10. AI 인터페이스: 구조화 우선

AI는 화면 대신 구조를 본다. 사람용 데스크톱은 없고, GUI 앱은 worktree별 헤드리스 디스플레이에서만 실행한다.

**인터페이스 우선순위** (시스템 스킬에 명시)

1. API / CLI — 예: `gh`, REST API
2. 구조화된 UI — 웹: Playwright/CDP 접근성 스냅샷, 데스크톱 앱: AT-SPI, D-Bus
3. 화면(픽셀) — 스크린샷 + 좌표. 캔버스, 차트처럼 구조 정보가 없을 때만

**상태 자동 주입**

에이전트가 시작하거나 명령이 실패하면 `agentd`가 짧은 상태 요약을 넣어준다. 전체 로그나 프로세스 목록은 넣지 않고, 이상한 것만 강조한다. 더 필요하면 에이전트가 내장 MCP 도구로 조회한다.

```json
{
  "shell":  { "cwd": "~/projects/myapp", "last_cmd": "cargo build", "exit_code": 137 },
  "system": { "cpu": "23%", "mem": "14.2/16 GB", "disk": "/ 91%" },
  "gpu":    { "name": "RTX 4090", "vram": "22.1/24 GB" },
  "events": ["00:48 OOM kill: rustc (pid 4312, worktree login-fix)", "00:45 disk / exceeded 90%"]
}
```

상태 출처: `/proc`, `/sys`(`sysinfo`, `procfs`), NVML, cgroup `memory.events`와 PSI, journald, `/dev/kmsg`. 셸 훅(bash `PROMPT_COMMAND`, zsh `preexec`/`precmd`)으로 마지막 명령, 종료 코드, 현재 디렉터리를 기록한다.

**가상 디스플레이**

- GUI 앱이 필요한 worktree에만 헤드리스 디스플레이(헤드리스 Wayland 컴포지터 또는 Xvfb)를 띄운다.
- 브라우저 프로필(쿠키, 로그인)은 worktree별로 따로 둔다.
- AT-SPI 접근성 버스를 기본으로 켜고, 브라우저는 자동화 포트(CDP)를 worktree 내부에서만 열어 설치한다.
- GUI 라이브러리, 폰트, Mesa는 기본 OS에 넣지 않고 필요할 때 worktree에 설치한다.
- 사람이 보고 싶을 때만 `neurox screen capture`(스크린샷) 또는 `neurox screen view`(SSH 터널 위 VNC)로 꺼내 본다.

## 11. 보안: 승인, 네트워크, 비밀값

원칙은 하나다. worktree 안에서는 자유롭게, 밖으로 영향을 주는 행동은 승인을 받는다. 모든 강제는 에이전트가 아니라 `agentd`와 커널이 한다.

**위협 모델**: 에이전트는 실수하거나 프롬프트 인젝션으로 악의적인 지시를 따를 수 있다고 가정한다. 이 경우에도 소스 코드, 비밀값이 외부로 새거나 다른 worktree, 호스트 시스템이 손상되면 안 된다.

**승인이 필요한 행동 (기본 정책)**

| 행동 | 기본값 |
| --- | --- |
| git push, PR 생성, 병합 | ask |
| 허용 목록 밖 도메인으로의 네트워크 요청 | ask |
| 새 외부 MCP 서버 또는 연동(Slack 등) 추가 | ask |
| 스킬 추가, 수정 | ask |
| 시스템 층 변경(NixOS 설정, 서비스, 드라이버) | ask |
| 예산 상향 | ask |
| worktree 안의 파일 수정, 빌드, 테스트, 패키지 설치(허용 도메인) | allow |
| 스냅샷 생성, 롤백, 하위 worktree 생성 | allow |

승인 요청에는 무엇을, 왜, 어떤 권한으로 하는지와 diff를 반드시 넣는다. 사용자는 `neurox approve policy`로 정책을 바꿀 수 있다.

**네트워크 통제**

- worktree의 net namespace에는 `agentd` 프록시로 가는 경로만 있다. 직접 인터넷으로 나갈 수 없다.
- 프록시는 HTTP CONNECT의 호스트 이름으로 허용 여부를 판단한다. TLS는 풀지 않는다(v0.1).
- 기본 허용: 패키지 저장소, git 호스트, 설정된 모델 API. 나머지는 `ask`.
- 모든 요청(호스트, 시각, 허용 여부, 바이트 수)을 기록한다.
- DNS도 프록시를 통해서만 해석해 DNS 터널링으로 우회하지 못하게 한다.

**비밀값**

- API 키, 토큰, 에이전트 로그인 정보는 `agentd`만 보관한다. 저장 시 암호화하고 파일 권한은 `agentd` 전용으로 둔다.
- 에이전트 프로세스는 비밀값을 읽을 수 없다. 모델 API 호출도 가능하면 `agentd` 프록시가 인증 헤더를 붙이는 방식으로 한다.
- 에이전트 CLI가 인증 파일을 직접 읽어야 하는 경우, 해당 worktree에만 읽기 전용으로 넣고 환경 종료 시 제거한다. 이 예외는 어댑터마다 문서화한다.
- 로그와 상태 주입 내용에서 비밀값 패턴을 가린다.

**에이전트 로그인**

- `neurox agent login <에이전트>`로 한 번 로그인한다. 화면이 없으므로 기기 코드 방식 또는 API 키 방식을 지원한다.
- 구독 계정을 쓰는 경우 해당 서비스 약관을 확인하라는 안내를 로그인 화면에 표시한다.

## 12. CLI 명세

CLI 이름은 `neurox`다. `ai`(Builder.io AI Shell과 충돌), `nx`(Nx 빌드 도구와 충돌)는 쓰지 않는다. CLI는 `agentd`의 API를 부르는 얇은 클라이언트이고, 상태를 직접 들고 있지 않다.

**공통 규칙**

- `명사 동사` 구조 (`neurox wt create`). 줄임말: `worktree` → `wt`, `snapshot` → `snap`, `system` → `sys`.
- 모든 명령은 `--json`을 지원한다. 사람은 표, 에이전트는 JSON을 받는다.
- 같은 기능을 내장 MCP 도구로도 노출한다.
- 종료 코드: 0 성공, 1 일반 오류, 2 잘못된 사용, 3 승인 거절, 4 예산 초과, 5 `agentd` 연결 실패.
- 되돌릴 수 없는 명령(`wt rm`, `sys rollback`)은 확인을 받는다. `--yes`로 생략.

**명령어 목록**

| 명령 | 기능 | 마일스톤 |
| --- | --- | --- |
| `wt create <이름> [프롬프트] [--agent] [--from] [--budget]` | worktree 생성 후 에이전트 시작 | M1 |
| `wt list` | 이름, 에이전트, 상태, 시간, 변경량, 비용, 파일 충돌 경고 | M1 |
| `wt attach <이름>` | 에이전트 PTY에 접속 / 분리(`Ctrl-b d`) | M1 |
| `wt send <이름> <메시지>` | 접속 없이 추가 지시 | M1 |
| `wt logs <이름> [--follow]` | 명령, 도구 호출, 결과 기록 | M1 |
| `wt stop` / `wt resume <이름>` | 멈추기 / 재개 | M1 |
| `wt rm <이름>` | 삭제 (스냅샷은 보관 기간 동안 유지) | M1 |
| `review diff <이름>` | 기준 브랜치 대비 변경 | M2 |
| `review comment <이름> <파일:줄> <내용>` | 줄 단위 피드백을 에이전트에 전달 | M2 |
| `review pr` / `review merge [--resolve] <이름>` | PR 생성 / 병합 (승인 대상) | M3 |
| `snap list` / `snap create` / `snap rollback <이름> [스냅샷]` | 체크포인트 | M2 |
| `approve list` / `show <id>` / `yes <id>` / `no <id>` | 승인 처리 | M3 |
| `approve policy [get\|set]` | 승인 정책 | M3 |
| `project init [저장소]` | `project.toml` 초안 생성 | M4 |
| `project deps add\|rm\|lock` | 의존성 | M4 |
| `project network allow\|ask\|deny <도메인>` | 네트워크 정책 | M3 |
| `project mcp add\|rm\|list` | MCP 서버 | M5 |
| `project skill add\|rm\|list` | 스킬 | M5 |
| `agent login\|logout\|list` | 에이전트 인증 | M1 |
| `screen capture` / `screen view <이름>` | 가상 화면 보기 | M6 |
| `sys status` / `sys events` / `sys usage` | 자원, 사건, 비용 | M2 |
| `sys gc` / `sys backup` / `sys update` / `sys rollback` | 운영 | M7 |
| `mcp serve` | 내장 MCP 서버 (stdio) | M5 |
| `config get\|set <키> [값]` | 사용자 설정 | M1 |

**출력 예시**

```
$ neurox wt list
NAME        AGENT   STATUS            TIME   CHANGES   COST
login-fix   claude  done              18m    +34 -8    $1.20
add-oauth   codex   waiting_approval   7m    +120 -3   $0.45   ⚠ src/auth.rs 도 login-fix가 수정
```

## 13. 설치와 초기 설정

설정은 설치 단계에서 끝낸다. 별도의 `setup` 명령은 없고, 설치 후 변경은 `neurox config`로 한다. 사용자는 설치가 끝나면 바로 `ssh` 접속 후 `neurox wt create`를 쓸 수 있어야 한다.

| 상황 | 방법 |
| --- | --- |
| USB / ISO 직접 설치 | 텍스트 설치 화면에서 디스크(btrfs 포맷), 네트워크, SSH 공개키(GitHub 아이디로 가져오기 가능), 기본 에이전트, API 키, 알림을 입력 |
| 클라우드 / VM 자동 배포 | `neurox.toml`을 cloud-init으로 전달. 첫 부팅 시 적용 |
| 이미지 직접 빌드 | `neurox-image create --config neurox.toml --out neurox.qcow2` |
| 설정 파일에 빠진 항목 | 첫 SSH 접속 때만 물어본다 |
| 이후 변경 | `neurox config set agent.default codex` |

```toml
# neurox.toml
[user]
name = "me"
ssh_keys = ["ssh-ed25519 AAAA..."]

[agent]
default = "claude"

[notify]
slack = false
```

**API 키는 `neurox.toml`에 넣지 않는다.** cloud-init 데이터는 클라우드 메타데이터에서 읽힐 수 있고, 설정 파일은 git에 올라갈 수 있기 때문이다. 대신 설치 화면 입력, 클라우드 비밀값 서비스 참조, 또는 첫 SSH 접속 시 입력 중 하나로 받는다. `neurox.toml`에 비밀값 형태의 값이 있으면 설치를 멈추고 경고한다.

## 14. 운영: 비용, GPU, 디스크, 업데이트, 백업

| 항목 | 동작 |
| --- | --- |
| 비용 상한 | worktree별 예산(`--budget`, 기본값은 `project.toml`). 80%에서 알림, 100%에서 `budget_exceeded`로 멈춤. 하위 worktree 비용은 상위에 합산 |
| 사용량 | `sys usage`: worktree별, 에이전트별, 기간별 토큰과 비용. 비용은 프록시를 지나는 모델 API 응답의 사용량으로 계산하고, 계산할 수 없는 에이전트는 "알 수 없음"으로 표시 |
| GPU | `gpu = true`인 worktree는 GPU 대기열에서 순서대로 배정. 로쯬 모델은 시스템 서비스 하나(vLLM 또는 llama.cpp 서버)로 띄워 공유 |
| 디스크 정리 | `sys gc`: 보관 기간이 지난 스냅샷, 참조 없는 패키지, 삭제된 worktree. 디스크 85% 초과 시 자동 실행 + 알림 |
| OS 업데이트 | A/B 방식. 새 버전을 옆에 설치하고 재부팅 시 전환. 부팅 실패 시 자동으로 이전 버전. 진행 중인 worktree가 있으면 끝날 때까지 기다리거나 사용자에게 물음 |
| 시스템 롤백 | `sys rollback`: 이전 OS 세대로 되돌림 (NixOS 세대 + 루트 btrfs 스냅샷) |
| 백업 | 작업 완료 시 원격 git 저장소로 브랜치 자동 push(옵션, 승인 정책을 따름). `sys backup`: 설정, `project.toml`, 스냅샷을 외부 저장소로 내보냄 |
| 알림 | 기본은 없음(SSH로 확인). 사용자가 요청하면 에이전트가 연동(Slack 등)을 설치하고, 설치는 승인 대상 |
| 작업 간 기억 | `[memory].file`(기본 `.neurox/NOTES.md`)을 worktree마다 주입. 에이전트는 끌날 때 추가할 내용을 제안하고, 사람이 검토 후 반영 |

## 15. 마일스톤과 수용 기준

순서대로 진행한다. 각 마일스톤은 수용 기준을 NixOS VM 테스트로 자동 검증해야 끝난 것으로 본다. 네트워크 격리와 에이전트 로그인은 나중에 넣으면 구조가 깨지므로 M1에 넣는다.

1. **M0 저장소와 부팅 이미지**
   - Cargo workspace: `agentd`, `neurox`(CLI), `neurox-core`(공유 타입, API 정의)
   - NixOS flake로 VM 이미지 빌드, btrfs 루트, SSH 활성화
   - 수용: `nix build` 후 VM이 부팅되고 SSH 접속, `agentd`가 떠 있고 `neurox --version` 동작. CI에서 VM 테스트 통과
2. **M1 worktree와 에이전트 실행**
   - `wt create/list/attach/send/logs/stop/resume/rm`, `agent login`, `config`
   - 격리: git worktree, btrfs subvolume, mount/pid/user/net namespace, cgroup, Landlock, seccomp
   - 네트워크: `agentd` 프록시만 통과, 고정 허용 목록 외에는 차단(승인 흐름은 M3)
   - 에이전트 어댑터: Claude Code
   - SQLite 상태 저장, `agentd` 재시작 후 복구
   - 수용: worktree 2개가 동시에 같은 포트(3000)로 서버를 띄워도 충돌하지 않음. 허용 목록 밖 도메인으로의 `curl`이 실패. worktree 밖 경로 쓰기 실패. `agentd`를 재시작해도 에이전트 프로세스가 살아 있고 `wt list`에 다시 나타남. SSH를 끊어도 작업이 계속됨
3. **M2 자율 해결 기반**
   - 상태 수집(`sysinfo`, cgroup `memory.events`, PSI, journald, `/dev/kmsg`), 셸 훅, 실패 시 컨텍스트 주입
   - 자동 체크포인트, `snap list/create/rollback`, `verify` 기준, 재시도 한도
   - `review diff/comment`, `sys status/events/usage`, 비용 상한
   - 수용: 메모리 한도를 넘는 빌드가 OOM으로 죽으면 에이전트가 받는 컨텍스트에 해당 OOM 사건이 포함됨. 롤백 후 파일과 빌드 산출물이 스냅샷 시점과 일치. 예산 초과 시 `budget_exceeded`로 멈춤
4. **M3 승인과 외부 행동**
   - 승인 대기열, `approve *`, 정책 파일, 네트워크 `ask` 흐름, `project network`
   - `review pr/merge`, 비밀값 저장소
   - 수용: push와 PR 생성은 승인 전에 절대 실행되지 않음. 에이전트 프로세스의 환경 변수와 파일 시스템 어디에도 비밀값이 없음. 거절 시 종료 코드 3
5. **M4 프로젝트 의존성**
   - `project.toml` / `project.lock` 파서와 검증, `project init`, `project deps`
   - 백엔드는 먼저 Nix flake 생성으로 구현하고, 인터페이스를 분리해 이후 자체 저장소로 교체
   - 수용: 버전이 다른 Python(3.11, 3.13)을 쓰는 worktree 2개가 동시에 동작. 같은 `project.lock`으로 다른 서버에서 같은 해시의 환경 생성
6. **M5 MCP와 스킬**
   - 내장 MCP 서버, MCP 게이트웨이, 외부 MCP 설치, 시스템 스킬, 에이전트별 설정 생성, Codex 어댑터
   - 수용: Claude Code와 Codex 각각에서 `system_state`와 `snapshot_create`가 동작. `ask` 도구 호출은 승인 전에 실행되지 않음. 모든 호출이 로그에 남음
7. **M6 구조화 UI**
   - worktree별 헤드리스 디스플레이, `browser_*`, `app_tree`, `screen_capture`, `screen capture/view`
   - 수용: 스크린샷 없이 접근성 스냅샷만으로 로그인 폼 작성과 제출이 됨. worktree 3개가 동시에 브라우저를 써도 프로필과 화면이 섞이지 않음
8. **M7 운영과 배포**
   - 설치 화면, cloud-init, `neurox-image`, A/B 업데이트, `sys gc/backup/update/rollback`, GPU 대기열, 알림 연동
   - 수용: 부팅이 실패하는 업데이트 후 자동으로 이전 버전으로 부팅. `neurox.toml`만으로 새 VM이 설정 완료 상태로 올라옴

**v0.1 이후 (미정)**: 자체 경량 패키지 저장소로 완전 교체, eBPF 추적, 실험용 KVM VM, init/셸/기본 도구의 자체 구현, 일반 Linux용 앱 형태 배포.

## 16. Claude Code 작업 규칙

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
