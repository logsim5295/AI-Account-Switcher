//! Claude 데스크톱 앱의 파일 자리, config.json 다루기, 토큰 풀기, 설정 저널 처리.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::TimeZone;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use serde_json::Value;

use crate::auth_file::BearerToken;
use crate::files;
use crate::win::{aes_gcm_decrypt, base64_decode, hex_lower, local_app_data, roaming_app_data, sha256, unprotect};
use crate::{Error, Result};

/// config.json 에서 로그인한 계정에 딸린 항목. 나머지는 계정과 상관없는 앱 상태다.
pub const AUTH_KEYS: [&str; 3] = ["oauth:tokenCache", "oauth:tokenCacheV2", "lastKnownAccountUuid"];

pub const TOKEN_CACHE_KEY: &str = "oauth:tokenCacheV2";
pub const ACCOUNT_KEY: &str = "lastKnownAccountUuid";

// 모르는 로그인 항목을 가려내는 이름 머리
const TOKEN_CACHE_PREFIX: &str = "oauth:tokenCache";

/// Claude 데스크톱 앱의 데이터 폴더와 그 안의 로그인 관련 파일 자리.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeFiles {
    pub dir: PathBuf,
}

impl ClaudeFiles {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn config_path(&self) -> PathBuf {
        self.dir.join("config.json")
    }

    pub fn journal_path(&self) -> PathBuf {
        self.dir.join("config.json.journal")
    }

    pub fn local_state_path(&self) -> PathBuf {
        self.dir.join("Local State")
    }

    /// claude.ai 웹 로그인이 담긴 쿠키 파일. 앱이 켜져 있는 동안은 잠겨 있다.
    pub fn cookie_paths(&self) -> [PathBuf; 2] {
        let network = self.dir.join("Network");
        let folder = if network.is_dir() { network } else { self.dir.clone() };
        [folder.join("Cookies"), folder.join("Cookies-journal")]
    }

    /// 전환 전에 통째로 떠 두는 파일들.
    pub fn snapshot_paths(&self) -> Vec<PathBuf> {
        let [cookies, cookies_journal] = self.cookie_paths();
        vec![self.config_path(), self.journal_path(), cookies, cookies_journal]
    }

    /// 데이터 폴더를 찾는다. 스토어판은 버전에 따라 자리가 달라, config.json 이 가장 새것인 폴더를 고른다.
    /// 어디에도 config.json 이 없으면 None.
    pub fn find() -> Option<Self> {
        let local = local_app_data();
        let mut candidates: Vec<PathBuf> = sub_dirs(&local.join("Packages"), "claude_")
            .into_iter()
            .map(|d| d.join("LocalCache").join("Roaming").join("Claude"))
            .collect();
        candidates.extend(sub_dirs(&local.join("Claude-Data"), ""));
        candidates.push(roaming_app_data().join("Claude"));
        Self::newest(&candidates)
    }

    pub fn newest(candidates: &[PathBuf]) -> Option<Self> {
        let mut best: Option<(SystemTime, &PathBuf)> = None;
        for dir in candidates {
            let Some(written) =
                fs::metadata(dir.join("config.json")).ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok())
            else {
                continue;
            };
            if best.is_none_or(|(time, _)| written > time) {
                best = Some((written, dir));
            }
        }
        best.map(|(_, dir)| Self::new(dir))
    }

    /// 이 프로그램이 모르는 로그인 항목이 있으면 전환을 그만둔다. 아는 항목만 바꾸면 Claude 가 두 계정에 반씩 걸친다.
    /// Claude 가 마지막에 저장해 둔 저널도 다음 시작 때 config.json 에 들어가므로 함께 본다.
    pub fn check_sign_in_keys(&self) -> Result<()> {
        let mut names = Vec::new();
        if let Some(config) = files::read_or_none(&self.config_path())? {
            names.extend(JsonEntries::parse(&config)?.names().map(str::to_owned));
        }
        names.extend(journal::keys(self)?);

        let mut unknown: Vec<String> = Vec::new();
        for name in names {
            if name.starts_with(TOKEN_CACHE_PREFIX) && !AUTH_KEYS.contains(&name.as_str()) && !unknown.contains(&name) {
                unknown.push(name);
            }
        }
        if unknown.is_empty() {
            return Ok(());
        }

        Err(Error::Abort(format!(
            "Claude 가 이 프로그램이 모르는 방식({})으로 로그인을 보관하고 있어 전환을 그만뒀습니다.\n\
             아무것도 바꾸지 않았습니다. 프로그램을 새 버전으로 바꿔 주세요.",
            unknown.join(", ")
        )))
    }
}

// 이름이 prefix 로 시작하는 하위 폴더. 대소문자는 가리지 않는다.
fn sub_dirs(parent: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().is_dir() && e.file_name().to_string_lossy().to_lowercase().starts_with(prefix))
        .map(|e| e.path())
        .collect()
}

// ───────────── JSON 항목 ─────────────

const BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

/// 맨 위 항목의 순서와 값의 원래 글자를 그대로 지키는 JSON 객체.
/// config.json 에서 손댄 항목만 달라지게 한다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonEntries {
    items: Vec<(String, String)>,

    /// 항목 앞의 들여쓰기. None 이면 줄을 나누지 않고 붙여 적는다.
    indent: Option<String>,
}

impl Default for JsonEntries {
    fn default() -> Self {
        Self { items: Vec::new(), indent: Some("\t".into()) }
    }
}

struct RawItems(Vec<(String, String)>);

impl<'de> Deserialize<'de> for RawItems {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ItemsVisitor;

        impl<'de> Visitor<'de> for ItemsVisitor {
            type Value = RawItems;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON 객체")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<RawItems, A::Error> {
                let mut items = Vec::new();
                while let Some((name, raw)) = map.next_entry::<String, Box<RawValue>>()? {
                    items.push((name, raw.get().to_owned()));
                }
                Ok(RawItems(items))
            }
        }

        deserializer.deserialize_map(ItemsVisitor)
    }
}

impl JsonEntries {
    pub fn new() -> Self {
        Self::default()
    }

    /// JSON 객체가 아니면 오류.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        // Claude 는 맨 앞의 BOM 을 건너뛰고 읽는다
        let bytes = bytes.strip_prefix(BOM).unwrap_or(bytes);
        let RawItems(items) = serde_json::from_slice(bytes)?;
        let mut entries = Self::new();
        for (name, raw) in items {
            entries.set(&name, raw);
        }
        Ok(entries)
    }

    /// 읽은 파일의 들여쓰기대로 다시 적게 읽는다.
    pub fn parse_keeping_style(bytes: &[u8]) -> Result<Self> {
        let mut entries = Self::parse(bytes)?;
        entries.indent = detect_indent(bytes.strip_prefix(BOM).unwrap_or(bytes));
        Ok(entries)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(|(name, _)| name.as_str())
    }

    pub fn has(&self, name: &str) -> bool {
        self.items.iter().any(|(n, _)| n == name)
    }

    pub fn get_raw(&self, name: &str) -> Option<&str> {
        self.items.iter().find(|(n, _)| n == name).map(|(_, raw)| raw.as_str())
    }

    /// 값이 문자열이 아니거나 항목이 없으면 None.
    pub fn get_string(&self, name: &str) -> Option<String> {
        match serde_json::from_str(self.get_raw(name)?).ok()? {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn set(&mut self, name: &str, raw: impl Into<String>) {
        match self.items.iter_mut().find(|(n, _)| n == name) {
            Some(item) => item.1 = raw.into(),
            None => self.items.push((name.to_owned(), raw.into())),
        }
    }

    pub fn set_or_remove(&mut self, name: &str, raw: Option<&str>) {
        match raw {
            Some(raw) => self.set(name, raw),
            None => self.remove(name),
        }
    }

    pub fn remove(&mut self, name: &str) {
        self.items.retain(|(n, _)| n != name);
    }

    /// Claude 가 쓰는 모양대로 적는다. 기본은 탭 들여쓰기이고 끝 줄바꿈이 없다.
    pub fn to_bytes(&self) -> Vec<u8> {
        if self.items.is_empty() {
            return b"{}".to_vec();
        }

        let quoted = |name: &str| serde_json::to_string(name).expect("글은 언제나 JSON 으로 적을 수 있다");
        let text = match &self.indent {
            None => {
                let items: Vec<String> = self.items.iter().map(|(n, raw)| format!("{}:{raw}", quoted(n))).collect();
                format!("{{{}}}", items.join(","))
            }
            Some(indent) => {
                let lines: Vec<String> =
                    self.items.iter().map(|(n, raw)| format!("{indent}{}: {raw}", quoted(n))).collect();
                format!("{{\n{}\n}}", lines.join(",\n"))
            }
        };
        text.into_bytes()
    }
}

// 여는 괄호와 첫 항목 사이에 줄바꿈이 있으면 그 뒤의 공백이 들여쓰기다
fn detect_indent(bytes: &[u8]) -> Option<String> {
    let open = bytes.iter().position(|&b| b == b'{')?;
    let rest = &bytes[open + 1..];
    let end = rest.iter().position(|b| !b" \t\r\n".contains(b)).unwrap_or(rest.len());
    let gap = &rest[..end];
    let line = gap.iter().rposition(|&b| b == b'\n')?;
    Some(String::from_utf8_lossy(&gap[line + 1..]).into_owned())
}

// ───────────── 토큰 풀기 ─────────────

/// Claude 가 로그인 토큰을 잠근 방식을 푼다. 열쇠는 Local State 에 있고 Windows 사용자 계정으로 잠겨 있다.
/// 값은 "v10" + 12바이트 nonce + 암호문 + 16바이트 꼬리표(AES-256-GCM)다.
pub mod crypto {
    use super::*;

    pub const KEY_HEADER: &str = "DPAPI";
    pub const VALUE_HEADER: &str = "v10";
    pub const NONCE_SIZE: usize = 12;
    pub const TAG_SIZE: usize = 16;

    // 프로필과 사용량을 읽을 수 있는 토큰만 고른다
    const PROFILE_SCOPE: &str = "user:profile";

    pub fn load_key(local_state_path: &Path) -> Result<Vec<u8>> {
        let state: Value = serde_json::from_slice(&fs::read(local_state_path)?)?;
        let encoded = state
            .get("os_crypt")
            .and_then(|c| c.get("encrypted_key"))
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Crypto("Local State 에 열쇠가 없습니다.".into()))?;
        let blob =
            base64_decode(encoded).ok_or_else(|| Error::Crypto("Local State 의 열쇠를 읽을 수 없습니다.".into()))?;
        let locked = blob
            .strip_prefix(KEY_HEADER.as_bytes())
            .filter(|rest| !rest.is_empty())
            .ok_or_else(|| Error::Crypto("Local State 의 열쇠가 알던 모양이 아닙니다.".into()))?;
        unprotect(locked, None).map_err(|e| Error::Crypto(e.to_string()))
    }

    pub fn decrypt(key: &[u8], base64_value: &str) -> Result<Vec<u8>> {
        let unknown = || Error::Crypto("잠긴 값이 알던 모양이 아닙니다.".into());
        let data = base64_decode(base64_value).ok_or_else(unknown)?;
        let body = data
            .strip_prefix(VALUE_HEADER.as_bytes())
            .filter(|b| b.len() >= NONCE_SIZE + TAG_SIZE)
            .ok_or_else(unknown)?;

        let (nonce, rest) = body.split_at(NONCE_SIZE);
        let (cipher, tag) = rest.split_at(rest.len() - TAG_SIZE);
        aes_gcm_decrypt(key, nonce, cipher, tag).map_err(|e| Error::Crypto(e.to_string()))
    }

    /// 풀어 낸 토큰 묶음에서 그 계정의 가장 새 토큰을 고른다. 없으면 None.
    /// 항목 이름은 "acct:계정|클라이언트:조직:대상:권한" 모양이다.
    pub fn pick_token(plain_json: &[u8], account_uuid: &str) -> Result<Option<BearerToken>> {
        let root: Value = serde_json::from_slice(plain_json)?;
        let Some(entries) = root.as_object() else {
            return Ok(None);
        };

        let prefix = format!("acct:{account_uuid}|");
        let mut best: Option<(&str, i64)> = None;
        for (name, entry) in entries {
            if !name.starts_with(&prefix) || !name.contains(PROFILE_SCOPE) || !entry.is_object() {
                continue;
            }

            let token = entry.get("token").and_then(Value::as_str).unwrap_or_default();
            let expiry = entry.get("expiresAt").and_then(Value::as_f64).map_or(0, |ms| ms as i64);
            if !token.is_empty() && expiry > best.map_or(0, |(_, e)| e) {
                best = Some((token, expiry));
            }
        }

        Ok(best.map(|(token, expiry)| BearerToken {
            token: token.to_owned(),
            account_id: None,
            expires_at: chrono::Utc.timestamp_millis_opt(expiry).single().map(|t| t.fixed_offset()),
        }))
    }
}

// ───────────── 설정 저널 ─────────────

/// Claude 는 설정을 config.json.journal 에 먼저 적고 config.json 에 옮긴다.
/// 저널 첫 줄은 "자료의 SHA-256, 덮어쓸 config.json 의 SHA-256, ..." 이고 그 뒤가 자료다.
/// 옮기기 전에 꺼진 Claude 는 다음 시작 때, config.json 이 그때 그 파일일 때에만 저널을 반영한다.
pub mod journal {
    use super::*;

    const DIGEST_LENGTH: usize = 64;
    const NO_FILE: &str = "-";
    const NO_DIGEST: &str = ".";

    const SETTINGS_CHANGED: &str =
        "전환하는 사이에 Claude 가 다시 켜졌거나 설정을 저장해서 전환을 그만뒀습니다.\nClaude 가 켜진 뒤 다시 시도해 주세요.";

    const UNKNOWN_JOURNAL: &str =
        "Claude 의 설정 저널(config.json.journal)이 이 프로그램이 아는 모양이 아니라 전환을 그만뒀습니다.\n\
         아무것도 바꾸지 않았습니다. Claude 를 한 번 켰다가 다시 시도해 주세요.";

    pub fn changed_error() -> Error {
        Error::Abort(SETTINGS_CHANGED.into())
    }

    /// 남은 저널을 Claude 가 다음 시작 때 할 대로 처리한다. 전환이 config.json 을 고치기 전에 부른다.
    /// 맞는 저널은 config.json 에 반영하고, 나머지는 지운다. 반영했으면 applied 가 true 가 된다. 실패해도 그렇다.
    /// closed 는 Claude 가 아직 꺼져 있는지 답한다.
    pub fn settle(files: &ClaudeFiles, closed: &dyn Fn() -> bool, applied: &mut bool) -> Result<()> {
        *applied = false;

        // #01. 저널과 config.json 을 읽는다
        let journal_path = files.journal_path();
        let config_path = files.config_path();
        let Some(journal) = files::read_or_none(&journal_path)? else {
            return Ok(());
        };
        let mut config = files::read_or_none(&config_path)?;

        // #02. 첫 줄이 온전한데 모르는 모양이면 손대지 않는다. 지우면 Claude 의 마지막 저장을 잃는다.
        let torn = !journal.contains(&b'\n');
        if !torn && !is_known(&journal) {
            return Err(Error::Abort(UNKNOWN_JOURNAL.into()));
        }

        // #03. 읽은 뒤로 Claude 가 켜졌거나 파일이 달라졌으면 그만둔다
        let as_read = |config: &Option<Vec<u8>>| -> Result<bool> {
            Ok(closed() && same(&journal_path, Some(&journal))? && same(&config_path, config.as_deref())?)
        };
        let data = fits(&journal, config.as_deref());
        if !as_read(&config)? {
            return Err(changed_error());
        }

        // #04. 맞는 저널은 반영하고, 저널을 지운다
        if let Some(data) = data {
            files::write_atomic(&config_path, data)?;
            *applied = true;
            config = Some(data.to_vec());
            if !as_read(&config)? {
                return Err(changed_error());
            }
        }

        files::remove_file(&journal_path)?;
        Ok(())
    }

    /// 저널이 담은 설정의 항목 이름. 저널이 없거나 자료를 읽을 수 없으면 비어 있다.
    pub fn keys(files: &ClaudeFiles) -> Result<Vec<String>> {
        let Some(journal) = files::read_or_none(&files.journal_path())? else {
            return Ok(Vec::new());
        };
        let Some(newline) = journal.iter().position(|&b| b == b'\n') else {
            return Ok(Vec::new());
        };

        Ok(JsonEntries::parse(&journal[newline + 1..])
            .map(|entries| entries.names().map(str::to_owned).collect())
            .unwrap_or_default())
    }

    // 첫 줄이 "자료 해시 + 덮어쓴 파일 해시 하나 이상" 인지
    pub fn is_known(journal: &[u8]) -> bool {
        let Some(newline) = journal.iter().position(|&b| b == b'\n') else {
            return false;
        };

        let head = String::from_utf8_lossy(&journal[..newline]);
        let fields: Vec<&str> = head.split(' ').collect();
        fields.len() >= 2
            && is_digest(fields[0])
            && fields[1..].iter().all(|f| *f == NO_FILE || *f == NO_DIGEST || is_digest(f))
    }

    // 반영할 자료를 돌려준다. 온전하고, 지금 config.json 위에 쓰인 것이고, JSON 일 때만이다.
    pub fn fits<'a>(journal: &'a [u8], config: Option<&[u8]>) -> Option<&'a [u8]> {
        let newline = journal.iter().position(|&b| b == b'\n')?;
        let head = String::from_utf8_lossy(&journal[..newline]);
        let head: Vec<&str> = head.split(' ').collect();
        let data = &journal[newline + 1..];
        if head.len() < 2 || head[0] != digest(data) || JsonEntries::parse(data).is_err() {
            return None;
        }

        let current = config.map_or_else(|| NO_FILE.to_owned(), digest);
        head[1..].contains(&current.as_str()).then_some(data)
    }

    pub fn digest(bytes: &[u8]) -> String {
        hex_lower(&sha256(bytes))
    }

    fn is_digest(text: &str) -> bool {
        text.len() == DIGEST_LENGTH && text.bytes().all(|b| b.is_ascii_hexdigit())
    }

    fn same(path: &Path, expected: Option<&[u8]>) -> Result<bool> {
        Ok(files::read_or_none(path)?.as_deref() == expected)
    }
}
