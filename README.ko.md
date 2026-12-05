# Neurox OS

[English](README.md) | **한국어**

AI 코딩 에이전트를 위한 서버 OS입니다. 사람은 SSH로 접속해 일을 맡기고,
에이전트는 격리된 **worktree** 안에서 스크린샷 대신 구조화된 인터페이스(API,
CLI, 접근성 트리)로 컴퓨터를 씁니다.

> **상태: v0.1 개발 중.** 마일스톤 M0~M7이 구현되어 각 NixOS VM 수용 테스트를
> 통과합니다. 설치 ISO는 빌드되지만, 실제 하드웨어에 설치해 보지는 않았습니다.
> 호환성이 깨지는 변경이 있을 수 있습니다.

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
| Worktree | git worktree + 전용 btrfs 서브볼륨, mount/pid/user/net 네임스페이스, 메모리·CPU·태스크 한도가 걸린 cgroup, Landlock, seccomp. SSH를 끊거나 `agentd`를 재시작해도 에이전트는 계속 돕니다. 에이전트는 하위 worktree로 일을 나눌 수 있습니다(깊이와 개수 제한). |
| 네트워크 | 모든 통신이 worktree별 프록시를 지나고, 호스트마다 `allow` / `ask` / `deny` 규칙이 적용됩니다. |
| 자율 해결 | 명령이 실패하면 시스템 상태(OOM kill, 디스크, PSI 압력, 커널 오류, GPU)를 자동으로 넣어 주고, 자동 체크포인트, `verify` 명령, 재시도 한도, 롤백을 제공합니다. |
| 승인과 비밀값 | 승인 대기열과 정책. 비밀값은 암호화되어 `agentd`만 보관하고 에이전트의 환경 변수나 파일에는 나타나지 않습니다. 승인 후 GitHub push/PR/병합. |
| 의존성 | `project.toml` / `project.lock`을 Nix로 풀어 worktree마다 읽기 전용으로 붙입니다(예: Python 3.11과 3.13 동시 사용). |
| MCP와 스킬 | 내장 MCP 서버(`neurox mcp serve`)가 시스템 상태, 스냅샷, 하위 worktree를 도구로 제공합니다. MCP 게이트웨이는 외부 MCP 서버를 별도 샌드박스에서 실행하고, 도구별 `allow`/`ask`/`deny`를 적용하고, 비밀값을 그 서버에만 주입하고, 모든 호출을 기록합니다. 스킬은 시스템/사용자/프로젝트 세 층(Agent Skills 형식)입니다. |
| 구조화 UI | worktree별 헤드리스 디스플레이, 접근성 스냅샷 기반 브라우저 도구(CDP), AT-SPI 기반 데스크톱 앱 도구, 사람용 `screen capture`와 `screen view`(SSH 위 VNC). |
| 에이전트 | Claude Code, Codex CLI 어댑터. 수동 작업용 `bash`. |
| 비용 | worktree별 토큰 사용량과 비용, 100%에 도달하면 멈추는 예산. |
| 설치와 업데이트 | 설치 ISO, 첫 부팅 때 `neurox.toml`로 설정되는 클라우드 이미지, 새 시스템이 부팅에 실패하면 이전 시스템으로 스스로 돌아오는 A/B 업데이트, `sys rollback`. |
| 운영 | `sys gc`(디스크 85% 초과 시 자동 실행), `sys backup`, `gpu = true` worktree를 위한 GPU 대기열. |
| 커널 보안 | 부팅이 끝나면 커널 모듈 로드를 잠그고, 커널 락다운을 `integrity` 모드로 켭니다. |

## 설치

### ISO로 설치 (USB 또는 VM)

```sh
nix build .#iso          # result/iso/neurox-installer-*.iso, 약 1.8 GB
```

ISO는 UEFI와 레거시 BIOS 모두로 부팅되고, DVD 드라이브·VM·USB 메모리 어디서나
씁니다. 보안 부팅(Secure Boot)은 꺼야 합니다(서명된 부팅은 v0.1 이후). 메모리
4 GB, 디스크 32 GB 이상을 권장합니다(2 GB, 20 GB 미만이면 설치 프로그램이
경고만 합니다). 설치할 것이 모두 ISO에 들어 있어 인터넷은 없어도 됩니다.

#### 설치 프로그램이 묻는 것

부팅 메뉴는 5초 뒤 **Install Neurox OS**로 시작하고, 화면에 설치 프로그램이
뜹니다. 모든 화면에 기본값이 있어 Enter만 눌러도 진행되고, 화살표 키로 선택을
바꿉니다.

1. 언어: English 또는 한국어.
2. 시스템 확인: 부팅 방식, 메모리, 디스크, 네트워크. 부족해도 경고만 합니다.
3. 네트워크: DHCP(받은 주소를 보여 줌). 고정 주소는 다음 버전에서 지원하고,
   설치된 시스템도 DHCP를 씁니다.
4. 원격 설치(선택): 다른 컴퓨터에서 `ssh nixos@<주소>`와 화면에 나온 일회용
   비밀번호로 접속한 뒤, 그 창에서 `sudo neurox-installer`를 실행해 이어서
   진행합니다. 콘솔에 붙여 넣기가 안 될 때(Proxmox 콘솔, 원격 KVM) SSH 키와
   토큰을 붙여 넣는 데 씁니다. 재부팅하면 사라집니다.
5. 디스크: 모델, 크기, 기존 파티션과 운영체제. 디스크 전체를 씁니다. GPT로
   부팅 파티션과 btrfs 파티션(`@root`, `@nix`, `@home`, `@var-lib-neurox`)을
   만듭니다.
6. 사용자 이름(기본 `neurox`). 비밀번호는 없고 SSH 키로만 로그인합니다.
7. SSH 키, 하나 이상: GitHub 사용자에게서 가져오거나(지문을 보여 주고 확인)
   공개 키를 붙여 넣습니다.
8. 기본 에이전트(Claude Code, Codex, 셸)와 인증 정보, 지금 또는 나중에.
   Claude 구독이라면 브라우저가 있는 컴퓨터에서 `claude setup-token`을 실행해
   나온 토큰을 붙여 넣습니다.
9. 호스트 이름과 시간대(기본 Asia/Seoul).
10. 요약. **설치**를 고르면 "/dev/sda의 모든 데이터가 지워집니다"를 한 번 더
    묻고, 예 / 아니요로 답합니다.
11. 진행 상황. 실패하면 어느 단계인지 보여 주고, 다시 시도·로그 보기·로그를
    USB에 저장을 고를 수 있습니다.
12. 완료. **지금 재부팅**은 다음 부팅을 설치한 디스크로 정하고 설치 매체를
    꺼냅니다. 손으로 뺄 필요가 없습니다.

설치 중 다른 콘솔: `Ctrl+Alt+F2`는 셸(사용자 `nixos`, 비밀번호 없이 `sudo`),
`Ctrl+Alt+F3`은 설치 로그, `Ctrl+Alt+F1`은 설치 프로그램으로 돌아갑니다.
한국어는 그래픽 콘솔이 있어야 보이고, 없으면 영어로만 진행합니다. 첫 콘솔이
검은 화면에 머물면 부팅 항목에 `neurox.basic_console`을 덧붙이거나(BIOS 메뉴는
`Tab`, UEFI 메뉴는 `e`) `Ctrl+Alt+F2`에서 `sudo neurox-installer`를 실행합니다.

재부팅하면 설치된 시스템의 콘솔에 주소, 접속 명령(예: `ssh neurox@192.168.0.23`),
처음 접속할 때 비교할 SSH 호스트 키 지문이 나옵니다. 접속해서
`neurox wt create`부터 시작하면 됩니다.

#### Proxmox VE

1. ISO 올리기: *노드 → local → ISO Images → Upload*.
2. *Create VM*:
   - **OS**: 올린 ISO, 게스트 OS 종류 *Linux*.
   - **System**: 머신 **q35**. BIOS는 **SeaBIOS**(기본값)나 **OVMF (UEFI)**
     둘 다 됩니다. OVMF라면 EFI 디스크를 추가하고 **Pre-Enroll keys**를
     끕니다(켜면 보안 부팅이 켜집니다). SCSI 컨트롤러 **VirtIO SCSI single**.
     **Qemu Agent**를 체크합니다. Neurox가 게스트 에이전트를 돌리므로 VM의
     *Summary*에 주소가 나오고 *Shutdown*이 동작합니다.
   - **Disks**: 32 GB 이상, **Discard** 켜기(btrfs가 비운 공간을 씬 스토리지에
     돌려줍니다).
   - **CPU**: 종류 **host**, 2코어 이상.
   - **Memory**: 4096 MB 이상.
   - **Network**: 사용하는 브리지(`vmbr0`)에 VirtIO.
3. VM을 시작하고 *Console*을 엽니다. 이 콘솔은 붙여 넣기가 안 되므로 SSH 키를
   GitHub에서 가져오거나, 원격 설치(4번 화면)를 켜고 내 컴퓨터에서 키와 토큰을
   붙여 넣습니다.

#### VirtualBox

1. *새로 만들기*: 종류 *Linux*, 버전 *Other Linux (64-bit)*, 메모리 4096 MB,
   CPU 2개 이상, 디스크 32 GB.
2. *설정 → 시스템*: **EFI 사용**은 켜도 꺼도 됩니다.
3. *설정 → 저장소*: 광학 드라이브에 ISO를 넣습니다.
4. *설정 → 네트워크*: **어댑터에 브리지**로 두면 내 네트워크에 바로 붙습니다.
   NAT라면 호스트 포트 2222를 게스트 포트 22로 넘기는 포트 포워딩 규칙을 만들고
   `ssh -p 2222 neurox@localhost`로 접속합니다.

#### USB 메모리 (실제 컴퓨터)

ISO를 파일이 아니라 디스크 이미지로 씁니다.

- Windows: **Rufus**, 물어보면 **DD 이미지 모드**를 고릅니다.
- Windows, macOS, Linux: **balenaEtcher**.
- Linux, macOS: `sudo dd if=neurox-installer-*.iso of=/dev/sdX bs=4M status=progress conv=fsync`
  (`/dev/sdX`는 파티션이 아니라 USB 메모리 전체).

보안 부팅을 끄고, 펌웨어의 부팅 메뉴(흔히 `F12`, `F11`, `Esc`)에서 USB로
부팅합니다.

#### 질문 없이 설치

자동 설치: 파일 시스템 라벨이 `NEUROXCFG`인 두 번째 USB 메모리(또는 디스크)에
`autoinstall.toml`을 넣어 두면, ISO가 아무것도 묻지 않고 설치한 뒤 재부팅합니다.
이 파일은 `neurox.toml`에 `[install]` 표를 더한 것입니다.

```toml
[install]
disk = "/dev/sda"               # 또는 "auto": 쓸 수 있는 디스크가 하나일 때
finish = "reboot"               # "reboot"(기본), "poweroff", "none"
credential_file = "claude.key"  # 선택, 같은 매체에 둔 파일

[user]
name = "me"
ssh_keys = ["ssh-ed25519 AAAA... me@laptop"]
```

`user-data` 첫 줄이 `#neurox-autoinstall`인 NoCloud `cidata` 볼륨도 됩니다
(자세한 내용은 [ADR 0013](docs/decisions/0013-installer-ux.md)). 설치 프로그램의
셸에서 일반 명령으로도 같은 일을 합니다.

```sh
sudo neurox-install --config neurox.toml --disk /dev/sda --api-key-file key.txt --yes
```

### 클라우드·VM 이미지

```sh
nix build .#qcow2        # 범용 이미지, 첫 부팅 때 설정
```

첫 부팅 때 cloud-init user data에서 `neurox.toml`을 읽습니다. `cidata` 라벨의
볼륨에 든 `user-data` 파일(TOML 자체, 또는 `#neurox-config` 다음에 TOML)이나
`169.254.169.254` 메타데이터 서비스를 씁니다. 설정을 이미지에 미리 넣으려면:

```sh
neurox-image create --config neurox.toml --out neurox.qcow2
```

### `neurox.toml`

```toml
[user]
name = "me"
ssh_keys = ["ssh-ed25519 AAAA..."]
github = "my-github-id"          # https://github.com/<id>.keys 의 키도 추가

[agent]
default = "claude"               # 또는 "codex", "shell"

[network]
allow = ["crates.io", "github.com"]

[resources]                      # worktree별 한도
memory = "8G"
cpus = 4

[system]
hostname = "neurox"
timezone = "Asia/Seoul"
update_flake = "github:noobnuby/neurox-os"
```

API 키는 `neurox.toml`에 넣지 않습니다. 비밀값처럼 보이는 값이 있으면 거부합니다.
키는 설치할 때 입력하거나, 첫 SSH 접속 후 `neurox agent login <에이전트>`로
넣습니다(첫 접속 때 한 번 안내가 나옵니다).

### 소스에서 VM으로 써 보기

Nix(flakes 사용)가 설치된 Linux가 필요하고, KVM을 강력히 권장합니다.
`nixos/hosts/neurox.nix`에 SSH 키(`neurox.sshKeys = [ "ssh-ed25519 ..." ];`)를 넣은 뒤:

```sh
nix build .#vm
./result/bin/run-neurox-vm
ssh -p 2222 neurox@localhost
```

### NixOS 모듈로 쓰기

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

## 둘러보기

```sh
neurox agent login claude          # API 키 입력 (agentd가 암호화해 보관)
cd ~/myrepo
neurox wt create login-fix "로그인 버그 고쳐줘" --agent claude
neurox wt list
neurox wt attach login-fix         # Ctrl-b d 로 분리
neurox review diff login-fix
neurox approve list
neurox sys status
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
| `sys update [--status]`, `sys rollback` | A/B 시스템 업데이트와 롤백 |
| `sys gc`, `sys backup --to DIR` | 디스크 정리, 설정·데이터베이스·프로젝트 백업 |
| `mcp serve`, `mcp log` | 내장 MCP 서버, MCP 호출 기록 |
| `screen capture/view` | worktree의 가상 화면 보기 |
| `config get/set` | 사용자 설정 |

## 업데이트

`neurox sys update`는 새 시스템을 빌드하거나(`--system <경로>`로 이미 빌드된 것을
받거나) **한 번만** 시도하는 부팅 항목으로 설치하고, 지금 시스템을 기본값으로
유지합니다. 재부팅 후 상태 검사(agentd와 SSH가 떠 있는지)를 통과하면 새 시스템이
기본값이 됩니다. 패닉이 나거나, 멈추거나, 검사에 떨어지면 다음 부팅은 다시 이전
시스템입니다. `neurox sys rollback`은 손으로 한 세대 전으로 되돌립니다. 실행 중인
worktree는 끝날 때까지 기다리거나, 멈추거나(`--stop`), 알려 줍니다(`--refuse`).

## 구조

```
사람 ── ssh ──> neurox (CLI) ──Unix 소켓 위 JSON-RPC──> agentd (root 데몬)
                                                          │
            ┌─────────────────────────────────────────────┤
            ▼                                             ▼
   worktree 샌드박스 (작업마다)                  상태: SQLite, 스냅샷, 비밀값,
   ├─ 에이전트 (Claude Code / Codex / bash)      승인, Nix 프로필, 업데이트,
   ├─ neurox mcp serve ── 에이전트 소켓 ──> agentd   GPU 대기열
   ├─ 네트워크 ── 프록시 ──> allow / ask / deny
   └─ Xvfb + Chromium (필요할 때)
```

| 경로 | 내용 |
| --- | --- |
| `crates/agentd` | 데몬: worktree, 샌드박스, 프록시, 승인, 비밀값, 스냅샷, 의존성, MCP 게이트웨이, 화면, 업데이트, gc, 백업, GPU 대기열 |
| `crates/neurox` | CLI와 내장 MCP 서버 |
| `crates/neurox-core` | CLI와 `agentd`가 공유하는 타입과 API, `neurox.toml` 모델 |
| `crates/adapters` | 에이전트별 설정 생성(Claude Code, Codex, shell) |
| `crates/provision` | `neurox-install`, `neurox-firstboot`, `neurox-image` |
| `crates/screen` | X 스크린샷 |
| `nixos/` | NixOS 모듈(기본 시스템, agentd, 업데이트, 첫 부팅, 이미지, 설치기) |
| `skills/system/` | 모든 에이전트가 받는 시스템 스킬 |
| `tests/vm/` | NixOS VM 테스트: 마일스톤마다 하나, M7은 세 개 |

## 문서

- [`docs/spec.md`](docs/spec.md) – 기술 명세.
- [`docs/decisions/`](docs/decisions) – 설계 결정 기록(ADR).
- [`CLAUDE.md`](CLAUDE.md) – 사람과 AI 기여자가 따르는 작업 규칙.

## 개발

크레이트는 Linux 전용입니다(PTY, 네임스페이스, Landlock). 커널을 락다운을 켠
설정으로 빌드하므로, 처음 Nix 빌드할 때 커널을 직접 컴파일합니다(바이너리 캐시
없음, 디스크 수 GB 필요).

```sh
nix develop
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

nix flake check -L                                         # 패키지 + 모든 VM 테스트
nix build -L .#checks.x86_64-linux.vm-m7-update --no-link  # VM 테스트 하나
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
- [x] M7 설치, cloud-init, `neurox-image`, A/B 업데이트, `sys gc/backup/update/rollback`, GPU 대기열, 커널 락다운
- [ ] 실제 하드웨어 설치, 실제 Claude Code / Codex 세션으로 시험
- [ ] v0.1 이후: 자체 경량 패키지 저장소, eBPF 추적, 보안 부팅

## 라이선스

[MIT](LICENSE-MIT) 또는 [Apache-2.0](LICENSE-APACHE) 중 선택해 쓸 수 있는
이중 라이선스입니다.
