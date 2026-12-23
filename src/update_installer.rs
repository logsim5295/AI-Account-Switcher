//! 내려받은 실행 파일로 이 프로그램을 바꾼다.
//!
//! 실행 중인 파일은 바꿀 수 없으므로, 지금 버전의 사본을 도우미로 띄워 이 프로세스가 끝난 뒤에 바꾸게 한다.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr::null;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

use crate::files::{self, with_suffix};
use crate::procs::{self, Proc};
use crate::update_client::{check_executable, AppUpdate, FileVersion, UpdateClient, ORIGINAL_FILENAME};
use crate::win::{self, hex_upper, is_id, last_error, new_id, path_wide, Sha256};
use crate::{dialogs, log, Error, Result};

const PRODUCT_NAME: &str = "AI Account Switcher";
const STARTUP_EVENT: &str = "Local\\AIAccountSwitcher.Update.";
const BACKUP_SUFFIX: &str = ".previous.exe";
const APPLY: &str = "--apply-update";
const UPDATED: &str = "--after-update";

const START_TIMEOUT: Duration = Duration::from_secs(30);
const PARENT_EXIT_TIMEOUT_MS: u32 = 30_000;

/// 새 버전을 내려받고 교체 도우미를 띄운다. 성공하면 이 프로세스는 곧 끝나야 한다.
pub fn install(client: &UpdateClient, update: &AppUpdate, cancel: &AtomicBool) -> Result<()> {
    let exe = std::env::current_exe()?;
    let id = new_id();
    let staged = staged_path(&exe, &id);
    let result = stage_and_hand_off(client, update, cancel, &exe, &id, &staged);
    if result.is_err() {
        delete_download(&staged);
    }
    result
}

fn stage_and_hand_off(
    client: &UpdateClient,
    update: &AppUpdate,
    cancel: &AtomicBool,
    exe: &Path,
    id: &str,
    staged: &Path,
) -> Result<()> {
    let stop_if_cancelled = || {
        if cancel.load(Ordering::Relaxed) {
            Err(Error::message("업데이트를 그만뒀습니다."))
        } else {
            Ok(())
        }
    };

    client.download(update, staged, cancel)?;
    check_executable(staged, update.version)?;
    stop_if_cancelled()?;

    // 지금 버전의 사본을 교체 도우미로 실행해, 이 프로세스가 끝날 때까지 기다리게 한다
    let backup = with_suffix(exe, BACKUP_SUFFIX);
    if backup.exists() {
        let ours =
            FileVersion::read(&backup).is_some_and(|v| v.original_filename.as_deref() == Some(ORIGINAL_FILENAME));
        if !ours {
            return Err(Error::message("백업할 위치에 다른 파일이 있습니다."));
        }
        files::remove_file(&backup)?;
    }
    fs::copy(exe, &backup)?;
    stop_if_cancelled()?;

    let pid = procs::current_pid().to_string();
    start_and_wait(&backup, id, APPLY, &[&pid, &update.sha256])
}

/// 교체 도우미로 실행됐으면 그 일을 하고 true 를 돌려준다. 계정 보관함이나 트레이는 건드리지 않는다.
pub fn try_apply(args: &[String]) -> bool {
    if args.first().map(String::as_str) != Some(APPLY) {
        return false;
    }
    let [_, id, pid, digest] = args else {
        return true;
    };
    let (Ok(parent_id), Ok(backup)) = (pid.parse::<u32>(), std::env::current_exe()) else {
        return true;
    };
    let backup_text = backup.to_string_lossy().into_owned();
    if !is_id(id) || !ends_with_ignore_case(&backup_text, BACKUP_SUFFIX) {
        return true;
    }

    let exe = PathBuf::from(&backup_text[..backup_text.len() - BACKUP_SUFFIX.len()]);
    let staged = staged_path(&exe, id);

    // 부른 쪽이 정말 바꿀 그 프로그램인지 확인하고, 시작했다고 알린다
    let parent_path = procs::path_of(parent_id);
    let is_parent = parent_path.as_deref().is_some_and(|path| path.eq_ignore_ascii_case(&exe.to_string_lossy()));
    if !is_parent {
        return true;
    }
    let parent = Proc::open(parent_id, parent_path.unwrap_or_default());
    if !win::signal_event(&format!("{STARTUP_EVENT}{id}")) {
        return true;
    }

    let mut parent_exited = false;
    let result = (|| -> Result<()> {
        parent_exited = parent.wait(PARENT_EXIT_TIMEOUT_MS);
        if !parent_exited {
            return Err(Error::message("기존 앱이 종료되지 않았습니다."));
        }

        if !hash_file(&staged)?.eq_ignore_ascii_case(digest) {
            return Err(Error::message("설치 전 파일 검증에 실패했습니다."));
        }
        replace(&exe, &staged, |path| start_and_wait(path, &new_id(), UPDATED, &[]))
    })();

    if let Err(error) = result {
        let message = format!(
            "업데이트를 완료하지 못했습니다.\n{error}\n\n이전 버전은 다음 위치에 있습니다.\n{}",
            backup.display()
        );
        dialogs::error(PRODUCT_NAME, &message);

        // 실패하면 안내한 백업 파일로 직접 복구한다
        if parent_exited && exe.exists() {
            let _ = start(&exe, &[]);
        }
    }
    delete_download(&staged);
    true
}

/// staged 를 exe 자리에 놓고 다시 시작한다. 다시 시작하지 못하면 이전 버전으로 되돌린다.
pub fn replace(exe: &Path, staged: &Path, restart: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    // SAFETY: 0 으로 끝나는 경로들
    let replaced =
        unsafe { ReplaceFileW(path_wide(exe).as_ptr(), path_wide(staged).as_ptr(), null(), 0, null(), null()) };
    if replaced == 0 {
        return Err(last_error().into());
    }

    let result = restart(exe);
    if result.is_err() {
        fs::copy(with_suffix(exe, BACKUP_SUFFIX), exe)?;
    }
    result
}

/// 업데이트 뒤에 다시 시작된 것이면, 기다리고 있는 교체 도우미에게 잘 떴다고 알린다.
pub fn signal_startup(args: &[String]) {
    if let [mode, id] = args {
        if mode == UPDATED && is_id(id) {
            win::signal_event(&format!("{STARTUP_EVENT}{id}"));
        }
    }
}

fn staged_path(exe: &Path, id: &str) -> PathBuf {
    with_suffix(exe, &format!(".{id}.download"))
}

fn ends_with_ignore_case(text: &str, suffix: &str) -> bool {
    text.len() >= suffix.len()
        && text.is_char_boundary(text.len() - suffix.len())
        && text[text.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

fn hash_file(path: &Path) -> io::Result<String> {
    use std::io::Read;

    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 81920];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(hex_upper(&hash.finish()));
        }
        hash.update(&buffer[..read]);
    }
}

fn start(exe: &Path, args: &[&str]) -> io::Result<Child> {
    let mut command = Command::new(exe);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(dir) = exe.parent() {
        command.current_dir(dir);
    }
    command.spawn()
}

// 띄운 프로세스가 이름 붙은 이벤트를 켤 때까지 기다린다
fn start_and_wait(exe: &Path, id: &str, mode: &str, args: &[&str]) -> Result<()> {
    let ready = win::create_event(&format!("{STARTUP_EVENT}{id}"))?;
    let mut all = vec![mode, id];
    all.extend_from_slice(args);
    let mut process = start(exe, &all)?;

    let started = Instant::now();
    while !ready.wait(0) {
        let exited = !matches!(process.try_wait(), Ok(None));
        if exited || started.elapsed() >= START_TIMEOUT {
            // 끝난 직후에 켰을 수도 있으니 한 번 더 본다
            if ready.wait(0) {
                break;
            }
            return Err(Error::Io(io::Error::other("업데이트 프로세스의 시작을 확인하지 못했습니다.")));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn delete_download(file: &Path) {
    if let Err(error) = files::remove_file(file) {
        log!("[업데이트] 임시 파일 삭제 실패 {error}");
    }
}
