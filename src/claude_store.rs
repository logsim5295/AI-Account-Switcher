//! Claude 계정 목록의 공통 부분과, 데스크톱 앱 계정 보관 · 전환 · 되돌리기.

use std::cell::RefCell;
use std::fs;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::account_store::{load_json_state, not_registered, trimmed, unique_name, Account};
use crate::auth_file::BearerToken;
use crate::claude_desktop::{crypto, journal, ClaudeFiles, JsonEntries, ACCOUNT_KEY, AUTH_KEYS, TOKEN_CACHE_KEY};
use crate::files;
use crate::usage::UsageAccounts;
use crate::win::{hex_upper, new_id, sha256};
use crate::{now, Error, Result};

/// Claude 서버가 알려 준 계정 정보. 토큰이 누구 것인지 가려낸다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeProfile {
    pub uuid: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub plan: Option<String>,
}

const PLAN_TYPES: [&str; 4] = ["max", "pro", "team", "enterprise"];

impl ClaudeProfile {
    pub fn new(uuid: &str, email: Option<&str>, name: Option<&str>, plan: Option<&str>) -> Self {
        Self {
            uuid: uuid.to_owned(),
            email: email.map(str::to_owned),
            name: name.map(str::to_owned),
            plan: plan.map(str::to_owned),
        }
    }

    /// 응답 모양이 아니면 None.
    pub fn parse(json: &[u8]) -> Option<Self> {
        let root: Value = serde_json::from_slice(json).ok()?;
        let account = root.get("account").filter(|a| a.is_object())?;
        let uuid = text(account, "uuid").filter(|u| !u.is_empty())?;

        // 요금제는 조직 종류가 우선이고, 없으면 계정 표시를 본다
        let organization_type =
            root.get("organization").filter(|o| o.is_object()).and_then(|o| text(o, "organization_type"));
        let plan = organization_type
            .map(|kind| kind.strip_prefix("claude_").map(str::to_owned).unwrap_or(kind))
            .filter(|name| PLAN_TYPES.contains(&name.as_str()))
            .map(|name| capitalize(&name))
            .or_else(|| {
                let flag = |name: &str| account.get(name).and_then(Value::as_bool) == Some(true);
                if flag("has_claude_max") {
                    Some("Max".to_owned())
                } else if flag("has_claude_pro") {
                    Some("Pro".to_owned())
                } else {
                    None
                }
            });

        Some(Self { uuid, email: text(account, "email"), name: text(account, "display_name"), plan })
    }
}

fn text(object: &Value, name: &str) -> Option<String> {
    object.get(name)?.as_str().map(str::to_owned)
}

/// 첫 글자만 대문자로 바꾼다.
pub(crate) fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct ClaudeState {
    pub accounts: Vec<Account>,
    pub app_exe: Option<String>,
    pub app_id: Option<String>,

    // 터미널 Claude Code 전용. 누구 것인지 확인한 로그인의 지문과 그 계정.
    pub live_stamp: Option<String>,
    pub live_uuid: Option<String>,
}

const STATE_FILE_NAME: &str = "accounts.json";

// 이름을 모르는 계정을 부를 때 쓰는 식별자 앞자리 수
const SHORT_ID_LENGTH: usize = 8;

/// Claude 계정 목록의 공통 부분. 등록 · 이름 · 목록 파일을 맡는다.
pub struct ClaudeAccountList {
    data_dir: PathBuf,
    pub(crate) state: ClaudeState,

    /// "새 계정 추가" 뒤 새 로그인이 나타나기를 기다리는 중인지.
    pub pending_add: bool,

    /// 등록 안 된 지금 로그인의 계정 정보. 서버에서 받아 오면 채운다.
    pub seen_profile: Option<ClaudeProfile>,
}

impl ClaudeAccountList {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        let _ = fs::create_dir_all(data_dir.join("accounts"));
        let state = load_json_state(&data_dir);
        Self { data_dir, state, pending_add: false, seen_profile: None }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn accounts(&self) -> &[Account] {
        &self.state.accounts
    }

    /// 지금 로그인한 계정을 목록에 올린다. 로그인은 다음 전환 때 보관한다.
    pub fn register(&mut self, uuid: &str, profile: Option<&ClaudeProfile>, name: Option<&str>) -> Result<Account> {
        let name = trimmed(name);
        let index = match self.state.accounts.iter().position(|a| a.identity == uuid) {
            Some(index) => {
                if let Some(name) = name {
                    self.state.accounts[index].name = name.to_owned();
                }
                index
            }
            None => {
                let base_name = name
                    .map(str::to_owned)
                    .or_else(|| profile.and_then(|p| p.email.clone().or_else(|| p.name.clone())))
                    .unwrap_or_else(|| {
                        let short: String = uuid.chars().take(SHORT_ID_LENGTH).collect();
                        format!("Claude 계정 {short}")
                    });
                let plan = profile.and_then(|p| p.plan.as_deref());
                self.state.accounts.push(Account {
                    id: new_id(),
                    identity: uuid.to_owned(),
                    name: unique_name(&self.state.accounts, &base_name, plan),
                    ..Account::default()
                });
                self.state.accounts.len() - 1
            }
        };

        if let Some(profile) = profile {
            let account = &mut self.state.accounts[index];
            account.email = profile.email.clone();
            account.plan = profile.plan.clone();
        }
        self.save_state()?;
        Ok(self.state.accounts[index].clone())
    }

    /// 등록된 계정의 이메일 · 요금제를 새로 받은 값으로 맞춘다.
    pub fn update_profile(&mut self, profile: &ClaudeProfile) -> Result<()> {
        let Some(account) = self.state.accounts.iter_mut().find(|a| a.identity == profile.uuid) else {
            return Ok(());
        };
        if account.email == profile.email && account.plan == profile.plan {
            return Ok(());
        }
        account.email = profile.email.clone();
        account.plan = profile.plan.clone();
        self.save_state()
    }

    pub fn rename(&mut self, id: &str, name: &str) -> Result<()> {
        let name = trimmed(Some(name)).ok_or_else(|| Error::message("이름이 비어 있습니다."))?.to_owned();
        self.state.accounts.iter_mut().find(|a| a.id == id).ok_or_else(not_registered)?.name = name;
        self.save_state()
    }

    /// 보관한 로그인만 지운다. 지금 로그인된 상태는 건드리지 않는다.
    pub fn remove(&mut self, id: &str) -> Result<()> {
        self.get(id)?;
        let dir = self.profile_dir(id);
        if dir.is_dir() {
            fs::remove_dir_all(dir)?;
        }
        self.state.accounts.retain(|a| a.id != id);
        self.save_state()
    }

    /// 그 식별자의 계정 정보를 받아 둔 것이 있으면 돌려준다.
    pub fn seen(&self, uuid: &str) -> Option<&ClaudeProfile> {
        self.seen_profile.as_ref().filter(|p| p.uuid == uuid)
    }

    pub(crate) fn find(&self, uuid: &str) -> Option<&Account> {
        self.state.accounts.iter().find(|a| a.identity == uuid)
    }

    pub(crate) fn get(&self, id: &str) -> Result<&Account> {
        self.state.accounts.iter().find(|a| a.id == id).ok_or_else(not_registered)
    }

    pub(crate) fn get_mut(&mut self, id: &str) -> Result<&mut Account> {
        self.state.accounts.iter_mut().find(|a| a.id == id).ok_or_else(not_registered)
    }

    pub(crate) fn profile_dir(&self, id: &str) -> PathBuf {
        self.data_dir.join("accounts").join(id)
    }

    pub(crate) fn save_state(&self) -> Result<()> {
        let json = serde_json::to_vec_pretty(&self.state)?;
        files::write_atomic(&self.data_dir.join(STATE_FILE_NAME), &json)?;
        Ok(())
    }

    // 등록 안 된 계정이면 자동으로 등록해 로그인을 잃지 않는다
    pub(crate) fn find_or_register(&mut self, uuid: &str) -> Result<Account> {
        match self.find(uuid) {
            Some(account) => Ok(account.clone()),
            None => {
                let seen = self.seen(uuid).cloned();
                self.register(uuid, seen.as_ref(), None)
            }
        }
    }
}

const PROFILE_CONFIG: &str = "config.json";

// 전환 전에 떠 두는 사본을 이만큼만 남긴다
const KEEP_BACKUPS: usize = 10;

// 로그인이 바뀌었는지 가리는 해시의 길이(16진수 글자 수)
const STAMP_LENGTH: usize = 16;

type Locate = Box<dyn Fn() -> Option<ClaudeFiles>>;

#[derive(Default)]
struct Live {
    stamp: Option<(PathBuf, SystemTime, u64)>,
    uuid: Option<String>,
    token_cache: Option<String>,
}

/// Claude 데스크톱 앱의 계정별 로그인(config.json 의 로그인 항목 + 쿠키 파일)을 보관하고 바꿔 끼운다.
/// 토큰은 Claude 가 잠근 그대로 옮기고, 풀어서 적지 않는다. 파일을 고치는 일은 모두 Claude 를 닫은 뒤에 한다.
pub struct ClaudeStore {
    list: ClaudeAccountList,
    locate: Locate,
    live: RefCell<Live>,
}

impl Deref for ClaudeStore {
    type Target = ClaudeAccountList;

    fn deref(&self) -> &ClaudeAccountList {
        &self.list
    }
}

impl DerefMut for ClaudeStore {
    fn deref_mut(&mut self) -> &mut ClaudeAccountList {
        &mut self.list
    }
}

impl ClaudeStore {
    pub fn new(data_dir: impl Into<PathBuf>, locate: impl Fn() -> Option<ClaudeFiles> + 'static) -> Self {
        Self { list: ClaudeAccountList::new(data_dir), locate: Box::new(locate), live: RefCell::default() }
    }

    /// Claude 데스크톱 앱의 데이터 폴더가 있는지. 없으면 Claude 기능을 감춘다.
    pub fn is_installed(&self) -> bool {
        (self.locate)().is_some()
    }

    /// 마지막으로 본 Claude 앱의 실행 파일과 실행 ID. 다시 켤 때 쓴다.
    pub fn app(&self) -> (Option<String>, Option<String>) {
        (self.state.app_exe.clone(), self.state.app_id.clone())
    }

    pub fn remember_app(&mut self, exe: Option<&str>, app_id: Option<&str>) -> Result<()> {
        let Some(exe) = exe else {
            return Ok(());
        };
        if self.state.app_exe.as_deref() == Some(exe) && self.state.app_id.as_deref() == app_id {
            return Ok(());
        }
        self.state.app_exe = Some(exe.to_owned());
        if let Some(app_id) = app_id {
            self.state.app_id = Some(app_id.to_owned());
        }
        self.save_state()
    }

    /// 지금 로그인한 계정의 식별자와, 등록된 계정이면 그 계정. 로그인이 없으면 둘 다 None.
    pub fn current(&self) -> (Option<String>, Option<Account>) {
        let (uuid, _) = self.read_live();
        let account = uuid.as_deref().and_then(|u| self.find(u)).cloned();
        (uuid, account)
    }

    /// Claude 를 닫기 전에, 전환할 수 없는 경우를 미리 가려 오류를 낸다.
    pub fn prepare_switch(&self, id: &str) -> Result<()> {
        let target = self.get(id)?;
        let signed_in = self.current().0.as_deref() == Some(target.identity.as_str());
        if !signed_in && !self.profile_dir(&target.id).join(PROFILE_CONFIG).is_file() {
            return Err(Error::Message(format!(
                "'{}' 계정의 보관된 로그인 정보가 없습니다.\n'새 Claude 계정 추가' 로 다시 로그인해 주세요.",
                target.name
            )));
        }

        self.prepare_change()
    }

    /// Claude 를 닫기 전에, 모르는 로그인 항목이 있는지 본다. 지금 못 읽는 파일은 닫은 뒤에 다시 본다.
    pub fn prepare_change(&self) -> Result<()> {
        match self.require_files()?.check_sign_in_keys() {
            // Claude 가 쓰는 도중
            Err(error) if error.is_file_trouble() => Ok(()),
            other => other,
        }
    }

    /// 고른 계정의 로그인으로 바꾼다. Claude 를 닫은 뒤에 부른다.
    pub fn switch(&mut self, id: &str, closed: &dyn Fn() -> bool) -> Result<()> {
        let target = self.get(id)?.clone();
        let files = self.require_files()?;
        self.guarded(&files, closed, |store, active| {
            if active == Some(target.identity.as_str()) {
                return Ok(());
            }

            // #01. Claude 가 꺼지면서 더한 항목이 있는지 다시 본다
            files.check_sign_in_keys()?;

            // #02. 떠나는 계정의 로그인을 보관하고, 고른 계정의 것을 넣는다
            store.save_active(&files, active)?;
            restore_profile(&files, &store.profile_dir(&target.id))
        })
    }

    /// 지금 로그인을 보관한 뒤 지워, Claude 가 로그인 화면을 띄우게 한다. 로그아웃이 아니라 토큰은 살아 있다.
    pub fn clear_login(&mut self, closed: &dyn Fn() -> bool) -> Result<()> {
        let files = self.require_files()?;
        self.guarded(&files, closed, |store, active| {
            files.check_sign_in_keys()?;
            store.save_active(&files, active)?;

            let mut config = JsonEntries::parse(&fs::read(files.config_path())?)?;
            for key in AUTH_KEYS {
                config.remove(key);
            }
            for cookie in files.cookie_paths() {
                files::remove_file(&cookie)?;
            }
            files::write_atomic(&files.config_path(), &config.to_bytes())?;
            Ok(())
        })?;
        self.pending_add = true;
        Ok(())
    }

    /// 사용량 조회에 쓸 그 계정의 토큰. 지금 로그인한 계정은 Claude 의 파일에서, 나머지는 보관본에서 꺼낸다.
    pub fn bearer(&self, account: &Account) -> Option<BearerToken> {
        let (uuid, token_cache) = self.read_live();
        if uuid.as_deref() == Some(account.identity.as_str()) {
            self.unlock(|| Ok(token_cache), &account.identity)
        } else {
            self.unlock(|| read_token_cache(&self.profile_dir(&account.id).join(PROFILE_CONFIG)), &account.identity)
        }
    }

    /// 등록 안 된 지금 로그인의 토큰.
    pub fn live_bearer(&self, uuid: &str) -> Option<BearerToken> {
        let (live, token_cache) = self.read_live();
        if live.as_deref() != Some(uuid) {
            return None;
        }
        self.unlock(|| Ok(token_cache), uuid)
    }

    /// 그 계정의 로그인이 바뀌면 달라지는 값.
    pub fn stamp(&self, account: &Account) -> String {
        let (uuid, token_cache) = self.read_live();
        if uuid.as_deref() != Some(account.identity.as_str()) {
            return format!("saved:{}", account.saved_stamp());
        }

        let hash = sha256(token_cache.unwrap_or_default().as_bytes());
        format!("live:{}", &hex_upper(&hash)[..STAMP_LENGTH])
    }

    // ───────────── 전환의 안전 장치 ─────────────

    /// 사본을 뜨고, 남은 저널을 처리하고, change 로 파일을 고친다. 고치다 실패하면 사본으로 되돌린다.
    /// change 는 지금 로그인한 계정의 식별자(없으면 None)를 받는다.
    fn guarded(
        &mut self,
        files: &ClaudeFiles,
        closed: &dyn Fn() -> bool,
        change: impl FnOnce(&mut Self, Option<&str>) -> Result<()>,
    ) -> Result<()> {
        let result = self.guarded_inner(files, closed, change);
        self.live.borrow_mut().stamp = None;
        result
    }

    fn guarded_inner(
        &mut self,
        files: &ClaudeFiles,
        closed: &dyn Fn() -> bool,
        change: impl FnOnce(&mut Self, Option<&str>) -> Result<()>,
    ) -> Result<()> {
        let backup = self.backup(files)?;

        // #01. 저널 처리. 그만둔 경우와 아무것도 안 바뀐 실패는 되돌릴 것이 없다.
        let mut applied = false;
        let settled = journal::settle(files, closed, &mut applied).and_then(|()| {
            let active = read_active(files)?;

            // 이제부터 Claude 의 파일을 고치므로 여전히 꺼져 있어야 한다
            if closed() {
                Ok(active)
            } else {
                Err(journal::changed_error())
            }
        });
        let active = match settled {
            Ok(active) => active,
            Err(error) => {
                if !error.is_abort() && applied {
                    restore_or_broken(files, &backup, &error)?;
                }
                return Err(error);
            }
        };

        // #02. 파일을 고친다. 실패하면 전환 전으로 되돌린다.
        if let Err(error) = change(self, active.as_deref()) {
            restore_or_broken(files, &backup, &error)?;
            return Err(error);
        }
        Ok(())
    }

    fn backup(&self, files: &ClaudeFiles) -> Result<PathBuf> {
        let root = self.data_dir().join("backups");

        // 이름이 시각이라 이름순이 곧 오래된 순이다. 같은 밀리초에 뜬 사본과 겹치지 않게 한다.
        let dir = loop {
            let dir = root.join(chrono::Local::now().format("%Y%m%d-%H%M%S-%3f").to_string());
            if !dir.exists() {
                break dir;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        for path in files.snapshot_paths() {
            files::copy_or_remove(&path, &dir.join(path.file_name().unwrap_or_default()))?;
        }

        let mut old: Vec<PathBuf> = fs::read_dir(&root)
            .map(|entries| entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect())
            .unwrap_or_default();
        old.sort();
        let stale = old.len().saturating_sub(KEEP_BACKUPS);
        for dir in &old[..stale] {
            fs::remove_dir_all(dir)?;
        }
        Ok(dir)
    }

    fn save_active(&mut self, files: &ClaudeFiles, active: Option<&str>) -> Result<()> {
        let Some(active) = active else {
            return Ok(());
        };

        let account = self.find_or_register(active)?;
        let dir = self.profile_dir(&account.id);
        let config = JsonEntries::parse(&fs::read(files.config_path())?)?;
        let mut saved = JsonEntries::new();
        for key in AUTH_KEYS {
            if let Some(raw) = config.get_raw(key) {
                saved.set(key, raw);
            }
        }

        files::write_atomic(&dir.join(PROFILE_CONFIG), &saved.to_bytes())?;
        for cookie in files.cookie_paths() {
            files::copy_or_remove(&cookie, &dir.join(cookie.file_name().unwrap_or_default()))?;
        }

        self.get_mut(&account.id)?.saved_at = now();
        self.save_state()
    }

    // ───────────── 읽기 ─────────────

    // config.json 이 그대로면 지난번에 읽은 값을 쓴다. 쓰는 도중이라 못 읽으면 지난 값을 유지한다.
    fn read_live(&self) -> (Option<String>, Option<String>) {
        let mut live = self.live.borrow_mut();
        let config_path = (self.locate)().map(|f| f.config_path());
        let Some((config_path, (time, length))) = config_path.and_then(|p| files::stamp(&p).map(|s| (p, s))) else {
            *live = Live::default();
            return (None, None);
        };

        let stamp = Some((config_path.clone(), time, length));
        if stamp != live.stamp {
            // 못 읽으면 다음 차례에 다시 읽는다
            if let Some(config) = fs::read(&config_path).ok().and_then(|bytes| JsonEntries::parse(&bytes).ok()) {
                let cache = config.get_string(TOKEN_CACHE_KEY);
                let uuid = cache.as_ref().and_then(|_| config.get_string(ACCOUNT_KEY)).filter(|u| !u.is_empty());
                *live = Live { stamp, uuid, token_cache: cache };
            }
        }

        (live.uuid.clone(), live.token_cache.clone())
    }

    // 잠긴 토큰 묶음을 풀어 그 계정의 토큰을 고른다. 못 풀면 None.
    fn unlock(&self, token_cache: impl FnOnce() -> Result<Option<String>>, uuid: &str) -> Option<BearerToken> {
        let files = (self.locate)()?;
        let cache = token_cache().ok()??;
        let key = crypto::load_key(&files.local_state_path()).ok()?;
        crypto::pick_token(&crypto::decrypt(&key, &cache).ok()?, uuid).ok()?
    }

    fn require_files(&self) -> Result<ClaudeFiles> {
        (self.locate)().ok_or_else(|| Error::message("Claude 데스크톱 앱의 데이터 폴더를 찾지 못했습니다."))
    }
}

impl UsageAccounts for ClaudeStore {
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

// 되돌리기도 실패하면 로그인이 두 계정에 반씩 걸쳤을 수 있다. Claude 를 켜지 않게 따로 알린다.
fn restore_or_broken(files: &ClaudeFiles, backup: &Path, cause: &Error) -> Result<()> {
    let failed = files
        .snapshot_paths()
        .iter()
        .filter(|path| files::copy_or_remove(&backup.join(path.file_name().unwrap_or_default()), path).is_err())
        .count();
    if failed == 0 {
        return Ok(());
    }

    Err(Error::Broken(format!(
        "{cause}\n\nClaude 의 파일을 되돌리는 것도 실패해 Claude 를 다시 켜지 않았습니다.\n전환 전 파일은 여기에 있습니다:\n{}",
        backup.display()
    )))
}

fn restore_profile(files: &ClaudeFiles, dir: &Path) -> Result<()> {
    let saved = JsonEntries::parse(&fs::read(dir.join(PROFILE_CONFIG))?)?;
    let mut config = JsonEntries::parse(&fs::read(files.config_path())?)?;
    for key in AUTH_KEYS {
        config.set_or_remove(key, saved.get_raw(key));
    }

    for cookie in files.cookie_paths() {
        files::copy_or_remove(&dir.join(cookie.file_name().unwrap_or_default()), &cookie)?;
    }
    files::write_atomic(&files.config_path(), &config.to_bytes())?;
    Ok(())
}

fn read_active(files: &ClaudeFiles) -> Result<Option<String>> {
    let Some(bytes) = files::read_or_none(&files.config_path())? else {
        return Ok(None);
    };
    let config = JsonEntries::parse(&bytes)?;
    let uuid = if config.has(TOKEN_CACHE_KEY) { config.get_string(ACCOUNT_KEY) } else { None };
    Ok(uuid.filter(|u| !u.is_empty()))
}

fn read_token_cache(config_path: &Path) -> Result<Option<String>> {
    match files::read_or_none(config_path)? {
        Some(bytes) => Ok(JsonEntries::parse(&bytes)?.get_string(TOKEN_CACHE_KEY)),
        None => Ok(None),
    }
}
