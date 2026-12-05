//! Every text the installer shows, in English and Korean (ADR 0013
//! decision 3). `{name}` placeholders are filled by [`Msg::format`].

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Ko,
}

macro_rules! messages {
    ($($name:ident => $en:expr, $ko:expr;)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Msg { $($name),* }

        impl Msg {
            pub const ALL: &'static [Msg] = &[$(Msg::$name),*];

            pub fn text(self, lang: Lang) -> &'static str {
                match (self, lang) {
                    $(
                        (Msg::$name, Lang::En) => $en,
                        (Msg::$name, Lang::Ko) => $ko,
                    )*
                }
            }
        }
    };
}

impl Msg {
    /// The text with `{name}` replaced by the values of `args`.
    pub fn format(self, lang: Lang, args: &[(&str, &str)]) -> String {
        let mut text = self.text(lang).to_owned();
        for (name, value) in args {
            text = text.replace(&format!("{{{name}}}"), value);
        }
        text
    }
}

messages! {
    AppTitle => "Neurox OS installer", "Neurox OS 설치";
    HelpLine => "Enter: next  Esc: back  Arrows/Tab: move  F1: help",
                "Enter: 다음  Esc: 뒤로  화살표/Tab: 이동  F1: 도움말";
    HelpLineFirst => "Enter: next  Arrows: move  F1: help", "Enter: 다음  화살표: 이동  F1: 도움말";
    HelpLineProgress => "Alt+F3: full log  F1: help", "Alt+F3: 전체 로그  F1: 도움말";
    HelpLineDone => "Enter: reboot  F1: help", "Enter: 재부팅  F1: 도움말";
    HelpTitle => "Help", "도움말";
    HelpGeneral => "Every screen has a default: Enter alone moves on. Alt+F2 opens a rescue shell, Alt+F3 the installation log.",
                   "모든 화면에는 기본값이 있어 Enter만 눌러도 넘어갑니다. Alt+F2는 복구 셸, Alt+F3은 설치 로그입니다.";
    BusyTitle => "Please wait", "잠시 기다려 주세요";
    Yes => "Yes", "예";
    No => "No", "아니요";

    TitleLanguage => "Language", "언어";
    TitleCheck => "System check", "시스템 확인";
    TitleNetwork => "Network", "네트워크";
    TitleRemote => "Remote install", "원격 설치";
    TitleDisk => "Disk", "디스크";
    TitleUser => "User", "사용자";
    TitleKeys => "SSH keys", "SSH 키";
    TitleAgent => "Agent", "에이전트";
    TitleHost => "Host name and time zone", "호스트 이름과 시간대";
    TitleSummary => "Summary", "요약";
    TitleConfirm => "Erase the disk?", "디스크를 지울까요?";
    TitleProgress => "Installing", "설치 중";
    TitleFailed => "Installation failed", "설치 실패";
    TitleLog => "Installation log", "설치 로그";
    TitleSaveLog => "Save the log", "로그 저장";
    TitleDone => "Installation complete", "설치 완료";

    HelpLanguage => "Choose the language of the installer with the arrow keys.",
                    "화살표 키로 설치 프로그램의 언어를 고르세요.";
    HelpCheck => "This screen only checks the machine. Shortfalls are warnings; you can still install.",
                 "이 화면은 컴퓨터를 확인만 합니다. 부족한 점은 경고일 뿐이며 그래도 설치할 수 있습니다.";
    HelpNetwork => "The address comes from DHCP. Choose Refresh after plugging in a cable. Installing works without internet; only the GitHub key import needs it.",
                   "주소는 DHCP로 받습니다. 케이블을 연결했다면 새로 고침을 고르세요. 인터넷 없이도 설치할 수 있고, GitHub 키 가져오기만 인터넷이 필요합니다.";
    HelpRemote => "A remote session lets you paste keys and tokens from another computer with ssh. It exists only until the reboot.",
                  "원격 세션을 켜면 다른 컴퓨터에서 ssh로 접속해 키와 토큰을 붙여 넣을 수 있습니다. 재부팅하면 사라집니다.";
    HelpDisk => "Up/Down choose the disk. The whole disk is erased. Disks in use (such as the installation medium) are not offered.",
                "위/아래로 디스크를 고르세요. 디스크 전체가 지워집니다. 사용 중인 디스크(설치 매체 등)는 고를 수 없습니다.";
    HelpUser => "The name you log in with over SSH. There is no password.",
                "SSH로 로그인할 이름입니다. 비밀번호는 없습니다.";
    HelpKeys => "Type a GitHub user name and press Enter to import its keys, or paste a public key. Tab moves between fields; Delete removes the selected key.",
                "GitHub 사용자 이름을 입력하고 Enter를 누르면 키를 가져옵니다. 공개 키를 붙여 넣어도 됩니다. Tab으로 칸을 옮기고 Delete로 선택한 키를 지웁니다.";
    HelpAgent => "Up/Down choose the agent; Tab moves to the credential. The credential is optional and never shown or logged.",
                 "위/아래로 에이전트를 고르고 Tab으로 인증 정보 칸에 갑니다. 인증 정보는 선택 사항이며 화면이나 로그에 남지 않습니다.";
    HelpHost => "Tab switches between the host name and the time zone search. Up/Down choose the time zone.",
                "Tab으로 호스트 이름과 시간대 검색을 오갑니다. 위/아래로 시간대를 고르세요.";
    HelpSummary => "Check every answer. Esc goes back to change one; Enter installs after one more question.",
                   "모든 답을 확인하세요. 바꾸려면 Esc로 돌아가고, Enter를 누르면 한 번 더 물은 뒤 설치합니다.";
    HelpProgress => "The installation runs. Alt+F3 shows the full log.",
                    "설치가 진행 중입니다. Alt+F3에서 전체 로그를 볼 수 있습니다.";
    HelpFailed => "Retry runs the installation again. The log can be shown here or saved to a USB stick with a FAT file system.",
                  "다시 시도하면 설치를 처음부터 다시 합니다. 로그는 여기서 보거나 FAT 파일 시스템의 USB 메모리에 저장할 수 있습니다.";
    HelpDone => "Reboot now starts the installed system; the installation medium does not have to be removed.",
                "지금 재부팅하면 설치된 시스템으로 시작합니다. 설치 매체를 뺄 필요는 없습니다.";

    BusyRefresh => "Checking the system...", "시스템을 확인하는 중...";
    BusyGithub => "Fetching keys from GitHub...", "GitHub에서 키를 가져오는 중...";
    BusyRemote => "Starting the remote session...", "원격 세션을 시작하는 중...";
    BusyValidate => "Checking the answers...", "답을 확인하는 중...";
    BusyUsb => "Looking for USB sticks...", "USB 메모리를 찾는 중...";
    BusySaveLog => "Saving the log...", "로그를 저장하는 중...";
    BusyReboot => "Rebooting...", "재부팅하는 중...";

    LangPrompt => "Choose a language.", "언어를 고르세요.";
    KoreanUnavailable => "Korean (Hangugeo): not available on this console",
                         "한국어: 이 콘솔에서는 쓸 수 없습니다";
    LangNoCjk => "This text console cannot show Korean letters. Korean is offered on the graphical console and in the remote session (ssh).",
                 "이 텍스트 콘솔은 한글을 표시할 수 없습니다. 한국어는 그래픽 콘솔과 원격 세션(ssh)에서 쓸 수 있습니다.";

    StatusOk => "OK", "정상";
    StatusWarn => "Warning", "경고";
    CheckIntro => "The installer checked this computer.", "이 컴퓨터를 확인했습니다.";
    CheckBoot => "Boot mode", "부팅 방식";
    CheckMemory => "Memory", "메모리";
    CheckMemoryLow => "Less than 2 GB: the installation may fail or be slow.",
                      "2 GB 미만: 설치가 실패하거나 느릴 수 있습니다.";
    CheckDisk => "Disk", "디스크";
    CheckDiskValue => "{n} disk(s), largest {size}", "디스크 {n}개, 가장 큰 것 {size}";
    CheckDiskNone => "none", "없음";
    CheckDiskSmall => "No disk of 20 GB or more.", "20 GB 이상인 디스크가 없습니다.";
    CheckNetwork => "Network", "네트워크";
    CheckNetworkNone => "No network address. Installing works without internet; importing keys from GitHub needs it.",
                        "네트워크 주소가 없습니다. 인터넷 없이도 설치할 수 있지만 GitHub에서 키를 가져오려면 필요합니다.";
    CheckFooter => "Shortfalls are warnings only. Press Enter to continue.",
                   "부족한 점은 경고일 뿐입니다. 계속하려면 Enter를 누르세요.";

    NetIntro => "The network is set up automatically (DHCP).", "네트워크는 자동(DHCP)으로 설정됩니다.";
    NetNoInterface => "No network interface was found.", "네트워크 장치를 찾지 못했습니다.";
    NetUp => "up", "연결됨";
    NetDown => "down", "끊김";
    NetGateway => "Gateway", "게이트웨이";
    NetDns => "DNS", "DNS";
    NetStaticLater => "Static addresses: coming later. The installed system uses DHCP.",
                      "고정 주소: 다음 버전에서 지원합니다. 설치된 시스템은 DHCP를 씁니다.";
    NetContinue => "Continue", "계속";
    NetRefresh => "Refresh", "새로 고침";

    RemoteIntro => "Keys and tokens are hard to type here. You can continue the installation from another computer over SSH, with a one-time password. It works only until the reboot.",
                   "키와 토큰은 여기서 입력하기 어렵습니다. 다른 컴퓨터에서 일회용 비밀번호로 SSH 접속해 설치를 이어 갈 수 있습니다. 재부팅하기 전까지만 쓸 수 있습니다.";
    RemoteNo => "No, continue here", "아니요, 여기서 계속합니다";
    RemoteYes => "Yes, allow a remote session", "예, 원격 세션을 허용합니다";
    RemoteNeedsNetwork => "The remote session needs a network address.", "원격 세션에는 네트워크 주소가 필요합니다.";
    RemoteOn => "On the other computer, run:", "다른 컴퓨터에서 실행하세요:";
    RemotePassword => "One-time password:", "일회용 비밀번호:";
    RemoteStart => "Then start the installer in that window:", "접속한 뒤 그 창에서 설치 프로그램을 시작하세요:";
    RemoteEnds => "The session ends at the reboot. The installed system accepts SSH keys only.",
                  "세션은 재부팅하면 끝납니다. 설치된 시스템은 SSH 키로만 로그인할 수 있습니다.";
    RemoteContinue => "Press Enter to continue here instead.", "여기서 계속하려면 Enter를 누르세요.";
    RemoteFailed => "Could not start the remote session: {error}", "원격 세션을 시작하지 못했습니다: {error}";

    DiskIntro => "Choose the disk to install on. The whole disk is used.",
                 "설치할 디스크를 고르세요. 디스크 전체를 사용합니다.";
    DiskNone => "No disk to install on was found.", "설치할 디스크를 찾지 못했습니다.";
    DiskInUse => "This disk is in use (mounted) and cannot be chosen.", "이 디스크는 사용 중(마운트됨)이라 고를 수 없습니다.";
    DiskEmpty => "empty", "비어 있음";
    DiskPartitions => "{n} partition(s)", "파티션 {n}개";
    DiskInUseShort => "in use", "사용 중";
    DiskSmallShort => "under 20 GB", "20 GB 미만";
    DiskLayout => "Layout on {disk}:", "{disk}의 새 구성:";
    DiskEsp => "EFI system partition (vfat)", "EFI 시스템 파티션 (vfat)";
    DiskErased => "Everything on this disk will be erased.", "이 디스크의 모든 내용이 지워집니다.";
    OsWindows => "Windows", "Windows";
    OsLinux => "Linux", "Linux";
    OsMacos => "macOS", "macOS";
    OsNeurox => "Neurox OS", "Neurox OS";

    UserIntro => "The user you log in as over SSH. There is no password: you log in with your SSH key.",
                 "SSH로 로그인할 사용자입니다. 비밀번호는 없고 SSH 키로 로그인합니다.";
    UserLabel => "User name", "사용자 이름";
    UserRule => "Lowercase letters, digits, _ and -, up to 32; not root.",
                "영문 소문자, 숫자, _ 와 -, 32자까지. root는 안 됩니다.";
    UserInvalid => "Not a valid user name.", "올바른 사용자 이름이 아닙니다.";

    KeysIntro => "At least one SSH public key is needed: the installed system accepts SSH keys only.",
                 "SSH 공개 키가 하나 이상 필요합니다. 설치된 시스템은 SSH 키로만 로그인할 수 있습니다.";
    KeysGithubLabel => "GitHub user", "GitHub 사용자";
    KeysGithubHint => "Enter imports the keys of github.com/<user>.keys", "Enter를 누르면 github.com/<사용자>.keys의 키를 가져옵니다";
    KeysPasteLabel => "Public key", "공개 키";
    KeysPasteHint => "Paste one line: ssh-ed25519 AAAA... (easiest in the remote session)",
                     "한 줄을 붙여 넣으세요: ssh-ed25519 AAAA... (원격 세션에서 쉽습니다)";
    KeysList => "Keys ({n}):", "키 ({n}개):";
    KeysNone => "none yet", "아직 없음";
    KeysGithubSet => "GitHub user {id}: its keys are fetched again at the first boot.",
                     "GitHub 사용자 {id}: 첫 부팅 때 키를 다시 가져옵니다.";
    KeysAdded => "{n} key(s) added.", "키 {n}개를 추가했습니다.";
    KeysNeeded => "Add at least one key.", "키를 하나 이상 추가하세요.";
    KeyDuplicate => "That key is already in the list.", "이미 목록에 있는 키입니다.";
    KeySecret => "That looks like a private key or token, not a public key. Not used.",
                 "공개 키가 아니라 개인 키나 토큰으로 보입니다. 사용하지 않았습니다.";
    KeyInvalid => "Not a valid public key (expected: type, base64, comment).",
                  "올바른 공개 키가 아닙니다 (형식: 종류, base64, 설명).";
    GithubInvalid => "Not a GitHub user name.", "GitHub 사용자 이름이 아닙니다.";
    GithubNoKeys => "GitHub user {id} has no public keys.", "GitHub 사용자 {id}에게 공개 키가 없습니다.";
    GithubFailed => "Could not fetch keys from GitHub: {error}", "GitHub에서 키를 가져오지 못했습니다: {error}";
    GithubConfirmTitle => "Keys from GitHub", "GitHub의 키";
    GithubConfirm => "Keys of GitHub user {id}. Compare the fingerprints before adding them:",
                     "GitHub 사용자 {id}의 키입니다. 추가하기 전에 지문을 비교하세요:";

    AgentIntro => "The default agent of the installed system.", "설치된 시스템의 기본 에이전트입니다.";
    AgentClaude => "Claude Code", "Claude Code";
    AgentCodex => "Codex", "Codex";
    AgentShell => "Shell (no agent)", "셸 (에이전트 없음)";
    AgentNoCredential => "The shell needs no credential.", "셸에는 인증 정보가 필요 없습니다.";
    CredentialLabel => "Credential (hidden)", "인증 정보 (숨김)";
    CredAnthropicKey => "Recognised: Anthropic API key", "인식됨: Anthropic API 키";
    CredClaudeToken => "Recognised: Claude subscription token", "인식됨: Claude 구독 토큰";
    CredOpenAiKey => "Recognised: OpenAI API key", "인식됨: OpenAI API 키";
    CredUnknown => "Unrecognised form: check it", "알 수 없는 형식: 확인하세요";
    CredWrongAgent => "{kind}, but not for this agent", "{kind}, 하지만 이 에이전트용이 아닙니다";
    AgentClaudeHint => "Claude subscription: run `claude setup-token` on a computer with a browser and paste the token (sk-ant-oat...). Or paste an API key (sk-ant-api...).",
                       "Claude 구독: 브라우저가 있는 컴퓨터에서 `claude setup-token`을 실행해 나온 토큰(sk-ant-oat...)을 붙여 넣으세요. API 키(sk-ant-api...)도 됩니다.";
    AgentCodexHint => "Paste an OpenAI API key (sk-...).", "OpenAI API 키(sk-...)를 붙여 넣으세요.";
    AgentLater => "Empty: log in later with `neurox agent login {agent}`.",
                  "비워 두면 나중에 `neurox agent login {agent}`로 로그인합니다.";
    CredentialWhitespace => "The credential contains spaces.", "인증 정보에 공백이 있습니다.";
    CredentialShort => "The credential is too short.", "인증 정보가 너무 짧습니다.";

    HostLabel => "Host name", "호스트 이름";
    HostRule => "Letters, digits and -, up to 63 per part.", "영문자, 숫자와 -, 마디마다 63자까지.";
    HostInvalid => "Not a valid host name.", "올바른 호스트 이름이 아닙니다.";
    ZoneLabel => "Time zone", "시간대";
    ZoneSearch => "Search", "검색";
    ZoneNone => "No time zone matches.", "맞는 시간대가 없습니다.";

    SummaryIntro => "Check your answers.", "답을 확인하세요.";
    SumLanguage => "Language", "언어";
    SumDisk => "Disk", "디스크";
    SumErased => "erased", "지워짐";
    SumUser => "User", "사용자";
    SumKeysLabel => "SSH keys", "SSH 키";
    SumKeys => "{n} key(s)", "{n}개";
    SumAgent => "Agent", "에이전트";
    SumCredential => "Credential", "인증 정보";
    SumCredentialLater => "later", "나중에";
    SumCredentialGiven => "given (hidden)", "입력함 (숨김)";
    SumHost => "Host name", "호스트 이름";
    SumZone => "Time zone", "시간대";
    SumNetwork => "Network", "네트워크";
    SumRemote => "Remote", "원격 세션";
    SumOn => "on", "켜짐";
    SumOff => "off", "꺼짐";
    SummaryInstall => "Enter: install    Esc: change an answer", "Enter: 설치    Esc: 답 바꾸기";
    SummaryInvalid => "The answers cannot be installed: {error}", "이 답으로는 설치할 수 없습니다: {error}";

    ConfirmErase => "All data on {disk} will be erased.", "{disk}의 모든 데이터가 지워집니다.";
    ConfirmQuestion => "Install Neurox OS now?", "지금 Neurox OS를 설치할까요?";

    StepPartition => "Partitions", "파티션";
    StepFileSystems => "File systems", "파일 시스템";
    StepCopy => "Copying the system", "시스템 복사";
    StepBootLoader => "Boot loader", "부트 로더";
    StepSettings => "Settings", "설정";
    ProgressIntro => "Installing on {disk}. Do not turn off the computer.",
                     "{disk}에 설치하는 중입니다. 컴퓨터를 끄지 마세요.";
    LogTitle => "Log", "로그";
    LogEmpty => "The log is empty.", "로그가 비어 있습니다.";

    FailedAt => "The installation failed at: {step}", "설치가 실패한 단계: {step}";
    FailedUnknown => "The installation failed.", "설치가 실패했습니다.";
    FailedRetry => "Retry", "다시 시도";
    FailedBack => "Back to the summary", "요약으로 돌아가기";
    FailedShowLog => "Show the log", "로그 보기";
    FailedSaveLog => "Save the log to a USB stick", "로그를 USB 메모리에 저장";
    FailedShell => "Alt+F2: rescue shell    Alt+F3: installation log", "Alt+F2: 복구 셸    Alt+F3: 설치 로그";

    SaveLogIntro => "Choose a USB stick with a FAT file system:", "FAT 파일 시스템의 USB 메모리를 고르세요:";
    SaveLogNone => "No USB stick with a FAT file system was found. Insert one and choose Refresh.",
                   "FAT 파일 시스템의 USB 메모리가 없습니다. 꽂은 뒤 새로 고침을 고르세요.";
    SaveLogDone => "The log was saved as {file} on {device}.", "로그를 {device}에 {file}(으)로 저장했습니다.";
    SaveLogFailed => "Could not save the log: {error}", "로그를 저장하지 못했습니다: {error}";

    DoneIntro => "Neurox OS is installed on {disk}.", "Neurox OS를 {disk}에 설치했습니다.";
    DoneSsh => "After the reboot, log in from another computer:", "재부팅한 뒤 다른 컴퓨터에서 로그인하세요:";
    DoneAddress => "The address can change at the reboot; the console of the installed system shows it.",
                   "재부팅하면 주소가 바뀔 수 있습니다. 설치된 시스템의 콘솔 화면에 주소가 나옵니다.";
    DoneMedium => "The installation medium is ejected; you do not need to remove it.",
                  "설치 매체는 자동으로 꺼내지므로 직접 뺄 필요가 없습니다.";
    DoneReboot => "Reboot now", "지금 재부팅";
    Rebooting => "Rebooting...", "재부팅하는 중...";
    RebootFailed => "Could not reboot: {error}. Remove the medium and restart the computer.",
                    "재부팅하지 못했습니다: {error}. 매체를 빼고 컴퓨터를 다시 시작하세요.";
    AddressPlaceholder => "<address>", "<주소>";
}

/// Whether the terminal can show Hangul: `NEUROX_TUI_CJK=1` (set by the
/// launcher on kmscon) or `0` decides; otherwise any terminal but the
/// Linux VT (`TERM=linux`), e.g. an SSH session, is assumed to.
pub fn cjk_capable(cjk_env: Option<&str>, term: Option<&str>) -> bool {
    match cjk_env {
        Some("1") => true,
        Some("0") => false,
        _ => !matches!(term, None | Some("linux") | Some("dumb") | Some("")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholders(text: &str) -> Vec<String> {
        let mut out: Vec<String> = text
            .split('{')
            .skip(1)
            .filter_map(|s| s.split_once('}').map(|(name, _)| name.to_owned()))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn every_message_has_both_languages() {
        for msg in Msg::ALL {
            let en = msg.text(Lang::En);
            let ko = msg.text(Lang::Ko);
            assert!(!en.trim().is_empty(), "{msg:?} has no English text");
            assert!(!ko.trim().is_empty(), "{msg:?} has no Korean text");
            assert_eq!(
                placeholders(en),
                placeholders(ko),
                "{msg:?}: placeholders differ"
            );
            assert!(
                en.is_ascii(),
                "{msg:?}: the English text must be ASCII (Linux VT)"
            );
        }
    }

    #[test]
    fn korean_is_translated() {
        // Texts that are the same in both languages are names.
        let same: Vec<_> = Msg::ALL
            .iter()
            .filter(|m| m.text(Lang::En) == m.text(Lang::Ko))
            .collect();
        assert_eq!(
            same,
            [
                &Msg::NetDns,
                &Msg::OsWindows,
                &Msg::OsLinux,
                &Msg::OsMacos,
                &Msg::OsNeurox,
                &Msg::AgentClaude,
                &Msg::AgentCodex,
            ]
        );
    }

    #[test]
    fn formatting() {
        assert_eq!(
            Msg::ConfirmErase.format(Lang::En, &[("disk", "/dev/sda")]),
            "All data on /dev/sda will be erased."
        );
        assert_eq!(
            Msg::ConfirmErase.format(Lang::Ko, &[("disk", "/dev/sda")]),
            "/dev/sda의 모든 데이터가 지워집니다."
        );
    }

    #[test]
    fn cjk_detection() {
        assert!(cjk_capable(Some("1"), Some("linux")));
        assert!(!cjk_capable(Some("0"), Some("xterm-256color")));
        assert!(!cjk_capable(None, Some("linux")));
        assert!(!cjk_capable(None, None));
        assert!(cjk_capable(None, Some("xterm-256color")));
    }
}
