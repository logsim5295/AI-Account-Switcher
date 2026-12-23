//! 패널에 보일 내용과 그리기. 가짜 폴더만 쓰고 창은 띄우지 않는다.

mod support;

use std::path::PathBuf;
use std::sync::Arc;

use ai_account_switcher::account_store::{Account, AccountStore};
use ai_account_switcher::claude_code::{ClaudeCodeFiles, ClaudeCodeStore};
use ai_account_switcher::claude_desktop::ClaudeFiles;
use ai_account_switcher::claude_store::{ClaudeProfile, ClaudeStore};
use ai_account_switcher::gfx::{Bitmap, Color};
use ai_account_switcher::panel::{self, PanelCard, PanelItem, PanelPage, PanelSettings, Service, Theme, ThemeMode};
use ai_account_switcher::tray_app::{should_register_auto_start, App};
use ai_account_switcher::usage::{
    self, Fetch, UsageBar, UsageMonitor, UsageResponse, UsageSnapshot, UsageState, UsageWindow,
};
use support::{days, hours, local_day_time, local_time, make_auth, start, TempRoot};

// 미리 보기 그림을 남길 폴더. 주어졌을 때만 남긴다.
const PREVIEW_DIR_VARIABLE: &str = "AI_SWITCHER_PREVIEW_DIR";

struct Harness {
    root: TempRoot,
    codex_home: PathBuf,
    desktop: ClaudeFiles,
    files: ClaudeCodeFiles,
    app: App,
}

fn no_answer() -> Fetch {
    Arc::new(|_| UsageResponse::new(0, None, None))
}

impl Harness {
    fn new() -> Self {
        let root = TempRoot::new();
        let codex_home = root.join("codex");
        std::fs::create_dir_all(&codex_home).unwrap();
        let data = root.join("data");
        let codex = AccountStore::new(&codex_home, &data);

        let desktop = ClaudeFiles::new(root.join("claude-app"));
        let located = desktop.clone();
        let claude = ClaudeStore::new(data.join("claude"), move || located.dir.is_dir().then(|| located.clone()));

        let files = ClaudeCodeFiles::new(root.join(".claude"), root.join(".claude.json"));
        let located = files.clone();
        let code = ClaudeCodeStore::new(data.join("claude-code"), move || Some(located.clone()));

        // Codex 는 주간 창만 92% 쓴 것으로 답한다
        let reset_at = (ai_account_switcher::now() + days(3)).timestamp();
        let body = format!(
            "{{\"rate_limit\":{{\"secondary_window\":{{\"used_percent\":92,\"limit_window_seconds\":604800,\"reset_at\":{reset_at}}}}}}}"
        );
        let codex_fetch: Fetch = Arc::new(move |_| UsageResponse::new(200, Some(body.as_bytes()), None));
        let app = App::new(
            codex,
            UsageMonitor::new(codex_fetch, usage::parse),
            claude,
            UsageMonitor::new(no_answer(), usage::parse_claude),
            code,
            UsageMonitor::new(no_answer(), usage::parse_claude),
            no_answer(),
        );
        Self { root, codex_home, desktop, files, app }
    }

    fn sign_in_codex(&self, email: &str, account_id: &str, plan: &str) {
        std::fs::write(self.codex_home.join("auth.json"), make_auth(email, account_id, plan, None)).unwrap();
    }

    fn register_codex(&mut self, email: &str, account_id: &str, plan: &str, name: Option<&str>) -> Account {
        self.sign_in_codex(email, account_id, plan);
        self.app.codex.register_current(name).unwrap()
    }

    fn sign_in_code(&self, token: &str) {
        std::fs::create_dir_all(&self.files.dir).unwrap();
        let expires_at = (ai_account_switcher::now() + hours(5)).timestamp_millis();
        let json = format!(
            "{{\"claudeAiOauth\":{{\"accessToken\":\"a-{token}\",\"refreshToken\":\"r-{token}\",\"expiresAt\":{expires_at},\"subscriptionType\":\"max\"}}}}"
        );
        std::fs::write(self.files.credentials_path(), json).unwrap();
    }

    fn settings_path(&self) -> PathBuf {
        self.root.join("data").join("settings.json")
    }
}

fn cards(page: &PanelPage) -> Vec<&PanelCard> {
    page.items
        .iter()
        .filter_map(|item| match item {
            PanelItem::Card(card) => Some(card),
            _ => None,
        })
        .collect()
}

fn row_texts(page: &PanelPage) -> Vec<&str> {
    page.items
        .iter()
        .filter_map(|item| match item {
            PanelItem::Row(row) => Some(row.text.as_str()),
            _ => None,
        })
        .collect()
}

fn heading(item: &PanelItem) -> &str {
    match item {
        PanelItem::Heading(text) => text,
        other => panic!("구역 이름이 아니다: {other:?}"),
    }
}

fn note(item: &PanelItem) -> &str {
    match item {
        PanelItem::Note(text) => text,
        other => panic!("안내 글이 아니다: {other:?}"),
    }
}

fn rgb(color: Color) -> u32 {
    (u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)
}

fn draw(page: PanelPage, scale: f32, theme: Theme) -> Bitmap {
    panel::preview(page, scale, theme, None, None, 0)
}

// ───────────── 사용량 막대 ─────────────

#[test]
fn bars_list_every_window_with_its_reset_time() {
    let week = 7 * 24 * 3600;
    let mut snapshot = UsageSnapshot::new(
        UsageState::Ok,
        Some(UsageWindow::new(42.0, 5 * 3600, Some(start() + hours(1)))),
        Some(UsageWindow::new(17.4, week, Some(start() + days(3)))),
        start(),
    );
    snapshot.extra = Some(vec![UsageWindow::new(74.0, week, Some(start() + days(3))).named("Fable")]);

    let (bars, note) = usage::bars(Some(&snapshot), start(), None);

    let today = local_time(start() + hours(1));
    let later = local_day_time(start() + days(3));
    let bar = |label: &str, percent, reset: &str| UsageBar {
        label: label.to_owned(),
        percent,
        reset: Some(reset.to_owned()),
    };
    assert!(note.is_none());
    assert_eq!(vec![bar("5시간", 42, &today), bar("주간", 17, &later), bar("Fable 주간", 74, &later)], bars);
}

#[test]
fn bars_start_again_from_zero_after_the_window_reset() {
    let window = UsageWindow::new(42.0, 5 * 3600, Some(start() + hours(1)));
    let snapshot = UsageSnapshot::new(UsageState::Ok, Some(window), None, start());

    let (bars, _) = usage::bars(Some(&snapshot), start() + hours(2), None);

    assert_eq!(vec![UsageBar { label: "5시간".to_owned(), percent: 0, reset: None }], bars);
}

#[test]
fn bars_say_why_there_is_nothing_to_draw() {
    let note_for = |state| usage::bars(Some(&UsageSnapshot::new(state, None, None, start())), start(), None).1;

    assert_eq!((vec![], None), usage::bars(None, start(), None));
    assert_eq!(Some("로그인 갱신 필요 (전환하면 갱신됩니다)".to_owned()), note_for(UsageState::Expired));
    assert_eq!(Some("사용량 조회 실패".to_owned()), note_for(UsageState::Failed));
    assert_eq!(Some("사용량 정보 없음".to_owned()), note_for(UsageState::Ok));
}

// ───────────── 화면 내용 ─────────────

#[test]
fn main_page_leaves_out_a_service_without_account_or_login() {
    let h = Harness::new();

    let page = h.app.main_page();

    assert_eq!(1, page.items.len());
    assert!(note(&page.items[0]).contains("등록한 계정이 없습니다"));
    assert_eq!(2, page.footer.len());
    assert_eq!(PanelItem::Divider, page.footer[0]);
    assert!(matches!(&page.footer[1], PanelItem::Row(row) if row.text == "계정 추가"));
}

#[test]
fn main_page_shows_a_card_per_account_and_only_other_accounts_can_be_clicked() {
    let mut h = Harness::new();
    let work = h.register_codex("dev@example.com", "acc-a", "team", Some("회사 계정"));
    h.register_codex("me@example.com", "acc-b", "plus", None);
    let app = &mut h.app;
    app.codex_usage.refresh(&mut app.codex, Some(&work.id), true);

    let page = h.app.main_page();

    assert_eq!("Codex", heading(&page.items[0]));
    assert_eq!(3, page.items.len());
    let cards = cards(&page);
    let (first, second) = (cards[0], cards[1]);

    // 이름에 이미 들어 있는 이메일은 되풀이해 적지 않는다
    assert_eq!(("me@example.com", None, true), (first.name.as_str(), first.detail.as_deref(), first.active));
    assert_eq!(
        ("회사 계정", Some("dev@example.com"), Some("team"), false),
        (second.name.as_str(), second.detail.as_deref(), second.plan.as_deref(), second.active)
    );
    assert!(first.click.is_none());
    assert!(second.click.is_some());
    assert!(first.more.is_some());
    assert!(second.more.is_some());
    assert_eq!(("주간", 92), (second.bars[0].label.as_str(), second.bars[0].percent));
    assert_ne!(first.tint, second.tint);
    assert!(page.updated.is_some());
}

#[test]
fn each_group_shows_its_active_account_first_and_keeps_other_accounts_in_registration_order() {
    let mut h = Harness::new();
    for name in ["A", "B", "C"] {
        h.register_codex(&format!("{name}@example.com"), &format!("acc-{name}"), "plus", Some(name));
        h.app.claude.register(&format!("uuid-{name}"), None, Some(name)).unwrap();
    }
    std::fs::create_dir_all(&h.desktop.dir).unwrap();
    std::fs::write(h.desktop.config_path(), r#"{"lastKnownAccountUuid":"uuid-B","oauth:tokenCacheV2":"test"}"#)
        .unwrap();

    let page = h.app.main_page();
    assert_eq!("Codex", heading(&page.items[0]));
    assert_eq!("Claude", heading(&page.items[4]));
    let before = cards(&page);
    let shown: Vec<(&str, bool)> = before.iter().map(|card| (card.name.as_str(), card.active)).collect();
    assert_eq!(vec![("C", true), ("A", false), ("B", false), ("B", true), ("A", false), ("C", false)], shown);

    h.sign_in_codex("A@example.com", "acc-A", "plus");
    let page_after = h.app.main_page();
    let after = cards(&page_after);
    let names: Vec<&str> = after.iter().map(|card| card.name.as_str()).collect();
    assert_eq!(vec!["A", "B", "C", "B", "A", "C"], names);
    assert_eq!(before[0].tint, after[2].tint);
}

#[test]
fn login_that_is_not_registered_gets_a_register_card() {
    let mut h = Harness::new();
    h.sign_in_codex("new@example.com", "acc-new", "plus");
    h.sign_in_code("one");

    // Claude Code 는 누구 로그인인지 확인하기 전에는 등록할 수 없다
    let before = h.app.main_page().items;
    assert_eq!("Codex", heading(&before[0]));
    let PanelItem::Login { label, register } = &before[1] else {
        panic!("등록 카드가 아니다: {:?}", before[1]);
    };
    assert!(label.contains("new@example.com"));
    assert!(register.is_some());
    assert_eq!("Claude Code (터미널)", heading(&before[2]));
    assert!(note(&before[3]).contains("확인하는 중"));

    let stamp = h.app.code.current().0.unwrap().stamp();
    h.app.code.identify(&stamp, &ClaudeProfile::new("u-new", Some("code@example.com"), None, Some("Max"))).unwrap();

    let after = h.app.main_page().items;
    assert!(matches!(&after[3], PanelItem::Login { label, .. } if label == "code@example.com"), "{:?}", after[3]);
}

#[test]
fn add_page_offers_only_the_services_found_on_this_pc() {
    let h = Harness::new();
    assert_eq!(vec!["Codex"], row_texts(&h.app.add_page()));

    h.sign_in_code("one");

    assert_eq!(vec!["Codex", "Claude Code"], row_texts(&h.app.add_page()));
}

// ───────────── 그리기 · 설정 ─────────────

#[test]
fn every_page_draws_at_the_screen_scale() {
    for (scale, width) in [(1.0_f32, 360), (1.75, 630)] {
        let mut h = Harness::new();
        let work = h.register_codex("dev@example.com", "acc-a", "team", Some("회사 계정"));
        h.sign_in_codex("new@example.com", "acc-new", "plus");
        h.sign_in_code("one");
        let app = &h.app;

        let pages = [app.main_page(), app.add_page(), app.settings_page(), app.account_page(&work, Service::Codex)];
        for page in &pages {
            for theme in [Theme::LIGHT, Theme::DARK] {
                let drawn = panel::preview(page.clone(), scale, theme, Some(1), None, 0);

                assert_eq!(width, drawn.width, "{}", page.title);
                let range = (80.0 * scale) as i32..=(600.0 * scale) as i32;
                assert!(range.contains(&drawn.height), "{} 높이 {}", page.title, drawn.height);
                assert_eq!(rgb(theme.back), drawn.pixel(2, drawn.height - 2), "{}", page.title);
            }
        }

        // 카드가 있는 화면이 더 길다
        let main = draw(app.main_page(), scale, Theme::LIGHT);
        let add = draw(app.add_page(), scale, Theme::LIGHT);
        assert!(main.height > add.height);
    }
}

#[test]
fn add_row_stays_at_the_bottom_when_the_cards_do_not_fit() {
    let mut h = Harness::new();
    for index in 0..8 {
        h.register_codex(&format!("user{index}@example.com"), &format!("acc-{index}"), "plus", None);
    }

    const LIMIT: i32 = 300;
    let whole = draw(h.app.main_page(), 1.0, Theme::LIGHT);
    let top = panel::preview(h.app.main_page(), 1.0, Theme::LIGHT, None, Some(LIMIT), 0);
    let scrolled = panel::preview(h.app.main_page(), 1.0, Theme::LIGHT, None, Some(LIMIT), 200);

    // 다 들어가지 않으면 정한 높이까지만 쓴다
    assert!(whole.height > LIMIT);
    assert_eq!(LIMIT, top.height);

    // 맨 아래 계정 추가 줄은 전체를 그린 것과 같고, 스크롤해도 그대로다
    const FOOTER: i32 = 40;
    assert!(same_rows(&whole, whole.height - FOOTER, &top, LIMIT - FOOTER, FOOTER));
    assert!(same_rows(&top, LIMIT - FOOTER, &scrolled, LIMIT - FOOTER, FOOTER));

    // 그 위의 카드 자리는 스크롤하면 달라진다
    assert!(!same_rows(&top, 60, &scrolled, 60, 150));
}

fn same_rows(a: &Bitmap, from_a: i32, b: &Bitmap, from_b: i32, rows: i32) -> bool {
    // 오른쪽 끝의 스크롤 위치 막대는 빼고 견준다
    (0..rows).all(|y| (0..a.width - 8).all(|x| a.pixel(x, from_a + y) == b.pixel(x, from_b + y)))
}

#[test]
fn settings_keep_the_screen_mode_and_fall_back_when_the_file_is_broken() {
    let h = Harness::new();
    let path = h.settings_path();
    assert_eq!(ThemeMode::Auto, PanelSettings::new(&path).mode());

    PanelSettings::new(&path).set_mode(ThemeMode::Dark);

    assert_eq!(ThemeMode::Dark, PanelSettings::new(&path).mode());
    std::fs::write(&path, "{\"theme\":\"보라\"").unwrap();
    assert_eq!(ThemeMode::Auto, PanelSettings::new(&path).mode());
}

#[test]
fn settings_file_keeps_the_shape_of_earlier_versions() {
    let h = Harness::new();
    let path = h.settings_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();

    // 이전 버전이 쓴 파일을 그대로 읽는다
    std::fs::write(&path, r#"{"theme":"Light","autoStartSet":true}"#).unwrap();
    let mut settings = PanelSettings::new(&path);
    assert_eq!((ThemeMode::Light, true), (settings.mode(), settings.auto_start_set()));

    settings.set_mode(ThemeMode::Dark);
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(serde_json::json!({ "theme": "Dark", "autoStartSet": true }), saved);
}

#[test]
fn creating_the_tray_panel_does_not_register_the_test_host_at_startup() {
    let h = Harness::new();

    h.app.settings_page();

    assert!(!PanelSettings::new(h.settings_path()).auto_start_set());
}

#[test]
fn start_with_windows_defaults_to_on_and_only_repairs_existing_entries() {
    let cases = [
        (false, None, true),
        (true, None, false),
        (true, Some("\"C:\\Apps\\AI Account Switcher.exe\""), false),
        (true, Some("C:\\Apps\\testhost.exe"), true),
        (true, Some("\"D:\\Old\\AI Account Switcher.exe\""), true),
    ];
    for (initialized, command, expected) in cases {
        let actual = should_register_auto_start(initialized, command, Some("C:\\Apps\\AI Account Switcher.exe"));
        assert_eq!(expected, actual, "{initialized} {command:?}");
    }
}

#[test]
fn settings_remember_that_start_with_windows_was_turned_on_once() {
    let h = Harness::new();
    let path = h.settings_path();
    assert!(!PanelSettings::new(&path).auto_start_set());

    PanelSettings::new(&path).set_auto_start_set(true);
    let mut settings = PanelSettings::new(&path);
    assert!(settings.auto_start_set());

    settings.set_mode(ThemeMode::Dark);
    assert!(PanelSettings::new(&path).auto_start_set());
    assert_eq!(ThemeMode::Dark, PanelSettings::new(&path).mode());
}

// ───────────── 눈으로 보기 ─────────────

// 폴더를 알려 주면 화면마다 그림을 남긴다. 평소에는 아무것도 하지 않는다.
#[test]
fn previews_are_saved_when_a_folder_is_given() {
    let Some(dir) = std::env::var_os(PREVIEW_DIR_VARIABLE).map(PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();

    let mut h = Harness::new();
    let work = h.register_codex("dev@example.com", "acc-a", "team", Some("회사 계정"));
    h.register_codex("me@example.com", "acc-b", "plus", None);
    h.sign_in_codex("new@example.com", "acc-new", "plus");
    h.sign_in_code("one");
    let app = &mut h.app;
    app.codex_usage.refresh(&mut app.codex, Some(&work.id), true);

    let pages = [
        ("main", h.app.main_page()),
        ("add", h.app.add_page()),
        ("settings", h.app.settings_page()),
        ("account", h.app.account_page(&work, Service::Codex)),
    ];
    for (name, page) in pages {
        for (theme_name, theme) in [("light", Theme::LIGHT), ("dark", Theme::DARK)] {
            for (scale_name, scale) in [("100", 1.0), ("175", 1.75)] {
                let drawn = panel::preview(page.clone(), scale, theme, Some(1), None, 0);
                drawn.save_png(&dir.join(format!("{name}-{theme_name}-{scale_name}.png"))).unwrap();
            }
        }
    }
}
