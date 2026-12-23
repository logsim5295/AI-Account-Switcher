//! Codex 와 Claude 의 계정을 트레이에서 전환하고 사용량을 보여 주는 Windows 프로그램.

#![cfg(windows)]

pub mod account_store;
pub mod auth_file;
pub mod claude_code;
pub mod claude_desktop;
pub mod claude_processes;
pub mod claude_store;
pub mod codex_processes;
pub mod dialogs;
pub mod error;
pub mod files;
pub mod flyout;
pub mod gfx;
pub mod http;
pub mod log;
pub mod panel;
pub mod procs;
pub mod tray_app;
pub mod update_client;
pub mod update_installer;
pub mod updates;
pub mod usage;
pub mod win;

pub use error::{Error, Result};

/// 시각. 파일에는 지역 시각과 UTC 와의 차이를 함께 적는다.
pub type Time = chrono::DateTime<chrono::FixedOffset>;

/// 지금. 파일에 적었다가 다시 읽어도 같은 값이게 마이크로초 아래는 버린다.
pub fn now() -> Time {
    use chrono::SubsecRound;

    chrono::Local::now().fixed_offset().trunc_subsecs(6)
}

/// 세 자리 버전(예: 1.2.0).
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
