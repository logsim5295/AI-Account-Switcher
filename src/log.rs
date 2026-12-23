//! 데이터 폴더의 switcher.log 에 한 줄씩 적는다. 토큰 값은 적지 않는다.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

// 이 크기를 넘으면 옛 로그 하나만 남기고 새로 시작한다
const MAX_BYTES: u64 = 1024 * 1024;

static PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn init(data_dir: &Path) {
    let _ = fs::create_dir_all(data_dir);
    *PATH.lock().unwrap_or_else(|e| e.into_inner()) = Some(data_dir.join("switcher.log"));
}

pub fn write(message: impl AsRef<str>) {
    let guard = PATH.lock().unwrap_or_else(|e| e.into_inner());
    let Some(path) = guard.as_ref() else {
        return;
    };

    // 로그를 못 적어도 프로그램은 계속 돈다
    if fs::metadata(path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let mut old = path.clone().into_os_string();
        old.push(".old");
        let _ = fs::rename(path, old);
    }

    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = write!(file, "{stamp} {}\r\n", message.as_ref());
    }
}

/// `log!("[전환] 요청 대상={}", name)` 처럼 쓴다.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        $crate::log::write(format!($($arg)*))
    };
}
