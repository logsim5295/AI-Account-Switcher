//! Codex 계정 보관함 시험. 임시 폴더만 쓴다. 실제 Codex 로그인 파일은 건드리지 않는다.

#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};

use ai_account_switcher::account_store::{AccountStore, SyncEvent};
use ai_account_switcher::auth_file;
use ai_account_switcher::codex_processes::{classify, CodexKind};
use ai_account_switcher::win::{base64url_encode, new_id};
use ai_account_switcher::Error;
use serde_json::json;

/// 시험 하나가 쓰는 임시 폴더. 시험이 끝나면 통째로 지운다.
struct Fixture {
    root: PathBuf,
    codex_home: PathBuf,
    data_dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join("ai-account-switcher-tests").join(new_id());
        let codex_home = root.join("codex");
        let data_dir = root.join("data");
        fs::create_dir_all(&codex_home).expect("임시 폴더를 만든다");
        Self { root, codex_home, data_dir }
    }

    fn auth_path(&self) -> PathBuf {
        self.codex_home.join("auth.json")
    }

    fn new_store(&self) -> AccountStore {
        AccountStore::new(&self.codex_home, &self.data_dir)
    }

    fn write_auth(&self, bytes: &[u8]) {
        fs::write(self.auth_path(), bytes).expect("auth.json 을 쓴다");
    }

    fn read_auth(&self) -> Vec<u8> {
        fs::read(self.auth_path()).expect("auth.json 을 읽는다")
    }

    fn delete_auth(&self) {
        fs::remove_file(self.auth_path()).expect("auth.json 을 지운다");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // 실패한 시험이 풀리는 도중에도 불리므로 여기서는 실패를 넘긴다
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// 가짜 토큰으로 auth.json 과 같은 모양을 만든다. 갱신 토큰은 "refresh-1", 요금제는 "plus" 다.
fn make_auth(email: &str, account_id: &str) -> Vec<u8> {
    make_auth_with(email, account_id, "refresh-1", "plus")
}

fn make_auth_with(email: &str, account_id: &str, refresh: &str, plan: &str) -> Vec<u8> {
    let encode = |text: &str| base64url_encode(text.as_bytes());

    let payload = json!({
        "email": email,
        "sub": format!("auth0|{email}"),
        "https://api.openai.com/auth": {
            "chatgpt_plan_type": plan,
            "chatgpt_user_id": format!("user-{email}"),
            "chatgpt_account_id": account_id,
        },
    });
    let jwt = format!("{}.{}.signature", encode(r#"{"alg":"none"}"#), encode(&payload.to_string()));

    let auth = json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": null,
        "tokens": {
            "id_token": jwt,
            "access_token": format!("access-{email}"),
            "refresh_token": refresh,
            "account_id": account_id,
        },
        "last_refresh": "2026-01-01T00:00:00Z",
    });
    serde_json::to_vec(&auth).expect("JSON 으로 적는다")
}

/// 폴더 아래의 모든 파일. 하위 폴더까지 본다.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).expect("폴더를 읽는다") {
        let path = entry.expect("폴더를 읽는다").path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

#[test]
fn parse_reads_email_plan_and_identity() {
    let info = auth_file::parse(&make_auth_with("a@example.com", "acc-a", "refresh-1", "team"));

    let info = info.expect("계정을 알아낸다");
    assert_eq!(info.email.as_deref(), Some("a@example.com"));
    assert_eq!(info.plan.as_deref(), Some("team"));
    assert_eq!(info.label, "a@example.com");
}

#[test]
fn parse_separates_workspaces_of_same_user() {
    let personal = auth_file::parse(&make_auth("a@example.com", "acc-personal")).expect("계정을 알아낸다");
    let team = auth_file::parse(&make_auth("a@example.com", "acc-team")).expect("계정을 알아낸다");

    assert_ne!(personal.identity, team.identity);
}

#[test]
fn parse_keeps_identity_when_tokens_refresh() {
    let before = auth_file::parse(&make_auth_with("a@example.com", "acc-a", "refresh-1", "plus"));
    let after = auth_file::parse(&make_auth_with("a@example.com", "acc-a", "refresh-2", "plus"));

    assert_eq!(before.expect("계정을 알아낸다").identity, after.expect("계정을 알아낸다").identity);
}

#[test]
fn parse_reads_api_key_login_without_exposing_key() {
    let json = br#"{"auth_mode":"apikey","OPENAI_API_KEY":"sk-test-abcdwxyz"}"#;

    let info = auth_file::parse(json);

    let info = info.expect("계정을 알아낸다");
    assert!(info.identity.starts_with("apikey:"), "{}", info.identity);
    assert!(!format!("{}{}", info.identity, info.label).contains("sk-test-abcd"));
}

#[test]
fn parse_returns_null_for_unknown_content() {
    for text in ["", "not json", "[]", r#"{"tokens":{}}"#] {
        assert_eq!(auth_file::parse(text.as_bytes()), None, "{text:?}");
    }
}

#[test]
fn register_current_without_login_throws() {
    let fx = Fixture::new();

    let result = fx.new_store().register_current(None);

    assert!(matches!(result, Err(Error::Message(_))), "{result:?}");
}

#[test]
fn register_current_stores_encrypted_copy() {
    let fx = Fixture::new();
    fx.write_auth(&make_auth_with("a@example.com", "acc-a", "secret-refresh-token", "plus"));
    let mut store = fx.new_store();

    let account = store.register_current(Some("회사")).unwrap();

    assert_eq!(account.name, "회사");
    assert_eq!(store.current().1, Some(account));
    let files = files_under(&fx.data_dir);
    assert!(!files.is_empty());
    for file in files {
        let text = String::from_utf8_lossy(&fs::read(&file).unwrap()).into_owned();
        assert!(!text.contains("secret-refresh-token"), "{}", file.display());
    }
}

#[test]
fn register_current_twice_keeps_one_account() {
    let fx = Fixture::new();
    fx.write_auth(&make_auth("a@example.com", "acc-a"));
    let mut store = fx.new_store();

    store.register_current(None).unwrap();
    store.register_current(None).unwrap();

    assert_eq!(store.accounts().len(), 1);
}

#[test]
fn switch_restores_exact_login_file() {
    let fx = Fixture::new();
    let auth_a = make_auth("a@example.com", "acc-a");
    let auth_b = make_auth("b@example.com", "acc-b");
    let mut store = fx.new_store();
    fx.write_auth(&auth_a);
    let a = store.register_current(None).unwrap();
    fx.write_auth(&auth_b);
    let b = store.register_current(None).unwrap();

    store.switch(&a.id).unwrap();

    assert_eq!(fx.read_auth(), auth_a);
    assert_eq!(store.current().1.as_ref(), Some(&a));

    store.switch(&b.id).unwrap();

    assert_eq!(fx.read_auth(), auth_b);
}

#[test]
fn switch_saves_refreshed_tokens_of_account_being_left() {
    let fx = Fixture::new();
    let mut store = fx.new_store();
    fx.write_auth(&make_auth_with("a@example.com", "acc-a", "refresh-1", "plus"));
    let a = store.register_current(None).unwrap();
    fx.write_auth(&make_auth("b@example.com", "acc-b"));
    let b = store.register_current(None).unwrap();
    store.switch(&a.id).unwrap();

    // Codex 가 A 계정으로 도는 동안 토큰을 갱신했다
    let refreshed = make_auth_with("a@example.com", "acc-a", "refresh-2", "plus");
    fx.write_auth(&refreshed);
    store.switch(&b.id).unwrap();
    store.switch(&a.id).unwrap();

    assert_eq!(fx.read_auth(), refreshed);
}

#[test]
fn switch_registers_unknown_current_login_instead_of_losing_it() {
    let fx = Fixture::new();
    let mut store = fx.new_store();
    fx.write_auth(&make_auth("a@example.com", "acc-a"));
    let a = store.register_current(None).unwrap();
    let auth_c = make_auth("c@example.com", "acc-c");
    fx.write_auth(&auth_c);

    store.switch(&a.id).unwrap();

    assert_eq!(store.accounts().len(), 2);
    let found: Vec<_> = store.accounts().iter().filter(|x| x.email.as_deref() == Some("c@example.com")).collect();
    assert_eq!(found.len(), 1);
    let c = found[0].clone();
    store.switch(&c.id).unwrap();
    assert_eq!(fx.read_auth(), auth_c);
}

#[test]
fn switch_without_current_login_still_works() {
    let fx = Fixture::new();
    let auth_a = make_auth("a@example.com", "acc-a");
    let mut store = fx.new_store();
    fx.write_auth(&auth_a);
    let a = store.register_current(None).unwrap();
    fx.delete_auth();

    store.switch(&a.id).unwrap();

    assert_eq!(fx.read_auth(), auth_a);
}

#[test]
fn clear_login_then_new_login_is_registered_by_sync() {
    let fx = Fixture::new();
    let mut store = fx.new_store();
    fx.write_auth(&make_auth("a@example.com", "acc-a"));

    store.clear_login().unwrap();

    assert!(!fx.auth_path().exists());
    assert_eq!(store.accounts().len(), 1);
    assert_eq!(store.sync().event, SyncEvent::None);

    fx.write_auth(&make_auth("b@example.com", "acc-b"));
    let result = store.sync();

    assert_eq!(result.event, SyncEvent::Added);
    assert_eq!(result.account.expect("등록한 계정을 돌려준다").email.as_deref(), Some("b@example.com"));
    assert_eq!(store.accounts().len(), 2);
    assert!(!store.pending_add);
}

#[test]
fn clear_login_then_same_account_login_reports_already_registered() {
    let fx = Fixture::new();
    let mut store = fx.new_store();
    fx.write_auth(&make_auth("a@example.com", "acc-a"));
    store.clear_login().unwrap();

    fx.write_auth(&make_auth_with("a@example.com", "acc-a", "refresh-2", "plus"));
    let result = store.sync();

    assert_eq!(result.event, SyncEvent::AlreadyRegistered);
    assert_eq!(store.accounts().len(), 1);
}

#[test]
fn sync_does_not_register_unknown_login_on_its_own() {
    let fx = Fixture::new();
    let mut store = fx.new_store();
    fx.write_auth(&make_auth("a@example.com", "acc-a"));

    assert_eq!(store.sync().event, SyncEvent::None);
    assert!(store.accounts().is_empty());
}

#[test]
fn sync_saves_refreshed_tokens_of_registered_account() {
    let fx = Fixture::new();
    let mut store = fx.new_store();
    fx.write_auth(&make_auth_with("a@example.com", "acc-a", "refresh-1", "plus"));
    let a = store.register_current(None).unwrap();
    let refreshed = make_auth_with("a@example.com", "acc-a", "refresh-2-longer", "plus");
    fx.write_auth(&refreshed);

    store.sync();
    fx.delete_auth();
    store.switch(&a.id).unwrap();

    assert_eq!(fx.read_auth(), refreshed);
}

#[test]
fn accounts_survive_restart() {
    let fx = Fixture::new();
    let auth_a = make_auth("a@example.com", "acc-a");
    fx.write_auth(&auth_a);
    let id = fx.new_store().register_current(Some("회사")).unwrap().id;
    fx.delete_auth();

    let mut reopened = fx.new_store();
    reopened.switch(&id).unwrap();

    assert_eq!(reopened.accounts().len(), 1);
    assert_eq!(reopened.accounts()[0].name, "회사");
    assert_eq!(fx.read_auth(), auth_a);
}

#[test]
fn rename_and_remove_leave_current_login_untouched() {
    let fx = Fixture::new();
    let auth_a = make_auth("a@example.com", "acc-a");
    fx.write_auth(&auth_a);
    let mut store = fx.new_store();
    let a = store.register_current(None).unwrap();

    store.rename(&a.id, "  개인  ").unwrap();
    assert_eq!(store.accounts().len(), 1);
    assert_eq!(store.accounts()[0].name, "개인");

    store.remove(&a.id).unwrap();
    assert!(store.accounts().is_empty());
    assert!(files_under(&fx.data_dir.join("accounts")).is_empty());
    assert_eq!(fx.read_auth(), auth_a);
}

#[test]
fn same_email_in_two_workspaces_gets_distinct_names() {
    let fx = Fixture::new();
    let mut store = fx.new_store();
    fx.write_auth(&make_auth_with("a@example.com", "acc-personal", "refresh-1", "plus"));
    store.register_current(None).unwrap();
    fx.write_auth(&make_auth_with("a@example.com", "acc-team", "refresh-1", "team"));
    store.register_current(None).unwrap();

    let names: Vec<&str> = store.accounts().iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["a@example.com", "a@example.com (team)"]);
}

#[test]
fn classify_recognizes_codex_processes_only() {
    let cases = [
        (
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1212.5555.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe",
            CodexKind::DesktopApp,
        ),
        (
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1212.5555.0_x64__2p2nqsd0c76g0\app\resources\codex.exe",
            CodexKind::DesktopChild,
        ),
        (
            r"C:\Program Files\WindowsApps\OpenAI.CodexPrimaryRuntime.v26-1215-218-0_26.1215.218.0_x64__3k8sg7r9htsxt\dependencies\node\bin\node.exe",
            CodexKind::DesktopChild,
        ),
        (r"C:\Users\someone\AppData\Local\Programs\OpenAI\Codex\bin\codex.exe", CodexKind::Cli),
        (
            r"C:\Program Files\WindowsApps\OpenAI.ChatGPT-Desktop_1.2025.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe",
            CodexKind::None,
        ),
        (r"D:\tools\AIAccountSwitcher.exe", CodexKind::None),
        (r"C:\Program Files\nodejs\node.exe", CodexKind::None),
    ];

    for (path, expected) in cases {
        assert_eq!(classify(path), expected, "{path}");
    }
}
