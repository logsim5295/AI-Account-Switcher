//! 사용량 응답의 해석과 조회 주기. 가짜 응답과 가짜 시계만 쓴다. 서버에 묻지 않는다.

mod support;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ai_account_switcher::account_store::{Account, AccountStore};
use ai_account_switcher::auth_file::{self, BearerToken};
use ai_account_switcher::usage::{
    self, Fetch, UsageCache, UsageMonitor, UsageResponse, UsageSnapshot, UsageState, ACTIVE_INTERVAL, FIRST_BACKOFF,
    IDLE_INTERVAL,
};
use ai_account_switcher::Time;
use support::{days, hours, local_day_time, local_time, make_auth, start, TempRoot};

fn span(duration: Duration) -> chrono::Duration {
    chrono::Duration::from_std(duration).unwrap()
}

fn seconds(count: i64) -> chrono::Duration {
    chrono::Duration::seconds(count)
}

fn minutes(count: i64) -> chrono::Duration {
    chrono::Duration::minutes(count)
}

fn ok(primary: i32, secondary: i32) -> UsageResponse {
    let json = format!(
        r#"{{
          "plan_type": "plus",
          "rate_limit": {{
            "allowed": true, "limit_reached": false,
            "primary_window": {{ "used_percent": {primary}, "limit_window_seconds": 18000, "reset_after_seconds": 3600, "reset_at": {} }},
            "secondary_window": {{ "used_percent": {secondary}, "limit_window_seconds": 604800, "reset_after_seconds": 259200, "reset_at": {} }}
          }}
        }}"#,
        (start() + hours(1)).timestamp(),
        (start() + days(3)).timestamp(),
    );
    UsageResponse::new(200, Some(json.as_bytes()), None)
}

fn status(code: u16) -> UsageResponse {
    UsageResponse::new(code, None, None)
}

struct Harness {
    root: TempRoot,
    codex_home: PathBuf,
    store: AccountStore,
    calls: Arc<Mutex<Vec<BearerToken>>>,
    now: Rc<Cell<Time>>,
    response: Arc<Mutex<UsageResponse>>,
}

impl Harness {
    fn new() -> Self {
        let root = TempRoot::new();
        let codex_home = root.join("codex");
        std::fs::create_dir_all(&codex_home).unwrap();
        let store = AccountStore::new(&codex_home, root.join("data"));
        Self {
            root,
            codex_home,
            store,
            calls: Arc::default(),
            now: Rc::new(Cell::new(start())),
            response: Arc::new(Mutex::new(ok(42, 17))),
        }
    }

    fn monitor(&self) -> UsageMonitor {
        let (calls, response) = (self.calls.clone(), self.response.clone());
        let fetch: Fetch = Arc::new(move |bearer| {
            calls.lock().unwrap().push(bearer.clone());
            response.lock().unwrap().clone()
        });
        let now = self.now.clone();
        UsageMonitor::new(fetch, usage::parse).with_clock(move || now.get())
    }

    fn monitor_with_cache(&self) -> UsageMonitor {
        self.monitor().with_cache(UsageCache::shared(self.cache_path()), "codex")
    }

    fn cache_path(&self) -> PathBuf {
        self.root.join("data").join("usage.json")
    }

    fn register(&mut self, email: &str, account_id: &str, access_expiry: Option<Time>) -> Account {
        std::fs::write(self.codex_home.join("auth.json"), make_auth(email, account_id, "plus", access_expiry)).unwrap();
        self.store.register_current(None).unwrap()
    }

    fn refresh(&mut self, monitor: &mut UsageMonitor, active: Option<&str>, force: bool) -> bool {
        monitor.refresh(&mut self.store, active, force)
    }

    fn respond(&self, response: UsageResponse) {
        *self.response.lock().unwrap() = response;
    }

    fn set_now(&self, now: Time) {
        self.now.set(now);
    }

    fn advance(&self, by: chrono::Duration) {
        self.now.set(self.now.get() + by);
    }

    fn now(&self) -> Time {
        self.now.get()
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn called_accounts(&self) -> Vec<String> {
        self.calls.lock().unwrap().iter().map(|call| call.account_id.clone().unwrap_or_default()).collect()
    }

    fn clear_calls(&self) {
        self.calls.lock().unwrap().clear();
    }
}

fn primary_percent(monitor: &UsageMonitor, id: &str) -> f64 {
    monitor.get(id).unwrap().primary.unwrap().used_percent
}

// ───────────── 응답 해석 · 화면 글 ─────────────

#[test]
fn parse_reads_both_windows() {
    let windows = usage::parse(&ok(42, 17).body.unwrap(), start()).unwrap();

    let primary = windows.primary.unwrap();
    assert_eq!(42.0, primary.used_percent);
    assert_eq!(18000, primary.window_seconds);
    assert_eq!(Some(start() + hours(1)), primary.reset_at);
    assert_eq!(17.0, windows.secondary.unwrap().used_percent);
}

#[test]
fn parse_uses_remaining_seconds_when_reset_time_is_missing() {
    let json =
        r#"{"rate_limit":{"primary_window":{"used_percent":5,"limit_window_seconds":3600,"reset_after_seconds":120}}}"#;

    let windows = usage::parse(json.as_bytes(), start()).unwrap();

    assert_eq!(Some(start() + seconds(120)), windows.primary.unwrap().reset_at);
    assert!(windows.secondary.is_none());
}

#[test]
fn parse_accepts_response_without_limits() {
    let windows = usage::parse(br#"{"plan_type":"enterprise","rate_limit":null}"#, start());

    assert!(windows.is_some_and(|windows| windows.primary.is_none()));
    let empty = UsageSnapshot::new(UsageState::Ok, None, None, start());
    assert_eq!(Some("사용량: 정보 없음".to_owned()), usage::describe(Some(&empty), start(), true));
}

#[test]
fn parse_returns_none_for_other_content() {
    for text in ["", "<html>blocked</html>", "[]"] {
        assert!(usage::parse(text.as_bytes(), start()).is_none(), "{text}");
    }
}

#[test]
fn label_names_window_by_length() {
    let cases =
        [(18000, "5시간"), (604800, "주간"), (3600, "1시간"), (86400, "24시간"), (2592000, "30일"), (0, "한도")];
    for (window_seconds, expected) in cases {
        assert_eq!(expected, usage::label(window_seconds));
    }
}

#[test]
fn describe_shows_percent_and_reset_time() {
    let windows = usage::parse(&ok(42, 17).body.unwrap(), start()).unwrap();
    let snapshot = UsageSnapshot::new(UsageState::Ok, windows.primary, windows.secondary, start());

    let text = usage::describe(Some(&snapshot), start(), true).unwrap();

    let reset_soon = local_day_time(start() + hours(1));
    let reset_later = local_day_time(start() + days(3));
    assert_eq!(format!("5시간 42% ({reset_soon} 초기화)  ·  주간 17% ({reset_later} 초기화)"), text);
    assert!(reset_later.contains('/'));
}

#[test]
fn describe_names_the_date_and_weekday_of_every_reset() {
    // 시간대가 어디든 같은 날이 되게 이 PC 의 시각으로 잡는다
    use chrono::TimeZone;
    let at = |day, hour| chrono::Local.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap().fixed_offset();
    let window = |reset| Some(usage::UsageWindow::new(17.0, 604800, Some(reset)));
    let now = at(20, 12);

    // 오늘 초기화되어도 날짜와 요일을 적는다
    let cases = [
        (at(20, 18), "12/20 (일) 18:00"),
        (at(21, 12), "12/21 (월) 12:00"),
        (at(26, 12), "12/26 (토) 12:00"),
        (at(27, 12), "12/27 (일) 12:00"),
    ];
    for (reset, expected) in cases {
        let snapshot = UsageSnapshot::new(UsageState::Ok, None, window(reset), now);
        assert_eq!(Some(format!("주간 17% ({expected} 초기화)")), usage::describe(Some(&snapshot), now, true));
    }
}

#[test]
fn describe_shows_zero_after_window_reset() {
    let windows = usage::parse(&ok(42, 17).body.unwrap(), start()).unwrap();
    let snapshot = UsageSnapshot::new(UsageState::Ok, windows.primary, None, start());

    assert_eq!(Some("5시간 0%".to_owned()), usage::describe(Some(&snapshot), start() + hours(2), true));
}

#[test]
fn describe_can_leave_out_the_reset_time() {
    let windows = usage::parse(&ok(42, 17).body.unwrap(), start()).unwrap();
    let snapshot = UsageSnapshot::new(UsageState::Ok, windows.primary, windows.secondary, start());

    assert_eq!(Some("5시간 42%  ·  주간 17%".to_owned()), usage::describe(Some(&snapshot), start(), false));
}

#[test]
fn read_bearer_returns_token_account_and_expiry() {
    let expiry = start() + days(10);

    let bearer = auth_file::read_bearer(&make_auth("a@example.com", "acc-a", "plus", Some(expiry))).unwrap();

    assert!(bearer.token.ends_with("access-a@example.com"));
    assert_eq!(Some("acc-a"), bearer.account_id.as_deref());
    assert_eq!(Some(expiry), bearer.expires_at);
}

#[test]
fn read_bearer_returns_none_for_api_key_login() {
    assert!(auth_file::read_bearer(br#"{"auth_mode":"apikey","OPENAI_API_KEY":"sk-test"}"#).is_none());
}

// ───────────── 주기 조회 ─────────────

#[test]
fn refresh_asks_with_stored_login_of_each_account() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    let b = h.register("b@example.com", "acc-b", None);
    let mut monitor = h.monitor();

    let changed = h.refresh(&mut monitor, Some(&b.id), false);

    assert!(changed);
    assert_eq!(vec!["acc-a", "acc-b"], h.called_accounts());
    let tokens: Vec<String> = h.calls.lock().unwrap().iter().map(|call| call.token.clone()).collect();
    assert_eq!(vec!["access-a@example.com", "access-b@example.com"], tokens);
    assert_eq!(42.0, primary_percent(&monitor, &a.id));
    assert_eq!(UsageState::Ok, monitor.get(&b.id).unwrap().state);
}

#[test]
fn refresh_asks_active_account_more_often_than_others() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    h.register("b@example.com", "acc-b", None);
    let mut monitor = h.monitor();
    h.refresh(&mut monitor, Some(&a.id), false);
    h.clear_calls();

    h.set_now(start() + span(ACTIVE_INTERVAL) - seconds(1));
    h.refresh(&mut monitor, Some(&a.id), false);
    assert_eq!(0, h.call_count());

    h.set_now(start() + span(ACTIVE_INTERVAL));
    h.refresh(&mut monitor, Some(&a.id), false);
    assert_eq!(vec!["acc-a"], h.called_accounts());

    h.set_now(start() + span(IDLE_INTERVAL));
    h.refresh(&mut monitor, Some(&a.id), false);
    assert!(h.called_accounts().contains(&"acc-b".to_owned()));
}

#[test]
fn refresh_with_force_asks_all_accounts_now() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    h.register("b@example.com", "acc-b", None);
    let mut monitor = h.monitor();
    h.refresh(&mut monitor, Some(&a.id), false);
    h.clear_calls();

    h.refresh(&mut monitor, Some(&a.id), true);

    assert_eq!(2, h.call_count());
}

#[test]
fn refresh_does_not_send_expired_token() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", Some(start() - minutes(1)));
    let mut monitor = h.monitor();

    h.refresh(&mut monitor, None, false);
    h.set_now(start() + span(IDLE_INTERVAL));
    h.refresh(&mut monitor, None, true);

    assert_eq!(0, h.call_count());
    assert_eq!(UsageState::Expired, monitor.get(&a.id).unwrap().state);
    assert_eq!(
        Some("사용량: 로그인 갱신 필요 (전환하면 갱신됩니다)".to_owned()),
        usage::describe(monitor.get(&a.id).as_ref(), h.now(), true)
    );
}

#[test]
fn refresh_asks_again_once_login_file_is_renewed() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", Some(start() - minutes(1)));
    let mut monitor = h.monitor();
    h.refresh(&mut monitor, Some(&a.id), false);

    // Codex 가 그 계정의 토큰을 갱신했다
    h.register("a@example.com", "acc-a", Some(start() + days(10)));
    h.refresh(&mut monitor, Some(&a.id), false);

    assert_eq!(1, h.call_count());
    assert_eq!(UsageState::Ok, monitor.get(&a.id).unwrap().state);
}

#[test]
fn refresh_stops_asking_after_unauthorized() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    let mut monitor = h.monitor();
    h.respond(status(401));

    h.refresh(&mut monitor, Some(&a.id), false);
    h.set_now(start() + span(IDLE_INTERVAL));
    h.refresh(&mut monitor, Some(&a.id), true);

    assert_eq!(1, h.call_count());
    assert_eq!(UsageState::Expired, monitor.get(&a.id).unwrap().state);
}

#[test]
fn refresh_backs_off_when_server_says_too_many_requests() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    let mut monitor = h.monitor();
    h.refresh(&mut monitor, Some(&a.id), false);
    h.clear_calls();

    h.respond(status(429));
    h.set_now(start() + span(ACTIVE_INTERVAL));
    h.refresh(&mut monitor, Some(&a.id), false);
    assert_eq!(1, h.call_count());

    // 쉬는 동안은 직접 새로 고쳐도 묻지 않고, 받아 둔 값은 그대로 보인다
    h.advance(span(FIRST_BACKOFF) - seconds(1));
    h.refresh(&mut monitor, Some(&a.id), true);
    assert_eq!(1, h.call_count());
    assert_eq!(42.0, primary_percent(&monitor, &a.id));

    h.respond(ok(50, 20));
    h.advance(seconds(1));
    h.refresh(&mut monitor, Some(&a.id), false);
    assert_eq!(50.0, primary_percent(&monitor, &a.id));
}

#[test]
fn server_wait_time_is_followed_only_when_it_is_longer() {
    for (server_minutes, waited_minutes) in [(0, 5), (60, 60)] {
        let mut h = Harness::new();
        let a = h.register("a@example.com", "acc-a", None);
        let mut monitor = h.monitor();
        h.refresh(&mut monitor, Some(&a.id), false);
        h.clear_calls();

        // 0초를 알려 주는 서버를 그대로 믿으면 3초마다 다시 묻게 된다
        h.respond(UsageResponse::new(429, None, Some(Duration::from_secs(server_minutes * 60))));
        h.set_now(start() + span(ACTIVE_INTERVAL));
        h.refresh(&mut monitor, Some(&a.id), false);
        h.advance(minutes(waited_minutes) - seconds(1));
        h.refresh(&mut monitor, Some(&a.id), false);
        assert_eq!(1, h.call_count(), "서버가 알려 준 시간 {server_minutes}분");

        h.advance(seconds(1));
        h.refresh(&mut monitor, Some(&a.id), false);
        assert_eq!(2, h.call_count(), "서버가 알려 준 시간 {server_minutes}분");
    }
}

#[test]
fn card_says_when_it_asks_again_while_there_is_nothing_to_show() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    let mut monitor = h.monitor();
    h.respond(status(429));

    // 값이 없는 채로 거절당하면 화면을 다시 그리게 하고, 다시 묻는 시각을 알린다
    assert!(h.refresh(&mut monitor, Some(&a.id), false));
    assert!(monitor.get(&a.id).is_none());
    let retry_at = start() + span(FIRST_BACKOFF);
    assert_eq!(Some(retry_at), monitor.retry_at(&a.id));
    let (bars, note) = usage::bars(monitor.get(&a.id).as_ref(), h.now(), monitor.retry_at(&a.id));
    assert!(bars.is_empty());
    assert_eq!(Some(format!("요청이 많아 {} 에 다시 조회합니다", local_time(retry_at))), note);

    // 값을 받으면 안내는 사라진다
    h.respond(ok(50, 20));
    h.advance(span(FIRST_BACKOFF));
    h.refresh(&mut monitor, Some(&a.id), false);
    assert!(monitor.retry_at(&a.id).is_none());
    assert!(usage::bars(monitor.get(&a.id).as_ref(), h.now(), monitor.retry_at(&a.id)).1.is_none());
}

#[test]
fn bars_stay_while_waiting_when_there_is_an_earlier_value() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    let mut monitor = h.monitor();
    h.refresh(&mut monitor, Some(&a.id), false);

    h.respond(status(429));
    h.set_now(start() + span(ACTIVE_INTERVAL));
    assert!(!h.refresh(&mut monitor, Some(&a.id), false));

    let (bars, note) = usage::bars(monitor.get(&a.id).as_ref(), h.now(), monitor.retry_at(&a.id));
    assert_eq!(2, bars.len());
    assert!(note.is_none());
}

#[test]
fn last_values_are_shown_again_after_a_restart() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    let mut first = h.monitor_with_cache();
    h.refresh(&mut first, Some(&a.id), false);

    // 다시 띄운 뒤에는 묻기 전에도, 거절당한 뒤에도 보관한 값이 보인다
    h.respond(status(429));
    h.set_now(start() + minutes(30));
    let mut monitor = h.monitor_with_cache();
    assert_eq!(42.0, primary_percent(&monitor, &a.id));
    h.refresh(&mut monitor, Some(&a.id), false);
    let shown = monitor.get(&a.id).unwrap();
    assert_eq!(42.0, shown.primary.unwrap().used_percent);
    assert_eq!(17.0, shown.secondary.unwrap().used_percent);
    assert_eq!(start(), shown.at);

    // 토큰은 파일에 담지 않는다
    let saved = std::fs::read_to_string(h.cache_path()).unwrap();
    assert!(!saved.to_lowercase().contains("token"));
    assert!(!saved.contains("example.com"));
}

#[test]
fn saved_values_keep_the_file_shape_of_earlier_versions() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    let mut monitor = h.monitor_with_cache();
    h.refresh(&mut monitor, Some(&a.id), false);

    // 이전 버전이 쓴 파일을 그대로 읽고, 이전 버전도 이 파일을 읽을 수 있어야 한다
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(h.cache_path()).unwrap()).unwrap();
    let entry = &saved[format!("codex:{}", a.id)];
    assert_eq!(0, entry["State"]);
    assert_eq!(42.0, entry["Primary"]["UsedPercent"]);
    assert_eq!(18000, entry["Primary"]["WindowSeconds"]);
    // 서버가 초 단위로 알려 준 시각은 UTC 로 적는다
    assert_eq!("2026-12-18T02:00:00+00:00", entry["Primary"]["ResetAt"]);
    assert!(entry["Primary"]["Name"].is_null());
    assert_eq!("2026-12-18T10:00:00+09:00", entry["At"]);
    assert!(entry["Extra"].is_null());
}

#[test]
fn saved_values_follow_the_accounts_and_a_broken_file_is_ignored() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    let key = format!("codex:{}", a.id);
    let mut monitor = h.monitor_with_cache();
    h.refresh(&mut monitor, Some(&a.id), false);
    assert!(UsageCache::new(h.cache_path()).get(&key).is_some());

    // 지운 계정의 값은 파일에서도 지운다
    h.store.remove(&a.id).unwrap();
    h.refresh(&mut monitor, None, false);
    assert!(UsageCache::new(h.cache_path()).get(&key).is_none());

    std::fs::write(h.cache_path(), "{ broken").unwrap();
    assert!(UsageCache::new(h.cache_path()).get(&key).is_none());
}

#[test]
fn refresh_keeps_last_values_when_server_is_unreachable() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    let mut monitor = h.monitor();
    h.refresh(&mut monitor, Some(&a.id), false);

    h.respond(status(0));
    h.set_now(start() + span(ACTIVE_INTERVAL));
    h.refresh(&mut monitor, Some(&a.id), false);

    assert_eq!(UsageState::Ok, monitor.get(&a.id).unwrap().state);
    assert_eq!(42.0, primary_percent(&monitor, &a.id));
}

#[test]
fn refresh_reports_failure_when_nothing_was_ever_received() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    let mut monitor = h.monitor();
    h.respond(UsageResponse::new(403, Some(b"<html>blocked</html>"), None));

    h.refresh(&mut monitor, Some(&a.id), false);

    assert_eq!(Some("사용량: 조회 실패".to_owned()), usage::describe(monitor.get(&a.id).as_ref(), h.now(), true));
}

#[test]
fn refresh_forgets_removed_account() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    let mut monitor = h.monitor();
    h.refresh(&mut monitor, Some(&a.id), false);

    h.store.remove(&a.id).unwrap();
    h.refresh(&mut monitor, None, false);

    assert!(monitor.get(&a.id).is_none());
}

// 함께 쓰는 보관함도 서비스 이름으로 값을 가른다
#[test]
fn services_share_one_cache_file_without_mixing_values() {
    let mut h = Harness::new();
    let a = h.register("a@example.com", "acc-a", None);
    let cache: Rc<RefCell<UsageCache>> = UsageCache::shared(h.cache_path());
    let mut codex = h.monitor().with_cache(cache.clone(), "codex");
    let other = h.monitor().with_cache(cache, "claude");

    h.refresh(&mut codex, Some(&a.id), false);

    assert!(codex.get(&a.id).is_some());
    assert!(other.get(&a.id).is_none());
}
