//! Codex 계정 보관 · 전환 · 되저장.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::auth_file::{self, AuthInfo, BearerToken};
use crate::files::{self, time_text};
use crate::usage::UsageAccounts;
use crate::win::{new_id, protect, unprotect};
use crate::{now, Error, Result, Time};

/// 보관함에 등록된 계정 하나. 토큰은 여기 없고 계정별 암호화 파일에 있다.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub identity: String,
    pub email: Option<String>,
    pub plan: Option<String>,
    #[serde(with = "time_text")]
    pub saved_at: Time,
}

impl Account {
    /// 그 계정의 보관한 로그인이 바뀌면 달라지는 값.
    pub fn saved_stamp(&self) -> String {
        format!("{}.{}", self.saved_at.timestamp(), self.saved_at.timestamp_subsec_nanos())
    }
}

/// 목록에 없는 이름을 만든다. 겹치면 요금제나 번호를 붙인다.
pub fn unique_name(accounts: &[Account], base_name: &str, plan: Option<&str>) -> String {
    let exists = |name: &str| accounts.iter().any(|a| a.name.to_lowercase() == name.to_lowercase());

    if !exists(base_name) {
        return base_name.to_owned();
    }
    if let Some(plan) = plan.filter(|p| !p.is_empty()) {
        let with_plan = format!("{base_name} ({plan})");
        if !exists(&with_plan) {
            return with_plan;
        }
    }

    (2..).map(|n| format!("{base_name} {n}")).find(|name| !exists(name)).expect("번호는 끝없이 있다")
}

/// 비어 있지 않게 다듬은 이름. 빈 글이면 None.
pub(crate) fn trimmed(name: Option<&str>) -> Option<&str> {
    name.map(str::trim).filter(|n| !n.is_empty())
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct StoreState {
    accounts: Vec<Account>,
    codex_app_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyncEvent {
    #[default]
    None,
    Added,
    AlreadyRegistered,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncResult {
    pub event: SyncEvent,
    pub account: Option<Account>,
}

const STATE_FILE_NAME: &str = "accounts.json";
const AUTH_FILE_NAME: &str = "auth.json";

// DPAPI 에 섞는 고정 값. 다른 프로그램이 같은 사용자로 만든 암호문과 구분한다.
const ENTROPY: &[u8] = b"CodexAccountSwitcher.v1";

/// 계정별 로그인 파일을 보관하고 Codex 의 auth.json 과 바꿔 끼운다.
/// Codex 는 로그인을 갱신하면서 옛 토큰을 무효로 만들기 때문에, 떠나는 계정의 파일은 늘 되저장한다.
pub struct AccountStore {
    codex_home: PathBuf,
    data_dir: PathBuf,
    state: StoreState,
    last_stamp: Option<(SystemTime, u64)>,

    /// "새 계정 추가" 뒤 새 로그인이 나타나기를 기다리는 중인지.
    pub pending_add: bool,
}

impl AccountStore {
    pub fn new(codex_home: impl Into<PathBuf>, data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        let _ = fs::create_dir_all(data_dir.join("accounts"));
        let state = load_state(&data_dir);
        Self { codex_home: codex_home.into(), data_dir, state, last_stamp: None, pending_add: false }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn auth_path(&self) -> PathBuf {
        self.codex_home.join(AUTH_FILE_NAME)
    }

    pub fn accounts(&self) -> &[Account] {
        &self.state.accounts
    }

    /// 마지막으로 본 Codex 데스크톱 앱의 실행 ID.
    pub fn codex_app_id(&self) -> Option<&str> {
        self.state.codex_app_id.as_deref()
    }

    pub fn set_codex_app_id(&mut self, value: Option<String>) -> Result<()> {
        if self.state.codex_app_id == value {
            return Ok(());
        }
        self.state.codex_app_id = value;
        self.save_state()
    }

    /// 지금 auth.json 의 계정 정보와, 그것이 등록된 계정이면 그 계정.
    pub fn current(&self) -> (Option<AuthInfo>, Option<Account>) {
        let Ok(bytes) = self.read_auth_bytes() else {
            return (None, None);
        };
        let info = bytes.as_deref().and_then(auth_file::parse);
        let account = info.as_ref().and_then(|i| self.find(&i.identity)).cloned();
        (info, account)
    }

    /// 지금 로그인을 보관함에 등록한다. 이미 있으면 로그인 파일만 새로 담는다.
    pub fn register_current(&mut self, name: Option<&str>) -> Result<Account> {
        self.save_current(name)?.ok_or_else(|| Error::message("Codex 에 로그인된 계정이 없습니다."))
    }

    /// 고른 계정의 로그인으로 auth.json 을 바꾼다. Codex 를 닫은 뒤에 부른다.
    pub fn switch(&mut self, id: &str) -> Result<()> {
        let target = self.get(id)?.clone();
        let blob_path = self.blob_path(&target.id);
        if !blob_path.is_file() {
            return Err(Error::Message(format!(
                "'{}' 계정의 보관된 로그인 정보가 없습니다. 다시 등록해 주세요.",
                target.name
            )));
        }

        // #01. 떠나는 계정의 로그인을 되저장한다. 등록 안 된 계정이면 자동으로 등록해 잃지 않는다.
        self.save_current(None)?;

        // #02. 고른 계정의 로그인 파일로 교체한다
        let bytes = unlock(&fs::read(&blob_path)?)?;
        files::write_atomic(&self.auth_path(), &bytes)?;
        Ok(())
    }

    /// 보관한 로그인 파일을 풀어 돌려준다. 없으면 None.
    pub fn load_auth(&self, id: &str) -> Result<Option<Vec<u8>>> {
        match files::read_or_none(&self.blob_path(id))? {
            Some(locked) => Ok(Some(unlock(&locked)?)),
            None => Ok(None),
        }
    }

    /// 지금 로그인을 보관한 뒤 auth.json 을 치워 Codex 가 로그인 화면을 띄우게 한다.
    pub fn clear_login(&mut self) -> Result<()> {
        self.save_current(None)?;
        files::remove_file(&self.auth_path())?;
        self.pending_add = true;
        Ok(())
    }

    /// auth.json 이 바뀌었으면 보관함에 반영한다. 주기적으로 부른다.
    /// 등록된 계정이면 갱신된 토큰을 되저장하고, 새 계정 추가 대기 중이면 새 로그인을 등록한다.
    pub fn sync(&mut self) -> SyncResult {
        // 쓰는 도중이라 실패했으면 다음 차례에 다시 본다. 그 밖의 실패는 흔적을 남긴다.
        self.try_sync().unwrap_or_else(|error| {
            if !error.is_io() {
                crate::log!("[동기화] 실패 {error}");
            }
            SyncResult::default()
        })
    }

    fn try_sync(&mut self) -> Result<SyncResult> {
        // #01. 파일이 그대로면 아무것도 하지 않는다
        let stamp = files::stamp(&self.auth_path());
        if stamp == self.last_stamp {
            return Ok(SyncResult::default());
        }

        // #02. 읽을 수 없으면(쓰는 도중 등) 다음 차례에 다시 본다
        let bytes = self.read_auth_bytes()?;
        let Some(info) = bytes.as_deref().and_then(auth_file::parse) else {
            if bytes.is_none() {
                self.last_stamp = stamp;
            }
            return Ok(SyncResult::default());
        };

        self.last_stamp = stamp;

        // #03. 등록된 계정이면 되저장, 아니면 추가 대기 중일 때만 등록
        let known = self.find(&info.identity).is_some();
        if !known && !self.pending_add {
            return Ok(SyncResult::default());
        }

        let saved = self.save_current(None)?;
        if !self.pending_add {
            return Ok(SyncResult { event: SyncEvent::None, account: saved });
        }

        self.pending_add = false;
        let event = if known { SyncEvent::AlreadyRegistered } else { SyncEvent::Added };
        Ok(SyncResult { event, account: saved })
    }

    pub fn rename(&mut self, id: &str, name: &str) -> Result<()> {
        let name = trimmed(Some(name)).ok_or_else(|| Error::message("이름이 비어 있습니다."))?.to_owned();
        self.get_mut(id)?.name = name;
        self.save_state()
    }

    /// 보관한 로그인만 지운다. Codex 의 현재 로그인은 건드리지 않는다.
    pub fn remove(&mut self, id: &str) -> Result<()> {
        self.get(id)?;
        files::remove_file(&self.blob_path(id))?;
        self.state.accounts.retain(|a| a.id != id);
        self.save_state()
    }

    fn save_current(&mut self, name: Option<&str>) -> Result<Option<Account>> {
        // #01. 로그인 파일이 없으면 보관할 것이 없다
        let Some(bytes) = self.read_auth_bytes()? else {
            return Ok(None);
        };

        // #02. 누구 것인지 모르는 파일은 잃지 않게 따로 둔다
        let Some(info) = auth_file::parse(&bytes) else {
            if !bytes.is_empty() {
                let file = format!("unknown-{}.bin", chrono::Local::now().format("%Y%m%d-%H%M%S"));
                write_blob(&self.data_dir.join("backups").join(file), &bytes)?;
            }
            return Ok(None);
        };

        // #03. 계정을 찾거나 새로 만들어 로그인 파일을 담는다
        let name = trimmed(name);
        let index = match self.state.accounts.iter().position(|a| a.identity == info.identity) {
            Some(index) => {
                if let Some(name) = name {
                    self.state.accounts[index].name = name.to_owned();
                }
                index
            }
            None => {
                let account = Account {
                    id: new_id(),
                    identity: info.identity.clone(),
                    name: unique_name(&self.state.accounts, name.unwrap_or(&info.label), info.plan.as_deref()),
                    ..Account::default()
                };
                self.state.accounts.push(account);
                self.state.accounts.len() - 1
            }
        };

        let account = &mut self.state.accounts[index];
        account.email = info.email;
        account.plan = info.plan;
        account.saved_at = now();
        let account = account.clone();
        write_blob(&self.blob_path(&account.id), &bytes)?;
        self.save_state()?;
        Ok(Some(account))
    }

    // 없으면 None, 잠겨서 못 읽으면 오류. 못 읽은 것을 "없음" 으로 보면 그 로그인을 잃는다.
    fn read_auth_bytes(&self) -> std::io::Result<Option<Vec<u8>>> {
        files::read_or_none(&self.auth_path())
    }

    fn find(&self, identity: &str) -> Option<&Account> {
        self.state.accounts.iter().find(|a| a.identity == identity)
    }

    fn get(&self, id: &str) -> Result<&Account> {
        self.state.accounts.iter().find(|a| a.id == id).ok_or_else(not_registered)
    }

    fn get_mut(&mut self, id: &str) -> Result<&mut Account> {
        self.state.accounts.iter_mut().find(|a| a.id == id).ok_or_else(not_registered)
    }

    fn blob_path(&self, id: &str) -> PathBuf {
        self.data_dir.join("accounts").join(format!("{id}.bin"))
    }

    fn save_state(&self) -> Result<()> {
        let json = serde_json::to_vec_pretty(&self.state)?;
        files::write_atomic(&self.data_dir.join(STATE_FILE_NAME), &json)?;
        Ok(())
    }
}

impl UsageAccounts for AccountStore {
    fn usage_accounts(&mut self) -> Vec<Account> {
        self.state.accounts.clone()
    }

    fn usage_stamp(&mut self, account: &Account) -> String {
        account.saved_stamp()
    }

    fn usage_bearer(&mut self, account: &Account) -> Option<BearerToken> {
        auth_file::read_bearer(&self.load_auth(&account.id).ok()??)
    }
}

pub(crate) fn not_registered() -> Error {
    Error::message("등록되지 않은 계정입니다.")
}

fn unlock(locked: &[u8]) -> Result<Vec<u8>> {
    unprotect(locked, Some(ENTROPY)).map_err(|e| Error::Crypto(e.to_string()))
}

fn write_blob(path: &Path, plain: &[u8]) -> Result<()> {
    let locked = protect(plain, Some(ENTROPY)).map_err(|e| Error::Crypto(e.to_string()))?;
    files::write_atomic(path, &locked)?;
    Ok(())
}

/// 목록 파일을 읽는다. 깨진 목록은 옆에 남겨 두고 빈 목록으로 시작한다.
pub(crate) fn load_json_state<T: Default + for<'de> Deserialize<'de>>(data_dir: &Path) -> T {
    let path = data_dir.join(STATE_FILE_NAME);
    let Ok(bytes) = fs::read(&path) else {
        return T::default();
    };

    serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        let _ = fs::rename(&path, data_dir.join("accounts.broken.json"));
        T::default()
    })
}

fn load_state(data_dir: &Path) -> StoreState {
    load_json_state(data_dir)
}
