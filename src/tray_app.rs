//! 알림 영역 아이콘과 패널. Codex · Claude · Claude Code 계정의 전환 · 등록 · 관리를 여기서 한다.

use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::Mutex;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::UI::Controls::{LoadIconMetric, LIM_SMALL};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    KillTimer, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SetTimer, TranslateMessage,
    MSG, SW_SHOWNORMAL, WM_APP, WM_LBUTTONUP, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW,
};

use crate::account_store::{Account, AccountStore, SyncEvent};
use crate::auth_file::BearerToken;
use crate::claude_code::{ClaudeCodeLogin, ClaudeCodeStore};
use crate::claude_desktop::ClaudeFiles;
use crate::claude_processes;
use crate::claude_store::{ClaudeAccountList, ClaudeProfile, ClaudeStore};
use crate::codex_processes::{self, CodexKind};
use crate::flyout::Flyout;
use crate::gfx::Color;
use crate::panel::{
    glyph, Cmd, PageKind, PanelButton, PanelCard, PanelItem, PanelPage, PanelRow, PanelSettings, Service, Theme,
    ThemeMode,
};
use crate::updates::Updates;
use crate::usage::{self, Fetch, UsageMonitor, UsageResponse};
use crate::win::{self, wide};
use crate::{dialogs, log, Error, Result, Time, APP_VERSION};

pub const TITLE: &str = "AI 계정 전환";
pub(crate) const PRODUCT_NAME: &str = "AI Account Switcher";
const APP_NAME: &str = "AIAccountSwitcher";
const REPO_URL: &str = "https://github.com/logsim5295/AI-Account-Switcher";

// 터미널 Claude Code 구역의 이름
const CODE_HEADER: &str = "Claude Code (터미널)";
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

// 로그인 파일의 변화를 살피는 주기
const SYNC_INTERVAL_MS: u32 = 3000;
const BALLOON_MS: u32 = 3000;

// 알림 영역 풍선말이 받는 최대 글자 수(127)보다 조금 짧게 자른다
const TOOLTIP_MAX: usize = 120;

// 창 닫기를 요청한 뒤 Codex 가 스스로 끝나기를 기다리는 시간
const CLOSE_GRACE: Duration = Duration::from_secs(5);

// Claude 가 새 로그인의 쿠키를 디스크에 적기까지 걸리는 최대 시간. 그 전에 끄면 웹 로그인을 잃는다.
const COOKIE_COMMIT_WAIT: Duration = Duration::from_secs(35);
const COOKIE_POLL: Duration = Duration::from_millis(500);

// Claude 계정 정보를 묻는 데 실패했을 때 다시 묻기까지 쉬는 시간
const PROFILE_RETRY_SECONDS: i64 = 30;

// 패널에서 계정 순서대로 돌려 쓰는 바탕색
const PALETTE: [Color; 6] = [
    Color::rgb(0x10A37F),
    Color::rgb(0x3B82F6),
    Color::rgb(0xF59E0B),
    Color::rgb(0xEF4444),
    Color::rgb(0x8B5CF6),
    Color::rgb(0xEC4899),
];

// 패널이 닫힌 뒤 이 시간 안의 아이콘 클릭은 닫으려던 클릭으로 본다
const REOPEN_GUARD_MS: u64 = 250;

const STATUS_OK: u16 = 200;

// 계정을 바꾸는 일의 갈래. 닫기가 끝난 뒤에 이어서 할 일을 가른다.
enum Swap {
    Switch(Account),
    Add,
}

pub struct App {
    pub codex: AccountStore,
    pub codex_usage: UsageMonitor,
    pub claude: ClaudeStore,
    pub claude_usage: UsageMonitor,
    pub code: ClaudeCodeStore,
    pub code_usage: UsageMonitor,
    claude_profile: Fetch,
    pub settings: PanelSettings,
    pub(crate) updates: Updates,
    shell: Option<Shell>,

    // 패널이 보여 주는 화면
    page: PageKind,
    pub(crate) busy: bool,
    refreshing: bool,

    // 지난번에 본 Claude 로그인과, 새 로그인이 나타난 시각
    claude_uuid: Option<String>,
    claude_looked: bool,
    claude_signed_in_at: Option<Time>,
    profile_asked_at: Option<Time>,
    profile_asking: bool,

    // 지난번에 본 터미널 Claude Code 로그인의 지문
    code_stamp: Option<String>,
    code_asked_at: Option<Time>,
    code_asking: bool,
}

impl App {
    /// 창과 아이콘 없이 만든다. `run` 에 넘기면 알림 영역에 뜬다.
    pub fn new(
        codex: AccountStore,
        codex_usage: UsageMonitor,
        claude: ClaudeStore,
        claude_usage: UsageMonitor,
        code: ClaudeCodeStore,
        code_usage: UsageMonitor,
        claude_profile: Fetch,
    ) -> Self {
        let settings = PanelSettings::new(codex.data_dir().join("settings.json"));
        Self {
            codex,
            codex_usage,
            claude,
            claude_usage,
            code,
            code_usage,
            claude_profile,
            settings,
            updates: Updates::new(),
            shell: None,
            page: PageKind::Main,
            busy: false,
            refreshing: false,
            claude_uuid: None,
            claude_looked: false,
            claude_signed_in_at: None,
            profile_asked_at: None,
            profile_asking: false,
            code_stamp: None,
            code_asked_at: None,
            code_asking: false,
        }
    }

    // ───────────── 패널 ─────────────

    fn toggle_panel(&mut self) {
        let Some(shell) = &self.shell else {
            return;
        };

        // 패널이 떠 있을 때 아이콘을 누르면 패널이 포커스를 잃어 먼저 닫힌다. 그 클릭으로 다시 열지 않는다.
        // SAFETY: 인자가 없는 함수
        let since_hidden = unsafe { GetTickCount64() }.saturating_sub(shell.flyout.hidden_at());
        if shell.flyout.is_visible() || since_hidden < REOPEN_GUARD_MS {
            shell.flyout.hide();
            return;
        }

        let mut cursor = POINT { x: 0, y: 0 };
        // SAFETY: 받을 자리
        unsafe { GetCursorPos(&mut cursor) };
        self.page = PageKind::Main;
        let page = self.main_page();
        let theme = Theme::for_mode(self.settings.mode());
        if let Some(shell) = &self.shell {
            shell.flyout.show_at(page, theme, (cursor.x, cursor.y));
        }
    }

    fn hide_panel(&self) {
        if let Some(shell) = &self.shell {
            shell.flyout.hide();
        }
    }

    /// 패널이 떠 있으면 지금 화면을 새 값으로 다시 그린다.
    pub(crate) fn reload_panel(&mut self) {
        self.fill_panel(false);
    }

    // 같은 자리에서 다른 화면으로 바꾼다
    fn go(&mut self, kind: PageKind) {
        self.page = kind;
        self.fill_panel(true);
    }

    fn fill_panel(&mut self, reset: bool) {
        if !self.shell.as_ref().is_some_and(|shell| shell.flyout.is_visible()) {
            return;
        }

        let page = self.build_page(&self.page.clone());
        let theme = Theme::for_mode(self.settings.mode());
        if let Some(shell) = &self.shell {
            shell.flyout.fill(page, theme, reset);
        }
    }

    pub fn build_page(&self, kind: &PageKind) -> PanelPage {
        match kind {
            PageKind::Main => self.main_page(),
            PageKind::Add => self.add_page(),
            PageKind::Settings => self.settings_page(),
            // 그사이 지운 계정이면 첫 화면을 보인다
            PageKind::Account { service, id } => match self.find_account(*service, id) {
                Some(account) => self.account_page(&account, *service),
                None => self.main_page(),
            },
        }
    }

    fn accounts(&self, service: Service) -> &[Account] {
        match service {
            Service::Codex => self.codex.accounts(),
            Service::Claude => self.claude.accounts(),
            Service::Code => self.code.accounts(),
        }
    }

    fn find_account(&self, service: Service, id: &str) -> Option<Account> {
        self.accounts(service).iter().find(|account| account.id == id).cloned()
    }

    /// 첫 화면. 구역마다 계정 카드를 쌓는다. 계정도 로그인도 없는 구역은 뺀다.
    pub fn main_page(&self) -> PanelPage {
        let now = crate::now();
        let mut items = Vec::new();

        // #01. Codex
        let (info, codex_active) = self.codex.current();
        if !self.codex.accounts().is_empty() || info.is_some() {
            items.push(PanelItem::Heading("Codex".to_owned()));
            self.add_cards(&mut items, Service::Codex, codex_active.as_ref(), &self.codex_usage, now);
            if let Some(info) = info.filter(|_| codex_active.is_none()) {
                let register = self.act(Cmd::Register { service: Service::Codex, uuid: None });
                items.push(PanelItem::Login { label: info.label, register });
            }
        }

        // #02. Claude 데스크톱 앱
        let (uuid, claude_active) = self.claude.current();
        if self.claude.is_installed() && (!self.claude.accounts().is_empty() || uuid.is_some()) {
            items.push(PanelItem::Heading("Claude".to_owned()));
            self.add_cards(&mut items, Service::Claude, claude_active.as_ref(), &self.claude_usage, now);
            if let Some(uuid) = uuid.filter(|_| claude_active.is_none()) {
                let label = label(&self.claude, &uuid);
                let register = self.act(Cmd::Register { service: Service::Claude, uuid: Some(uuid) });
                items.push(PanelItem::Login { label, register });
            }
        }

        // #03. 터미널 Claude Code. 로그인 파일에는 계정 이름이 없어 서버에 물어야 안다. 토큰 기한이 지나면 물을 수 없다.
        let (login, code_uuid, code_active) = self.code.current();
        if self.code.is_installed() && (!self.code.accounts().is_empty() || login.is_some()) {
            items.push(PanelItem::Heading(CODE_HEADER.to_owned()));
            self.add_cards(&mut items, Service::Code, code_active.as_ref(), &self.code_usage, now);
            match (&login, code_uuid) {
                (Some(login), None) => {
                    let expired = login.expires_at.is_some_and(|at| at <= now);
                    items.push(PanelItem::Note(
                        if expired {
                            "지금 로그인을 확인할 수 없습니다. 터미널에서 claude 를 한 번 실행해 주세요."
                        } else {
                            "지금 로그인을 확인하는 중입니다..."
                        }
                        .to_owned(),
                    ));
                }
                (_, Some(uuid)) if code_active.is_none() => {
                    let label = label(&self.code, &uuid);
                    let register = self.act(Cmd::Register { service: Service::Code, uuid: Some(uuid) });
                    items.push(PanelItem::Login { label, register });
                }
                _ => {}
            }
        }

        if items.is_empty() {
            items.push(PanelItem::Note("등록한 계정이 없습니다. 아래에서 계정을 추가해 주세요.".to_owned()));
        }

        if self.updates.available.is_some() && !self.updates.installing {
            items.insert(0, self.update_row().into());
        }

        let status = if self.updates.installing {
            Some("업데이트를 설치하는 중입니다...")
        } else if self.busy {
            Some("계정을 바꾸는 중입니다...")
        } else {
            None
        };
        let add = PanelRow::new(glyph::ADD, "계정 추가").click((!self.busy).then_some(Cmd::Go(PageKind::Add)));
        PanelPage {
            title: TITLE.to_owned(),
            can_go_back: false,
            items,
            buttons: vec![
                PanelButton { glyph: glyph::REFRESH, tip: "사용량 새로 고침", click: Cmd::RefreshUsage },
                PanelButton { glyph: glyph::SETTINGS, tip: "설정", click: Cmd::Go(PageKind::Settings) },
            ],
            status: status.map(str::to_owned),
            updated: self.updated_text(now),
            // 계정이 많아 카드를 스크롤해도 계정 추가는 패널 아래에 남는다
            footer: vec![PanelItem::Divider, add.into()],
        }
    }

    // 계정 카드. 지금 쓰는 계정은 눌러도 할 일이 없어 누를 수 없게 둔다.
    fn add_cards(
        &self,
        items: &mut Vec<PanelItem>,
        service: Service,
        active: Option<&Account>,
        usage: &UsageMonitor,
        now: Time,
    ) {
        // 등록 순서로 카드 색을 정하고, 사용 중인 카드만 이 구역 맨 앞에 넣는다.
        let group_start = items.len();
        for (index, account) in self.accounts(service).iter().enumerate() {
            let is_active = active.is_some_and(|a| a.id == account.id);
            let (bars, note) = usage::bars(usage.get(&account.id).as_ref(), now, usage.retry_at(&account.id));
            let lower_name = account.name.to_lowercase();
            let email = account.email.as_deref().filter(|e| !e.is_empty() && !lower_name.contains(&e.to_lowercase()));
            let plan = account
                .plan
                .as_deref()
                .filter(|p| !p.is_empty() && !lower_name.contains(&format!("({p})").to_lowercase()));
            let card = PanelCard {
                name: account.name.clone(),
                detail: email.map(str::to_owned),
                plan: plan.map(str::to_owned),
                active: is_active,
                tint: PALETTE[index % PALETTE.len()],
                bars,
                note,
                click: if is_active { None } else { self.act(Cmd::Switch { service, id: account.id.clone() }) },
                more: (!self.busy).then(|| Cmd::Go(PageKind::Account { service, id: account.id.clone() })),
            };
            let at = if is_active { group_start } else { items.len() };
            items.insert(at, PanelItem::Card(card));
        }
    }

    /// 계정 하나의 이름 바꾸기 · 삭제 화면.
    pub fn account_page(&self, account: &Account, service: Service) -> PanelPage {
        let app = service.label();
        let heading = match account.email.as_deref().filter(|email| !email.is_empty()) {
            Some(email) => format!("{app} · {email}"),
            None => app.to_owned(),
        };
        let id = account.id.clone();
        PanelPage {
            title: account.name.clone(),
            can_go_back: true,
            items: vec![
                PanelItem::Heading(heading),
                PanelRow::new(glyph::EDIT, "이름 바꾸기")
                    .click(self.act(Cmd::Rename { service, id: id.clone() }))
                    .into(),
                PanelRow::new(glyph::DELETE, "삭제").click(self.act(Cmd::Remove { service, id })).danger().into(),
            ],
            ..PanelPage::default()
        }
    }

    /// 어느 서비스의 계정을 추가할지 고르는 화면.
    pub fn add_page(&self) -> PanelPage {
        let mut items: Vec<PanelItem> =
            vec![PanelRow::new(glyph::ADD, "Codex").click(self.act(Cmd::Add(Service::Codex))).into()];
        if self.claude.is_installed() {
            items.push(
                PanelRow::new(glyph::ADD, "Claude")
                    .value("데스크톱 앱")
                    .click(self.act(Cmd::Add(Service::Claude)))
                    .into(),
            );
        }
        if self.code.is_installed() {
            items.push(
                PanelRow::new(glyph::ADD, "Claude Code")
                    .value("터미널")
                    .click(self.act(Cmd::Add(Service::Code)))
                    .into(),
            );
        }
        items.push(PanelItem::Note(
            "지금 로그인은 보관해 두고 로그인 화면을 엽니다. 새 계정으로 로그인하면 자동으로 등록됩니다.".to_owned(),
        ));
        PanelPage { title: "계정 추가".to_owned(), can_go_back: true, items, ..PanelPage::default() }
    }

    /// 프로그램 설정과 버전 정보 화면.
    pub fn settings_page(&self) -> PanelPage {
        let auto_start = is_auto_start();
        let mode = self.settings.mode();
        let mode_name = match mode {
            ThemeMode::Light => "밝게",
            ThemeMode::Dark => "어둡게",
            ThemeMode::Auto => "Windows 설정 따름",
        };
        let items = vec![
            PanelRow::new(glyph::START, "Windows 시작 시 실행")
                .click(Cmd::SetAutoStart(!auto_start))
                .toggle(auto_start)
                .into(),
            PanelRow::new(glyph::COLOR, "화면 모드").value(mode_name).click(Cmd::SetMode(mode.next())).into(),
            PanelRow::new(glyph::FOLDER, "데이터 폴더 열기").click(Cmd::OpenDataDir).into(),
            PanelItem::Divider,
            PanelRow::new(glyph::INFO, PRODUCT_NAME).value(format!("버전 {APP_VERSION}")).into(),
            PanelRow::new(glyph::LINK, "GitHub 에서 보기").click(Cmd::OpenRepo).into(),
            self.update_row().into(),
            PanelRow::new(glyph::LINK, "릴리스 노트 및 직접 다운로드").click(Cmd::OpenReleases).into(),
            PanelItem::Divider,
            PanelRow::new(glyph::QUIT, "프로그램 종료").click((!self.updates.installing).then_some(Cmd::Quit)).into(),
        ];
        PanelPage { title: "설정".to_owned(), can_go_back: true, items, ..PanelPage::default() }
    }

    // 계정을 바꾸는 동작. 다른 전환이 진행 중이면 누를 수 없게 None 을 준다.
    pub(crate) fn act(&self, command: Cmd) -> Option<Cmd> {
        (!self.busy).then_some(command)
    }

    // 사용량을 마지막으로 읽은 때
    fn updated_text(&self, now: Time) -> Option<String> {
        if self.refreshing {
            return Some("읽는 중...".to_owned());
        }

        let services = [
            (self.codex.accounts(), &self.codex_usage),
            (self.claude.accounts(), &self.claude_usage),
            (self.code.accounts(), &self.code_usage),
        ];
        let latest = services
            .iter()
            .flat_map(|(accounts, usage)| accounts.iter().filter_map(|account| usage.get(&account.id).map(|s| s.at)))
            .max()?;

        // 다시 띄운 직후에는 보관해 둔 값이라 오래됐을 수 있다
        let minutes = (now - latest).num_minutes();
        Some(match minutes {
            ..=0 => "방금 갱신".to_owned(),
            1..=59 => format!("{minutes}분 전 갱신"),
            _ => format!("{}시간 전 갱신", minutes / 60),
        })
    }

    /// 패널의 한 자리를 눌렀을 때 할 일을 한다.
    pub fn run(&mut self, command: Cmd) {
        match command {
            Cmd::Home => self.go(PageKind::Main),
            Cmd::Go(kind) => self.go(kind),
            Cmd::RefreshUsage => self.refresh_usage(true),

            // 설정을 바꾸고 패널을 그 값으로 다시 그린다
            Cmd::SetAutoStart(on) => {
                if let Err(error) = set_auto_start(on) {
                    log!("[설정] Windows 시작 시 실행 변경 실패 {error}");
                }
                self.reload_panel();
            }
            Cmd::SetMode(mode) => {
                self.settings.set_mode(mode);
                self.reload_panel();
            }

            Cmd::OpenDataDir => {
                self.hide_panel();
                open(&self.codex.data_dir().to_string_lossy());
            }
            Cmd::OpenRepo => {
                self.hide_panel();
                open(REPO_URL);
            }
            Cmd::OpenReleases => {
                self.hide_panel();
                open(&format!("{REPO_URL}/releases/latest"));
            }
            Cmd::Quit => {
                self.hide_panel();
                self.exit();
            }

            // 계정을 바꾸는 동작은 패널을 닫고 실행한다
            _ if self.busy => {}
            Cmd::Switch { service, id } => {
                self.hide_panel();
                self.switch(service, &id);
            }
            Cmd::Add(service) => {
                self.hide_panel();
                self.add(service);
            }
            Cmd::Register { service, uuid } => {
                self.hide_panel();
                match (service, uuid) {
                    (Service::Codex, _) => self.register_codex(),
                    (_, Some(uuid)) => self.register_seen(service, &uuid),
                    _ => {}
                }
            }
            Cmd::Rename { service, id } => {
                self.hide_panel();
                self.rename(service, &id);
            }
            Cmd::Remove { service, id } => {
                self.hide_panel();
                self.remove(service, &id);
            }
            Cmd::CheckUpdate => {
                self.hide_panel();
                self.check_updates(true);
            }
            Cmd::OfferUpdate => {
                self.hide_panel();
                self.offer_update();
            }
        }
    }

    // ───────────── 동작 ─────────────

    fn switch(&mut self, service: Service, id: &str) {
        let Some(target) = self.find_account(service, id) else {
            return;
        };
        let active = match service {
            Service::Codex => self.codex.current().1,
            Service::Claude => self.claude.current().1,
            Service::Code => self.code.current().2,
        };
        if active.is_some_and(|account| account.id == target.id) {
            return;
        }

        let question = format!("'{}' 계정으로 전환할까요?", target.name);
        match service {
            Service::Codex => {
                log!("[전환] 요청 대상={}", target.name);
                self.codex_swap(question, Swap::Switch(target), false, false);
            }
            Service::Claude => {
                log!("[Claude 전환] 요청 대상={}", target.name);
                self.claude_swap(question, Swap::Switch(target), false, false);
            }
            Service::Code => {
                log!("[Claude Code 전환] 요청 대상={}", target.name);
                self.code_swap(question, Swap::Switch(target), false);
            }
        }
    }

    fn add(&mut self, service: Service) {
        match service {
            Service::Codex => {
                log!("[추가] 요청");
                let question = "지금 로그인은 보관해 두고 Codex 를 로그인 화면으로 엽니다.\n\
                    Codex 에서 새 계정으로 로그인하면 자동으로 등록됩니다.\n\n계속할까요?";
                self.codex_swap(question.to_owned(), Swap::Add, true, true);
            }
            Service::Claude => {
                log!("[Claude 추가] 요청");
                let question = "지금 로그인은 보관해 두고 Claude 를 로그인 화면으로 엽니다.\n\
                    Claude 에서 새 계정으로 로그인하면 자동으로 등록됩니다.\n\n\
                    Claude 메뉴의 로그아웃은 쓰지 마세요. 보관해 둔 로그인까지 못 쓰게 됩니다.\n\n계속할까요?";
                self.claude_swap(question.to_owned(), Swap::Add, true, true);
            }
            Service::Code => {
                log!("[Claude Code 추가] 요청");
                let question = "지금 로그인은 보관해 두고, 터미널을 열어 로그인을 시작합니다.\n\
                    새 계정으로 로그인하면 자동으로 등록됩니다.\n\n\
                    Claude Code 의 /logout 은 쓰지 마세요. 보관해 둔 로그인까지 못 쓰게 될 수 있습니다.\n\n계속할까요?";
                self.code_swap(question.to_owned(), Swap::Add, true);
            }
        }
    }

    /// Codex 를 닫고, 로그인 파일을 바꾸고, 필요하면 Codex 를 다시 켠다.
    fn codex_swap(&mut self, question: String, swap: Swap, always_confirm: bool, always_launch: bool) {
        if self.busy {
            return;
        }

        // #01. Codex 가 켜져 있으면 닫아도 되는지 묻는다
        let procs = codex_processes::find();
        let text = if procs.is_empty() {
            question
        } else {
            format!(
                "{}이(가) 실행 중입니다.\n닫으면 진행 중이던 Codex 작업이 끊깁니다.\n\n{question}",
                codex_processes::describe(&procs)
            )
        };
        if (!procs.is_empty() || always_confirm) && !dialogs::confirm(TITLE, &text) {
            log!("[전환] 취소 사용자가 닫기를 거절");
            return;
        }

        // #02. 켜져 있던 Codex 를 닫는다. 켜진 채로 바꾸면 Codex 가 옛 계정 값으로 덮어쓴다.
        self.busy = true;
        let desktop_was_running = procs.iter().any(|p| p.kind == CodexKind::DesktopApp);
        let launch = desktop_was_running || always_launch;
        let remembered = match codex_processes::find_app_id(&procs) {
            Some(app_id) => self.codex.set_codex_app_id(Some(app_id)),
            None => Ok(()),
        };
        if remembered.is_err() || procs.is_empty() {
            self.codex_swap_finish(remembered, swap, launch);
            return;
        }

        log!("[전환] Codex 닫기 프로세스={}", procs.len());
        self.spawn(
            move || codex_processes::close_all(&procs, CLOSE_GRACE),
            move |app, closed| app.codex_swap_finish(closed, swap, launch),
        );
    }

    fn codex_swap_finish(&mut self, closed: Result<()>, swap: Swap, launch: bool) {
        // #03. 로그인 파일을 바꾼다
        let swapped = closed.and_then(|()| match &swap {
            Swap::Switch(target) => self.codex.switch(&target.id),
            Swap::Add => self.codex.clear_login(),
        });

        match &swapped {
            // #04. 켜져 있었으면 다시 켠다
            Ok(()) if launch => {
                let app_id = self.codex.codex_app_id().unwrap_or(codex_processes::DEFAULT_APP_ID).to_owned();
                let launched = codex_processes::launch_desktop(&app_id);
                log!("[전환] Codex 다시 켜기 결과={launched}");
            }
            Ok(()) => {}
            Err(error) => {
                log!("[전환] 실패 {error}");
                dialogs::error(TITLE, &error.to_string());
            }
        }

        self.busy = false;
        self.refresh_icon();
        if swapped.is_err() {
            return;
        }
        match swap {
            Swap::Switch(target) => {
                log!("[전환] 완료 대상={}", target.name);
                self.notify(&format!("Codex 를 '{}' 계정으로 전환했습니다.", target.name));
            }
            Swap::Add => self.notify("Codex 에서 새 계정으로 로그인해 주세요. 로그인하면 자동으로 등록됩니다."),
        }
    }

    fn register_codex(&mut self) {
        let Some(info) = self.codex.current().0 else {
            return;
        };
        let Some(name) = dialogs::prompt("계정 등록", "이 계정을 부를 이름을 적어 주세요.", &info.label)
        else {
            return;
        };

        match self.codex.register_current(Some(&name)) {
            Ok(account) => {
                log!("[등록] 완료 이름={}", account.name);
                self.refresh_icon();
            }
            Err(error) => {
                log!("[등록] 실패 {error}");
                dialogs::error(TITLE, &error.to_string());
            }
        }
    }

    fn rename(&mut self, service: Service, id: &str) {
        let Some(account) = self.find_account(service, id) else {
            return;
        };
        let Some(name) = dialogs::prompt("이름 바꾸기", "새 이름을 적어 주세요.", &account.name) else {
            return;
        };

        let renamed = match service {
            Service::Codex => self.codex.rename(id, &name),
            Service::Claude => self.claude.rename(id, &name),
            Service::Code => self.code.rename(id, &name),
        };
        if let Err(error) = renamed {
            log!("[이름 바꾸기] 실패 {error}");
            dialogs::error(TITLE, &error.to_string());
        }
        self.refresh_icon();
    }

    fn remove(&mut self, service: Service, id: &str) {
        let Some(account) = self.find_account(service, id) else {
            return;
        };
        let app = service.label();
        let text = format!(
            "'{}' 계정의 보관된 로그인 정보를 지웁니다.\n{app} 에 지금 로그인된 상태는 그대로 둡니다.\n\n지울까요?",
            account.name
        );
        if !dialogs::confirm(TITLE, &text) {
            return;
        }

        let removed = match service {
            Service::Codex => self.codex.remove(id),
            Service::Claude => self.claude.remove(id),
            Service::Code => self.code.remove(id),
        };
        match removed {
            Ok(()) => {
                log!("[삭제] 완료 대상={app} 이름={}", account.name);
                self.refresh_icon();
            }
            Err(error) => {
                log!("[삭제] 실패 {error}");
                dialogs::error(TITLE, &error.to_string());
            }
        }
    }

    // ───────────── Claude 동작 ─────────────

    /// Claude 를 끝내고, 로그인 파일을 바꾸고, 필요하면 Claude 를 다시 켠다.
    fn claude_swap(&mut self, question: String, swap: Swap, always_confirm: bool, always_launch: bool) {
        if self.busy {
            return;
        }

        // #01. Claude 를 끄기 전에 가릴 수 있는 것은 미리 가린다. 안 될 전환 때문에 Claude 를 껐다 켜지 않는다.
        let prepared = match &swap {
            Swap::Switch(target) => self.claude.prepare_switch(&target.id),
            Swap::Add => self.claude.prepare_change(),
        };
        if let Err(error) = prepared {
            log!("[Claude 전환] 시작 전 그만둠 {error}");
            dialogs::error(TITLE, &error.to_string());
            return;
        }

        // #02. Claude 가 켜져 있으면 닫아도 되는지 묻는다
        let running = self.remember_claude_app();
        let text = if running {
            format!("Claude 데스크톱 앱이 실행 중입니다.\n닫으면 진행 중이던 대화와 작업이 멈춥니다.\n\n{question}")
        } else {
            question
        };
        if (running || always_confirm) && !dialogs::confirm(TITLE, &text) {
            log!("[Claude 전환] 취소 사용자가 닫기를 거절");
            return;
        }

        self.busy = true;
        let launch = running || always_launch;
        if !running {
            self.claude_swap_finish(Ok(()), swap, launch);
            return;
        }

        // #03. 방금 한 로그인이 디스크에 적히기를 기다렸다가 Claude 를 끝낸다
        let signed_in_at = self.claude_signed_in_at;
        log!("[Claude 전환] Claude 끝내기");
        self.spawn(
            move || {
                wait_cookies_saved(signed_in_at);
                claude_processes::quit()
            },
            move |app, quit| app.claude_swap_finish(quit, swap, launch),
        );
    }

    fn claude_swap_finish(&mut self, quit: Result<()>, swap: Swap, launch: bool) {
        let outcome = quit.and_then(|()| {
            self.claude_signed_in_at = None;

            // #04. 로그인 파일을 바꾼다
            let closed = || !claude_processes::is_running();
            let failure = match &swap {
                Swap::Switch(target) => self.claude.switch(&target.id, &closed),
                Swap::Add => self.claude.clear_login(&closed),
            }
            .err();

            // #05. 켜져 있었으면 다시 켠다. 파일을 되돌리지 못한 경우만 켜지 않는다.
            if launch && !failure.as_ref().is_some_and(Error::is_broken) {
                let (exe, app_id) = self.claude.app();
                let launched = claude_processes::launch(exe.as_deref(), app_id.as_deref());
                log!("[Claude 전환] Claude 다시 켜기 결과={launched}");
                if !launched && failure.is_none() {
                    self.notify("Claude 를 다시 켜지 못했습니다. 직접 켜 주세요.");
                }
            }
            failure.map_or(Ok(()), Err)
        });

        if let Err(error) = &outcome {
            log!("[Claude 전환] 실패 {error}");
            dialogs::error(TITLE, &error.to_string());
        }
        self.busy = false;
        self.refresh_icon();
        if outcome.is_err() {
            return;
        }
        match swap {
            Swap::Switch(target) => {
                log!("[Claude 전환] 완료 대상={}", target.name);
                self.notify(&format!("Claude 를 '{}' 계정으로 전환했습니다.", target.name));
            }
            Swap::Add => self.notify("Claude 에서 새 계정으로 로그인해 주세요. 로그인하면 자동으로 등록됩니다."),
        }
    }

    // 켜져 있는 Claude 의 실행 파일과 실행 ID 를 적어 둔다. 켜져 있으면 true.
    fn remember_claude_app(&mut self) -> bool {
        let procs = claude_processes::find();
        if let Some(first) = procs.first() {
            let app_id = claude_processes::find_app_id(&procs);
            if let Err(error) = self.claude.remember_app(Some(&first.path), app_id.as_deref()) {
                log!("[Claude 전환] 실행 파일 위치 보관 실패 {error}");
            }
        }
        !procs.is_empty()
    }

    // 지금 로그인한 Claude · Claude Code 계정을 이름을 물어 등록한다
    fn register_seen(&mut self, service: Service, uuid: &str) {
        let (store, log_tag): (&mut ClaudeAccountList, &str) = match service {
            Service::Code => (&mut self.code, "Claude Code 등록"),
            _ => (&mut self.claude, "Claude 등록"),
        };
        let Some(name) = dialogs::prompt("계정 등록", "이 계정을 부를 이름을 적어 주세요.", &label(store, uuid))
        else {
            return;
        };

        let seen = store.seen(uuid).cloned();
        match store.register(uuid, seen.as_ref(), Some(&name)) {
            Ok(account) => {
                log!("[{log_tag}] 완료 이름={}", account.name);
                self.refresh_icon();
            }
            Err(error) => {
                log!("[{log_tag}] 실패 {error}");
                dialogs::error(TITLE, &error.to_string());
            }
        }
    }

    /// Claude 의 로그인이 바뀌었는지 살핀다. 추가 대기 중이면 새 로그인을 등록한다.
    fn watch_claude(&mut self) {
        let (uuid, account) = self.claude.current();

        // #01. 새 로그인이 나타난 때를 적어 둔다
        if uuid != self.claude_uuid {
            if self.claude_looked && uuid.is_some() {
                self.claude_signed_in_at = Some(crate::now());
            }
            self.claude_uuid = uuid.clone();
        }

        self.claude_looked = true;
        let Some(uuid) = uuid else {
            return;
        };

        // #02. 추가 대기 중이면 등록한다. 누구인지 아직 모르면 서버에 묻는다.
        let seen = self.claude.seen(&uuid).cloned();
        match (account, seen) {
            (Some(account), _) if self.claude.pending_add => {
                self.claude.pending_add = false;
                log!("[Claude 추가] 이미 등록된 계정으로 로그인 이름={}", account.name);
                self.notify(&format!("이미 등록된 계정입니다: {}", account.name));
            }
            (None, Some(seen)) if self.claude.pending_add => {
                self.claude.pending_add = false;
                match self.claude.register(&uuid, Some(&seen), None) {
                    Ok(added) => {
                        log!("[Claude 추가] 새 계정 등록 이름={}", added.name);
                        self.notify(&format!("새 Claude 계정을 등록했습니다: {}", added.name));
                    }
                    Err(error) => log!("[Claude 추가] 등록 실패 {error}"),
                }
            }
            (_, None) => self.ask_claude_profile(uuid),
            _ => {}
        }
    }

    fn ask_claude_profile(&mut self, uuid: String) {
        let now = crate::now();
        if self.profile_asking || asked_recently(self.profile_asked_at, now) {
            return;
        }

        self.profile_asked_at = Some(now);
        let Some(bearer) = self.claude.live_bearer(&uuid).filter(|bearer| !bearer.expired(now)) else {
            return;
        };

        self.profile_asking = true;
        let fetch = self.claude_profile.clone();
        self.spawn(
            move || fetch(&bearer),
            move |app, response| {
                app.profile_asking = false;
                let Some(profile) = read_profile(&response).filter(|profile| profile.uuid == uuid) else {
                    log!("[Claude 계정] 정보 조회 실패 응답={}", response.status);
                    return;
                };

                // 등록은 다음 차례의 watch_claude 가 한다
                app.claude.seen_profile = Some(profile.clone());
                match app.claude.update_profile(&profile) {
                    Ok(()) => log!("[Claude 계정] 정보 조회 완료 요금제={}", profile.plan.as_deref().unwrap_or("")),
                    Err(error) => log!("[Claude 계정] 정보 조회 실패 {error}"),
                }
            },
        );
    }

    // ───────────── Claude Code 동작 ─────────────

    /// 터미널 Claude Code 를 끝내고 로그인 항목을 바꾼다. 터미널 프로그램이라 다시 켜지는 않는다.
    fn code_swap(&mut self, question: String, swap: Swap, always_confirm: bool) {
        if self.busy {
            return;
        }

        // #01. 안 될 전환 때문에 Claude Code 를 끄지 않게 미리 가린다
        let prepared = match &swap {
            Swap::Switch(target) => self.code.prepare_switch(&target.id),
            Swap::Add => self.code.prepare_change(),
        };
        if let Err(error) = prepared {
            log!("[Claude Code 전환] 시작 전 그만둠 {error}");
            dialogs::error(TITLE, &error.to_string());
            return;
        }

        // #02. 켜져 있으면 닫아도 되는지 묻는다
        let procs = claude_processes::find_terminal();
        let text = if procs.is_empty() {
            question
        } else {
            format!(
                "Claude Code 가 {}개 실행 중입니다(터미널 · 편집기 확장).\n\
                 닫으면 진행 중이던 작업이 끊깁니다. 대화는 claude --resume 으로 이어 갈 수 있습니다.\n\n{question}",
                procs.len()
            )
        };
        if (!procs.is_empty() || always_confirm) && !dialogs::confirm(TITLE, &text) {
            log!("[Claude Code 전환] 취소 사용자가 닫기를 거절");
            return;
        }

        self.busy = true;
        if procs.is_empty() {
            self.code_swap_finish(swap);
            return;
        }

        // #03. 켜진 채로 바꾸면 Claude Code 가 토큰을 새로 받으면서 옛 계정 값으로 덮어쓴다
        log!("[Claude Code 전환] Claude Code 끝내기 프로세스={}", procs.len());
        self.spawn(move || claude_processes::kill_terminal(&procs), move |app, ()| app.code_swap_finish(swap));
    }

    fn code_swap_finish(&mut self, swap: Swap) {
        // #04. 로그인 항목을 바꾼다
        let closed = || !claude_processes::is_terminal_running();
        let swapped = match &swap {
            Swap::Switch(target) => self.code.switch(&target.id, &closed),
            Swap::Add => self.code.clear_login(&closed),
        };
        if let Err(error) = &swapped {
            log!("[Claude Code 전환] 실패 {error}");
            dialogs::error(TITLE, &error.to_string());
        }

        self.busy = false;
        self.refresh_icon();
        if swapped.is_err() {
            return;
        }
        match swap {
            Swap::Switch(target) => {
                log!("[Claude Code 전환] 완료 대상={}", target.name);
                self.notify(&format!("터미널 Claude Code 를 '{}' 계정으로 전환했습니다.", target.name));
            }
            Swap::Add => {
                let opened = open_code_login();
                log!("[Claude Code 추가] 로그인 터미널 열기 결과={opened}");
                self.notify(if opened {
                    "열린 터미널에서 새 계정으로 로그인해 주세요. 로그인하면 자동으로 등록됩니다."
                } else {
                    "터미널에서 claude 를 실행해 새 계정으로 로그인해 주세요. 로그인하면 자동으로 등록됩니다."
                });
            }
        }
    }

    /// 터미널 Claude Code 의 로그인이 누구 것인지 확인한다. 추가 대기 중이면 새 로그인을 등록한다.
    fn watch_code(&mut self) {
        let (login, uuid, account) = self.code.current();

        // #01. 로그인이 바뀌면 기다리지 않고 바로 누구인지 묻는다
        let stamp = login.as_ref().map(ClaudeCodeLogin::stamp);
        if stamp != self.code_stamp {
            self.code_stamp = stamp;
            self.code_asked_at = None;
        }

        let Some(login) = login else {
            return;
        };
        let Some(uuid) = uuid else {
            self.ask_code_profile(login);
            return;
        };

        // #02. 추가 대기 중이면 등록한다
        if !self.code.pending_add {
            return;
        }

        self.code.pending_add = false;
        if let Some(account) = account {
            log!("[Claude Code 추가] 이미 등록된 계정으로 로그인 이름={}", account.name);
            self.notify(&format!("이미 등록된 계정입니다: {}", account.name));
            return;
        }

        let seen = self.code.seen(&uuid).cloned();
        match self.code.register(&uuid, seen.as_ref(), None) {
            Ok(added) => {
                log!("[Claude Code 추가] 새 계정 등록 이름={}", added.name);
                self.notify(&format!("새 Claude Code 계정을 등록했습니다: {}", added.name));
            }
            Err(error) => log!("[Claude Code 추가] 등록 실패 {error}"),
        }
    }

    fn ask_code_profile(&mut self, login: ClaudeCodeLogin) {
        let now = crate::now();
        if self.code_asking || asked_recently(self.code_asked_at, now) {
            return;
        }

        self.code_asked_at = Some(now);
        let Some(bearer) = login.bearer().filter(|bearer| !bearer.expired(now)) else {
            return;
        };

        self.code_asking = true;
        let fetch = self.claude_profile.clone();
        let stamp = login.stamp();
        self.spawn(
            move || fetch(&bearer),
            move |app, response| {
                app.code_asking = false;
                let Some(profile) = read_profile(&response) else {
                    log!("[Claude Code 계정] 확인 실패 응답={}", response.status);
                    return;
                };

                // 등록은 다음 차례의 watch_code 가 한다
                match app.code.identify(&stamp, &profile) {
                    Ok(()) => log!("[Claude Code 계정] 확인 완료 요금제={}", profile.plan.as_deref().unwrap_or("")),
                    Err(error) => log!("[Claude Code 계정] 확인 실패 {error}"),
                }
            },
        );
    }

    // ───────────── 주기 ─────────────

    /// 로그인 파일의 변화를 살피고 아이콘과 사용량을 새로 고친다.
    pub fn on_tick(&mut self) {
        if self.busy {
            return;
        }

        let result = self.codex.sync();
        if let Some(account) = &result.account {
            match result.event {
                SyncEvent::Added => {
                    log!("[추가] 새 계정 등록 이름={}", account.name);
                    self.notify(&format!("새 Codex 계정을 등록했습니다: {}", account.name));
                }
                SyncEvent::AlreadyRegistered => {
                    log!("[추가] 이미 등록된 계정으로 로그인 이름={}", account.name);
                    self.notify(&format!("이미 등록된 계정입니다: {}", account.name));
                }
                SyncEvent::None => {}
            }
        }

        self.watch_claude();
        self.watch_code();
        self.refresh_icon();
        self.refresh_usage(false);
    }

    fn refresh_usage(&mut self, force: bool) {
        // 직접 누른 새로 고침은 패널에 읽는 중이라고 알린다
        if force {
            self.refreshing = true;
            self.reload_panel();
        }
        self.usage_step(Service::Codex, force, false);
    }

    // 서비스를 하나씩 차례로 묻는다. 다 끝나면 화면을 고친다.
    fn usage_step(&mut self, service: Service, force: bool, changed: bool) {
        let batch = match service {
            Service::Codex => {
                let active = self.codex.current().1.map(|account| account.id);
                self.codex_usage.begin(&mut self.codex, active.as_deref(), force)
            }
            Service::Claude => {
                let active = self.claude.current().1.map(|account| account.id);
                self.claude_usage.begin(&mut self.claude, active.as_deref(), force)
            }
            Service::Code => {
                let active = self.code.current().2.map(|account| account.id);
                self.code_usage.begin(&mut self.code, active.as_deref(), force)
            }
        };

        match batch {
            // 앞선 조회가 아직 끝나지 않았다
            None => self.usage_next(service, force, changed),
            Some(batch) if batch.is_empty() => {
                let fetched = batch.run();
                self.usage_done(service, force, changed, fetched);
            }
            Some(batch) => {
                self.spawn(move || batch.run(), move |app, fetched| app.usage_done(service, force, changed, fetched))
            }
        }
    }

    fn usage_done(&mut self, service: Service, force: bool, changed: bool, fetched: usage::Fetched) {
        let changed = changed
            | match service {
                Service::Codex => self.codex_usage.finish(&mut self.codex, fetched),
                Service::Claude => self.claude_usage.finish(&mut self.claude, fetched),
                Service::Code => self.code_usage.finish(&mut self.code, fetched),
            };
        self.usage_next(service, force, changed);
    }

    fn usage_next(&mut self, service: Service, force: bool, changed: bool) {
        match service {
            Service::Codex => self.usage_step(Service::Claude, force, changed),
            Service::Claude => self.usage_step(Service::Code, force, changed),
            Service::Code => {
                if changed {
                    self.refresh_icon();
                }
                if force {
                    self.refreshing = false;
                    self.reload_panel();
                }
            }
        }
    }

    // 오래 걸리는 일을 다른 스레드에서 하고, 끝나면 이 스레드에서 done 을 부른다.
    // 창 없이 만든 경우(테스트)에는 그 자리에서 한다.
    pub(crate) fn spawn<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut App, T) + Send + 'static,
    ) {
        let Some(shell) = &self.shell else {
            let value = work();
            done(self, value);
            return;
        };

        let window = shell.hwnd as isize;
        std::thread::spawn(move || {
            let value = work();
            post(window, Box::new(move |app| done(app, value)));
        });
    }

    // ───────────── 아이콘 ─────────────

    pub(crate) fn refresh_icon(&mut self) {
        // 패널이 떠 있으면 같은 값으로 다시 그린다
        self.reload_panel();
        if self.shell.is_none() {
            return;
        }

        let now = crate::now();
        let (info, codex_active) = self.codex.current();
        let (uuid, claude_active) = self.claude.current();
        let (code_login, _, code_active) = self.code.current();

        // 풍선말은 서비스마다 계정과 사용량을 적는다. 길면 초기화 시각을, 그래도 길면 사용량을 뺀다.
        let mut services: Vec<(String, Option<&Account>, &UsageMonitor)> = vec![(
            match (&codex_active, &info) {
                (Some(active), _) => format!("Codex: {}", active.name),
                (None, Some(info)) => format!("Codex: {} (등록 안 됨)", info.label),
                (None, None) => "Codex: 로그인 없음".to_owned(),
            },
            codex_active.as_ref(),
            &self.codex_usage,
        )];
        if self.claude.is_installed() {
            services.push((
                match (&claude_active, &uuid) {
                    (Some(active), _) => format!("Claude: {}", active.name),
                    (None, Some(uuid)) => format!("Claude: {} (등록 안 됨)", label(&self.claude, uuid)),
                    (None, None) => "Claude: 로그인 없음".to_owned(),
                },
                claude_active.as_ref(),
                &self.claude_usage,
            ));
        }
        if self.code.is_installed() {
            services.push((
                match (&code_active, &code_login) {
                    (Some(active), _) => format!("Claude Code: {}", active.name),
                    (None, Some(_)) => "Claude Code: 등록 안 됨".to_owned(),
                    (None, None) => "Claude Code: 로그인 없음".to_owned(),
                },
                code_active.as_ref(),
                &self.code_usage,
            ));
        }

        let mut tip = tooltip(&services, now, true, true);
        if utf16_len(&tip) > TOOLTIP_MAX {
            tip = tooltip(&services, now, true, false);
        }
        if utf16_len(&tip) > TOOLTIP_MAX {
            tip = tooltip(&services, now, false, false);
        }
        let tip = cut_utf16(&tip, TOOLTIP_MAX);

        if let Some(shell) = &mut self.shell {
            shell.set_tip(tip);
        }
    }

    // ───────────── 창 · 설정 ─────────────

    pub(crate) fn notify(&mut self, text: &str) {
        self.updates.balloon = false;
        self.balloon(TITLE, text, BALLOON_MS);
    }

    pub(crate) fn balloon(&self, title: &str, text: &str, milliseconds: u32) {
        if let Some(shell) = &self.shell {
            shell.balloon(title, text, milliseconds);
        }
    }

    pub(crate) fn exit(&mut self) {
        // SAFETY: 이 스레드의 메시지 순환을 끝낸다
        unsafe { PostQuitMessage(0) };
    }

    /// 실제 프로그램의 진입점에서만 부른다. 패널을 만드는 테스트가 시작 프로그램을 바꾸면 안 된다.
    pub fn initialize_auto_start(&mut self) {
        let path = exe_path();
        if !should_register_auto_start(self.settings.auto_start_set(), auto_start_command().as_deref(), path.as_deref())
        {
            return;
        }

        match set_auto_start(true) {
            Ok(()) if !self.settings.auto_start_set() => self.settings.set_auto_start_set(true),
            Ok(()) => {}
            Err(error) => log!("[설정] Windows 시작 시 실행 기본 등록 실패 {error}"),
        }
    }
}

fn asked_recently(asked_at: Option<Time>, now: Time) -> bool {
    asked_at.is_some_and(|at| (now - at).num_seconds() < PROFILE_RETRY_SECONDS)
}

fn read_profile(response: &UsageResponse) -> Option<ClaudeProfile> {
    let body = response.body.as_deref().filter(|_| response.status == STATUS_OK)?;
    ClaudeProfile::parse(body)
}

// 등록하지 않은 로그인을 부르는 이름
fn label(store: &ClaudeAccountList, uuid: &str) -> String {
    store
        .seen(uuid)
        .and_then(|seen| seen.email.clone().or_else(|| seen.name.clone()))
        .unwrap_or_else(|| "Claude 계정".to_owned())
}

// Claude 는 쿠키를 얼마간 모았다가 디스크에 적는다. 로그인 직후에 끄면 그 로그인의 쿠키가 빠진다.
fn wait_cookies_saved(signed_in_at: Option<Time>) {
    let (Some(since), Some(files)) = (signed_in_at, ClaudeFiles::find()) else {
        return;
    };

    let cookies = &files.cookie_paths()[0];
    let wait = chrono::Duration::from_std(COOKIE_COMMIT_WAIT).unwrap_or_default();
    while crate::now() - since < wait && claude_processes::is_running() {
        let written = std::fs::metadata(cookies).and_then(|meta| meta.modified()).ok();
        if written.is_some_and(|at| chrono::DateTime::<chrono::Utc>::from(at) > since) {
            return;
        }
        std::thread::sleep(COOKIE_POLL);
    }
}

// 새 터미널 창에서 Claude Code 의 로그인을 시작한다
fn open_code_login() -> bool {
    let home = win::path_wide(&win::profile_dir());
    // SAFETY: 0 으로 끝나는 글들
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            wide("open").as_ptr(),
            wide("cmd.exe").as_ptr(),
            wide("/k claude auth login").as_ptr(),
            home.as_ptr(),
            SW_SHOWNORMAL,
        )
    };
    // 32 이하는 실패다
    result as usize > 32
}

/// 알림 영역 아이콘에 마우스를 올리면 보이는 글.
pub fn tooltip(
    services: &[(String, Option<&Account>, &UsageMonitor)],
    now: Time,
    with_usage: bool,
    with_reset: bool,
) -> String {
    let mut lines = Vec::new();
    for (title, active, monitor) in services {
        lines.push(title.clone());
        let used = active
            .filter(|_| with_usage)
            .and_then(|active| usage::describe(monitor.get(&active.id).as_ref(), now, with_reset));
        lines.extend(used);
    }
    lines.join("\n")
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

// UTF-16 으로 센 길이가 max 를 넘지 않게 자른다
fn cut_utf16(text: &str, max: usize) -> String {
    let mut length = 0;
    text.chars()
        .take_while(|c| {
            length += c.len_utf16();
            length <= max
        })
        .collect()
}

// ───────────── Windows 시작 시 실행 ─────────────

fn exe_path() -> Option<String> {
    std::env::current_exe().ok().map(|path| path.to_string_lossy().into_owned())
}

/// 처음에는 켜고, 이후에는 등록된 경로만 고친다. 사용자가 등록을 해제한 경우는 그대로 둔다.
pub fn should_register_auto_start(initialized: bool, command: Option<&str>, path: Option<&str>) -> bool {
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        return false;
    };
    if !initialized {
        return true;
    }
    command.is_some_and(|command| !command.trim().is_empty() && !matches_auto_start_path(Some(command), Some(path)))
}

fn matches_auto_start_path(command: Option<&str>, path: Option<&str>) -> bool {
    match (command, path.filter(|path| !path.is_empty())) {
        (Some(command), Some(path)) => command.trim().trim_matches('"').to_lowercase() == path.to_lowercase(),
        _ => false,
    }
}

fn auto_start_command() -> Option<String> {
    win::reg_read_string(RUN_KEY, APP_NAME)
}

fn is_auto_start() -> bool {
    matches_auto_start_path(auto_start_command().as_deref(), exe_path().as_deref())
}

fn set_auto_start(on: bool) -> std::io::Result<()> {
    if on {
        let path = exe_path().ok_or_else(|| std::io::Error::other("실행 파일의 위치를 알 수 없습니다"))?;
        win::reg_write_string(RUN_KEY, APP_NAME, &format!("\"{path}\""))?;
    } else {
        win::reg_delete_value(RUN_KEY, APP_NAME)?;
    }
    log!("[설정] Windows 시작 시 실행={on}");
    Ok(())
}

fn open(target: &str) {
    if let Err(error) = win::shell_open(target) {
        log!("[열기] 실패 {error}");
    }
}

// ───────────── 알림 영역 아이콘과 메시지 창 ─────────────

const CLASS_NAME: &str = "AIAccountSwitcher.Tray";
const WM_TRAY: u32 = WM_APP + 1;
const WM_JOBS: u32 = WM_APP + 2;
const TIMER_ID: usize = 1;
const TRAY_ID: u32 = 1;
// build.rs 에서 실행 파일에 넣은 리본 아이콘의 리소스 ID
const APP_ICON_ID: *const u16 = std::ptr::without_provenance(1);

// 풍선 알림을 눌렀을 때 오는 알림
const NIN_BALLOONUSERCLICK: u32 = 0x0405;

struct Shell {
    hwnd: HWND,
    flyout: Rc<Flyout>,
    tip: String,
}

impl Shell {
    fn data(&self) -> NOTIFYICONDATAW {
        // SAFETY: 숫자와 글자 배열만 든 구조체라 0 으로 채워도 된다
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.hwnd;
        data.uID = TRAY_ID;
        data
    }

    // 아이콘을 알림 영역에 올린다. 탐색기가 다시 시작됐을 때도 부른다.
    fn add_icon(&self) {
        let mut data = self.data();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = WM_TRAY;
        copy_text(&mut data.szTip, &self.tip);
        // SAFETY: 작업 표시줄 배율에 맞는 리본을 그대로 쓴다. 탐색기가 복사한 뒤 핸들을 해제한다.
        unsafe {
            LoadIconMetric(GetModuleHandleW(null()), APP_ICON_ID, LIM_SMALL, &mut data.hIcon);
            Shell_NotifyIconW(NIM_ADD, &data);
            if !data.hIcon.is_null() {
                DestroyIcon(data.hIcon);
            }
        }
    }

    fn set_tip(&mut self, tip: String) {
        if self.tip == tip {
            return;
        }
        let mut data = self.data();
        data.uFlags = NIF_TIP | NIF_SHOWTIP;
        copy_text(&mut data.szTip, &tip);
        // SAFETY: 풍선말만 갱신하고 아이콘은 그대로 둔다.
        if unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } != 0 {
            self.tip = tip;
        }
    }

    fn balloon(&self, title: &str, text: &str, milliseconds: u32) {
        let mut data = self.data();
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_INFO;
        data.Anonymous.uTimeout = milliseconds;
        copy_text(&mut data.szInfoTitle, title);
        copy_text(&mut data.szInfo, text);
        // SAFETY: 채운 구조체
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    fn remove(&mut self) {
        let data = self.data();
        // SAFETY: 이 구조체가 가진 것들
        unsafe {
            KillTimer(self.hwnd, TIMER_ID);
            Shell_NotifyIconW(NIM_DELETE, &data);
            DestroyWindow(self.hwnd);
        }
    }
}

// 끝의 0 을 남기고 들어가는 만큼만 넣는다
fn copy_text(target: &mut [u16], text: &str) {
    let room = target.len() - 1;
    let text = cut_utf16(text, room);
    for (slot, unit) in target.iter_mut().zip(text.encode_utf16()) {
        *slot = unit;
    }
}

type Job = Box<dyn FnOnce(&mut App) + Send>;

// 다른 스레드가 끝낸 일의 뒷부분. 화면 스레드가 꺼내 실행한다.
static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new());

fn post(window: isize, job: Job) {
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).push(job);
    // SAFETY: 창이 이미 사라졌으면 실패할 뿐이다
    unsafe { PostMessageW(window as HWND, WM_JOBS, 0, 0) };
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

// 창 메시지에서 프로그램 상태를 꺼내 쓴다. 묻는 창이 떠 있는 동안에는 쓰는 중이라 건너뛴다.
fn with_app(action: impl FnOnce(&mut App)) -> bool {
    APP.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(app) = guard.as_mut() else {
            return false;
        };
        action(app);

        // 그사이 다른 스레드가 끝낸 일을 이어서 한다
        loop {
            let jobs = std::mem::take(&mut *JOBS.lock().unwrap_or_else(|e| e.into_inner()));
            if jobs.is_empty() {
                return true;
            }
            for job in jobs {
                job(app);
            }
        }
    })
}

fn taskbar_created() -> u32 {
    thread_local! {
        // SAFETY: 0 으로 끝나는 글
        static MESSAGE: u32 = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
    }
    MESSAGE.with(|message| *message)
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        // 왼쪽 · 오른쪽 어느 쪽으로 눌러도 패널을 연다
        WM_TRAY => match lparam as u32 & 0xFFFF {
            WM_LBUTTONUP | WM_RBUTTONUP => {
                with_app(App::toggle_panel);
            }
            NIN_BALLOONUSERCLICK => {
                with_app(|app| {
                    if app.updates.balloon {
                        app.offer_update();
                    }
                });
            }
            _ => {}
        },
        WM_TIMER if wparam == TIMER_ID => {
            with_app(App::on_tick);
        }
        WM_JOBS => {
            with_app(|_| {});
        }

        // 탐색기가 다시 시작되면 아이콘이 사라지므로 다시 올린다
        _ if message == taskbar_created() => {
            with_app(|app| {
                if let Some(shell) = &app.shell {
                    shell.add_icon();
                }
            });
        }
        _ => return DefWindowProcW(hwnd, message, wparam, lparam),
    }
    0
}

/// 알림 영역에 아이콘을 올리고, 프로그램을 끝낼 때까지 돈다.
/// started 는 아이콘이 뜬 뒤 한 번 부른다. 시작 프로그램 등록처럼 실제 프로그램만 할 일을 거기서 한다.
pub fn run(mut app: App, started: impl FnOnce(&mut App)) {
    let class = wide(CLASS_NAME);
    // SAFETY: 0 으로 끝나는 글들과 채운 구조체
    let hwnd = unsafe {
        let instance = GetModuleHandleW(null());
        let mut info: WNDCLASSEXW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        info.lpfnWndProc = Some(window_proc);
        info.hInstance = instance;
        info.lpszClassName = class.as_ptr();
        RegisterClassExW(&info);

        // 보이지 않는 창. 아이콘과 타이머의 알림을 받는다.
        CreateWindowExW(
            0,
            class.as_ptr(),
            wide(TITLE).as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        )
    };

    let flyout = Flyout::new();
    flyout.set_handler(|command| {
        with_app(|app| app.run(command));
    });
    let shell = Shell { hwnd, flyout, tip: PRODUCT_NAME.to_owned() };
    shell.add_icon();
    app.shell = Some(shell);

    app.on_tick();
    started(&mut app);
    APP.with(|cell| *cell.borrow_mut() = Some(app));

    // SAFETY: 이 스레드가 만든 창의 타이머와 메시지 순환
    unsafe {
        SetTimer(hwnd, TIMER_ID, SYNC_INTERVAL_MS, None);
        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    if let Some(mut app) = APP.with(|cell| cell.borrow_mut().take()) {
        app.updates.cancel();
        if let Some(mut shell) = app.shell.take() {
            shell.remove();
        }
    }
}

/// 사용량과 계정 정보를 묻는 데 쓰는 토큰 하나짜리 조회.
pub fn fetcher(fetch: fn(&BearerToken) -> UsageResponse) -> Fetch {
    usage::fetcher(fetch)
}
