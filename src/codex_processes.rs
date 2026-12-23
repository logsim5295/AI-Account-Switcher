//! 실행 중인 Codex 를 찾고, 닫고, 다시 켠다.

use std::time::{Duration, Instant};

use crate::procs::{self, contains_ignore_case, file_name, Proc};
use crate::win::local_app_data;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexKind {
    None,
    DesktopApp,
    DesktopChild,
    Cli,
}

pub struct CodexProc {
    pub process: Proc,
    pub kind: CodexKind,
}

/// 스토어판 Codex 데스크톱 앱의 실행 ID. 실행 중인 앱에서 읽은 값이 있으면 그쪽을 쓴다.
pub const DEFAULT_APP_ID: &str = "OpenAI.Codex_2p2nqsd0c76g0!App";

// 스토어 앱이 설치되는 폴더 아래의 Codex 패키지 이름 머리. 본체와 런타임 패키지가 모두 이 이름으로 시작한다.
const PACKAGE_MARKER: &str = r"\WindowsApps\OpenAI.Codex";
const APP_PACKAGE_MARKER: &str = r"\WindowsApps\OpenAI.Codex_";
const DESKTOP_EXE: &str = "ChatGPT.exe";
const CLI_EXE: &str = "codex.exe";

// 강제 종료 뒤 프로세스가 사라지기를 기다리는 시간
const KILL_WAIT: Duration = Duration::from_secs(5);

/// 실행 파일 경로만 보고 Codex 인지 가린다.
pub fn classify(path: &str) -> CodexKind {
    let file = file_name(path);
    if contains_ignore_case(path, PACKAGE_MARKER) {
        let is_main = contains_ignore_case(path, APP_PACKAGE_MARKER) && file.eq_ignore_ascii_case(DESKTOP_EXE);
        return if is_main { CodexKind::DesktopApp } else { CodexKind::DesktopChild };
    }

    if file.eq_ignore_ascii_case(CLI_EXE) {
        CodexKind::Cli
    } else {
        CodexKind::None
    }
}

pub fn find() -> Vec<CodexProc> {
    let own = procs::current_pid();
    let mut found = Vec::new();
    for entry in procs::snapshot() {
        // 경로를 읽을 수 없는 프로세스(서비스 등)는 건드리지 않는다
        let Some(path) = (entry.pid != own).then(|| procs::path_of(entry.pid)).flatten() else {
            continue;
        };
        let kind = classify(&path);
        if kind != CodexKind::None {
            found.push(CodexProc { process: Proc::open(entry.pid, path), kind });
        }
    }
    found
}

pub fn describe(procs: &[CodexProc]) -> String {
    let mut parts = Vec::new();
    if procs.iter().any(|p| matches!(p.kind, CodexKind::DesktopApp | CodexKind::DesktopChild)) {
        parts.push("Codex 데스크톱 앱".to_owned());
    }
    let cli = procs.iter().filter(|p| p.kind == CodexKind::Cli).count();
    if cli > 0 {
        parts.push(format!("Codex CLI {cli}개"));
    }
    parts.join(", ")
}

/// 실행 중인 데스크톱 앱에서 실행 ID 를 읽는다.
pub fn find_app_id(procs: &[CodexProc]) -> Option<String> {
    procs.iter().filter(|p| p.kind == CodexKind::DesktopApp).find_map(|p| procs::read_app_id(p.process.pid))
}

/// 닫기를 먼저 요청하고, 남은 것은 강제로 끝낸다. 끝내 남으면 오류를 낸다.
pub fn close_all(procs: &[CodexProc], grace: Duration) -> Result<()> {
    // #01. 창을 가진 본체에 닫기를 요청한다
    let mut asked = false;
    for proc in procs.iter().filter(|p| p.kind == CodexKind::DesktopApp) {
        asked |= proc.process.close_main_window();
    }

    // #02. 스스로 끝나기를 기다린다
    if asked {
        wait_for_exit(procs, grace);
    }

    // #03. 남은 것은 강제로 끝낸다
    kill(procs);
    wait_for_exit(procs, KILL_WAIT);

    // #04. 그 사이에 새로 뜬 것까지 한 번 더 훑는다
    let left = find();
    if left.is_empty() {
        return Ok(());
    }

    kill(&left);
    wait_for_exit(&left, KILL_WAIT);
    if find().is_empty() {
        Ok(())
    } else {
        Err(Error::message("Codex 를 닫지 못했습니다. Codex 를 직접 닫은 뒤 다시 시도해 주세요."))
    }
}

/// 데스크톱 앱이 설치돼 있지 않으면 false.
pub fn launch_desktop(app_id: &str) -> bool {
    let family = app_id.split('!').next().unwrap_or(app_id);
    if !local_app_data().join("Packages").join(family).is_dir() {
        return false;
    }

    procs::start("explorer.exe", &[&format!(r"shell:AppsFolder\{app_id}")]);
    true
}

fn kill(procs: &[CodexProc]) {
    for proc in procs {
        // 이미 끝났거나 권한이 없는 프로세스는 넘어간다. 남았는지는 뒤에서 다시 훑어 확인한다.
        if !proc.process.has_exited() {
            proc.process.kill_tree();
        }
    }
}

fn wait_for_exit(procs: &[CodexProc], timeout: Duration) {
    let started = Instant::now();
    for proc in procs {
        let left = timeout.saturating_sub(started.elapsed());
        proc.process.wait(left.as_millis() as u32);
    }
}
