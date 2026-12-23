//! 공개 릴리스에서 새 버전을 찾고 내려받는다. 계정이나 사용량 요청의 인증 정보는 쓰지 않는다.

use std::ffi::c_void;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO,
};

use crate::http::{self, Http, WinHttp};
use crate::win::{hex_upper, path_wide, wide, Sha256};
use crate::{Error, Result, APP_VERSION};

const REPOSITORY: &str = "logsim5295/AI-Account-Switcher";
const ASSET: &str = "AIAccountSwitcher.exe";
const MAX_SIZE: u64 = 200 * 1024 * 1024;
const MAX_RELEASE_JSON: usize = 1024 * 1024;

/// 실행 파일의 버전 정보에 적힌 원래 파일 이름. 이전 버전의 업데이트 기능이 이 이름으로 같은 제품인지 확인한다.
pub const ORIGINAL_FILENAME: &str = "AIAccountSwitcher.dll";

/// 세 자리 버전.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self { major, minor, patch }
    }

    /// "1.2.3" 모양만 받는다. 앞에 0 을 붙였거나 자리 수가 다르면 None.
    pub fn parse(text: &str) -> Option<Self> {
        let mut numbers = text.split('.').map(|part| {
            let plain = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            part.parse::<u32>().ok().filter(|n| plain && *n <= i32::MAX as u32)
        });
        let version = Self::new(numbers.next()??, numbers.next()??, numbers.next()??);
        (numbers.next().is_none() && version.to_string() == text).then_some(version)
    }

    /// 이 프로그램의 버전.
    pub fn current() -> Self {
        Self::parse(APP_VERSION).expect("Cargo.toml 의 버전은 세 자리다")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppUpdate {
    pub version: Version,
    pub size: u64,
    pub sha256: String,
}

pub struct UpdateClient {
    http: Box<dyn Http>,
    // 내려받기는 오래 걸려도 된다. 따로 주지 않으면 http 를 그대로 쓴다.
    download_http: Option<Box<dyn Http>>,
}

impl UpdateClient {
    pub fn new(http: Box<dyn Http>) -> Self {
        Self { http, download_http: None }
    }

    pub fn github() -> Self {
        let agent = format!("AIAccountSwitcher/{APP_VERSION}");
        Self {
            http: Box::new(WinHttp::new(&agent, true, Duration::from_secs(15)).without_cookies()),
            download_http: Some(Box::new(WinHttp::new(&agent, true, Duration::from_secs(5 * 60)).without_cookies())),
        }
    }

    /// 새 버전이 없으면 None. 서버에 닿지 못했으면 `Error::Io` 다.
    pub fn check(&self, current: Version) -> Result<Option<AppUpdate>> {
        let url = format!("https://api.github.com/repos/{REPOSITORY}/releases/latest");
        let (head, json) = http::get_bytes(self.http.as_ref(), &url, &[], MAX_RELEASE_JSON)?;
        if !head.is_success() {
            return Err(Error::message(format!("릴리스 정보를 받지 못했습니다. (응답 {})", head.status)));
        }

        let release: Value = serde_json::from_slice(&json)?;
        let flag = |name: &str| release.get(name).and_then(Value::as_bool).ok_or_else(|| missing(name));
        if flag("draft")? || flag("prerelease")? {
            return Ok(None);
        }

        let tag = release.get("tag_name").and_then(Value::as_str).unwrap_or_default();
        let version = tag
            .strip_prefix('v')
            .and_then(Version::parse)
            .ok_or_else(|| Error::message("릴리스 버전 형식을 확인할 수 없습니다."))?;
        if version <= current {
            return Ok(None);
        }

        let assets = release.get("assets").and_then(Value::as_array).ok_or_else(|| missing("assets"))?;
        for file in assets {
            let text = |name: &str| file.get(name).and_then(Value::as_str);
            if text("name") != Some(ASSET) || text("state") != Some("uploaded") {
                continue;
            }

            let size = file.get("size").and_then(Value::as_u64).unwrap_or(0);
            let hash = text("digest").and_then(|digest| digest.strip_prefix("sha256:"));
            if let Some(hash) = hash.filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())) {
                if size > 0 && size <= MAX_SIZE {
                    return Ok(Some(AppUpdate { version, size, sha256: hash.to_owned() }));
                }
            }
        }
        Err(Error::message("검증할 수 있는 실행 파일이 릴리스에 없습니다."))
    }

    /// API 응답에 든 주소를 열지 않고, 확인한 버전의 정해진 파일만 받는다.
    /// destination 에 이미 파일이 있으면 실패한다. cancel 이 켜지면 그만둔다.
    pub fn download(&self, update: &AppUpdate, destination: &Path, cancel: &AtomicBool) -> Result<()> {
        let url = format!("https://github.com/{REPOSITORY}/releases/download/v{}/{ASSET}", update.version);
        let mut output = fs::OpenOptions::new().write(true).create_new(true).open(destination)?;
        let mut hash = Sha256::new();
        let mut written = 0u64;
        let mut failure: Option<Error> = None;

        let http = self.download_http.as_ref().unwrap_or(&self.http);
        let result = http.get(&url, &[], &mut |head, chunk| {
            let problem = if cancel.load(Ordering::Relaxed) {
                Some(Error::message("업데이트를 그만뒀습니다."))
            } else if !head.is_success() {
                Some(Error::message(format!("실행 파일을 받지 못했습니다. (응답 {})", head.status)))
            } else if written + chunk.len() as u64 > update.size {
                Some(Error::message("다운로드 크기가 릴리스와 다릅니다."))
            } else {
                hash.update(chunk);
                written += chunk.len() as u64;
                output.write_all(chunk).err().map(Error::Io)
            };
            failure = problem;
            failure.is_none()
        });
        if let Some(failure) = failure {
            return Err(failure);
        }

        let head = result?;
        if !head.is_success() {
            return Err(Error::message(format!("실행 파일을 받지 못했습니다. (응답 {})", head.status)));
        }
        output.flush()?;
        if written != update.size || !hex_upper(&hash.finish()).eq_ignore_ascii_case(&update.sha256) {
            return Err(Error::message("실행 파일의 크기 또는 SHA-256이 릴리스와 다릅니다."));
        }
        Ok(())
    }
}

fn missing(name: &str) -> Error {
    Error::message(format!("릴리스 정보에 {name} 항목이 없습니다."))
}

/// 내려받은 파일이 이 제품의 그 버전인지 확인한다.
pub fn check_executable(path: &Path, version: Version) -> Result<()> {
    let info = FileVersion::read(path);
    let matches = info.as_ref().is_some_and(|info| {
        info.original_filename.as_deref() == Some(ORIGINAL_FILENAME)
            && (info.major, info.minor, info.build) == (version.major, version.minor, version.patch)
    });
    if matches {
        Ok(())
    } else {
        Err(Error::message("실행 파일의 제품 또는 버전이 릴리스와 다릅니다."))
    }
}

/// 실행 파일에 든 버전 정보.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileVersion {
    pub original_filename: Option<String>,
    pub major: u32,
    pub minor: u32,
    pub build: u32,
}

impl FileVersion {
    /// 버전 정보가 없는 파일이면 None.
    pub fn read(path: &Path) -> Option<Self> {
        let file = path_wide(path);
        // SAFETY: 0 으로 끝나는 글, 크기를 맞춘 버퍼. 돌려받은 포인터는 data 가 살아 있는 동안만 쓴다.
        unsafe {
            let size = GetFileVersionInfoSizeW(file.as_ptr(), null_mut());
            if size == 0 {
                return None;
            }
            let mut data = vec![0u8; size as usize];
            if GetFileVersionInfoW(file.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
                return None;
            }

            let query = |name: &str| -> Option<(*const c_void, usize)> {
                let mut pointer = null_mut();
                let mut length = 0u32;
                let found = VerQueryValueW(data.as_ptr().cast(), wide(name).as_ptr(), &mut pointer, &mut length) != 0;
                (found && !pointer.is_null() && length > 0).then_some((pointer.cast_const(), length as usize))
            };

            let (fixed, length) = query("\\")?;
            if length < std::mem::size_of::<VS_FIXEDFILEINFO>() {
                return None;
            }
            let fixed = std::ptr::read_unaligned(fixed.cast::<VS_FIXEDFILEINFO>());

            // 언어마다 따로 적혀 있다. 첫 언어의 것을 읽는다.
            let original_filename =
                query("\\VarFileInfo\\Translation").filter(|(_, length)| *length >= 4).and_then(|(pair, _)| {
                    let pair = std::ptr::read_unaligned(pair.cast::<[u16; 2]>());
                    let name = format!("\\StringFileInfo\\{:04x}{:04x}\\OriginalFilename", pair[0], pair[1]);
                    let (text, length) = query(&name)?;
                    let text = std::slice::from_raw_parts(text.cast::<u16>(), length);
                    Some(crate::win::from_wide(text))
                });

            Some(Self {
                original_filename,
                major: fixed.dwFileVersionMS >> 16,
                minor: fixed.dwFileVersionMS & 0xFFFF,
                build: fixed.dwFileVersionLS >> 16,
            })
        }
    }
}
