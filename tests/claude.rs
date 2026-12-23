//! Claude 데스크톱 앱 계정 시험. 임시 폴더에 만든 가짜 Claude 데이터 폴더만 쓴다.
//! 실제 Claude 의 파일과 서버는 건드리지 않는다.

#![cfg(windows)]

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use ai_account_switcher::account_store::Account;
use ai_account_switcher::auth_file::BearerToken;
use ai_account_switcher::claude_desktop::{crypto, journal, ClaudeFiles, JsonEntries, AUTH_KEYS};
use ai_account_switcher::claude_processes;
use ai_account_switcher::claude_store::{ClaudeProfile, ClaudeStore};
use ai_account_switcher::usage::{
    self, UsageMonitor, UsageResponse, UsageSnapshot, UsageState, UsageWindow, UsageWindows,
};
use ai_account_switcher::win::{aes_gcm_encrypt, base64_decode, base64_encode, new_id, protect, random};
use ai_account_switcher::{Error, Result, Time};
use chrono::TimeZone;

const UUID_A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const UUID_B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

fn later() -> Time {
    chrono::Utc.with_ymd_and_hms(2027, 1, 20, 0, 0, 0).single().expect("있는 시각이다").fixed_offset()
}

fn days(count: i64) -> chrono::Duration {
    chrono::Duration::days(count)
}

fn hours(count: i64) -> chrono::Duration {
    chrono::Duration::hours(count)
}

/// 서버가 보내는 날짜 글. 초 아래 일곱 자리까지 적는다.
fn iso(time: Time) -> String {
    format!("{}.{:07}{}", time.format("%Y-%m-%dT%H:%M:%S"), time.timestamp_subsec_nanos() / 100, time.format("%:z"))
}

fn text(path: &Path) -> String {
    path.to_str().expect("임시 폴더 경로는 글로 적을 수 있다").to_owned()
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("파일을 읽는다")
}

/// 시험 하나가 쓰는 임시 폴더와 그 안의 가짜 Claude. 시험이 끝나면 통째로 지운다.
struct Fixture {
    root: PathBuf,
    files: ClaudeFiles,
    key: [u8; 32],
    store: ClaudeStore,
    closed: Cell<bool>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join("ai-account-switcher-tests").join(new_id());
        let files = ClaudeFiles::new(root.join("claude-app"));
        fs::create_dir_all(files.dir.join("Network")).expect("임시 폴더를 만든다");

        // Claude 와 같은 방식으로, Windows 사용자 계정으로 잠근 열쇠를 Local State 에 둔다
        let mut key = [0u8; 32];
        random(&mut key);
        let mut blob = crypto::KEY_HEADER.as_bytes().to_vec();
        blob.extend(protect(&key, None).expect("열쇠를 잠근다"));
        let state = format!(r#"{{"os_crypt":{{"audit_enabled":true,"encrypted_key":"{}"}}}}"#, base64_encode(&blob));
        fs::write(files.local_state_path(), state).expect("Local State 를 쓴다");

        let located = files.clone();
        let store = ClaudeStore::new(root.join("data"), move || Some(located.clone()));
        Self { root, files, key, store, closed: Cell::new(true) }
    }

    // ───────────── 가짜 자료 ─────────────

    fn token_cache(&self, uuid: &str, token: &str) -> String {
        self.token_cache_until(uuid, token, later())
    }

    fn token_cache_until(&self, uuid: &str, token: &str, expires_at: Time) -> String {
        let far = (later() + days(9)).timestamp_millis();
        let at = expires_at.timestamp_millis();
        let plain = format!(
            r#"{{
  "acct:{uuid}|client:org:aud:user:inference": {{ "token": "wrong-scope", "expiresAt": {far} }},
  "acct:{uuid}|client:org:aud:user:inference user:profile": {{ "token": "{token}", "expiresAt": {at} }},
  "acct:someone-else|client:org:aud:user:profile": {{ "token": "other-account", "expiresAt": {far} }}
}}"#
        );

        let mut nonce = [0u8; crypto::NONCE_SIZE];
        random(&mut nonce);
        let (cipher, tag) = aes_gcm_encrypt(&self.key, &nonce, plain.as_bytes()).expect("토큰 묶음을 잠근다");
        assert_eq!(tag.len(), crypto::TAG_SIZE);

        let mut value = crypto::VALUE_HEADER.as_bytes().to_vec();
        value.extend(nonce);
        value.extend(cipher);
        value.extend(tag);
        base64_encode(&value)
    }

    fn sign_in(&self, uuid: &str, token: &str, cookies: &str) {
        let [cookie_file, cookie_journal] = self.files.cookie_paths();
        fs::write(self.files.config_path(), config(Some(uuid), Some(&self.token_cache(uuid, token))))
            .expect("config.json 을 쓴다");
        fs::write(cookie_file, cookies).expect("쿠키 파일을 쓴다");
        fs::write(cookie_journal, "").expect("쿠키 저널을 쓴다");
    }

    fn live_config(&self) -> String {
        read(&self.files.config_path())
    }

    fn live_entries(&self) -> JsonEntries {
        JsonEntries::parse(&fs::read(self.files.config_path()).expect("config.json 을 읽는다"))
            .expect("config.json 은 JSON 이다")
    }

    fn live_cookies(&self) -> String {
        read(&self.files.cookie_paths()[0])
    }

    fn switch(&mut self, id: &str) -> Result<()> {
        let closed = &self.closed;
        self.store.switch(id, &|| closed.get())
    }

    fn clear_login(&mut self) -> Result<()> {
        let closed = &self.closed;
        self.store.clear_login(&|| closed.get())
    }

    /// A 로 로그인해 등록하고, 로그인 화면으로 보낸 뒤 B 로 로그인해 등록한다.
    fn register_two(&mut self) -> (Account, Account) {
        self.sign_in(UUID_A, "token-a", "cookies-a");
        let profile = ClaudeProfile::new(UUID_A, Some("a@example.com"), Some("A"), Some("Max"));
        let a = self.store.register(UUID_A, Some(&profile), None).expect("A 를 등록한다");
        self.clear_login().expect("로그인을 비운다");
        self.sign_in(UUID_B, "token-b", "cookies-b");
        let profile = ClaudeProfile::new(UUID_B, Some("b@example.com"), Some("B"), Some("Pro"));
        let b = self.store.register(UUID_B, Some(&profile), None).expect("B 를 등록한다");
        (a, b)
    }

    /// 목록에 있는 그 계정의 지금 값. 등록한 뒤에 보관한 시각이 달라진다.
    fn account(&self, account: &Account) -> Account {
        self.store.accounts().iter().find(|a| a.id == account.id).expect("등록된 계정이다").clone()
    }

    fn token(&self, account: &Account) -> Option<String> {
        self.store.bearer(&self.account(account)).map(|bearer| bearer.token)
    }

    fn stamp(&self, account: &Account) -> String {
        self.store.stamp(&self.account(account))
    }

    fn saved_config_path(&self, account: &Account) -> PathBuf {
        self.store.data_dir().join("accounts").join(&account.id).join("config.json")
    }

    fn write_journal(&self, data: &str, written_over: &str) {
        let journal = format!("{} {written_over} .\n{data}", journal::digest(data.as_bytes()));
        fs::write(self.files.journal_path(), journal).expect("저널을 쓴다");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // 실패한 시험이 풀리는 도중에도 불리므로 여기서는 실패를 넘긴다
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Claude 가 쓰는 모양(탭 들여쓰기, 끝 줄바꿈 없음)의 config.json.
fn config(uuid: Option<&str>, token_cache: Option<&str>) -> String {
    let mut lines = vec![
        "\t\"locale\": \"ko-KR\"".to_owned(),
        "\t\"bootFrameLayout\": {\n\t\t\"width\": 1280,\n\t\t\"sidebar\": [\n\t\t\t1,\n\t\t\t2.50\n\t\t]\n\t}"
            .to_owned(),
    ];
    if let Some(uuid) = uuid {
        lines.push(format!("\t\"lastKnownAccountUuid\": \"{uuid}\""));
    }
    if let Some(token_cache) = token_cache {
        lines.push(format!("\t\"oauth:tokenCache\": \"old-{}\"", uuid.unwrap_or_default()));
        lines.push(format!("\t\"oauth:tokenCacheV2\": \"{token_cache}\""));
    }

    lines.push("\t\"updaterAppliedTimes\": 3".to_owned());
    format!("{{\n{}\n}}", lines.join(",\n"))
}

// ───────────── config.json 다루기 ─────────────

#[test]
fn json_entries_writes_back_the_same_bytes() {
    let text = config(Some(UUID_A), Some("cache-value"));

    let written = JsonEntries::parse(text.as_bytes()).expect("JSON 이다").to_bytes();

    assert_eq!(String::from_utf8(written).expect("UTF-8 이다"), text);
}

#[test]
fn json_entries_changes_only_the_touched_entries() {
    let mut entries = JsonEntries::parse(config(Some(UUID_A), Some("cache-value")).as_bytes()).expect("JSON 이다");

    entries.set("lastKnownAccountUuid", format!("\"{UUID_B}\""));
    entries.remove("oauth:tokenCache");

    let expected = config(Some(UUID_A), Some("cache-value"))
        .replace(&format!("\t\"oauth:tokenCache\": \"old-{UUID_A}\",\n"), "")
        .replace(UUID_A, UUID_B);
    assert_eq!(String::from_utf8(entries.to_bytes()).expect("UTF-8 이다"), expected);
}

#[test]
fn json_entries_skips_a_leading_byte_order_mark() {
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend(b"{\"a\": 1}");

    assert_eq!(JsonEntries::parse(&bytes).expect("JSON 이다").get_raw("a"), Some("1"));
}

#[test]
fn newest_picks_the_folder_whose_config_was_written_last() {
    let fx = Fixture::new();
    let old = fx.root.join("old");
    let empty = fx.root.join("empty");
    fs::create_dir_all(&old).expect("폴더를 만든다");
    fs::create_dir_all(&empty).expect("폴더를 만든다");
    fs::write(old.join("config.json"), "{}").expect("옛 config.json 을 쓴다");
    fs::File::options()
        .write(true)
        .open(old.join("config.json"))
        .and_then(|file| file.set_modified(SystemTime::now() - Duration::from_secs(3 * 24 * 3600)))
        .expect("고친 시각을 사흘 전으로 돌린다");
    fs::write(fx.files.config_path(), "{}").expect("config.json 을 쓴다");

    let newest = ClaudeFiles::newest(&[old, empty.clone(), fx.files.dir.clone()]);
    assert_eq!(newest.map(|files| files.dir), Some(fx.files.dir.clone()));
    assert_eq!(ClaudeFiles::newest(&[empty, fx.root.join("missing")]), None);
}

// ───────────── 토큰 풀기 ─────────────

#[test]
fn token_is_unlocked_with_the_key_from_local_state() {
    let fx = Fixture::new();
    let key = crypto::load_key(&fx.files.local_state_path()).expect("열쇠를 푼다");
    let plain = crypto::decrypt(&key, &fx.token_cache(UUID_A, "token-a")).expect("토큰 묶음을 푼다");

    let bearer = crypto::pick_token(&plain, UUID_A).expect("토큰 묶음은 JSON 이다").expect("토큰이 있다");

    assert_eq!(bearer.token, "token-a");
    assert_eq!(bearer.expires_at, Some(later()));
}

#[test]
fn pick_token_ignores_other_accounts() {
    let fx = Fixture::new();
    let plain = crypto::decrypt(&fx.key, &fx.token_cache(UUID_A, "token-a")).expect("토큰 묶음을 푼다");

    assert!(crypto::pick_token(&plain, UUID_B).expect("토큰 묶음은 JSON 이다").is_none());
}

#[test]
fn decrypt_rejects_a_value_changed_after_locking() {
    let fx = Fixture::new();
    let mut bytes = base64_decode(&fx.token_cache(UUID_A, "token-a")).expect("base64 다");
    *bytes.last_mut().expect("비어 있지 않다") ^= 0xFF;

    let result = crypto::decrypt(&fx.key, &base64_encode(&bytes));

    assert!(matches!(result, Err(Error::Crypto(_))));
}

// ───────────── 지금 로그인 ─────────────

#[test]
fn current_is_empty_without_a_token_cache() {
    let fx = Fixture::new();
    fs::write(fx.files.config_path(), config(Some(UUID_A), None)).expect("config.json 을 쓴다");

    assert_eq!(fx.store.current().0, None);
}

#[test]
fn current_follows_the_config_file() {
    let mut fx = Fixture::new();
    fx.sign_in(UUID_A, "token-a", "cookies-a");
    let a = fx.store.register(UUID_A, None, Some("회사")).expect("A 를 등록한다");
    assert_eq!(fx.store.current(), (Some(UUID_A.to_owned()), Some(a)));

    fx.sign_in(UUID_B, "token-b-longer", "cookies-b");

    assert_eq!(fx.store.current(), (Some(UUID_B.to_owned()), None));
}

#[test]
fn register_names_the_account_by_email_and_keeps_names_apart() {
    let mut fx = Fixture::new();
    let same =
        |uuid: &str, name: &str, plan: &str| ClaudeProfile::new(uuid, Some("same@example.com"), Some(name), Some(plan));

    let first = fx.store.register(UUID_A, Some(&same(UUID_A, "A", "Max")), None).expect("등록한다");
    let second = fx.store.register(UUID_B, Some(&same(UUID_B, "B", "Pro")), None).expect("등록한다");
    let third = fx.store.register("cccccccc-0000-4000-8000-000000000003", None, None).expect("등록한다");

    assert_eq!(first.name, "same@example.com");
    assert_eq!(second.name, "same@example.com (Pro)");
    assert_eq!(third.name, "Claude 계정 cccccccc");
}

// ───────────── 전환 ─────────────

#[test]
fn switch_swaps_the_sign_in_and_leaves_other_settings_alone() {
    let mut fx = Fixture::new();
    let (a, b) = fx.register_two();
    let cache_b = fx.live_entries().get_string("oauth:tokenCacheV2");
    assert!(cache_b.is_some());

    fx.switch(&a.id).expect("A 로 전환한다");

    let entries = fx.live_entries();
    assert_eq!(entries.get_string("lastKnownAccountUuid").as_deref(), Some(UUID_A));
    assert_eq!(entries.get_string("oauth:tokenCache"), Some(format!("old-{UUID_A}")));
    assert_eq!(fx.token(&a).as_deref(), Some("token-a"));
    assert_eq!(fx.live_cookies(), "cookies-a");
    assert_eq!(entries.get_raw("locale"), Some("\"ko-KR\""));
    assert_eq!(entries.get_raw("updaterAppliedTimes"), Some("3"));
    assert_eq!(fx.store.current(), (Some(UUID_A.to_owned()), Some(fx.account(&a))));

    // 떠난 계정의 로그인은 보관돼 있어 되돌아갈 수 있다
    fx.switch(&b.id).expect("B 로 전환한다");
    assert_eq!(fx.live_entries().get_string("oauth:tokenCacheV2"), cache_b);
    assert_eq!(fx.live_cookies(), "cookies-b");
}

#[test]
fn switch_keeps_the_latest_tokens_of_the_account_it_leaves() {
    let mut fx = Fixture::new();
    let (a, b) = fx.register_two();
    fx.switch(&a.id).expect("A 로 전환한다");

    // Claude 가 A 로 도는 동안 토큰과 쿠키를 새로 받았다
    fx.sign_in(UUID_A, "token-a-renewed", "cookies-a-renewed");
    fx.switch(&b.id).expect("B 로 전환한다");
    fx.switch(&a.id).expect("A 로 전환한다");

    assert_eq!(fx.token(&a).as_deref(), Some("token-a-renewed"));
    assert_eq!(fx.live_cookies(), "cookies-a-renewed");
}

#[test]
fn switch_registers_an_unknown_account_before_leaving_it() {
    let mut fx = Fixture::new();
    fx.sign_in(UUID_A, "token-a", "cookies-a");
    let a = fx.store.register(UUID_A, None, Some("A")).expect("A 를 등록한다");
    fx.clear_login().expect("로그인을 비운다");
    fx.sign_in(UUID_B, "token-b", "cookies-b");
    fx.store.seen_profile = Some(ClaudeProfile::new(UUID_B, Some("b@example.com"), Some("B"), Some("Pro")));

    fx.switch(&a.id).expect("A 로 전환한다");

    let found: Vec<Account> = fx.store.accounts().iter().filter(|x| x.identity == UUID_B).cloned().collect();
    assert_eq!(found.len(), 1);
    let b = &found[0];
    assert_eq!(b.name, "b@example.com");
    fx.switch(&b.id).expect("B 로 전환한다");
    assert_eq!(fx.live_cookies(), "cookies-b");
}

#[test]
fn switch_to_the_signed_in_account_changes_nothing() {
    let mut fx = Fixture::new();
    let (_, b) = fx.register_two();
    let before = fx.live_config();

    fx.switch(&b.id).expect("이미 로그인한 계정이다");

    assert_eq!(fx.live_config(), before);
}

#[test]
fn prepare_switch_refuses_an_account_without_a_saved_sign_in() {
    let mut fx = Fixture::new();
    fx.sign_in(UUID_A, "token-a", "cookies-a");
    fx.store.register(UUID_A, None, Some("A")).expect("A 를 등록한다");
    let b = fx.store.register(UUID_B, None, Some("B")).expect("B 를 등록한다");

    let error = fx.store.prepare_switch(&b.id).expect_err("보관된 로그인이 없다");

    assert!(matches!(error, Error::Message(_)), "{error:?}");
    assert!(error.to_string().contains("보관된 로그인 정보가 없습니다"));
}

#[test]
fn clear_login_saves_the_sign_in_and_removes_it_from_claude() {
    let mut fx = Fixture::new();
    fx.sign_in(UUID_A, "token-a", "cookies-a");
    let a = fx.store.register(UUID_A, None, Some("A")).expect("A 를 등록한다");

    fx.clear_login().expect("로그인을 비운다");

    let entries = fx.live_entries();
    assert!(entries.names().all(|name| !AUTH_KEYS.contains(&name)));
    assert_eq!(entries.get_raw("locale"), Some("\"ko-KR\""));
    assert!(!fx.files.cookie_paths()[0].exists());
    assert!(fx.store.pending_add);
    assert_eq!(fx.store.current().0, None);
    assert_eq!(fx.token(&a).as_deref(), Some("token-a"));
}

// ───────────── 그만두기 · 되돌리기 ─────────────

#[test]
fn switch_is_called_off_when_claude_keeps_a_sign_in_entry_we_do_not_know() {
    let mut fx = Fixture::new();
    let (a, _) = fx.register_two();
    let text = fx
        .live_config()
        .replace("\t\"updaterAppliedTimes\"", "\t\"oauth:tokenCacheV3\": \"new\",\n\t\"updaterAppliedTimes\"");
    fs::write(fx.files.config_path(), &text).expect("config.json 을 쓴다");

    let error = fx.switch(&a.id).expect_err("모르는 로그인 항목이 있다");

    assert!(error.is_abort(), "{error:?}");
    assert!(error.to_string().contains("oauth:tokenCacheV3"));
    assert_eq!(fx.live_config(), text);
    assert_eq!(fx.live_cookies(), "cookies-b");
}

#[test]
fn switch_is_called_off_when_claude_is_running_again() {
    let mut fx = Fixture::new();
    let (a, _) = fx.register_two();
    let before = fx.live_config();
    fx.closed.set(false);

    let error = fx.switch(&a.id).expect_err("Claude 가 켜져 있다");

    assert!(error.is_abort(), "{error:?}");
    assert_eq!(fx.live_config(), before);
    assert_eq!(fx.live_cookies(), "cookies-b");
}

#[test]
fn failed_switch_puts_the_files_back() {
    let mut fx = Fixture::new();
    let (a, _) = fx.register_two();
    let before = fx.live_config();

    // 보관본이 깨져 있으면 쿠키까지 바꾸기 전에 실패한다
    fs::write(fx.saved_config_path(&a), "not json").expect("보관본을 깨뜨린다");

    assert!(fx.switch(&a.id).is_err());

    assert_eq!(fx.live_config(), before);
    assert_eq!(fx.live_cookies(), "cookies-b");
    assert_eq!(fx.store.current().0.as_deref(), Some(UUID_B));
}

#[test]
fn backups_keep_only_the_latest_ten() {
    let mut fx = Fixture::new();
    let (a, b) = fx.register_two();

    for _ in 0..7 {
        fx.switch(&a.id).expect("A 로 전환한다");
        fx.switch(&b.id).expect("B 로 전환한다");
    }

    let backups = fs::read_dir(fx.store.data_dir().join("backups")).expect("사본 폴더가 있다");
    assert_eq!(backups.flatten().filter(|entry| entry.path().is_dir()).count(), 10);
}

#[test]
fn remove_deletes_the_saved_sign_in() {
    let mut fx = Fixture::new();
    let (a, _) = fx.register_two();
    let dir = fx.store.data_dir().join("accounts").join(&a.id);
    assert!(dir.is_dir());

    fx.store.remove(&a.id).expect("A 를 지운다");

    assert!(!dir.exists());
    assert!(fx.store.accounts().iter().all(|x| x.id != a.id));
}

// ───────────── 설정 저널 ─────────────

#[test]
fn journal_written_over_the_current_config_is_applied_before_the_switch() {
    let mut fx = Fixture::new();
    let (a, _) = fx.register_two();
    let newer = fx.live_config().replace("ko-KR", "en-US");
    fx.write_journal(&newer, &journal::digest(fx.live_config().as_bytes()));

    fx.switch(&a.id).expect("A 로 전환한다");

    let entries = fx.live_entries();
    assert_eq!(entries.get_raw("locale"), Some("\"en-US\""));
    assert_eq!(entries.get_string("lastKnownAccountUuid").as_deref(), Some(UUID_A));
    assert!(!fx.files.journal_path().exists());
}

#[test]
fn journal_written_over_another_config_is_dropped() {
    let mut fx = Fixture::new();
    let (a, _) = fx.register_two();
    fx.write_journal(&fx.live_config().replace("ko-KR", "en-US"), &journal::digest(b"something else"));

    fx.switch(&a.id).expect("A 로 전환한다");

    assert_eq!(fx.live_entries().get_raw("locale"), Some("\"ko-KR\""));
    assert!(!fx.files.journal_path().exists());
}

#[test]
fn journal_in_an_unknown_form_calls_the_switch_off() {
    let mut fx = Fixture::new();
    let (a, _) = fx.register_two();
    let before = fx.live_config();
    fs::write(fx.files.journal_path(), "v2 header we do not know\n{}").expect("저널을 쓴다");

    let error = fx.switch(&a.id).expect_err("모르는 모양의 저널이다");

    assert!(error.is_abort(), "{error:?}");
    assert_eq!(fx.live_config(), before);
    assert!(fx.files.journal_path().exists());
}

#[test]
fn journal_with_an_unknown_sign_in_entry_calls_the_switch_off() {
    let mut fx = Fixture::new();
    let (a, _) = fx.register_two();
    let before = fx.live_config();
    fx.write_journal("{\"oauth:tokenCacheV3\": \"new\"}", &journal::digest(b"something else"));

    // Claude 를 끄기 전에 미리 가려낸다
    let error = fx.store.prepare_switch(&a.id).expect_err("저널에 모르는 로그인 항목이 있다");

    assert!(error.is_abort(), "{error:?}");
    assert_eq!(fx.live_config(), before);
}

#[test]
fn failure_after_applying_the_journal_puts_the_journal_back_too() {
    let mut fx = Fixture::new();
    let (a, _) = fx.register_two();
    let before = fx.live_config();
    fx.write_journal(&before.replace("ko-KR", "en-US"), &journal::digest(before.as_bytes()));
    let journal_text = read(&fx.files.journal_path());
    fs::write(fx.saved_config_path(&a), "not json").expect("보관본을 깨뜨린다");

    assert!(fx.switch(&a.id).is_err());

    assert_eq!(fx.live_config(), before);
    assert_eq!(read(&fx.files.journal_path()), journal_text);
}

// ───────────── 사용량 · 계정 정보 ─────────────

#[test]
fn bearer_reads_the_saved_sign_in_of_an_account_that_is_not_signed_in() {
    let mut fx = Fixture::new();
    let (a, b) = fx.register_two();

    assert_eq!(fx.token(&a).as_deref(), Some("token-a"));
    assert_eq!(fx.token(&b).as_deref(), Some("token-b"));
    assert_eq!(fx.store.live_bearer(UUID_B).map(|bearer| bearer.token).as_deref(), Some("token-b"));
    assert!(fx.store.live_bearer(UUID_A).is_none());
}

#[test]
fn stamp_changes_when_claude_renews_the_tokens_of_the_signed_in_account() {
    let mut fx = Fixture::new();
    let (a, b) = fx.register_two();
    let live_before = fx.stamp(&b);
    let saved_before = fx.stamp(&a);

    fx.sign_in(UUID_B, "token-b-renewed", "cookies-b");

    assert_ne!(fx.stamp(&b), live_before);
    assert_eq!(fx.stamp(&a), saved_before);
}

#[test]
fn usage_is_asked_with_each_accounts_own_token() {
    let mut fx = Fixture::new();
    let (a, b) = fx.register_two();
    let now = later() - days(1);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let body = format!(
        r#"{{"five_hour":{{"utilization":42.4,"resets_at":"{}"}},"seven_day":{{"utilization":18,"resets_at":{}}},"limits":[]}}"#,
        iso(now + hours(2)),
        (now + days(3)).timestamp()
    );
    let seen = asked.clone();
    let mut monitor = UsageMonitor::new(
        Arc::new(move |bearer: &BearerToken| {
            seen.lock().expect("잠근다").push(bearer.token.clone());
            UsageResponse::new(200, Some(body.as_bytes()), None)
        }),
        usage::parse_claude,
    )
    .with_clock(move || now);

    monitor.refresh(&mut fx.store, Some(&b.id), false);

    assert_eq!(*asked.lock().expect("잠근다"), ["token-a", "token-b"]);
    let usage = monitor.get(&a.id).expect("A 의 사용량을 받았다");
    assert_eq!(usage.state, UsageState::Ok);
    let primary = usage.primary.as_ref().expect("5시간 창이 있다");
    let secondary = usage.secondary.as_ref().expect("주간 창이 있다");
    assert_eq!(primary.used_percent, 42.4);
    assert_eq!(primary.reset_at, Some(now + hours(2)));
    assert_eq!(secondary.reset_at.map(|at| at.timestamp()), Some((now + days(3)).timestamp()));
    assert!(usage::describe(Some(&usage), now, true).expect("보일 글이 있다").starts_with("5시간 42%"));
    assert_eq!(usage::describe(Some(&usage), now, false).as_deref(), Some("5시간 42%  ·  주간 18%"));
}

#[test]
fn expired_token_is_not_sent() {
    let mut fx = Fixture::new();
    let cache = fx.token_cache_until(UUID_A, "token-a", later() - days(30));
    fs::write(fx.files.config_path(), config(Some(UUID_A), Some(&cache))).expect("config.json 을 쓴다");
    let a = fx.store.register(UUID_A, None, Some("A")).expect("A 를 등록한다");
    let asked = Arc::new(Mutex::new(0));
    let seen = asked.clone();
    let mut monitor = UsageMonitor::new(
        Arc::new(move |_: &BearerToken| {
            *seen.lock().expect("잠근다") += 1;
            UsageResponse::new(200, Some(b"{}"), None)
        }),
        usage::parse_claude,
    )
    .with_clock(later);

    monitor.refresh(&mut fx.store, Some(&a.id), false);

    assert_eq!(*asked.lock().expect("잠근다"), 0);
    assert_eq!(monitor.get(&a.id).map(|usage| usage.state), Some(UsageState::Expired));
}

#[test]
fn parse_claude_leaves_out_a_limit_the_account_does_not_have() {
    let windows =
        usage::parse_claude(br#"{"five_hour":null,"seven_day":{"utilization":null,"resets_at":null}}"#, later());

    assert_eq!(windows, Some(UsageWindows { primary: None, secondary: None, extra: None }));
    assert_eq!(usage::parse_claude(b"[]", later()), None);
}

#[test]
fn parse_claude_reads_the_limit_of_one_model() {
    let weekly = later() + days(2);
    let json = r#"
        {"five_hour":{"utilization":10,"resets_at":"SESSION"},
         "seven_day":{"utilization":28,"resets_at":"WEEKLY"},
         "limits":[
          {"kind":"session","group":"session","percent":10,"resets_at":"SESSION","scope":null},
          {"kind":"weekly_all","group":"weekly","percent":28,"resets_at":"WEEKLY","scope":null},
          {"kind":"weekly_scoped","group":"weekly","percent":47,"percent_precise":46.9,"resets_at":"WEEKLY",
           "scope":{"model":{"id":null,"display_name":"Fable"},"surface":null}},
          {"kind":"weekly_scoped","group":"weekly","percent":5,"resets_at":null,"scope":{"model":null,"surface":"x"}}]}
        "#
    .replace("SESSION", &iso(later() + hours(3)))
    .replace("WEEKLY", &iso(weekly));

    let windows = usage::parse_claude(json.as_bytes(), later()).expect("응답 모양이다");

    let extra = windows.extra.clone().expect("모델별 한도가 있다");
    assert_eq!(extra.len(), 1);
    let fable = extra[0].clone();
    assert_eq!(fable, UsageWindow::new(46.9, 7 * 24 * 3600, Some(weekly)).named("Fable"));

    // 초기화 시각이 주간 창과 같아 되풀이해 적지 않는다
    let snapshot = UsageSnapshot {
        state: UsageState::Ok,
        primary: windows.primary,
        secondary: windows.secondary,
        at: later(),
        extra: windows.extra,
    };
    assert_eq!(
        usage::describe(Some(&snapshot), later(), false).as_deref(),
        Some("5시간 10%  ·  주간 28%  ·  Fable 주간 47%")
    );
    assert!(usage::describe(Some(&snapshot), later(), true)
        .expect("보일 글이 있다")
        .ends_with("초기화)  ·  Fable 주간 47%"));

    // 초기화 시각이 다르면 적는다
    let other =
        UsageSnapshot { extra: Some(vec![UsageWindow { reset_at: Some(weekly + days(1)), ..fable }]), ..snapshot };
    assert!(usage::describe(Some(&other), later(), true).expect("보일 글이 있다").ends_with("초기화)"));
}

#[test]
fn profile_reads_the_plan() {
    let cases = [
        (
            r#"{"account":{"uuid":"u1","email":"a@example.com","display_name":"A"},"organization":{"organization_type":"claude_max"}}"#,
            Some("Max"),
        ),
        (
            r#"{"account":{"uuid":"u1","email":"a@example.com","has_claude_pro":true},"organization":{"organization_type":"other"}}"#,
            Some("Pro"),
        ),
        (r#"{"account":{"uuid":"u1","email":"a@example.com"}}"#, None),
    ];

    for (json, plan) in cases {
        let profile = ClaudeProfile::parse(json.as_bytes()).expect("계정 정보다");

        assert_eq!(profile.uuid, "u1", "{json}");
        assert_eq!(profile.email.as_deref(), Some("a@example.com"), "{json}");
        assert_eq!(profile.plan.as_deref(), plan, "{json}");
    }
}

#[test]
fn profile_without_an_account_is_not_a_profile() {
    assert_eq!(ClaudeProfile::parse(br#"{"error":"unauthorized"}"#), None);
    assert_eq!(ClaudeProfile::parse(b"not json"), None);
}

// ───────────── 실행 파일 · 데이터 폴더 ─────────────

#[test]
fn app_id_is_made_from_the_store_install_folder() {
    let cases = [
        (
            r"C:\Program Files\WindowsApps\Claude_19.39161.1.0_x64__pzs8sxrjxfjjc\app\Claude.exe",
            Some("Claude_pzs8sxrjxfjjc!Claude"),
        ),
        (r"C:\Users\me\AppData\Local\AnthropicClaude\claude.exe", None),
    ];

    for (exe, app_id) in cases {
        assert_eq!(claude_processes::app_id_from_path(exe).as_deref(), app_id, "{exe}");
    }
}

#[test]
fn only_a_claude_exe_next_to_the_app_bundle_is_the_desktop_app() {
    let fx = Fixture::new();
    let app = fx.root.join("app");
    fs::create_dir_all(app.join("resources")).expect("폴더를 만든다");
    fs::write(app.join("resources").join("app.asar"), "").expect("app.asar 를 쓴다");
    let cli = fx.root.join("claude-code");
    fs::create_dir_all(&cli).expect("폴더를 만든다");

    assert!(claude_processes::is_desktop_app(&text(&app.join("Claude.exe"))));
    assert!(!claude_processes::is_desktop_app(&text(&cli.join("claude.exe"))));
    assert!(!claude_processes::is_desktop_app(&text(&app.join("other.exe"))));
}
