//! 터미널 Claude Code 의 로그인 자리, 계정 보관 · 전환.

use std::cell::RefCell;
use std::fs;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

use chrono::TimeZone;
use serde_json::Value;

use crate::account_store::Account;
use crate::auth_file::BearerToken;
use crate::claude_desktop::JsonEntries;
use crate::claude_store::{capitalize, ClaudeAccountList, ClaudeProfile};
use crate::files;
use crate::usage::UsageAccounts;
use crate::win::{env_var, hex_upper, profile_dir, protect, sha256, unprotect};
use crate::{now, Error, Result, Time};

pub const LOGIN_KEY: &str = "claudeAiOauth";
pub const ACCOUNT_KEY: &str = "oauthAccount";

const CONFIG_DIR_VARIABLE: &str = "CLAUDE_CONFIG_DIR";
const CONFIG_FILE_NAME: &str = ".claude.json";

/// 터미널 Claude Code 가 로그인을 두는 자리.
/// 토큰은 .credentials.json 의 claudeAiOauth 항목, 계정 표시는 .claude.json 의 oauthAccount 항목이다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeCodeFiles {
    pub dir: PathBuf,
    pub config_path: PathBuf,
}

impl ClaudeCodeFiles {
    pub fn new(dir: impl Into<PathBuf>, config_path: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into(), config_path: config_path.into() }
    }

    pub fn credentials_path(&self) -> PathBuf {
        self.dir.join(".credentials.json")
    }

    /// Claude Code 의 설정 폴더가 없는 PC 면 None.
    pub fn find() -> Option<Self> {
        let files = match env_var(CONFIG_DIR_VARIABLE) {
            Some(custom) => Self::new(&custom, Path::new(&custom).join(CONFIG_FILE_NAME)),
            None => {
                let home = profile_dir();
                Self::new(home.join(".claude"), home.join(CONFIG_FILE_NAME))
            }
        };
        files.dir.is_dir().then_some(files)
    }
}

// 지문으로 쓰는 해시의 길이(16진수 글자 수)
const STAMP_LENGTH: usize = 16;

// 이보다 큰 밀리초 값은 날짜로 바꿀 수 없다
const MAX_UNIX_MS: i64 = 253_402_300_799_999;

/// claudeAiOauth 항목 하나. raw 는 파일에 적힌 글 그대로라 토큰이 들어 있다. 로그에 적지 않는다.
#[derive(Clone, PartialEq, Eq)]
pub struct ClaudeCodeLogin {
    pub raw: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: Option<Time>,
    pub plan: Option<String>,
}

impl ClaudeCodeLogin {
    /// 로그인이 바뀌면 달라지는 지문. 토큰을 새로 받아도 같은 로그인이면 되도록 갱신 토큰으로 만든다.
    pub fn stamp(&self) -> String {
        hash(if self.refresh_token.is_empty() { &self.access_token } else { &self.refresh_token })
    }

    /// 토큰을 새로 받을 때마다 달라지는 지문.
    pub fn access_stamp(&self) -> String {
        hash(&self.access_token)
    }

    pub fn bearer(&self) -> Option<BearerToken> {
        (!self.access_token.is_empty()).then(|| BearerToken {
            token: self.access_token.clone(),
            account_id: None,
            expires_at: self.expires_at,
        })
    }

    /// 토큰이 없으면(로그아웃 상태) None.
    pub fn parse(raw: Option<&str>) -> Option<Self> {
        let raw = raw?;
        let root: Value = serde_json::from_str(raw).ok()?;
        let root = root.as_object()?;
        let text = |name: &str| root.get(name).and_then(Value::as_str).unwrap_or_default().to_owned();

        let (access, refresh) = (text("accessToken"), text("refreshToken"));
        if access.is_empty() && refresh.is_empty() {
            return None;
        }

        let expires_at = root
            .get("expiresAt")
            .and_then(Value::as_i64)
            .filter(|ms| (1..=MAX_UNIX_MS).contains(ms))
            .and_then(|ms| chrono::Utc.timestamp_millis_opt(ms).single())
            .map(|t| t.fixed_offset());
        let plan = Some(text("subscriptionType")).filter(|p| !p.is_empty()).map(|p| capitalize(&p));
        Some(Self { raw: raw.to_owned(), access_token: access, refresh_token: refresh, expires_at, plan })
    }
}

fn hash(text: &str) -> String {
    hex_upper(&sha256(text.as_bytes()))[..STAMP_LENGTH].to_owned()
}

const LOGIN_FILE: &str = "login.bin";

// Claude Code 가 같은 파일을 고쳐 쓰는 중이면 이만큼 다시 해 본다
const WRITE_ATTEMPTS: u32 = 5;
const RETRY_PAUSE: Duration = Duration::from_millis(100);
const LOCK_WAIT: Duration = Duration::from_secs(2);
const LOCK_POLL: Duration = Duration::from_millis(50);

const ENTROPY: &[u8] = b"AIAccountSwitcher.ClaudeCode.v1";

type Locate = Box<dyn Fn() -> Option<ClaudeCodeFiles>>;

#[derive(Default)]
struct Live {
    stamp: Option<(PathBuf, SystemTime, u64)>,
    login: Option<ClaudeCodeLogin>,
}

/// 보관해 둔 로그인 항목과 계정 표시 항목.
struct Saved {
    login: String,
    account: Option<String>,
}

/// 터미널 Claude Code 의 계정별 로그인을 보관하고 바꿔 끼운다. 보관본은 Windows 사용자 계정으로 잠근다.
/// 로그인 파일에는 계정 이름이 없어, 누구 것인지는 서버에 물어 확인한 것만 믿는다.
pub struct ClaudeCodeStore {
    list: ClaudeAccountList,
    locate: Locate,
    live: RefCell<Live>,
}

impl Deref for ClaudeCodeStore {
    type Target = ClaudeAccountList;

    fn deref(&self) -> &ClaudeAccountList {
        &self.list
    }
}

impl DerefMut for ClaudeCodeStore {
    fn deref_mut(&mut self) -> &mut ClaudeAccountList {
        &mut self.list
    }
}

impl ClaudeCodeStore {
    pub fn new(data_dir: impl Into<PathBuf>, locate: impl Fn() -> Option<ClaudeCodeFiles> + 'static) -> Self {
        Self { list: ClaudeAccountList::new(data_dir), locate: Box::new(locate), live: RefCell::default() }
    }

    /// 터미널 Claude Code 에 로그인한 적이 있는지. 없으면 Claude Code 구역을 감춘다.
    pub fn is_installed(&self) -> bool {
        (self.locate)().is_some_and(|files| files.credentials_path().is_file() || !self.accounts().is_empty())
    }

    /// 지금 로그인과, 누구 것인지 확인됐으면 그 식별자와 등록된 계정. 확인 전에는 식별자가 None 이다.
    pub fn current(&self) -> (Option<ClaudeCodeLogin>, Option<String>, Option<Account>) {
        let login = self.read_live();
        let known = login.as_ref().is_some_and(|l| Some(l.stamp()) == self.state.live_stamp);
        let uuid = if known { self.state.live_uuid.clone() } else { None };
        let account = uuid.as_deref().and_then(|u| self.find(u)).cloned();
        (login, uuid, account)
    }

    /// 서버가 알려 준 계정을 그 지문의 로그인에 붙인다. 그사이 로그인이 바뀌었으면 버린다.
    pub fn identify(&mut self, stamp: &str, profile: &ClaudeProfile) -> Result<()> {
        if self.read_live().map(|l| l.stamp()).as_deref() != Some(stamp) {
            return Ok(());
        }

        self.seen_profile = Some(profile.clone());
        self.state.live_stamp = Some(stamp.to_owned());
        self.state.live_uuid = Some(profile.uuid.clone());
        self.save_state()?;
        self.update_profile(profile)
    }

    /// Claude Code 를 닫기 전에, 전환할 수 없는 경우를 미리 가려 오류를 낸다.
    pub fn prepare_switch(&self, id: &str) -> Result<()> {
        let target = self.get(id)?;
        self.prepare_change()?;
        let signed_in = self.current().1.as_deref() == Some(target.identity.as_str());
        if !signed_in && !self.login_path(&target.id).is_file() {
            return Err(Error::Message(format!(
                "'{}' 계정의 보관된 로그인 정보가 없습니다.\n'새 Claude Code 계정 추가' 로 다시 로그인해 주세요.",
                target.name
            )));
        }
        Ok(())
    }

    /// 누구 것인지 모르는 로그인은 보관할 수 없어 덮어쓰지 않는다.
    pub fn prepare_change(&self) -> Result<()> {
        let (login, uuid, _) = self.current();
        if login.is_some() && uuid.is_none() {
            return Err(Error::message(
                "지금 터미널 Claude Code 의 로그인이 어느 계정인지 아직 확인하지 못했습니다.\n\
                 터미널에서 claude 를 한 번 실행한 뒤 다시 해 주세요.",
            ));
        }
        Ok(())
    }

    /// 고른 계정의 로그인으로 바꾼다. Claude Code 를 닫은 뒤에 부른다.
    pub fn switch(&mut self, id: &str, closed: &dyn Fn() -> bool) -> Result<()> {
        let target = self.get(id)?.clone();
        self.change(closed, |store, files, login, uuid| {
            if uuid == Some(target.identity.as_str()) {
                return Ok(());
            }

            let saved = store
                .load_saved(&target.id)?
                .ok_or_else(|| Error::Message(format!("'{}' 계정의 보관된 로그인 정보가 없습니다.", target.name)))?;
            store.save_active(files, login, uuid)?;
            replace(files, Some(&saved.login), saved.account.as_deref())?;
            store.state.live_stamp = ClaudeCodeLogin::parse(Some(&saved.login)).map(|l| l.stamp());
            store.state.live_uuid = Some(target.identity.clone());
            store.save_state()
        })
    }

    /// 지금 로그인을 보관한 뒤 지워, Claude Code 가 로그인을 다시 받게 한다. 로그아웃이 아니라 토큰은 살아 있다.
    pub fn clear_login(&mut self, closed: &dyn Fn() -> bool) -> Result<()> {
        self.change(closed, |store, files, login, uuid| {
            store.save_active(files, login, uuid)?;
            replace(files, None, None)?;
            store.state.live_stamp = None;
            store.state.live_uuid = None;
            store.save_state()
        })?;
        self.pending_add = true;
        Ok(())
    }

    /// 사용량 조회에 쓸 그 계정의 토큰. 지금 로그인한 계정은 Claude Code 의 파일에서, 나머지는 보관본에서 꺼낸다.
    pub fn bearer(&self, account: &Account) -> Option<BearerToken> {
        let (login, uuid, _) = self.current();
        if uuid.as_deref() == Some(account.identity.as_str()) {
            return login?.bearer();
        }
        let saved = self.load_saved(&account.id).ok()??;
        ClaudeCodeLogin::parse(Some(&saved.login))?.bearer()
    }

    /// 그 계정의 로그인이 바뀌면 달라지는 값.
    pub fn stamp(&self, account: &Account) -> String {
        match self.current() {
            (Some(login), Some(uuid), _) if uuid == account.identity => format!("live:{}", login.access_stamp()),
            _ => format!("saved:{}", account.saved_stamp()),
        }
    }

    // ───────────── 바꾸기 ─────────────

    fn change(
        &mut self,
        closed: &dyn Fn() -> bool,
        change: impl FnOnce(&mut Self, &ClaudeCodeFiles, Option<&ClaudeCodeLogin>, Option<&str>) -> Result<()>,
    ) -> Result<()> {
        let files = (self.locate)().ok_or_else(|| Error::message("Claude Code 의 설정 폴더를 찾지 못했습니다."))?;
        self.live.borrow_mut().stamp = None;
        let result = (|| {
            self.prepare_change()?;
            let (login, uuid, _) = self.current();

            // 켜진 Claude Code 는 토큰을 새로 받으면서 옛 계정 값으로 덮어쓴다
            if !closed() {
                return Err(Error::message("Claude Code 가 다시 실행돼 전환을 그만두었습니다."));
            }
            change(self, &files, login.as_ref(), uuid.as_deref())
        })();
        self.live.borrow_mut().stamp = None;
        result
    }

    fn save_active(
        &mut self,
        files: &ClaudeCodeFiles,
        login: Option<&ClaudeCodeLogin>,
        uuid: Option<&str>,
    ) -> Result<()> {
        let (Some(login), Some(uuid)) = (login, uuid) else {
            return Ok(());
        };

        let account = self.find_or_register(uuid)?;
        let mut saved = JsonEntries::new();
        saved.set(LOGIN_KEY, login.raw.as_str());

        // 계정 표시는 데스크톱 앱의 Code 탭도 고쳐 쓴다. 이 계정 것일 때만 보관하고, 아니면 전에 보관한 것을 둔다.
        let info = match read_account_info(files, uuid) {
            Some(info) => Some(info),
            None => self.load_saved(&account.id)?.and_then(|s| s.account),
        };
        if let Some(info) = info {
            saved.set(ACCOUNT_KEY, info);
        }

        let locked = protect(&saved.to_bytes(), Some(ENTROPY)).map_err(|e| Error::Crypto(e.to_string()))?;
        files::write_atomic(&self.login_path(&account.id), &locked)?;
        let account = self.get_mut(&account.id)?;
        account.saved_at = now();
        if account.plan.is_none() {
            account.plan = login.plan.clone();
        }
        self.save_state()
    }

    // ───────────── 읽기 ─────────────

    // 파일이 그대로면 지난번에 읽은 값을 쓴다. 쓰는 도중이라 못 읽으면 지난 값을 유지한다.
    fn read_live(&self) -> Option<ClaudeCodeLogin> {
        let mut live = self.live.borrow_mut();
        let path = (self.locate)().map(|f| f.credentials_path());
        let Some((path, (time, length))) = path.and_then(|p| files::stamp(&p).map(|s| (p, s))) else {
            *live = Live::default();
            return None;
        };

        let stamp = Some((path.clone(), time, length));
        if stamp != live.stamp {
            // 못 읽으면 다음 차례에 다시 읽는다
            if let Some(entries) = fs::read(&path).ok().and_then(|bytes| JsonEntries::parse(&bytes).ok()) {
                *live = Live { stamp, login: ClaudeCodeLogin::parse(entries.get_raw(LOGIN_KEY)) };
            }
        }

        live.login.clone()
    }

    fn load_saved(&self, id: &str) -> Result<Option<Saved>> {
        let Some(locked) = files::read_or_none(&self.login_path(id))? else {
            return Ok(None);
        };

        let plain = unprotect(&locked, Some(ENTROPY)).map_err(|e| Error::Crypto(e.to_string()))?;
        let saved = JsonEntries::parse(&plain)?;
        Ok(saved
            .get_raw(LOGIN_KEY)
            .map(|login| Saved { login: login.to_owned(), account: saved.get_raw(ACCOUNT_KEY).map(str::to_owned) }))
    }

    fn login_path(&self, id: &str) -> PathBuf {
        self.profile_dir(id).join(LOGIN_FILE)
    }
}

impl UsageAccounts for ClaudeCodeStore {
    fn usage_accounts(&mut self) -> Vec<Account> {
        self.accounts().to_vec()
    }

    fn usage_stamp(&mut self, account: &Account) -> String {
        self.stamp(account)
    }

    fn usage_bearer(&mut self, account: &Account) -> Option<BearerToken> {
        self.bearer(account)
    }
}

// 로그인 항목과 계정 표시 항목만 바꾼다. 같은 파일의 다른 항목(MCP 토큰, 설정)은 그대로 둔다.
fn replace(files: &ClaudeCodeFiles, login: Option<&str>, account: Option<&str>) -> Result<()> {
    let credentials = files.credentials_path();
    let mut before = None;
    edit_json(&credentials, login.is_some(), |entries| {
        before = entries.get_raw(LOGIN_KEY).map(str::to_owned);
        entries.set_or_remove(LOGIN_KEY, login);
    })?;

    if let Err(error) = edit_json(&files.config_path, false, |entries| entries.set_or_remove(ACCOUNT_KEY, account)) {
        // 반만 바뀐 채로 두지 않는다
        if error.is_file_trouble() {
            edit_json(&credentials, true, |entries| entries.set_or_remove(LOGIN_KEY, before.as_deref()))?;
        }
        return Err(error);
    }
    Ok(())
}

/// JSON 파일의 항목 몇 개만 고친다. Claude Code 와 데스크톱 앱의 Code 탭이 같은 파일을 수시로 고쳐 쓰므로,
/// 읽은 뒤에 파일이 바뀌었으면 처음부터 다시 한다.
fn edit_json(path: &Path, create: bool, mut edit: impl FnMut(&mut JsonEntries)) -> Result<()> {
    let mut attempt = 1;
    loop {
        match try_edit_json(path, create, &mut edit) {
            Err(error) if error.is_file_trouble() && attempt < WRITE_ATTEMPTS => {
                attempt += 1;
                sleep(RETRY_PAUSE);
            }
            result => return result,
        }
    }
}

fn try_edit_json(path: &Path, create: bool, edit: &mut impl FnMut(&mut JsonEntries)) -> Result<()> {
    // #01. Claude Code 가 쓰는 중이라는 표시가 사라지기를 잠깐 기다린다
    wait_unlocked(path);
    let before = files::read_or_none(path)?;
    if before.is_none() && !create {
        return Ok(());
    }

    // #02. 읽은 모양 그대로 두고 항목만 고친다
    let mut entries = match &before {
        Some(bytes) => JsonEntries::parse_keeping_style(bytes)?,
        None => JsonEntries::new(),
    };
    edit(&mut entries);
    let after = entries.to_bytes();
    if before.as_deref() == Some(after.as_slice()) {
        return Ok(());
    }

    // #03. 그사이 바뀌지 않았을 때만 적는다
    if files::read_or_none(path)? != before {
        return Err(Error::Io(std::io::Error::other(format!(
            "다른 프로그램이 파일을 고치는 중입니다: {}",
            path.display()
        ))));
    }
    files::write_atomic(path, &after)?;
    Ok(())
}

fn wait_unlocked(path: &Path) {
    let mark = files::with_suffix(path, ".lock");
    let until = Instant::now() + LOCK_WAIT;
    while mark.exists() && Instant::now() < until {
        sleep(LOCK_POLL);
    }
}

// .claude.json 의 계정 표시가 그 계정 것이면 적힌 글 그대로 돌려준다
fn read_account_info(files: &ClaudeCodeFiles, uuid: &str) -> Option<String> {
    let bytes = files::read_or_none(&files.config_path).ok()??;
    let entries = JsonEntries::parse(&bytes).ok()?;
    let raw = entries.get_raw(ACCOUNT_KEY)?;
    let info: Value = serde_json::from_str(raw).ok()?;
    let owner = info.as_object()?.get("accountUuid")?.as_str()?;
    (owner == uuid).then(|| raw.to_owned())
}
