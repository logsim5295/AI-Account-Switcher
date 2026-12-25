//! 사용량 조회 · 해석 · 조회 주기.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{Datelike, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::account_store::Account;
use crate::auth_file::BearerToken;
use crate::files::{self, time_text};
use crate::http::{Http, WinHttp};
use crate::{log, Time};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageState {
    Ok,
    Expired,
    Failed,
}

/// 사용량 창 하나. 5시간 창이나 주간 창이다. name 은 모델 하나에만 걸린 한도의 모델 이름이다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct UsageWindow {
    pub used_percent: f64,
    pub window_seconds: i64,
    #[serde(with = "time_text::option", default)]
    pub reset_at: Option<Time>,
    #[serde(default)]
    pub name: Option<String>,
}

impl UsageWindow {
    pub fn new(used_percent: f64, window_seconds: i64, reset_at: Option<Time>) -> Self {
        Self { used_percent, window_seconds, reset_at, name: None }
    }

    pub fn named(mut self, name: &str) -> Self {
        self.name = Some(name.to_owned());
        self
    }
}

/// extra 는 모델별 한도다. 없으면 None 이다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct UsageSnapshot {
    #[serde(with = "state_number")]
    pub state: UsageState,
    #[serde(default)]
    pub primary: Option<UsageWindow>,
    #[serde(default)]
    pub secondary: Option<UsageWindow>,
    #[serde(with = "time_text")]
    pub at: Time,
    #[serde(default)]
    pub extra: Option<Vec<UsageWindow>>,
}

impl UsageSnapshot {
    pub fn new(state: UsageState, primary: Option<UsageWindow>, secondary: Option<UsageWindow>, at: Time) -> Self {
        Self { state, primary, secondary, at, extra: None }
    }

    fn is_ok(&self) -> bool {
        self.state == UsageState::Ok
    }
}

// 파일에는 상태를 숫자로 적는다
mod state_number {
    use serde::{Deserialize, Deserializer, Serializer};

    use super::UsageState;

    pub fn serialize<S: Serializer>(state: &UsageState, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(*state as u8)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<UsageState, D::Error> {
        match u8::deserialize(deserializer)? {
            0 => Ok(UsageState::Ok),
            1 => Ok(UsageState::Expired),
            2 => Ok(UsageState::Failed),
            other => Err(serde::de::Error::custom(format!("모르는 상태 {other}"))),
        }
    }
}

/// 패널에 그리는 사용량 막대 하나. reset 은 초기화 시각이고, 지났거나 모르면 None 이다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageBar {
    pub label: String,
    pub percent: i32,
    pub reset: Option<String>,
}

/// 응답 하나에서 읽은 창들.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UsageWindows {
    pub primary: Option<UsageWindow>,
    pub secondary: Option<UsageWindow>,
    pub extra: Option<Vec<UsageWindow>>,
}

/// 조회 응답. status 0 은 서버에 닿지 못했다는 뜻이다.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UsageResponse {
    pub status: u16,
    pub body: Option<Vec<u8>>,
    pub retry_after: Option<Duration>,
}

impl UsageResponse {
    pub fn new(status: u16, body: Option<&[u8]>, retry_after: Option<Duration>) -> Self {
        Self { status, body: body.map(<[u8]>::to_vec), retry_after }
    }
}

/// 사용량을 묻는 서비스 하나의 계정 쪽. stamp 는 그 계정의 로그인이 바뀌면 달라지는 값이다.
pub trait UsageAccounts {
    fn usage_accounts(&mut self) -> Vec<Account>;
    fn usage_stamp(&mut self, account: &Account) -> String;
    fn usage_bearer(&mut self, account: &Account) -> Option<BearerToken>;
}

/// 토큰 하나로 서버에 묻는 일. 화면 스레드 밖에서 부른다.
pub type Fetch = Arc<dyn Fn(&BearerToken) -> UsageResponse + Send + Sync>;

/// 응답을 창들로 해석하는 일.
pub type Parse = fn(&[u8], Time) -> Option<UsageWindows>;

// ───────────── 응답 해석 · 화면 글 ─────────────

const FIVE_HOURS: i64 = 5 * 3600;
const ONE_DAY: i64 = 24 * 3600;
const ONE_WEEK: i64 = 7 * ONE_DAY;

// 이보다 큰 초 값은 밀리초를 잘못 보낸 것으로 보고 버린다
const MAX_RESET_SECONDS: f64 = 1e11;

/// Codex 의 응답. 응답 모양이 아니면 None. 창이 하나도 없는 응답은 둘 다 None 인 결과다.
pub fn parse(json: &[u8], now: Time) -> Option<UsageWindows> {
    let root: Value = serde_json::from_slice(json).ok()?;
    let root = root.as_object()?;
    let Some(limit) = root.get("rate_limit").filter(|l| l.is_object()) else {
        return Some(UsageWindows::default());
    };

    Some(UsageWindows {
        primary: read_window(limit, "primary_window", now),
        secondary: read_window(limit, "secondary_window", now),
        extra: None,
    })
}

/// Claude 의 응답. 계정에 없는 한도는 항목이 없거나 값이 null 이다.
pub fn parse_claude(json: &[u8], _now: Time) -> Option<UsageWindows> {
    let root: Value = serde_json::from_slice(json).ok()?;
    root.as_object()?;
    Some(UsageWindows {
        primary: read_claude_window(&root, "five_hour", FIVE_HOURS),
        secondary: read_claude_window(&root, "seven_day", ONE_WEEK),
        extra: read_claude_model_limits(&root),
    })
}

/// 창의 길이를 부르는 이름.
pub fn label(window_seconds: i64) -> String {
    match window_seconds {
        ..=0 => "한도".to_owned(),
        FIVE_HOURS => "5시간".to_owned(),
        ONE_WEEK => "주간".to_owned(),
        seconds if seconds < 2 * ONE_DAY => {
            format!("{}시간", ((seconds as f64 / 3600.0).round_ties_even() as i64).max(1))
        }
        seconds => format!("{}일", (seconds as f64 / ONE_DAY as f64).round_ties_even() as i64),
    }
}

/// 초기화 시각이 지난 창은 다시 0% 에서 시작한다.
pub fn percent(window: &UsageWindow, now: Time) -> i32 {
    if window.reset_at.is_some_and(|at| at <= now) {
        0
    } else {
        window.used_percent.clamp(0.0, 100.0).round_ties_even() as i32
    }
}

/// 메뉴의 계정 둘째 줄에 적는 글. 보여 줄 것이 없으면 None. with_reset 이 false 면 초기화 시각을 뺀다.
pub fn describe(snapshot: Option<&UsageSnapshot>, now: Time, with_reset: bool) -> Option<String> {
    let snapshot = snapshot?;
    match snapshot.state {
        UsageState::Expired => return Some("사용량: 로그인 갱신 필요 (전환하면 갱신됩니다)".to_owned()),
        UsageState::Failed => return Some("사용량: 조회 실패".to_owned()),
        UsageState::Ok => {}
    }

    let mut parts: Vec<String> = [&snapshot.primary, &snapshot.secondary]
        .into_iter()
        .flatten()
        .map(|w| describe_window(w, now, with_reset))
        .collect();

    // 모델별 한도의 초기화 시각이 주간 창과 같으면 되풀이해 적지 않는다
    let weekly_reset = snapshot.secondary.as_ref().and_then(|w| w.reset_at);
    for extra in snapshot.extra.iter().flatten() {
        parts.push(describe_window(extra, now, with_reset && extra.reset_at != weekly_reset));
    }
    Some(if parts.is_empty() { "사용량: 정보 없음".to_owned() } else { parts.join("  ·  ") })
}

/// 패널의 계정 카드에 그리는 막대들. 막대가 없으면 둘째 값에 까닭을 적는다. 조회한 적이 없으면 둘 다 비어 있다.
/// retry_at 은 서버가 요청이 많다고 해서 다시 묻기로 한 시각이다.
pub fn bars(snapshot: Option<&UsageSnapshot>, now: Time, retry_at: Option<Time>) -> (Vec<UsageBar>, Option<String>) {
    // 보일 값 없이 기다리는 동안은 언제 다시 묻는지 알린다
    if let Some(retry) = retry_at.filter(|&retry| !snapshot.is_some_and(UsageSnapshot::is_ok) && retry > now) {
        let at = retry.with_timezone(&chrono::Local).format("%H:%M");
        return (Vec::new(), Some(format!("요청이 많아 {at} 에 다시 조회합니다")));
    }
    let Some(snapshot) = snapshot else {
        return (Vec::new(), None);
    };
    match snapshot.state {
        UsageState::Expired => return (Vec::new(), Some("로그인 갱신 필요 (전환하면 갱신됩니다)".to_owned())),
        UsageState::Failed => return (Vec::new(), Some("사용량 조회 실패".to_owned())),
        UsageState::Ok => {}
    }

    let bars: Vec<UsageBar> = [&snapshot.primary, &snapshot.secondary]
        .into_iter()
        .flatten()
        .chain(snapshot.extra.iter().flatten())
        .map(|w| UsageBar { label: window_label(w), percent: percent(w, now), reset: reset_text(w, now) })
        .collect();
    if bars.is_empty() {
        (bars, Some("사용량 정보 없음".to_owned()))
    } else {
        (bars, None)
    }
}

fn describe_window(window: &UsageWindow, now: Time, with_reset: bool) -> String {
    let text = format!("{} {}%", window_label(window), percent(window, now));
    match reset_text(window, now).filter(|_| with_reset) {
        Some(when) => format!("{text} ({when} 초기화)"),
        None => text,
    }
}

fn window_label(window: &UsageWindow) -> String {
    match &window.name {
        Some(name) => format!("{name} {}", label(window.window_seconds)),
        None => label(window.window_seconds),
    }
}

const WEEKDAYS: [&str; 7] = ["월", "화", "수", "목", "금", "토", "일"];

// 오늘이면 시각만, 아니면 날짜와 요일까지 적는다. Windows 의 날짜 구분 글자 설정과 상관없이 같은 모양이다.
fn reset_text(window: &UsageWindow, now: Time) -> Option<String> {
    let reset = window.reset_at.filter(|&reset| reset > now)?;
    let local = reset.with_timezone(&chrono::Local);
    let time = local.format("%H:%M");
    if local.date_naive() == now.with_timezone(&chrono::Local).date_naive() {
        return Some(time.to_string());
    }
    let weekday = WEEKDAYS[local.weekday().num_days_from_monday() as usize];
    Some(format!("{} ({weekday}) {time}", local.format("%-m/%-d")))
}

fn read_window(limit: &Value, name: &str, now: Time) -> Option<UsageWindow> {
    let window = limit.get(name).filter(|w| w.is_object())?;
    let used = read_number(window, "used_percent").unwrap_or(0.0);
    let seconds = read_number(window, "limit_window_seconds").unwrap_or(0.0) as i64;

    // 초기화 시각은 절대 시각이 우선이고, 없으면 남은 초로 계산한다
    let reset = match (read_number(window, "reset_at"), read_number(window, "reset_after_seconds")) {
        (Some(at), _) if at > 0.0 => from_unix_millis(at as i64 * 1000),
        (_, Some(after)) if after > 0.0 => Some(now + chrono::Duration::milliseconds((after * 1000.0) as i64)),
        _ => None,
    };
    Some(UsageWindow::new(used, seconds, reset))
}

fn read_claude_window(root: &Value, name: &str, seconds: i64) -> Option<UsageWindow> {
    let window = root.get(name).filter(|w| w.is_object())?;
    let used = read_number(window, "utilization")?;
    Some(UsageWindow::new(used, seconds, read_claude_reset(window)))
}

// limits 목록에서 모델 하나에만 걸린 한도(scope.model.display_name 이 있는 것)를 고른다. Fable 주간 한도가 여기에 온다.
fn read_claude_model_limits(root: &Value) -> Option<Vec<UsageWindow>> {
    let mut found = Vec::new();
    for limit in root.get("limits")?.as_array()? {
        let name = limit
            .get("scope")
            .and_then(|scope| scope.get("model"))
            .and_then(|model| model.get("display_name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty());
        let used = read_number(limit, "percent_precise").or_else(|| read_number(limit, "percent"));
        let (Some(name), Some(used)) = (name, used) else {
            continue;
        };

        let seconds = match limit.get("group").and_then(Value::as_str) {
            Some("weekly") => ONE_WEEK,
            Some("session") => FIVE_HOURS,
            _ => 0,
        };
        found.push(UsageWindow::new(used, seconds, read_claude_reset(limit)).named(name));
    }

    (!found.is_empty()).then_some(found)
}

// 초기화 시각은 날짜 글이거나 1970년부터 센 초다
fn read_claude_reset(window: &Value) -> Option<Time> {
    match window.get("resets_at")? {
        Value::String(text) => Time::parse_from_rfc3339(text).ok(),
        Value::Number(number) => {
            let seconds = number.as_f64().filter(|&s| s > 0.0 && s < MAX_RESET_SECONDS)?;
            from_unix_millis((seconds * 1000.0) as i64)
        }
        _ => None,
    }
}

fn read_number(object: &Value, name: &str) -> Option<f64> {
    object.get(name)?.as_f64()
}

fn from_unix_millis(milliseconds: i64) -> Option<Time> {
    chrono::Utc.timestamp_millis_opt(milliseconds).single().map(|t| t.fixed_offset())
}

// ───────────── 서버에 묻기 ─────────────

/// Codex · Claude 앱이 쓰는 것과 같은 주소에 사용량을 묻는다. 토큰은 그 서비스의 주소 밖으로 나가지 않는다.
pub mod http {
    use super::*;

    const CODEX_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
    const CODEX_ACCOUNT_HEADER: &str = "chatgpt-account-id";

    const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
    const CLAUDE_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
    const CLAUDE_BETA_HEADER: &str = "anthropic-beta";
    const CLAUDE_BETA: &str = "oauth-2025-04-20";

    // 응답이 이보다 크면 사용량 응답이 아니다
    const MAX_BODY: usize = 1024 * 1024;

    // 다른 주소로 넘기는 응답을 따라가지 않는다. 토큰이 다른 곳에 실리지 않게 한다.
    fn client() -> &'static WinHttp {
        static CLIENT: OnceLock<WinHttp> = OnceLock::new();
        CLIENT.get_or_init(|| WinHttp::new("AIAccountSwitcher/1.0", false, Duration::from_secs(15)))
    }

    pub fn fetch_codex(bearer: &BearerToken) -> UsageResponse {
        let header = bearer.account_id.as_deref().filter(|id| !id.is_empty()).map(|id| (CODEX_ACCOUNT_HEADER, id));
        get(CODEX_URL, bearer, header)
    }

    pub fn fetch_claude(bearer: &BearerToken) -> UsageResponse {
        get(CLAUDE_USAGE_URL, bearer, Some((CLAUDE_BETA_HEADER, CLAUDE_BETA)))
    }

    /// 토큰이 누구 것인지(이메일 · 요금제) 묻는다.
    pub fn fetch_claude_profile(bearer: &BearerToken) -> UsageResponse {
        get(CLAUDE_PROFILE_URL, bearer, Some((CLAUDE_BETA_HEADER, CLAUDE_BETA)))
    }

    fn get(url: &str, bearer: &BearerToken, header: Option<(&str, &str)>) -> UsageResponse {
        let authorization = format!("Bearer {}", bearer.token);
        let mut headers = vec![("Authorization", authorization.as_str())];
        headers.extend(header);

        let mut body = Vec::new();
        let result = client().get(url, &headers, &mut |_, chunk| {
            body.extend_from_slice(chunk);
            body.len() <= MAX_BODY
        });
        match result {
            Ok(head) => UsageResponse { status: head.status, body: Some(body), retry_after: head.retry_after },
            Err(_) => UsageResponse::default(),
        }
    }
}

// ───────────── 마지막 값 보관 ─────────────

/// 마지막으로 읽은 사용량을 파일에 둔다. 프로그램을 다시 띄운 직후에 보일 값이다.
/// 퍼센트와 시각만 담고 토큰은 담지 않는다. 화면 스레드에서만 부른다.
pub struct UsageCache {
    path: PathBuf,
    items: HashMap<String, UsageSnapshot>,
    dirty: bool,
}

impl UsageCache {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let items = Self::load(&path);
        Self { path, items, dirty: false }
    }

    /// 여러 서비스가 함께 쓰는 보관함.
    pub fn shared(path: impl Into<PathBuf>) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self::new(path)))
    }

    pub fn get(&self, key: &str) -> Option<&UsageSnapshot> {
        self.items.get(key)
    }

    pub fn set(&mut self, key: &str, snapshot: &UsageSnapshot) {
        if self.items.get(key) == Some(snapshot) {
            return;
        }

        self.items.insert(key.to_owned(), snapshot.clone());
        self.dirty = true;
    }

    pub fn remove(&mut self, key: &str) {
        self.dirty |= self.items.remove(key).is_some();
    }

    /// 바뀐 것이 있을 때만 쓴다. 쓰지 못해도 조회는 이어 간다.
    pub fn flush(&mut self) {
        if !self.dirty {
            return;
        }

        let written = serde_json::to_vec(&self.items)
            .map_err(|e| e.to_string())
            .and_then(|json| files::write_atomic(&self.path, &json).map_err(|e| e.to_string()));
        match written {
            Ok(()) => self.dirty = false,
            Err(error) => log!("[사용량] 보관 실패 {error}"),
        }
    }

    // 파일이 없거나 깨졌으면 빈 채로 시작한다
    fn load(path: &Path) -> HashMap<String, UsageSnapshot> {
        let Ok(bytes) = std::fs::read(path) else {
            return HashMap::new();
        };
        let items: HashMap<String, Option<UsageSnapshot>> = serde_json::from_slice(&bytes).unwrap_or_default();
        items.into_iter().filter_map(|(key, value)| Some((key, value.filter(UsageSnapshot::is_ok)?))).collect()
    }
}

// ───────────── 주기 조회 ─────────────

pub const ACTIVE_INTERVAL: Duration = Duration::from_secs(2 * 60);
pub const IDLE_INTERVAL: Duration = Duration::from_secs(10 * 60);

// 서버가 너무 잦다고 할 때 쉬는 시간. 거듭되면 두 배씩 늘린다.
pub const FIRST_BACKOFF: Duration = Duration::from_secs(5 * 60);
pub const MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);

const STATUS_OK: u16 = 200;
const STATUS_UNAUTHORIZED: u16 = 401;
const STATUS_TOO_MANY_REQUESTS: u16 = 429;

#[derive(Default)]
struct Entry {
    snapshot: Option<UsageSnapshot>,
    last_attempt: Option<Time>,
    backoff: Option<Duration>,

    // 이 로그인으로는 더 물어도 소용없다는 표시. 로그인이 바뀌면 다시 묻는다.
    gave_up_stamp: Option<String>,
}

/// 서버에 물을 계정 하나.
struct Job {
    account_id: String,
    bearer: BearerToken,
    asked_at: Time,
}

/// 이번 차례에 서버에 물을 것들. 화면 스레드 밖에서 `run` 을 부르고, 결과를 `finish` 에 넘긴다.
pub struct Batch {
    jobs: Vec<Job>,
    fetch: Fetch,
    changed: bool,
}

/// 서버에서 받은 답들.
pub struct Fetched {
    answers: Vec<(Job, UsageResponse)>,
    changed: bool,
}

impl Batch {
    /// 서버에 물을 것이 없으면 스레드를 띄울 것 없이 바로 `run` 해도 된다.
    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    pub fn run(self) -> Fetched {
        let fetch = self.fetch;
        let answers = self
            .jobs
            .into_iter()
            .map(|job| {
                let response = fetch(&job.bearer);
                (job, response)
            })
            .collect();
        Fetched { answers, changed: self.changed }
    }
}

/// 계정마다 사용량을 주기적으로 받아 둔다. 화면 스레드에서만 부른다.
/// 안 쓰는 계정의 토큰은 갱신하지 않는다. 갱신하면 보관한 로그인과 어긋날 수 있다.
pub struct UsageMonitor {
    fetch: Fetch,
    parse: Parse,
    now: Box<dyn Fn() -> Time>,
    entries: HashMap<String, Entry>,
    cache: Option<Rc<RefCell<UsageCache>>>,
    scope: String,
    running: bool,
}

impl UsageMonitor {
    pub fn new(fetch: Fetch, parse: Parse) -> Self {
        Self {
            fetch,
            parse,
            now: Box::new(crate::now),
            entries: HashMap::new(),
            cache: None,
            scope: String::new(),
            running: false,
        }
    }

    /// 시계를 바꾼다. 테스트에서 쓴다.
    pub fn with_clock(mut self, now: impl Fn() -> Time + 'static) -> Self {
        self.now = Box::new(now);
        self
    }

    /// 읽은 값을 cache 에 두고, 처음 묻기 전에는 거기 있던 값을 보인다. scope 는 서비스를 가르는 이름이다.
    pub fn with_cache(mut self, cache: Rc<RefCell<UsageCache>>, scope: &str) -> Self {
        self.cache = Some(cache);
        self.scope = scope.to_owned();
        self
    }

    pub fn get(&self, account_id: &str) -> Option<UsageSnapshot> {
        match self.entries.get(account_id) {
            Some(entry) => entry.snapshot.clone(),
            None => self.cached(account_id),
        }
    }

    /// 서버가 요청이 많다고 해서 쉬는 중이면 다시 묻는 시각, 아니면 None.
    pub fn retry_at(&self, account_id: &str) -> Option<Time> {
        let entry = self.entries.get(account_id)?;
        Some(entry.last_attempt? + chrono::Duration::from_std(entry.backoff?).ok()?)
    }

    fn key(&self, account_id: &str) -> String {
        format!("{}:{account_id}", self.scope)
    }

    fn cached(&self, account_id: &str) -> Option<UsageSnapshot> {
        self.cache.as_ref()?.borrow().get(&self.key(account_id)).cloned()
    }

    /// 조회할 때가 된 계정만 묻는다. 화면에 보일 값이 바뀌었으면 true. 답이 올 때까지 기다린다.
    pub fn refresh(&mut self, source: &mut dyn UsageAccounts, active_id: Option<&str>, force: bool) -> bool {
        match self.begin(source, active_id, force) {
            Some(batch) => self.finish(source, batch.run()),
            None => false,
        }
    }

    /// 조회할 때가 된 계정을 고르고 토큰을 꺼낸다. 앞선 조회가 아직 끝나지 않았으면 None.
    pub fn begin(&mut self, source: &mut dyn UsageAccounts, active_id: Option<&str>, force: bool) -> Option<Batch> {
        if self.running {
            return None;
        }

        self.running = true;
        let mut batch = Batch { jobs: Vec::new(), fetch: self.fetch.clone(), changed: false };
        for account in source.usage_accounts() {
            if !self.entries.contains_key(&account.id) {
                let snapshot = self.cached(&account.id);
                self.entries.insert(account.id.clone(), Entry { snapshot, ..Entry::default() });
            }
            if !self.is_due(source, &account, active_id == Some(account.id.as_str()), force) {
                continue;
            }

            let now = (self.now)();
            let entry = self.entries.get_mut(&account.id).expect("바로 위에서 넣었다");
            entry.last_attempt = Some(now);

            // #01. 보관한 로그인에서 토큰을 꺼낸다. API 키 계정은 사용량이 없다.
            let Some(bearer) = source.usage_bearer(&account) else {
                entry.gave_up_stamp = Some(source.usage_stamp(&account));
                batch.changed |= entry.snapshot.take().is_some();
                self.remember(&account.id);
                continue;
            };

            // #02. 기한이 지난 토큰은 보내지 않는다
            if bearer.expired(now) {
                batch.changed |= give_up(source, &account, entry, now);
                self.remember(&account.id);
                continue;
            }

            // #03. 조회할 것으로 올린다
            batch.jobs.push(Job { account_id: account.id, bearer, asked_at: now });
        }
        Some(batch)
    }

    /// 받은 답을 반영한다. 화면에 보일 값이 바뀌었으면 true.
    pub fn finish(&mut self, source: &mut dyn UsageAccounts, fetched: Fetched) -> bool {
        let mut changed = fetched.changed;
        let accounts = source.usage_accounts();
        for (job, response) in fetched.answers {
            // 묻는 사이에 지운 계정의 답은 버린다
            let Some(account) = accounts.iter().find(|a| a.id == job.account_id) else {
                continue;
            };
            changed |= self.apply(source, account, job.asked_at, response);
            self.remember(&account.id);
        }

        // 지운 계정의 값은 버린다
        let gone: Vec<String> =
            self.entries.keys().filter(|id| accounts.iter().all(|a| &a.id != *id)).cloned().collect();
        for id in gone {
            self.entries.remove(&id);
            if let Some(cache) = &self.cache {
                cache.borrow_mut().remove(&self.key(&id));
            }
        }

        if let Some(cache) = &self.cache {
            cache.borrow_mut().flush();
        }
        self.running = false;
        changed
    }

    // 읽은 값은 보관함에 두고, 보일 값이 없어졌으면 보관함에서도 지운다
    fn remember(&self, account_id: &str) {
        let Some(cache) = &self.cache else {
            return;
        };
        let key = self.key(account_id);
        match self.entries.get(account_id).and_then(|e| e.snapshot.as_ref()).filter(|s| s.is_ok()) {
            Some(read) => cache.borrow_mut().set(&key, read),
            None => cache.borrow_mut().remove(&key),
        }
    }

    fn is_due(&mut self, source: &mut dyn UsageAccounts, account: &Account, is_active: bool, force: bool) -> bool {
        let now = (self.now)();
        let entry = self.entries.get_mut(&account.id).expect("부르기 전에 넣었다");

        // 포기한 계정은 로그인이 바뀐 때에만, 그리고 바뀐 즉시 다시 묻는다
        if let Some(gave_up_stamp) = &entry.gave_up_stamp {
            if *gave_up_stamp == source.usage_stamp(account) {
                return false;
            }
            entry.gave_up_stamp = None;
            return true;
        }

        let Some(last) = entry.last_attempt else {
            return true;
        };

        // 서버가 쉬라고 한 동안은 직접 새로 고쳐도 묻지 않는다
        let elapsed = (now - last).to_std().unwrap_or_default();
        match entry.backoff {
            Some(backoff) => elapsed >= backoff,
            None => force || elapsed >= if is_active { ACTIVE_INTERVAL } else { IDLE_INTERVAL },
        }
    }

    fn apply(&mut self, source: &mut dyn UsageAccounts, account: &Account, now: Time, response: UsageResponse) -> bool {
        let entry = self.entries.entry(account.id.clone()).or_default();
        let before = entry.snapshot.clone();
        let windows = match (response.status, &response.body) {
            (STATUS_OK, Some(body)) => (self.parse)(body, now),
            _ => None,
        };

        match (response.status, windows) {
            (STATUS_OK, Some(windows)) => {
                entry.backoff = None;
                entry.snapshot = Some(UsageSnapshot {
                    state: UsageState::Ok,
                    primary: windows.primary,
                    secondary: windows.secondary,
                    at: now,
                    extra: windows.extra,
                });
            }

            (STATUS_UNAUTHORIZED, _) => return give_up(source, account, entry, now),

            (STATUS_TOO_MANY_REQUESTS, _) => {
                // 서버가 알려 준 시간이 더 길 때만 그것을 따른다. 0초를 알려 주는 서버가 있어 그대로 믿으면 쉬지 않고 묻게 된다.
                let next = entry.backoff.map_or(FIRST_BACKOFF, |current| current * 2);
                let wait = next.min(MAX_BACKOFF);
                let wait = response.retry_after.filter(|&asked| asked > wait).unwrap_or(wait);
                entry.backoff = Some(wait);
                log!("[사용량] 조회 쉼 계정={} 이유=429 쉬는시간={}초", account.name, wait.as_secs());

                // 보일 값이 없으면 카드의 안내가 바뀌므로 화면을 다시 그리게 한다
                return !entry.snapshot.as_ref().is_some_and(UsageSnapshot::is_ok);
            }

            _ => {
                // 받아 둔 값이 있으면 그대로 보여 주고, 없을 때만 실패로 적는다
                entry.backoff = None;
                if !entry.snapshot.as_ref().is_some_and(UsageSnapshot::is_ok) {
                    entry.snapshot = Some(UsageSnapshot::new(UsageState::Failed, None, None, now));
                }
            }
        }

        if before.as_ref().map(|s| s.state) != entry.snapshot.as_ref().map(|s| s.state) {
            log!(
                "[사용량] 상태 계정={} 상태={:?} 응답={} 값={}",
                account.name,
                entry.snapshot.as_ref().map(|s| s.state),
                response.status,
                describe(entry.snapshot.as_ref(), now, true).unwrap_or_default()
            );
        }
        before != entry.snapshot
    }
}

fn give_up(source: &mut dyn UsageAccounts, account: &Account, entry: &mut Entry, now: Time) -> bool {
    let was_expired = entry.snapshot.as_ref().is_some_and(|s| s.state == UsageState::Expired);
    entry.gave_up_stamp = Some(source.usage_stamp(account));
    entry.backoff = None;
    entry.snapshot = Some(UsageSnapshot::new(UsageState::Expired, None, None, now));
    if !was_expired {
        log!("[사용량] 상태 계정={} 상태=Expired 이유=로그인 기한 지남", account.name);
    }
    !was_expired
}

/// 조회에 쓰는 기본 `Fetch` 를 만든다.
pub fn fetcher(fetch: fn(&BearerToken) -> UsageResponse) -> Fetch {
    Arc::new(fetch)
}
