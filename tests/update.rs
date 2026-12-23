//! 새 버전 확인 · 내려받기 · 교체. 가짜 응답과 임시 폴더만 쓴다. 서버에 묻지 않는다.

mod support;

use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use ai_account_switcher::http::{Http, ResponseHead, Sink};
use ai_account_switcher::update_client::{check_executable, AppUpdate, UpdateClient, Version};
use ai_account_switcher::win::{create_event, hex_upper, new_id, sha256};
use ai_account_switcher::{update_installer, Error, APP_VERSION};
use support::TempRoot;

const BYTES: [u8; 4] = [1, 2, 3, 4];
const CURRENT: Version = Version::new(1, 9, 0);
const RELEASE_URL: &str = "https://api.github.com/repos/logsim5295/AI-Account-Switcher/releases/latest";
const DOWNLOAD_URL: &str =
    "https://github.com/logsim5295/AI-Account-Switcher/releases/download/v2.0.0/AIAccountSwitcher.exe";

fn hash() -> String {
    hex_upper(&sha256(&BYTES))
}

// 정해 둔 주소에만 정해 둔 내용으로 답하는 가짜 서버
struct Source {
    url: &'static str,
    body: Vec<u8>,
}

impl Http for Source {
    fn get(&self, url: &str, headers: &[(&str, &str)], sink: &mut Sink<'_>) -> io::Result<ResponseHead> {
        // 로그인 정보는 어디에도 보내지 않는다
        assert!(!headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("authorization")));
        assert_eq!(self.url, url);

        let head = ResponseHead { status: 200, retry_after: None };
        if sink(&head, &self.body) {
            Ok(head)
        } else {
            Err(io::Error::new(io::ErrorKind::Interrupted, "받기를 그만두었습니다"))
        }
    }
}

struct Release {
    tag: &'static str,
    draft: bool,
    preview: bool,
    name: &'static str,
    digest: Option<&'static str>,
    state: &'static str,
}

impl Release {
    fn tagged(tag: &'static str) -> Self {
        Self { tag, draft: false, preview: false, name: "AIAccountSwitcher.exe", digest: None, state: "uploaded" }
    }

    fn client(&self) -> UpdateClient {
        let json = serde_json::json!({
            "tag_name": self.tag,
            "draft": self.draft,
            "prerelease": self.preview,
            "assets": [{
                "name": self.name,
                "state": self.state,
                "size": BYTES.len(),
                "digest": self.digest.map_or_else(|| format!("sha256:{}", hash()), str::to_owned),
                "browser_download_url": "https://example.invalid/other.exe",
            }],
        });
        UpdateClient::new(Box::new(Source { url: RELEASE_URL, body: json.to_string().into_bytes() }))
    }
}

fn is_invalid_data<T>(result: &Result<T, Error>) -> bool {
    matches!(result, Err(Error::Message(_)))
}

#[test]
fn no_update_for_old_current_draft_or_preview_versions() {
    let cases =
        [("v1.9.0", false, false), ("v1.8.99", false, false), ("v2.0.0", true, false), ("v2.0.0-rc.1", false, true)];
    for (tag, draft, preview) in cases {
        let release = Release { draft, preview, ..Release::tagged(tag) };

        let found = release.client().check(CURRENT).unwrap();

        assert_eq!(None, found, "{tag}");
    }
}

#[test]
fn check_reads_only_metadata_and_compares_versions_numerically() {
    let update = Release::tagged("v1.10.0").client().check(CURRENT).unwrap();

    assert_eq!(Some(AppUpdate { version: Version::new(1, 10, 0), size: BYTES.len() as u64, sha256: hash() }), update);
}

#[test]
fn invalid_release_cannot_be_installed() {
    let cases = [
        Release::tagged("v2.0"),
        Release { name: "other.exe", ..Release::tagged("v2.0.0") },
        Release { digest: Some("sha256:bad"), ..Release::tagged("v2.0.0") },
        Release { state: "open", ..Release::tagged("v2.0.0") },
    ];
    for release in cases {
        let result = release.client().check(CURRENT);

        assert!(
            is_invalid_data(&result),
            "{} {} {:?} {}: {result:?}",
            release.tag,
            release.name,
            release.digest,
            release.state
        );
    }
}

#[test]
fn download_pins_the_requested_release_and_requires_exact_size_and_digest() {
    for (size, valid_hash) in [(4, true), (5, true), (3, true), (4, false)] {
        let root = TempRoot::new();
        let client = UpdateClient::new(Box::new(Source { url: DOWNLOAD_URL, body: BYTES.to_vec() }));
        let sha256 = if valid_hash { hash() } else { "0".repeat(64) };
        let update = AppUpdate { version: Version::new(2, 0, 0), size, sha256 };
        let path = root.join("staged");

        let result = client.download(&update, &path, &AtomicBool::new(false));

        if valid_hash && size == BYTES.len() as u64 {
            result.unwrap();
            assert_eq!(BYTES.to_vec(), std::fs::read(&path).unwrap());
        } else {
            assert!(is_invalid_data(&result), "크기 {size} 해시 {valid_hash}: {result:?}");
        }
    }
}

#[test]
fn download_stops_when_the_program_is_closing() {
    let root = TempRoot::new();
    let client = UpdateClient::new(Box::new(Source { url: DOWNLOAD_URL, body: BYTES.to_vec() }));
    let update = AppUpdate { version: Version::new(2, 0, 0), size: BYTES.len() as u64, sha256: hash() };

    let result = client.download(&update, &root.join("staged"), &AtomicBool::new(true));

    assert!(result.is_err());
}

#[test]
fn restart_signal_only_notifies_the_waiting_installer() {
    let id = new_id();
    let ready = create_event(&format!("Local\\AIAccountSwitcher.Update.{id}")).unwrap();
    let args = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect::<Vec<_>>();

    update_installer::signal_startup(&[]);
    update_installer::signal_startup(&args(&["--after-update", &new_id()]));
    assert!(!ready.wait(0));

    update_installer::signal_startup(&args(&["--after-update", &id]));
    assert!(ready.wait(0));
}

#[test]
fn missing_download_leaves_the_existing_executable_in_place() {
    let root = TempRoot::new();
    let exe = root.join("existing.exe");
    std::fs::write(&exe, "old").unwrap();

    let result =
        update_installer::replace(&exe, &root.join("existing.exe.missing"), |_| panic!("다시 시작하면 안 된다"));

    assert!(matches!(&result, Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound), "{result:?}");
    assert_eq!("old", std::fs::read_to_string(&exe).unwrap());
}

#[test]
fn reject_unrelated_or_wrong_version_files() {
    let version = Version::parse(APP_VERSION).unwrap();
    let app = Path::new(env!("CARGO_BIN_EXE_AIAccountSwitcher"));
    let this_test = std::env::current_exe().unwrap();

    check_executable(app, version).unwrap();
    assert!(is_invalid_data(&check_executable(&this_test, version)));
    assert!(is_invalid_data(&check_executable(app, Version::new(99, 0, 0))));
}

#[test]
fn update_preserves_the_path_and_rolls_back_if_restart_fails() {
    for starts in [true, false] {
        let root = TempRoot::new();
        let exe = root.join("내 앱.exe");
        let backup = root.join("내 앱.exe.previous.exe");
        let staged = root.join("내 앱.exe.download");
        std::fs::write(&exe, "old").unwrap();
        std::fs::copy(&exe, &backup).unwrap();
        std::fs::write(&staged, "new").unwrap();

        let result = update_installer::replace(&exe, &staged, |path| {
            assert_eq!(exe, path);
            assert_eq!("new", std::fs::read_to_string(path).unwrap());
            if starts {
                Ok(())
            } else {
                Err(Error::Io(io::Error::other("start failed")))
            }
        });

        if starts {
            result.unwrap();
            assert_eq!("new", std::fs::read_to_string(&exe).unwrap());
            assert_eq!("old", std::fs::read_to_string(&backup).unwrap());
        } else {
            assert!(matches!(result, Err(Error::Io(_))));
            assert_eq!("old", std::fs::read_to_string(&exe).unwrap());
        }
    }
}
