//! 파일을 안전하게 읽고 쓰는 도우미와, 시각을 파일에 적는 모양.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// 임시 파일에 다 쓴 뒤 이름을 바꿔, 쓰다 만 파일이 남지 않게 한다.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = with_suffix(path, ".switcher-tmp");
    fs::write(&temp, bytes)?;
    fs::rename(&temp, path)
}

/// 없으면 None, 잠겨서 못 읽으면 오류. 못 읽은 것을 "없음" 으로 보면 그 내용을 잃는다.
/// 다른 프로그램이 쓰거나 지우는 중인 파일도 읽는다.
pub fn read_or_none(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// 없는 파일을 지우는 것은 실패가 아니다.
pub fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// 원본이 없으면 대상도 지운다. 사본이 가진 파일 그대로 되돌아가게 한다.
pub fn copy_or_remove(source: &Path, target: &Path) -> io::Result<()> {
    if !source.is_file() {
        return remove_file(target);
    }

    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = with_suffix(target, ".switcher-tmp");
    fs::copy(source, &temp)?;
    fs::rename(&temp, target)
}

/// 파일이 바뀌면 달라지는 값(고친 시각과 크기). 파일이 없으면 None.
pub fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(path).ok().filter(|m| m.is_file())?;
    Some((meta.modified().ok()?, meta.len()))
}

/// 경로 끝에 글을 덧붙인다. 확장자를 바꾸지 않는다.
pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut text = path.as_os_str().to_owned();
    text.push(suffix);
    PathBuf::from(text)
}

/// 시각을 "2026-12-18T10:00:00.123456+09:00" 모양으로 적고 읽는다.
pub mod time_text {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::Time;

    pub fn to_text(time: &Time) -> String {
        time.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, false)
    }

    pub fn serialize<S: Serializer>(time: &Time, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&to_text(time))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Time, D::Error> {
        let text = String::deserialize(deserializer)?;
        Time::parse_from_rfc3339(&text).map_err(serde::de::Error::custom)
    }

    pub mod option {
        use super::*;

        pub fn serialize<S: Serializer>(time: &Option<Time>, serializer: S) -> Result<S::Ok, S::Error> {
            match time {
                Some(time) => serializer.serialize_str(&to_text(time)),
                None => serializer.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Time>, D::Error> {
            match Option::<String>::deserialize(deserializer)? {
                Some(text) => Time::parse_from_rfc3339(&text).map(Some).map_err(serde::de::Error::custom),
                None => Ok(None),
            }
        }
    }
}
