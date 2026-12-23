//! 터미널 Claude Code 계정 시험. 임시 폴더에 만든 가짜 Claude Code 설정 폴더만 쓴다.
//! 실제 로그인 파일과 서버는 건드리지 않는다.

#![cfg(windows)]

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};

use ai_account_switcher::account_store::Account;
use ai_account_switcher::claude_code::{ClaudeCodeFiles, ClaudeCodeStore};
use ai_account_switcher::claude_desktop::JsonEntries;
use ai_account_switcher::claude_processes;
use ai_account_switcher::claude_store::ClaudeProfile;
use ai_account_switcher::win::new_id;
use ai_account_switcher::{Error, Result, Time};
use chrono::TimeZone;

const UUID_A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const UUID_B: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const UUID_DESKTOP: &str = "dddddddd-0000-4000-8000-000000000009";

const MCP_ONLY: &str = r#"{"mcpOAuth":{"plugin:x|1":{"serverName":"x","accessToken":"mcp-secret"}}}"#;

fn later() -> Time {
    chrono::Utc.with_ymd_and_hms(2027, 1, 20, 0, 0, 0).single().expect("있는 시각이다").fixed_offset()
}

fn text(path: &Path) -> String {
    path.to_str().expect("임시 폴더 경로는 글로 적을 수 있다").to_owned()
}

/// Claude Code 가 쓰는 모양(한 줄, 끝 줄바꿈 없음). MCP 토큰이 같은 파일에 있다.
fn credentials(access: &str, refresh: &str) -> String {
    credentials_until(access, refresh, later())
}

fn credentials_until(access: &str, refresh: &str, expires_at: Time) -> String {
    format!(
        r#"{{"claudeAiOauth":{{"accessToken":"{access}","refreshToken":"{refresh}","expiresAt":{},"scopes":["user:inference","user:profile"],"subscriptionType":"max"}},"mcpOAuth":{{"plugin:x|1":{{"serverName":"x","accessToken":"mcp-secret"}}}}}}"#,
        expires_at.timestamp_millis()
    )
}

/// Claude Code 가 쓰는 모양(두 칸 들여쓰기, 끝 줄바꿈 없음)의 .claude.json. 시작 횟수는 48 이다.
fn config(uuid: Option<&str>) -> String {
    config_with(uuid, 48)
}

fn config_with(uuid: Option<&str>, startups: u32) -> String {
    let mut lines = vec![format!("  \"numStartups\": {startups}")];
    if let Some(uuid) = uuid {
        lines.push(format!(
            "  \"oauthAccount\": {{\n    \"accountUuid\": \"{uuid}\",\n    \"emailAddress\": \"{}@example.com\"\n  }}",
            &uuid[..1]
        ));
    }
    lines.push("  \"projects\": {\n    \"C:/work\": {\n      \"allowedTools\": []\n    }\n  }".to_owned());
    format!("{{\n{}\n}}", lines.join(",\n"))
}

/// 시험 하나가 쓰는 임시 폴더와 그 안의 가짜 Claude Code. 시험이 끝나면 통째로 지운다.
struct Fixture {
    root: PathBuf,
    files: ClaudeCodeFiles,
    store: ClaudeCodeStore,
    closed: Cell<bool>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join("ai-account-switcher-tests").join(new_id());
        let files = ClaudeCodeFiles::new(root.join(".claude"), root.join(".claude.json"));
        fs::create_dir_all(&files.dir).expect("임시 폴더를 만든다");
        let store = Self::open_store(&root, &files);
        Self { root, files, store, closed: Cell::new(true) }
    }

    fn open_store(root: &Path, files: &ClaudeCodeFiles) -> ClaudeCodeStore {
        let located = files.clone();
        ClaudeCodeStore::new(root.join("data"), move || Some(located.clone()))
    }

    // ───────────── 가짜 자료 ─────────────

    fn write_credentials(&self, text: &str) {
        fs::write(self.files.credentials_path(), text).expect(".credentials.json 을 쓴다");
    }

    fn write_config(&self, text: &str) {
        fs::write(&self.files.config_path, text).expect(".claude.json 을 쓴다");
    }

    fn credentials_text(&self) -> String {
        fs::read_to_string(self.files.credentials_path()).expect(".credentials.json 을 읽는다")
    }

    fn config_text(&self) -> String {
        fs::read_to_string(&self.files.config_path).expect(".claude.json 을 읽는다")
    }

    /// 지금 로그인의 지문.
    fn live_stamp(&self) -> String {
        self.store.current().0.expect("로그인이 있다").stamp()
    }

    /// 로그인하고, 서버가 누구인지 알려 준 것까지 흉내 낸다.
    fn sign_in(&mut self, uuid: &str, access: &str, refresh: &str) -> Account {
        self.write_credentials(&credentials(access, refresh));
        self.write_config(&config(Some(uuid)));
        let profile = ClaudeProfile::new(uuid, Some(&format!("{}@example.com", &uuid[..1])), None, Some("Max"));
        let stamp = self.live_stamp();
        self.store.identify(&stamp, &profile).expect("로그인의 주인을 적는다");
        self.store.register(uuid, Some(&profile), None).expect("계정을 등록한다")
    }

    fn register_two(&mut self) -> (Account, Account) {
        let a = self.sign_in(UUID_A, "access-a", "refresh-a");
        self.clear_login().expect("로그인을 비운다");
        self.store.pending_add = false;
        let b = self.sign_in(UUID_B, "access-b", "refresh-b");
        (a, b)
    }

    fn switch(&mut self, id: &str) -> Result<()> {
        let closed = &self.closed;
        self.store.switch(id, &|| closed.get())
    }

    fn clear_login(&mut self) -> Result<()> {
        let closed = &self.closed;
        self.store.clear_login(&|| closed.get())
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

    /// 지금 로그인한 계정의 ID. 누구 것인지 모르거나 등록 안 된 계정이면 None.
    fn current_id(&self) -> Option<String> {
        self.store.current().2.map(|account| account.id)
    }

    fn is_signed_out(&self) -> bool {
        let (login, uuid, account) = self.store.current();
        login.is_none() && uuid.is_none() && account.is_none()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // 실패한 시험이 풀리는 도중에도 불리므로 여기서는 실패를 넘긴다
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn is_message(error: &Error) -> bool {
    matches!(error, Error::Message(_))
}

// ───────────── 파일 모양 ─────────────

#[test]
fn json_entries_writes_the_file_back_in_its_own_style() {
    let cases = [
        "{\n  \"a\": 1,\n  \"b\": {\n    \"c\": [\n      1\n    ]\n  }\n}",
        "{\"a\":1,\"b\":{\"c\":[1]}}",
        "{\n\t\"a\": 1,\n\t\"b\": \"x\"\n}",
    ];

    for text in cases {
        let written = JsonEntries::parse_keeping_style(text.as_bytes()).expect("JSON 이다").to_bytes();

        assert_eq!(written, text.as_bytes(), "{text}");
    }
}

// ───────────── 지금 로그인 ─────────────

#[test]
fn signed_out_file_is_no_login() {
    let fx = Fixture::new();
    assert!(!fx.store.is_installed());

    // Claude Code 는 로그아웃하면 항목을 지우지 않고 토큰만 비운다
    fx.write_credentials(&credentials("", ""));

    assert!(fx.store.is_installed());
    assert!(fx.is_signed_out());
}

#[test]
fn login_is_nobodys_until_the_server_names_it() {
    let mut fx = Fixture::new();
    fx.write_credentials(&credentials("access-a", "refresh-a"));
    fx.write_config(&config(Some(UUID_A)));

    // 파일의 계정 표시는 데스크톱 앱도 고쳐 쓰므로 믿지 않는다
    let (login, uuid, account) = fx.store.current();
    let login = login.expect("로그인이 있다");
    assert_eq!(uuid, None);
    assert_eq!(account, None);
    let error = fx.store.prepare_change().expect_err("누구 것인지 모른다");
    assert!(is_message(&error), "{error:?}");
    let error = fx.clear_login().expect_err("누구 것인지 모른다");
    assert!(is_message(&error), "{error:?}");
    assert!(fx.credentials_text().contains("access-a"));

    fx.store
        .identify(&login.stamp(), &ClaudeProfile::new(UUID_A, Some("a@example.com"), None, Some("Max")))
        .expect("주인을 적는다");

    assert_eq!(fx.store.current().1.as_deref(), Some(UUID_A));
    assert_eq!(fx.store.current().2, None);
    let seen = fx.store.seen_profile.clone();
    let registered = fx.store.register(UUID_A, seen.as_ref(), None).expect("계정을 등록한다");
    assert_eq!(registered.name, "a@example.com");
    assert_eq!(fx.store.current().2, Some(registered));
}

#[test]
fn answer_for_an_older_login_is_dropped() {
    let mut fx = Fixture::new();
    fx.write_credentials(&credentials("access-a", "refresh-a"));
    let old = fx.live_stamp();
    fx.write_credentials(&credentials("access-b", "refresh-b-longer"));

    fx.store.identify(&old, &ClaudeProfile::new(UUID_A, None, None, None)).expect("옛 답은 버린다");

    assert_eq!(fx.store.current().1, None);
}

#[test]
fn same_login_is_still_known_after_claude_code_renews_the_token() {
    let mut fx = Fixture::new();
    let a = fx.sign_in(UUID_A, "access-a", "refresh-a");
    let before = fx.stamp(&a);

    fx.write_credentials(&credentials_until("access-a-renewed", "refresh-a", later() + chrono::Duration::days(1)));

    assert_eq!(fx.current_id(), Some(a.id.clone()));
    assert_eq!(fx.token(&a).as_deref(), Some("access-a-renewed"));
    assert_ne!(fx.stamp(&a), before);
}

// ───────────── 전환 ─────────────

#[test]
fn add_account_keeps_the_login_and_clears_only_the_login_entries() {
    let mut fx = Fixture::new();
    let a = fx.sign_in(UUID_A, "access-a", "refresh-a");

    fx.clear_login().expect("로그인을 비운다");

    assert!(fx.store.pending_add);
    assert_eq!(fx.credentials_text(), MCP_ONLY);
    assert_eq!(fx.config_text(), config(None));
    assert!(fx.is_signed_out());
    assert_eq!(fx.token(&a).as_deref(), Some("access-a"));
}

#[test]
fn switch_swaps_the_login_and_leaves_the_rest_of_both_files() {
    let mut fx = Fixture::new();
    let (a, b) = fx.register_two();
    fx.write_config(&config_with(Some(UUID_B), 77));

    fx.switch(&a.id).expect("A 로 전환한다");

    assert_eq!(fx.credentials_text(), credentials("access-a", "refresh-a"));
    assert_eq!(fx.config_text(), config_with(Some(UUID_A), 77));
    assert_eq!(fx.current_id(), Some(a.id.clone()));

    fx.switch(&b.id).expect("B 로 전환한다");

    assert_eq!(fx.credentials_text(), credentials("access-b", "refresh-b"));
    assert_eq!(fx.config_text(), config_with(Some(UUID_B), 77));
    assert_eq!(fx.current_id(), Some(b.id.clone()));
}

#[test]
fn switch_keeps_the_token_claude_code_renewed_last() {
    let mut fx = Fixture::new();
    let (a, b) = fx.register_two();
    fx.write_credentials(&credentials("access-b-renewed", "refresh-b-rotated"));
    let stamp = fx.live_stamp();
    fx.store.identify(&stamp, &ClaudeProfile::new(UUID_B, None, None, None)).expect("주인을 적는다");

    fx.switch(&a.id).expect("A 로 전환한다");
    fx.switch(&b.id).expect("B 로 전환한다");

    assert_eq!(fx.credentials_text(), credentials("access-b-renewed", "refresh-b-rotated"));
}

#[test]
fn account_info_written_by_the_desktop_app_is_not_kept_as_this_accounts() {
    let mut fx = Fixture::new();
    let (a, b) = fx.register_two();

    // 데스크톱 앱의 Code 탭이 자기 계정으로 고쳐 쓴 상태
    fx.write_config(&config(Some(UUID_DESKTOP)));
    fx.switch(&a.id).expect("A 로 전환한다");
    assert_eq!(fx.config_text(), config(Some(UUID_A)));

    // B 의 표시는 보관된 적이 없으므로 지워서 Claude Code 가 다시 받게 한다
    fx.write_config(&config(Some(UUID_DESKTOP)));
    fx.switch(&b.id).expect("B 로 전환한다");
    assert_eq!(fx.config_text(), config(None));
    assert_eq!(fx.current_id(), Some(b.id.clone()));
}

#[test]
fn switch_is_called_off_while_claude_code_runs() {
    let mut fx = Fixture::new();
    let (a, b) = fx.register_two();
    fx.closed.set(false);

    let error = fx.switch(&a.id).expect_err("Claude Code 가 켜져 있다");

    assert!(is_message(&error), "{error:?}");
    assert_eq!(fx.credentials_text(), credentials("access-b", "refresh-b"));
    assert_eq!(fx.current_id(), Some(b.id.clone()));
}

#[test]
fn switch_to_an_account_without_a_saved_login_is_refused_before_anything_closes() {
    let mut fx = Fixture::new();
    let (a, _) = fx.register_two();
    fs::remove_dir_all(fx.store.data_dir().join("accounts").join(&a.id)).expect("보관본을 지운다");

    let error = fx.store.prepare_switch(&a.id).expect_err("보관된 로그인이 없다");
    assert!(is_message(&error), "{error:?}");
    let error = fx.switch(&a.id).expect_err("보관된 로그인이 없다");
    assert!(is_message(&error), "{error:?}");
    assert_eq!(fx.credentials_text(), credentials("access-b", "refresh-b"));
}

#[test]
fn failed_switch_puts_the_login_back() {
    let mut fx = Fixture::new();
    let (a, b) = fx.register_two();
    fx.write_config("{ 쓰다 만 파일");

    let error = fx.switch(&a.id).expect_err(".claude.json 이 깨져 있다");

    assert!(error.is_json(), "{error:?}");
    assert_eq!(fx.credentials_text(), credentials("access-b", "refresh-b"));
    assert_eq!(fx.current_id(), Some(b.id.clone()));
}

#[test]
fn missing_config_file_is_not_created() {
    let mut fx = Fixture::new();
    let (a, _) = fx.register_two();
    fs::remove_file(&fx.files.config_path).expect(".claude.json 을 지운다");

    fx.switch(&a.id).expect("A 로 전환한다");

    assert_eq!(fx.credentials_text(), credentials("access-a", "refresh-a"));
    assert!(!fx.files.config_path.exists());
}

// ───────────── 보관 ─────────────

#[test]
fn saved_login_is_locked_and_removed_with_the_account() {
    let mut fx = Fixture::new();
    let (a, b) = fx.register_two();
    let saved = fx.store.data_dir().join("accounts").join(&a.id).join("login.bin");

    let locked = fs::read(&saved).expect("보관본을 읽는다");
    assert!(!locked.windows(b"refresh-a".len()).any(|part| part == b"refresh-a"));
    assert_eq!(fx.token(&a).as_deref(), Some("access-a"));
    assert_eq!(fx.token(&b).as_deref(), Some("access-b"));
    assert!(fx.stamp(&a).starts_with("saved:"));
    assert!(fx.stamp(&b).starts_with("live:"));

    fx.store.remove(&a.id).expect("A 를 지운다");

    assert!(!saved.exists());
    assert_eq!(fx.store.accounts().iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), [b.id.as_str()]);
    assert_eq!(fx.credentials_text(), credentials("access-b", "refresh-b"));
}

#[test]
fn list_and_known_login_survive_a_restart() {
    let mut fx = Fixture::new();
    let (a, b) = fx.register_two();

    let again = Fixture::open_store(&fx.root, &fx.files);

    assert_eq!(
        again.accounts().iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
        [a.name.as_str(), b.name.as_str()]
    );
    assert_eq!(again.current().2.map(|account| account.id), Some(b.id));
}

// ───────────── 프로세스 ─────────────

#[test]
fn claude_code_started_by_the_desktop_app_is_not_a_terminal_one() {
    let fx = Fixture::new();
    let desktop_data = fx.root.join("Claude-Data").join("claude_x");
    let terminal = text(&fx.root.join(".local").join("bin").join("claude.exe"));
    let from_desktop = text(&desktop_data.join("claude-code").join("2.1.0").join("claude.exe"));
    let desktop_data = text(&desktop_data);

    assert!(claude_processes::is_terminal_path(Some(&terminal), Some(&desktop_data)));
    assert!(claude_processes::is_terminal_path(Some(&terminal), None));
    assert!(!claude_processes::is_terminal_path(Some(&from_desktop), Some(&desktop_data)));
    assert!(!claude_processes::is_terminal_path(None, Some(&desktop_data)));
}
