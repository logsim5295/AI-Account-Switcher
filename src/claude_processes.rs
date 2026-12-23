//! 실행 중인 Claude 데스크톱 앱과 터미널 Claude Code 를 찾고 끝낸다. Claude 는 다시 켠다.

use std::collections::HashSet;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_ENDSESSION,
};

use crate::claude_desktop::ClaudeFiles;
use crate::procs::{self, contains_ignore_case, has_ancestor, parent_ids, Proc};
use crate::win::local_app_data;
use crate::{Error, Result};

const EXE_NAME: &str = "claude.exe";
const PROCESS_NAME: &str = "claude";

const STORE_MARKER: &str = r"\WindowsApps\";
const STORE_APP_NAME: &str = "Claude";

// 끝내 달라고 한 뒤 스스로 끝나기를 기다리는 시간. 돌던 대화를 멈추느라 오래 걸릴 수 있다.
const QUIT_GRACE: Duration = Duration::from_secs(20);
const KILL_WAIT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(300);

// 프로세스가 사라진 뒤 쿠키 파일의 잠금이 풀리기를 기다리는 시간
const RELEASE_WAIT: Duration = Duration::from_millis(700);

const ENDSESSION_CLOSEAPP: isize = 0x1;
const SEND_TIMEOUT_MS: u32 = 2000;

/// 실행 파일 경로만 보고 Claude 데스크톱 앱인지 가린다.
/// 터미널용 Claude Code 도 claude.exe 라, 폴더에 resources\app.asar 가 있는 것만 데스크톱 앱으로 본다.
pub fn is_desktop_app(path: &str) -> bool {
    let path = Path::new(path);
    path.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case(PROCESS_NAME))
        && path.parent().is_some_and(|dir| dir.join("resources").join("app.asar").is_file())
}

// claude.exe 로 도는 모든 프로세스와 그 경로
fn all_claude() -> Vec<(u32, Option<String>)> {
    procs::snapshot()
        .into_iter()
        .filter(|e| e.exe.eq_ignore_ascii_case(EXE_NAME))
        .map(|e| (e.pid, procs::path_of(e.pid)))
        .collect()
}

pub fn find() -> Vec<Proc> {
    all_claude()
        .into_iter()
        .filter_map(|(pid, path)| path.filter(|p| is_desktop_app(p)).map(|p| Proc::open(pid, p)))
        .collect()
}

pub fn is_running() -> bool {
    all_claude().iter().any(|(_, path)| path.as_deref().is_some_and(is_desktop_app))
}

/// 스토어판의 실행 ID. 실행 중인 앱에서 읽고, 못 읽으면 설치 폴더 이름에서 만든다.
pub fn find_app_id(procs: &[Proc]) -> Option<String> {
    procs
        .iter()
        .find_map(|p| procs::read_app_id(p.pid))
        .or_else(|| procs.iter().find_map(|p| app_id_from_path(&p.path)))
}

/// ...\WindowsApps\Claude_버전_x64__게시자\app\Claude.exe 에서 "Claude_게시자!Claude" 를 만든다.
/// 스토어판이 아니면 None.
pub fn app_id_from_path(exe: &str) -> Option<String> {
    if !contains_ignore_case(exe, STORE_MARKER) {
        return None;
    }

    let package = Path::new(exe).parent()?.parent()?.file_name()?.to_str()?;
    let name_end = package.find('_').filter(|&at| at > 0)?;
    let publisher_start = package.rfind("__")?;
    Some(format!("{}_{}!{STORE_APP_NAME}", &package[..name_end], &package[publisher_start + 2..]))
}

/// Claude 를 끝낸다. 창 닫기 요청은 Claude 가 알림 영역으로 숨는 것으로 받아들이므로,
/// 설치 프로그램처럼 "Windows 가 앱을 닫는다" 고 알린다. 그러면 돌던 대화를 멈추고 스스로 끝난다.
/// 끝내 남으면 오류를 낸다.
pub fn quit() -> Result<()> {
    // #01. 끝내 달라고 알리고 기다린다
    let procs = find();
    if procs.is_empty() {
        return Ok(());
    }

    end_session(&procs.iter().map(|p| p.pid).collect());
    if wait_gone(QUIT_GRACE) {
        return Ok(());
    }

    // #02. 남은 것은 강제로 끝낸다. 자식까지 끝내면 Claude 의 터미널에서 띄운 다른 프로그램도 같이 죽는다.
    for proc in find() {
        proc.kill();
    }

    if wait_gone(KILL_WAIT) {
        Ok(())
    } else {
        Err(Error::message("Claude 를 닫지 못했습니다. Claude 를 직접 종료한 뒤 다시 시도해 주세요."))
    }
}

/// Claude 를 켠다. 스토어판은 실행 파일로 켤 수 없어 실행 ID 로 켠다. 켤 방법을 못 찾으면 false.
pub fn launch(exe: Option<&str>, app_id: Option<&str>) -> bool {
    let app_id = app_id.map(str::to_owned).or_else(|| match exe {
        Some(exe) => app_id_from_path(exe),
        None => installed_app_id(),
    });
    if let Some(app_id) = app_id {
        return procs::start("explorer.exe", &[&format!(r"shell:AppsFolder\{app_id}")]);
    }

    let local = local_app_data();
    let candidates = [
        exe.map(str::to_owned),
        local.join("AnthropicClaude").join("claude.exe").to_str().map(str::to_owned),
        local.join("Programs").join("Claude").join("Claude.exe").to_str().map(str::to_owned),
    ];
    candidates.iter().flatten().find(|path| Path::new(path).is_file()).is_some_and(|found| procs::start(found, &[]))
}

/// 이 프로그램이 Claude 앱 아래에서(예: Claude 안의 터미널에서) 시작됐는지.
/// Claude 는 끝날 때 자기가 띄운 프로그램도 끝내므로, 그대로 두면 전환 도중에 이 프로그램이 죽는다.
pub fn is_inside_claude() -> bool {
    let claude: HashSet<u32> = all_claude()
        .into_iter()
        .filter(|(_, path)| path.as_deref().is_some_and(is_desktop_app))
        .map(|(pid, _)| pid)
        .collect();
    !claude.is_empty() && has_ancestor(procs::current_pid(), &claude, &parent_ids(&procs::snapshot()))
}

/// 터미널이나 편집기 확장에서 도는 Claude Code. 데스크톱 앱과, 그 앱이 Code 탭용으로 띄운 것은 뺀다.
/// npm 으로 설치해 node.exe 로 도는 것은 찾지 못한다.
pub fn find_terminal() -> Vec<Proc> {
    let all = all_claude();
    let desktop: HashSet<u32> =
        all.iter().filter(|(_, path)| path.as_deref().is_some_and(is_desktop_app)).map(|(pid, _)| *pid).collect();
    let parents = parent_ids(&procs::snapshot());
    let desktop_data = ClaudeFiles::find().and_then(|f| f.dir.to_str().map(str::to_owned));

    all.into_iter()
        .filter(|(pid, path)| {
            !desktop.contains(pid)
                && is_terminal_path(path.as_deref(), desktop_data.as_deref())
                && !has_ancestor(*pid, &desktop, &parents)
        })
        .filter_map(|(pid, path)| path.map(|p| Proc::open(pid, p)))
        .collect()
}

/// 경로를 못 읽은 것과 데스크톱 앱의 데이터 폴더 안에 있는 것은 터미널용으로 보지 않는다.
pub fn is_terminal_path(path: Option<&str>, desktop_data_dir: Option<&str>) -> bool {
    let Some(path) = path else {
        return false;
    };
    if is_desktop_app(path) {
        return false;
    }
    match desktop_data_dir {
        Some(dir) => {
            let inside = format!("{}\\", dir.trim_end_matches('\\')).to_lowercase();
            !path.to_lowercase().starts_with(&inside)
        }
        None => true,
    }
}

pub fn is_terminal_running() -> bool {
    !find_terminal().is_empty()
}

/// 터미널 Claude Code 를 끝낸다. 콘솔 프로그램이라 창 닫기를 부탁할 길이 없어 바로 끝낸다.
pub fn kill_terminal(procs: &[Proc]) {
    for process in procs {
        process.kill_tree();
        process.wait(KILL_WAIT.as_millis() as u32);
    }
}

// 설치된 스토어판의 패키지 폴더 이름에서 실행 ID 를 만든다
fn installed_app_id() -> Option<String> {
    let prefix = format!("{}_", STORE_APP_NAME.to_lowercase());
    std::fs::read_dir(local_app_data().join("Packages"))
        .ok()?
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .find(|name| name.to_lowercase().starts_with(&prefix))
        .map(|family| format!("{family}!{STORE_APP_NAME}"))
}

fn end_session(process_ids: &HashSet<u32>) {
    unsafe extern "system" fn visit(window: HWND, param: LPARAM) -> i32 {
        let process_ids = &*(param as *const HashSet<u32>);
        let mut owner = 0u32;
        GetWindowThreadProcessId(window, &mut owner);
        if process_ids.contains(&owner) {
            let mut result = 0usize;
            SendMessageTimeoutW(
                window,
                WM_ENDSESSION,
                1,
                ENDSESSION_CLOSEAPP,
                SMTO_ABORTIFHUNG,
                SEND_TIMEOUT_MS,
                &mut result,
            );
        }
        1
    }

    // SAFETY: 콜백은 이 호출이 끝나기 전에만 불리고, 그동안 process_ids 는 살아 있다
    unsafe { EnumWindows(Some(visit), process_ids as *const HashSet<u32> as LPARAM) };
}

fn wait_gone(timeout: Duration) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if !is_running() {
            sleep(RELEASE_WAIT);
            return true;
        }
        sleep(POLL_INTERVAL);
    }
    false
}
