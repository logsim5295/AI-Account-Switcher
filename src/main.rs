//! AI Account Switcher 의 진입점.

#![windows_subsystem = "windows"]

use std::path::Path;
use std::time::{Duration, SystemTime};

use ai_account_switcher::account_store::AccountStore;
use ai_account_switcher::claude_code::{ClaudeCodeFiles, ClaudeCodeStore};
use ai_account_switcher::claude_desktop::ClaudeFiles;
use ai_account_switcher::claude_store::ClaudeStore;
use ai_account_switcher::tray_app::{self, App};
use ai_account_switcher::usage::{self, UsageCache, UsageMonitor};
use ai_account_switcher::{claude_processes, log, procs, update_installer, win, APP_VERSION};

const DATA_FOLDER: &str = ".ai-account-switcher";
const MUTEX_NAME: &str = "Local\\AIAccountSwitcher";

// 다시 시작이 끝없이 되풀이되지 않게, 이 시간 안에는 한 번만 한다
const RELAUNCH_GUARD: Duration = Duration::from_secs(30);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if update_installer::try_apply(&args) {
        return;
    }

    // Claude 안에서 시작됐으면 탐색기를 거쳐 밖에서 다시 시작한다
    if relaunch_outside_claude() {
        return;
    }

    // 알림 영역에 아이콘이 둘 뜨지 않게 하나만 실행한다
    let _mutex = match win::create_mutex(MUTEX_NAME) {
        Some((mutex, true)) => mutex,
        _ => return,
    };

    let profile = win::profile_dir();
    let codex_home = win::env_var("CODEX_HOME").map_or_else(|| profile.join(".codex"), Into::into);
    let data_dir = profile.join(DATA_FOLDER);

    log::init(&data_dir);
    std::panic::set_hook(Box::new(|info| log!("[오류] 처리 안 된 예외 {info}")));

    let shown = |dir: Option<&Path>| dir.map_or_else(|| "없음".to_owned(), |dir| dir.display().to_string());
    log!(
        "[시작] 버전={APP_VERSION} codexHome={} claude={} claudeCode={}",
        codex_home.display(),
        shown(ClaudeFiles::find().as_ref().map(|files| files.dir.as_path())),
        shown(ClaudeCodeFiles::find().as_ref().map(|files| files.dir.as_path())),
    );
    let codex = AccountStore::new(codex_home, &data_dir);
    let claude = ClaudeStore::new(data_dir.join("claude"), ClaudeFiles::find);
    let code = ClaudeCodeStore::new(data_dir.join("claude-code"), ClaudeCodeFiles::find);

    // 마지막으로 읽은 사용량은 파일에 두어, 다시 띄운 직후에도 보이게 한다
    let cache = UsageCache::shared(data_dir.join("usage.json"));
    let monitor =
        |fetch, parse, scope| UsageMonitor::new(usage::fetcher(fetch), parse).with_cache(cache.clone(), scope);
    let codex_usage = monitor(usage::http::fetch_codex, usage::parse, "codex");
    let claude_usage = monitor(usage::http::fetch_claude, usage::parse_claude, "claude");
    let code_usage = monitor(usage::http::fetch_claude, usage::parse_claude, "claude-code");

    let app = App::new(
        codex,
        codex_usage,
        claude,
        claude_usage,
        code,
        code_usage,
        usage::fetcher(usage::http::fetch_claude_profile),
    );
    tray_app::run(app, |app| {
        app.initialize_auto_start();
        update_installer::signal_startup(&args);
        app.start_update_check();
    });
    log!("[종료]");
}

fn relaunch_outside_claude() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    if !claude_processes::is_inside_claude() {
        return false;
    }

    let marker = std::env::temp_dir().join("ai-account-switcher-relaunched");
    let written = std::fs::metadata(&marker).and_then(|meta| meta.modified()).ok();
    let recently = written.is_some_and(|at| SystemTime::now().duration_since(at).is_ok_and(|age| age < RELAUNCH_GUARD));
    if recently || std::fs::write(&marker, []).is_err() {
        return false;
    }
    procs::start("explorer.exe", &[&exe.to_string_lossy()])
}
