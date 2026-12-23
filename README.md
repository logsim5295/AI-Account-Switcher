<div align="center">

<a href="assets/intro.mp4">
  <img src="assets/intro.webp" width="880" alt="AI Account Switcher 사용 예시. Windows 트레이에서 Codex 계정별 사용량과 초기화 시각을 확인하고 개인 계정에서 회사 계정으로 전환한다.">
</a>

[16초 소개 영상 보기 (MP4 · 소리 포함)](assets/intro.mp4)

[![최신 릴리즈](https://img.shields.io/github/v/release/logsim5295/AI-Account-Switcher)](https://github.com/logsim5295/AI-Account-Switcher/releases/latest)
[![다운로드 수](https://img.shields.io/github/downloads/logsim5295/AI-Account-Switcher/total)](https://github.com/logsim5295/AI-Account-Switcher/releases)
[![테스트](https://github.com/logsim5295/AI-Account-Switcher/actions/workflows/test.yml/badge.svg)](https://github.com/logsim5295/AI-Account-Switcher/actions/workflows/test.yml)
[![라이선스: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
![Windows 10 | 11](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-lightgrey)

**Codex 와 Claude 의 사용량을 트레이에서 본다. 한도에 닿으면 다음 계정으로 넘어간다. 클릭 한 번이고, 다시 로그인하지 않는다.**

Codex(데스크톱 앱 · CLI), Claude 데스크톱 앱, 터미널 Claude Code 를 위한 Windows 트레이 프로그램이다.

[![Windows용 다운로드](https://img.shields.io/badge/Windows%EC%9A%A9_%EB%8B%A4%EC%9A%B4%EB%A1%9C%EB%93%9C-.exe-2ea44f?style=for-the-badge)](https://github.com/logsim5295/AI-Account-Switcher/releases/latest/download/AIAccountSwitcher.exe)

[설치](#설치) · [사용법](#사용법) · [꼭 알아 둘 것](#꼭-알아-둘-것) · [동작 방식](#동작-방식) · [데이터와 보안](#데이터와-보안) · [빌드](#빌드)

비공식 프로그램이다. OpenAI · Anthropic 과 관계가 없다.

</div>

---

- **계정 전환:** 계정을 등록해 두고 패널에서 고르면 앱을 닫고, 로그인을 바꾸고, 다시 켠다. 로그인은 계정마다 한 번만 한다.
- **사용량:** 등록한 모든 계정의 사용률과 초기화 시각을 한 화면에서 본다. 로그인하지 않은 계정 것도 보인다.
- **로그인은 이 PC 안에:** 보관한 로그인은 Windows 사용자 계정으로만 풀리게 잠겨 있고, 사용량을 물을 때 그 서비스의 주소로만 나간다.

## 설치

1. 위의 **Windows용 다운로드** 버튼으로 `AIAccountSwitcher.exe` 를 받는다.
2. 원하는 폴더에 두고 실행한다. 설치 과정이 없고 런타임을 따로 깔지 않아도 된다.
3. 작업표시줄 오른쪽 알림 영역에 아이콘이 생긴다. Windows 11 은 새 아이콘을 `^` 안에 숨기므로 끌어서 꺼내 둔다.

Windows 10 · 11(64비트)에서 돈다. Codex, Claude 데스크톱 앱, 터미널 Claude Code 중 이 PC 에서 쓰는 것만 패널에 보인다.

서명하지 않은 프로그램이라 처음 실행할 때 Windows 가 "PC 보호" 창을 띄울 수 있다. `추가 정보` → `실행` 을 누른다.
받은 파일은 릴리즈의 `SHA256SUMS.txt` 로 대조할 수 있다.

## 사용법

아이콘을 누르면 패널이 뜬다.

1. 지금 로그인된 계정이 `등록 안 된 로그인` 카드로 보인다. `등록` 을 누른다.
2. `계정 추가` 를 누르고 서비스를 고른다. 로그인 화면(Claude Code 는 터미널)이 열리고, 다른 계정으로 로그인하면 자동으로 등록된다.
3. 그 뒤로는 계정 카드를 누르면 그 계정으로 바뀐다.

| 자리 | 하는 일 |
|---|---|
| 계정 카드 | 누르면 전환한다. 사용률 막대와 초기화 시각이 보인다. 막대는 70% 부터 노란색, 90% 부터 빨간색이다 |
| 카드의 `⋯` | 이름을 바꾸거나 보관한 로그인을 지운다 |
| 새로 고침 | 모든 계정의 사용량을 지금 다시 받는다 |
| 설정 | Windows 시작 시 실행, 화면 모드, 데이터 폴더, 업데이트 확인, 종료 |
| 트레이 아이콘 | 실행 파일과 같은 리본 아이콘이 표시된다. 마우스를 올리면 서비스별 계정과 사용량이 보인다 |

새 버전이 나오면 Windows 알림으로 알린다. 받겠다고 한 경우에만 내려받아 검증한 뒤 같은 자리에 설치하고 다시 시작한다.

## 꼭 알아 둘 것

- **앱 안에서 로그아웃하지 않는다.** Codex 의 로그아웃, Claude 메뉴의 로그아웃, Claude Code 의 `/logout` 은 그 로그인을 서버에서 끊어 보관한 사본까지 못 쓰게 만들 수 있다. 계정을 더할 때는 패널의 `계정 추가` 를 쓴다.
- **전환하면 그 앱을 닫는다.** 진행 중이던 작업이 끊기므로 작업이 끝난 뒤에 전환한다. Claude Code 의 대화는 `claude --resume` 으로 이어 갈 수 있다.
- **오래 안 쓴 계정은 `로그인 갱신 필요` 로 보인다.** 그 계정으로 전환하면 앱이 갱신한다. 앱이 로그인을 요구하면 다시 로그인한다.
- **서비스가 방식을 바꾸면 멈춘다.** 로그인 파일의 구성과 사용량 주소는 공개된 규격이 아니다. 바뀌면 전환을 그만두고 알리거나 사용량이 `조회 실패` 로 보인다. 그때는 새 버전을 기다린다.
- **계정을 여럿 쓰는 것이 약관에 맞는지는 각 서비스가 정한다.** 쓰기 전에 확인한다.

<details>
<summary>대상이 아닌 경우와 서비스별 참고</summary>

- API 키로 로그인한 Codex 계정은 사용량이 보이지 않는다. API 키나 클라우드 제공자(Bedrock 등)로 쓰는 Claude Code 는 대상이 아니다.
- Codex 가 로그인 정보를 Windows 자격 증명 저장소에 두도록 설정돼 있으면 동작하지 않는다.
- npm 으로 설치해 `node.exe` 로 도는 Claude Code 는 찾지 못한다. 전환 전에 직접 닫는다.
- 터미널 Claude Code 는 실제 계정 둘로 전환해 보는 확인을 아직 하지 못했다.
- Claude 데스크톱 앱의 Code 탭은 데스크톱 앱의 로그인을 쓴다. 터미널 Claude Code 의 계정과는 따로 바뀐다.
- Claude 는 Code 탭의 대화 목록을 계정별로 따로 둔다. 다른 계정의 대화는 그 계정으로 돌아가면 다시 보인다.
- `CODEX_HOME`, `CLAUDE_CONFIG_DIR` 환경 변수가 있으면 그 폴더의 로그인 파일을 쓴다.

</details>

## 동작 방식

계정마다 로그인을 보관해 두었다가, 고른 계정의 것으로 바꿔 끼운다.
앱이 켜진 채로 바꾸면 앱이 메모리에 든 옛 계정 값으로 덮어쓰므로, 닫아도 되는지 묻고 닫은 뒤에 바꾼다.

| 서비스 | 바꿔 끼우는 것 | 그대로 두는 것 |
|---|---|---|
| Codex | `.codex\auth.json` | |
| Claude | `config.json` 의 로그인 항목 3개, `Network\Cookies` 쿠키 파일 | `config.json` 의 나머지 설정 |
| Claude Code | `.claude\.credentials.json` 의 `claudeAiOauth`, `.claude.json` 의 `oauthAccount` | 두 파일의 나머지 항목 |

- 떠나는 계정의 로그인은 전환할 때 다시 보관한다. 앱이 쓰는 동안 토큰을 갱신하기 때문이다.
- Claude 는 바꾸기 전에 파일 사본을 뜨고(최근 10개), 실패하면 그 사본으로 되돌린다.
- Codex 와 Claude 데스크톱 앱은 켜져 있었으면 다시 켠다. Claude Code 는 다시 켜지 않는다.

사용량은 지금 계정은 2분, 나머지는 10분마다 각 서비스에 묻는다.

| 서비스 | 묻는 주소 |
|---|---|
| Codex | `https://chatgpt.com/backend-api/wham/usage` |
| Claude · Claude Code | `https://api.anthropic.com/api/oauth/usage`, 계정 확인에 `/api/oauth/profile` |

## 데이터와 보안

모든 데이터는 `%USERPROFILE%\.ai-account-switcher\` 에 있다.

| 내용 | 보관 방식 |
|---|---|
| 계정 목록 (이름 · 이메일 · 요금제) | 토큰은 없다 |
| 계정별 로그인 사본 | Codex · Claude Code 는 Windows 사용자 계정으로만 풀리게 암호화한다. Claude 는 Claude 가 잠근 그대로 둔다 |
| Claude 전환 전 사본 | 최근 10개 |
| 설정, 마지막 사용량, 동작 기록 | 토큰 값은 적지 않는다 |

- 토큰은 위 표의 서비스 주소로만 나간다. 다른 주소로 넘기는 응답은 따라가지 않는다.
- 업데이트 확인과 다운로드는 GitHub 에 따로 요청하며, 계정 정보나 토큰을 보내지 않는다.
- 보관한 사본은 다른 PC 나 다른 Windows 사용자로 옮기면 풀리지 않는다.

지우려면 `Windows 시작 시 실행` 을 끄고 종료한 뒤, exe 와 위의 데이터 폴더를 지운다.

## 빌드

Rust(stable, `x86_64-pc-windows-msvc`)와 Visual Studio 의 C++ 빌드 도구 · Windows SDK 가 필요하다.

```powershell
cargo test
```

```powershell
cargo build --release
```

실행 파일은 `target\release\AIAccountSwitcher.exe` 에 만들어진다. 테스트는 임시 폴더와 가짜 응답만 쓰고, 실제 로그인 파일과 서버는 건드리지 않는다.
`v1.2.3` 같은 태그를 올리면 GitHub Actions 가 테스트한 뒤 exe 를 만들어 릴리즈에 붙인다.

Claude 쪽 방식은 [SnlperStripes/claude-account-switcher](https://github.com/SnlperStripes/claude-account-switcher)(Apache-2.0)를 참고해 새로 썼다. 라이선스는 [MIT](LICENSE)다.
