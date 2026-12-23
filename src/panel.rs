//! 패널에 보일 내용과 그 배치 · 그리기. 창은 여기서 다루지 않는다.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::Value;
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;

use crate::files;
use crate::gfx::{self, Align, Bitmap, Canvas, Color, Font, Rect};
use crate::log;
use crate::usage::UsageBar;
use crate::win::reg_read_u32;

// ───────────── 누르면 할 일 ─────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Codex,
    Claude,
    Code,
}

impl Service {
    /// 화면에 적는 이름.
    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude",
            Self::Code => "Claude Code",
        }
    }
}

/// 패널이 보여 줄 화면.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageKind {
    Main,
    Add,
    Settings,
    Account { service: Service, id: String },
}

/// 패널의 한 자리를 눌렀을 때 할 일.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// 첫 화면으로 돌아간다.
    Home,
    Go(PageKind),
    RefreshUsage,
    Switch {
        service: Service,
        id: String,
    },
    /// 지금 로그인한, 아직 등록하지 않은 계정을 등록한다. Claude 쪽은 그 계정의 UUID 를 함께 준다.
    Register {
        service: Service,
        uuid: Option<String>,
    },
    Add(Service),
    Rename {
        service: Service,
        id: String,
    },
    Remove {
        service: Service,
        id: String,
    },
    SetAutoStart(bool),
    SetMode(ThemeMode),
    OpenDataDir,
    OpenRepo,
    OpenReleases,
    CheckUpdate,
    OfferUpdate,
    Quit,
}

// ───────────── 패널에 보일 내용 ─────────────

#[derive(Debug, Clone, PartialEq)]
pub enum PanelItem {
    /// 구역 이름.
    Heading(String),
    Card(PanelCard),
    /// 등록하지 않은 계정으로 로그인돼 있을 때 보이는 카드.
    Login {
        label: String,
        register: Option<Cmd>,
    },
    Note(String),
    Divider,
    Row(PanelRow),
}

/// 계정 카드. click 이 None 이면 누를 수 없다. more 는 이름 바꾸기 · 삭제 화면을 연다.
#[derive(Debug, Clone, PartialEq)]
pub struct PanelCard {
    pub name: String,
    pub detail: Option<String>,
    pub plan: Option<String>,
    pub active: bool,
    pub tint: Color,
    pub bars: Vec<UsageBar>,
    pub note: Option<String>,
    pub click: Option<Cmd>,
    pub more: Option<Cmd>,
}

/// 한 줄 항목. toggle 이 있으면 오른쪽에 스위치를 그린다.
#[derive(Debug, Clone, PartialEq)]
pub struct PanelRow {
    pub glyph: &'static str,
    pub text: String,
    pub value: Option<String>,
    pub click: Option<Cmd>,
    pub danger: bool,
    pub toggle: Option<bool>,
}

impl PanelRow {
    pub fn new(glyph: &'static str, text: impl Into<String>) -> Self {
        Self { glyph, text: text.into(), value: None, click: None, danger: false, toggle: None }
    }

    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(value.into());
        self
    }

    pub fn click(mut self, click: impl Into<Option<Cmd>>) -> Self {
        self.click = click.into();
        self
    }

    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub fn toggle(mut self, on: bool) -> Self {
        self.toggle = Some(on);
        self
    }
}

impl From<PanelRow> for PanelItem {
    fn from(row: PanelRow) -> Self {
        Self::Row(row)
    }
}

/// 머리줄 오른쪽의 아이콘 버튼.
#[derive(Debug, Clone, PartialEq)]
pub struct PanelButton {
    pub glyph: &'static str,
    pub tip: &'static str,
    pub click: Cmd,
}

/// 패널 화면 하나. status 는 머리줄 아래 안내 줄, updated 는 머리줄 오른쪽의 흐린 글이다.
/// footer 는 본문을 스크롤해도 패널 아래에 남는 항목이다.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PanelPage {
    pub title: String,
    pub can_go_back: bool,
    pub items: Vec<PanelItem>,
    pub buttons: Vec<PanelButton>,
    pub status: Option<String>,
    pub updated: Option<String>,
    pub footer: Vec<PanelItem>,
}

/// Windows 아이콘 글꼴(Segoe Fluent Icons · Segoe MDL2 Assets)의 글자.
pub mod glyph {
    pub const BACK: &str = "\u{E72B}";
    pub const REFRESH: &str = "\u{E72C}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const MORE: &str = "\u{E712}";
    pub const ADD: &str = "\u{E710}";
    pub const PERSON: &str = "\u{E77B}";
    pub const EDIT: &str = "\u{E70F}";
    pub const DELETE: &str = "\u{E74D}";
    pub const START: &str = "\u{E768}";
    pub const COLOR: &str = "\u{E790}";
    pub const FOLDER: &str = "\u{E8B7}";
    pub const INFO: &str = "\u{E946}";
    pub const LINK: &str = "\u{E71B}";
    pub const DOWNLOAD: &str = "\u{E896}";
    pub const QUIT: &str = "\u{E7E8}";
}

/// 이름의 첫 글자를 대문자로. 이름이 비었으면 "?".
pub fn first_letter(name: &str) -> String {
    let Some(first) = name.trim().chars().next() else {
        return "?".to_owned();
    };
    let mut upper = first.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(one), None) => one.to_string(),
        _ => first.to_string(),
    }
}

// ───────────── 색 · 설정 ─────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Auto,
    Light,
    Dark,
}

impl ThemeMode {
    /// 설정 화면에서 누를 때마다 넘어가는 다음 값.
    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::Auto,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "Auto" | "0" => Some(Self::Auto),
            "Light" | "1" => Some(Self::Light),
            "Dark" | "2" => Some(Self::Dark),
            _ => None,
        }
    }
}

/// 패널의 색.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub back: Color,
    pub card: Color,
    pub border: Color,
    pub hover: Color,
    pub text: Color,
    pub sub: Color,
    pub accent: Color,
    pub on_accent: Color,
    pub warn: Color,
    pub danger: Color,
    pub track: Color,
    pub tag: Color,
}

// 사용률이 이 값부터 막대 색을 바꾼다
const WARN_PERCENT: i32 = 70;
const DANGER_PERCENT: i32 = 90;

const PERSONALIZE_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";

// Windows 11 의 첫 빌드
const ROUND_CORNERS_BUILD: u32 = 22000;

impl Theme {
    pub const LIGHT: Self = Self {
        back: Color::rgb(0xF3F3F3),
        card: Color::rgb(0xFFFFFF),
        border: Color::rgb(0xDCDCDC),
        hover: Color::rgb(0xE8E8E8),
        text: Color::rgb(0x1B1B1B),
        sub: Color::rgb(0x5F5F5F),
        accent: Color::rgb(0x005FB8),
        on_accent: Color::rgb(0xFFFFFF),
        warn: Color::rgb(0xC27C0E),
        danger: Color::rgb(0xC42B1C),
        track: Color::rgb(0xD6D6D6),
        tag: Color::rgb(0xE6E6E6),
    };

    pub const DARK: Self = Self {
        back: Color::rgb(0x202020),
        card: Color::rgb(0x2B2B2B),
        border: Color::rgb(0x3D3D3D),
        hover: Color::rgb(0x383838),
        text: Color::rgb(0xFFFFFF),
        sub: Color::rgb(0xC5C5C5),
        accent: Color::rgb(0x60CDFF),
        on_accent: Color::rgb(0x000000),
        warn: Color::rgb(0xF2C14E),
        danger: Color::rgb(0xFF7B6E),
        track: Color::rgb(0x484848),
        tag: Color::rgb(0x3A3A3A),
    };

    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Light => Self::LIGHT,
            ThemeMode::Dark => Self::DARK,
            ThemeMode::Auto if apps_use_light() => Self::LIGHT,
            ThemeMode::Auto => Self::DARK,
        }
    }

    pub fn bar(&self, percent: i32) -> Color {
        if percent >= DANGER_PERCENT {
            self.danger
        } else if percent >= WARN_PERCENT {
            self.warn
        } else {
            self.accent
        }
    }

    /// Windows 11 은 창 모서리를 둥글게 깎고 테두리도 그려 준다.
    pub fn rounds_windows() -> bool {
        static ROUNDS: OnceLock<bool> = OnceLock::new();
        *ROUNDS.get_or_init(|| windows_build() >= ROUND_CORNERS_BUILD)
    }
}

fn apps_use_light() -> bool {
    reg_read_u32(PERSONALIZE_KEY, "AppsUseLightTheme") != Some(0)
}

#[link(name = "ntdll")]
extern "system" {
    fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
}

fn windows_build() -> u32 {
    // SAFETY: 숫자와 글자 배열만 든 구조체라 0 으로 채워도 된다. 크기를 적어 넘긴다.
    unsafe {
        let mut info: OSVERSIONINFOW = std::mem::zeroed();
        info.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
        RtlGetVersion(&mut info);
        info.dwBuildNumber
    }
}

/// 패널의 설정. 데이터 폴더의 settings.json 에 둔다.
pub struct PanelSettings {
    path: PathBuf,
    mode: ThemeMode,
    auto_start_set: bool,
}

impl PanelSettings {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let (mode, auto_start_set) = Self::load(&path);
        Self { path, mode, auto_start_set }
    }

    pub fn mode(&self) -> ThemeMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: ThemeMode) {
        self.mode = mode;
        self.save();
    }

    /// Windows 시작 시 실행을 처음 한 번 기본으로 켰는지. 켠 뒤에는 사용자가 끈 선택을 그대로 둔다.
    pub fn auto_start_set(&self) -> bool {
        self.auto_start_set
    }

    pub fn set_auto_start_set(&mut self, value: bool) {
        self.auto_start_set = value;
        self.save();
    }

    // 파일이 없거나 깨졌으면 기본값이다
    fn load(path: &Path) -> (ThemeMode, bool) {
        let root: Option<Value> = std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let Some(root) = root.filter(Value::is_object) else {
            return (ThemeMode::Auto, false);
        };

        let mode = root.get("theme").and_then(Value::as_str).and_then(ThemeMode::parse).unwrap_or_default();
        let auto_start_set = root.get("autoStartSet") == Some(&Value::Bool(true));
        (mode, auto_start_set)
    }

    fn save(&self) {
        let json = format!("{{\"theme\":\"{}\",\"autoStartSet\":{}}}", self.mode.name(), self.auto_start_set);
        if let Err(error) = files::write_atomic(&self.path, json.as_bytes()) {
            log!("[설정] 저장 실패 {error}");
        }
    }
}

// ───────────── 배치 ─────────────

// 치수는 모두 배율 100% 기준이다
pub const PANEL_WIDTH: i32 = 360;
pub const SCREEN_GAP: i32 = 12;
pub const WHEEL_STEP: i32 = 48;
const PAD: i32 = 8;
const HEADER_HEIGHT: i32 = 44;
const STATUS_HEIGHT: i32 = 38;
const BUTTON_SIZE: i32 = 32;
const HEADING_HEIGHT: i32 = 30;
const CARD_PAD: i32 = 12;
const CARD_GAP: i32 = 6;
const AVATAR_SIZE: i32 = 28;
const NAME_LINE: i32 = 18;
const DETAIL_LINE: i32 = 16;
const BAR_LINE: i32 = 18;
const BAR_HEIGHT: i32 = 4;
const ROW_HEIGHT: i32 = 36;
const DIVIDER_HEIGHT: i32 = 9;
const NOTE_LINE: i32 = 18;

fn icon_family() -> &'static str {
    static FAMILY: OnceLock<&'static str> = OnceLock::new();
    FAMILY.get_or_init(|| if gfx::has_font("Segoe Fluent Icons") { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" })
}

fn text_family() -> &'static str {
    static FAMILY: OnceLock<String> = OnceLock::new();
    FAMILY.get_or_init(gfx::message_font_family)
}

struct FontSet {
    title: Font,
    body: Font,
    sub: Font,
    small: Font,
    avatar: Font,
    icon: Font,
}

impl FontSet {
    fn new(scale: f32) -> Self {
        let family = text_family();
        let make = |name: &str, pixels: f32, bold: bool| Font::new(name, pixels * scale, bold);
        Self {
            title: make(family, 14.0, true),
            body: make(family, 13.0, false),
            sub: make(family, 12.0, false),
            small: make(family, 11.0, false),
            avatar: make(family, 12.0, true),
            icon: make(icon_family(), 16.0, false),
        }
    }
}

/// 항목 하나를 가리킨다. 본문의 몇째인지, 또는 아래 고정 영역의 몇째인지.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Owner {
    footer: bool,
    index: usize,
}

/// 누를 수 있는 자리. fixed 는 스크롤하지 않는 자리이고, 그중 bottom 은 패널 아래에 붙은 자리다.
/// inner 는 카드 안의 작은 버튼이라 카드보다 먼저 잡힌다.
#[derive(Debug, Clone)]
pub struct Zone {
    bounds: Rect,
    pub click: Option<Cmd>,
    fixed: bool,
    owner: Option<Owner>,
    inner: bool,
    pub tip: Option<&'static str>,
    glyph: Option<&'static str>,
    bottom: bool,
}

/// 화면 하나를 어떤 배율로 놓은 모습. 자리를 정하고, 그리고, 누른 자리를 찾는다.
pub struct Layout {
    page: PanelPage,
    theme: Theme,
    scale: f32,
    fonts: FontSet,
    zones: Vec<Zone>,
    slots: Vec<Rect>,
    foot_slots: Vec<Rect>,

    // 그리는 크기, 머리줄 높이, 아래 고정 영역 높이, 본문 높이, 스크롤한 양
    view: (i32, i32),
    top: i32,
    bottom: i32,
    content_height: i32,
    scroll: i32,

    /// 마우스가 올라간 자리와 키보드로 고른 자리.
    pub hot: Option<usize>,
    pub focus: Option<usize>,
}

impl Layout {
    /// 항목마다 자리를 정하고 누를 수 있는 자리를 모은다. 본문의 세로 좌표는 머리줄 아래를 0 으로 센다.
    pub fn new(page: PanelPage, theme: Theme, scale: f32) -> Self {
        let mut layout = Self {
            page,
            theme,
            scale,
            fonts: FontSet::new(scale),
            zones: Vec::new(),
            slots: Vec::new(),
            foot_slots: Vec::new(),
            view: (0, 0),
            top: 0,
            bottom: 0,
            content_height: 0,
            scroll: 0,
            hot: None,
            focus: None,
        };
        layout.arrange();
        layout.view = (layout.s(PANEL_WIDTH), layout.full_height());
        layout
    }

    /// 배율을 곱한 치수.
    pub fn s(&self, value: i32) -> i32 {
        ((value as f32 * self.scale) as f64).round_ties_even() as i32
    }

    pub fn page(&self) -> &PanelPage {
        &self.page
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    pub fn zones(&self) -> &[Zone] {
        &self.zones
    }

    pub fn width(&self) -> i32 {
        self.s(PANEL_WIDTH)
    }

    /// 스크롤 없이 다 보이려면 필요한 높이.
    pub fn full_height(&self) -> i32 {
        self.top + self.content_height + self.bottom
    }

    pub fn view(&self) -> (i32, i32) {
        self.view
    }

    /// 그릴 높이를 정한다. 본문이 다 들어가지 않으면 스크롤한다.
    pub fn set_height(&mut self, height: i32) {
        self.view.1 = height;
        self.set_scroll(self.scroll);
    }

    pub fn scroll(&self) -> i32 {
        self.scroll
    }

    pub fn set_scroll(&mut self, scroll: i32) {
        self.scroll = scroll.clamp(0, self.max_scroll());
    }

    // 본문이 보이는 높이. 머리줄과 아래 고정 영역 사이다.
    fn body_height(&self) -> i32 {
        self.view.1 - self.top - self.bottom
    }

    pub fn max_scroll(&self) -> i32 {
        (self.content_height - self.body_height()).max(0)
    }

    fn arrange(&mut self) {
        let width = self.s(PANEL_WIDTH);

        // #01. 머리줄의 버튼
        let size = self.s(BUTTON_SIZE);
        let button_top = (self.s(HEADER_HEIGHT) - size) / 2;
        let header_zone = |bounds: Rect, click: Cmd, tip: &'static str, glyph: &'static str| Zone {
            bounds,
            click: Some(click),
            fixed: true,
            owner: None,
            inner: false,
            tip: Some(tip),
            glyph: Some(glyph),
            bottom: false,
        };
        if self.page.can_go_back {
            let bounds = Rect::new(self.s(PAD), button_top, size, size);
            self.zones.push(header_zone(bounds, Cmd::Home, "뒤로", glyph::BACK));
        }
        let mut x = width - self.s(PAD);
        for button in self.page.buttons.iter().rev() {
            x -= size;
            self.zones.push(header_zone(
                Rect::new(x, button_top, size, size),
                button.click.clone(),
                button.tip,
                button.glyph,
            ));
        }

        self.top = self.s(HEADER_HEIGHT) + if self.page.status.is_none() { 0 } else { self.s(STATUS_HEIGHT) };

        // #02. 본문과 아래 고정 영역
        let (height, slots) = self.stack(false);
        self.content_height = height + self.s(PAD);
        self.slots = slots;
        if self.page.footer.is_empty() {
            self.bottom = 0;
        } else {
            let (height, slots) = self.stack(true);
            self.bottom = height + self.s(PAD);
            self.foot_slots = slots;
        }
    }

    // 항목을 위에서부터 쌓고 쌓은 높이와 자리들을 돌려준다. 세로 좌표는 그 영역의 맨 위를 0 으로 센다.
    fn stack(&mut self, footer: bool) -> (i32, Vec<Rect>) {
        let inner = self.s(PANEL_WIDTH) - self.s(PAD) * 2;
        let items = if footer { &self.page.footer } else { &self.page.items };
        let mut zones = Vec::new();
        let mut slots = Vec::with_capacity(items.len());
        let mut y = 0;
        for (index, item) in items.iter().enumerate() {
            let zone = |bounds: Rect, click: Option<Cmd>, inner: bool, tip: Option<&'static str>| Zone {
                bounds,
                click,
                fixed: footer,
                owner: Some(Owner { footer, index }),
                inner,
                tip,
                glyph: None,
                bottom: footer,
            };
            let slot = match item {
                PanelItem::Card(card) => {
                    let slot = Rect::new(self.s(PAD), y, inner, self.card_height(card));
                    if card.click.is_some() || card.more.is_some() {
                        zones.push(zone(slot, card.click.clone(), false, None));
                    }
                    if card.more.is_some() {
                        zones.push(zone(
                            self.more_box(card, slot),
                            card.more.clone(),
                            true,
                            Some("이름 바꾸기 · 삭제"),
                        ));
                    }
                    y = slot.bottom() + self.s(CARD_GAP);
                    slot
                }

                PanelItem::Login { register, .. } => {
                    let slot = Rect::new(self.s(PAD), y, inner, self.s(CARD_PAD) * 2 + self.s(NAME_LINE + DETAIL_LINE));
                    if register.is_some() {
                        zones.push(zone(self.register_box(slot), register.clone(), true, None));
                    }
                    y = slot.bottom() + self.s(CARD_GAP);
                    slot
                }

                PanelItem::Row(row) => {
                    let slot = Rect::new(self.s(PAD), y, inner, self.s(ROW_HEIGHT));
                    if row.click.is_some() {
                        zones.push(zone(slot, row.click.clone(), false, None));
                    }
                    y = slot.bottom();
                    slot
                }

                PanelItem::Note(text) => {
                    let text_width = inner - self.s(PAD) * 2;
                    let lines = wrap(text, &self.fonts.sub, text_width).len() as i32;
                    let slot = Rect::new(self.s(PAD) * 2, y + self.s(4), text_width, lines * self.s(NOTE_LINE));
                    y = slot.bottom() + self.s(8);
                    slot
                }

                PanelItem::Heading(_) => {
                    let slot = Rect::new(self.s(PAD) * 2, y, inner - self.s(PAD) * 2, self.s(HEADING_HEIGHT));
                    y = slot.bottom();
                    slot
                }

                PanelItem::Divider => {
                    let slot = Rect::new(self.s(PAD), y, inner, self.s(DIVIDER_HEIGHT));
                    y = slot.bottom();
                    slot
                }
            };
            slots.push(slot);
        }

        self.zones.extend(zones);
        (y, slots)
    }

    fn top_height(&self, card: &PanelCard) -> i32 {
        if card.detail.is_none() {
            self.s(AVATAR_SIZE)
        } else {
            self.s(NAME_LINE + DETAIL_LINE)
        }
    }

    fn card_height(&self, card: &PanelCard) -> i32 {
        let lines = if !card.bars.is_empty() { card.bars.len() as i32 } else { card.note.is_some() as i32 };
        self.s(CARD_PAD) * 2 + self.top_height(card) + if lines == 0 { 0 } else { self.s(8) + lines * self.s(BAR_LINE) }
    }

    fn more_box(&self, card: &PanelCard, slot: Rect) -> Rect {
        let size = self.s(AVATAR_SIZE);
        Rect::new(
            slot.right() - self.s(CARD_PAD) - size + self.s(4),
            slot.y + self.s(CARD_PAD) + (self.top_height(card) - size) / 2,
            size,
            size,
        )
    }

    fn register_box(&self, slot: Rect) -> Rect {
        let width = gfx::measure("등록", &self.fonts.body) + self.s(28);
        let height = self.s(28);
        Rect::new(slot.right() - self.s(CARD_PAD) - width, slot.y + (slot.h - height) / 2, width, height)
    }

    // ───────────── 그리기 ─────────────

    pub fn draw(&self, canvas: &mut Canvas) {
        let theme = &self.theme;
        canvas.clear(theme.back);
        let hot = self.hot.and_then(|index| self.zones.get(index));

        // #01. 본문. 스크롤한 만큼 올려 그린다.
        let foot_top = self.view.1 - self.bottom;
        for (index, (item, at)) in self.page.items.iter().zip(&self.slots).enumerate() {
            let slot = at.moved_y(self.top - self.scroll);
            if slot.bottom() >= self.top && slot.y <= foot_top {
                self.draw_item(canvas, item, slot, hot, Owner { footer: false, index });
            }
        }

        // #02. 머리줄과 아래 고정 영역. 넘어온 본문을 덮는다.
        self.draw_header(canvas);
        if self.bottom > 0 {
            canvas.fill_rect(Rect::new(0, foot_top, self.view.0, self.bottom), theme.back);
            for (index, (item, at)) in self.page.footer.iter().zip(&self.foot_slots).enumerate() {
                self.draw_item(canvas, item, at.moved_y(foot_top), hot, Owner { footer: true, index });
            }
        }

        // #03. 키보드로 고른 자리
        if let Some(zone) = self.focus.and_then(|index| self.zones.get(index)) {
            canvas.stroke(self.on_screen(zone), self.s(6), theme.accent, self.s(2), false);
        }

        // #04. 스크롤 위치
        if self.max_scroll() > 0 {
            let track = self.body_height() - self.s(8);
            let length = self.s(24).max(track * self.body_height() / self.content_height);
            let offset = (track - length) * self.scroll / self.max_scroll();
            let bar = Rect::new(self.view.0 - self.s(5), self.top + self.s(4) + offset, self.s(3), length);
            canvas.fill_round(bar, self.s(2), theme.sub);
        }

        // #05. Windows 10 은 창 테두리를 그려 주지 않는다
        if !Theme::rounds_windows() {
            canvas.stroke(Rect::new(0, 0, self.view.0, self.view.1), 0, theme.border, 1, false);
        }
    }

    fn draw_item(&self, canvas: &mut Canvas, item: &PanelItem, slot: Rect, hot: Option<&Zone>, owner: Owner) {
        let theme = &self.theme;
        let over = hot.is_some_and(|zone| zone.owner == Some(owner));
        match item {
            PanelItem::Card(card) => {
                self.draw_card(canvas, card, slot, over, over && hot.is_some_and(|zone| zone.inner))
            }
            PanelItem::Login { label, register } => self.draw_login(canvas, label, register.is_some(), slot, over),
            PanelItem::Row(row) => self.draw_row(canvas, row, slot, over),
            PanelItem::Note(text) => {
                let mut line = Rect { h: self.s(NOTE_LINE), ..slot };
                for text in wrap(text, &self.fonts.sub, slot.w) {
                    canvas.text(&text, &self.fonts.sub, line, theme.sub, Align::Left);
                    line.y += line.h;
                }
            }
            PanelItem::Heading(text) => {
                let line = Rect { y: slot.y + self.s(6), h: slot.h - self.s(6), ..slot };
                canvas.text(text, &self.fonts.sub, line, theme.sub, Align::Left);
            }
            PanelItem::Divider => {
                canvas
                    .fill_rect(Rect::new(slot.x + self.s(4), slot.y + slot.h / 2, slot.w - self.s(8), 1), theme.border);
            }
        }
    }

    fn draw_header(&self, canvas: &mut Canvas) {
        let theme = &self.theme;
        let fonts = &self.fonts;
        let page = &self.page;
        canvas.fill_rect(Rect::new(0, 0, self.view.0, self.top), theme.back);

        let mut left = self.s(PAD) * 2;
        let mut right = self.view.0 - self.s(PAD);
        for (index, zone) in self.zones.iter().enumerate() {
            let Some(glyph) = zone.glyph else {
                continue;
            };
            if self.hot == Some(index) {
                canvas.fill_round(zone.bounds, self.s(6), theme.hover);
            }
            canvas.text(glyph, &fonts.icon, zone.bounds, theme.text, Align::Center);
            if zone.bounds.x < self.view.0 / 2 {
                left = zone.bounds.right() + self.s(6);
            } else {
                right = right.min(zone.bounds.x - self.s(4));
            }
        }

        if let Some(updated) = &page.updated {
            let width = gfx::measure(updated, &fonts.sub);
            canvas.text(
                updated,
                &fonts.sub,
                Rect::new(right - width, 0, width, self.s(HEADER_HEIGHT)),
                theme.sub,
                Align::Left,
            );
            right -= width + self.s(8);
        }

        canvas.text(
            &page.title,
            &fonts.title,
            Rect::new(left, 0, right - left, self.s(HEADER_HEIGHT)),
            theme.text,
            Align::Left,
        );

        if let Some(status) = &page.status {
            let slot = Rect::new(
                self.s(PAD),
                self.s(HEADER_HEIGHT),
                self.view.0 - self.s(PAD) * 2,
                self.s(STATUS_HEIGHT) - self.s(6),
            );
            canvas.fill_round(slot, self.s(6), theme.tag);
            let line = Rect { x: slot.x + self.s(CARD_PAD), w: slot.w - self.s(CARD_PAD) * 2, ..slot };
            canvas.text(status, &fonts.sub, line, theme.text, Align::Left);
        }
    }

    fn draw_card(&self, canvas: &mut Canvas, card: &PanelCard, slot: Rect, over: bool, over_more: bool) {
        let theme = &self.theme;
        let fonts = &self.fonts;

        // #01. 바탕과 테두리. 지금 쓰는 계정은 굵은 강조색 테두리다.
        canvas.fill_round(slot, self.s(8), if over && card.click.is_some() { theme.hover } else { theme.card });
        if card.active {
            canvas.stroke(slot, self.s(8), theme.accent, self.s(2), false);
        } else {
            canvas.stroke(slot, self.s(8), theme.border, 1, false);
        }

        // #02. 이름 첫 글자를 넣은 동그라미
        let pad = self.s(CARD_PAD);
        let top_height = self.top_height(card);
        let avatar_size = self.s(AVATAR_SIZE);
        let avatar = Rect::new(slot.x + pad, slot.y + pad + (top_height - avatar_size) / 2, avatar_size, avatar_size);
        canvas.fill_ellipse(avatar, card.tint);
        canvas.text(&first_letter(&card.name), &fonts.avatar, avatar, Color::WHITE, Align::Center);

        // #03. 오른쪽: 더 보기 버튼 자리와 '사용 중'
        let mut right = slot.right() - pad;
        if card.more.is_some() {
            let more = self.more_box(card, slot);
            if over_more {
                canvas.fill_round(more, self.s(6), theme.track);
            }
            canvas.text(glyph::MORE, &fonts.icon, more, if over_more { theme.text } else { theme.sub }, Align::Center);
            right = more.x - self.s(2);
        }

        let top_x = avatar.right() + self.s(10);
        let top_y = slot.y + pad;
        if card.active {
            let width = gfx::measure("사용 중", &fonts.small);
            canvas.text(
                "사용 중",
                &fonts.small,
                Rect::new(right - width, top_y, width, top_height),
                theme.accent,
                Align::Left,
            );
            right -= width + self.s(8);
        }

        // #04. 이름과 요금제 표, 그 아래 이메일
        let name_height = if card.detail.is_none() { top_height } else { self.s(NAME_LINE) };
        let tag_width = card.plan.as_ref().map_or(0, |plan| gfx::measure(plan, &fonts.small) + self.s(12));
        let name_room = right - top_x - if tag_width == 0 { 0 } else { tag_width + self.s(6) };
        let name_width = gfx::measure(&card.name, &fonts.body).min(name_room);
        canvas.text(&card.name, &fonts.body, Rect::new(top_x, top_y, name_width, name_height), theme.text, Align::Left);
        if let Some(plan) = &card.plan {
            let tag = Rect::new(
                top_x + name_width + self.s(6),
                top_y + (name_height - self.s(16)) / 2,
                tag_width,
                self.s(16),
            );
            canvas.fill_round(tag, self.s(4), theme.tag);
            canvas.text(plan, &fonts.small, tag, theme.sub, Align::Center);
        }

        if let Some(detail) = &card.detail {
            let line = Rect::new(top_x, top_y + self.s(NAME_LINE), right - top_x, self.s(DETAIL_LINE));
            canvas.text(detail, &fonts.sub, line, theme.sub, Align::Left);
        }

        // #05. 사용량 막대. 이름 칸과 숫자 칸은 가장 긴 글에 맞춘다.
        let mut line =
            Rect::new(slot.x + pad, slot.y + pad + top_height + self.s(8), slot.w - pad * 2, self.s(BAR_LINE));
        if card.bars.is_empty() {
            if let Some(note) = &card.note {
                canvas.text(note, &fonts.sub, line, theme.sub, Align::Left);
            }
            return;
        }

        let values: Vec<String> = card
            .bars
            .iter()
            .map(|bar| match &bar.reset {
                Some(reset) => format!("{}% · {reset}", bar.percent),
                None => format!("{}%", bar.percent),
            })
            .collect();
        let label_width = card.bars.iter().map(|bar| gfx::measure(&bar.label, &fonts.sub)).max().unwrap_or(0);
        let value_width = values.iter().map(|value| gfx::measure(value, &fonts.sub)).max().unwrap_or(0);
        for (bar, value) in card.bars.iter().zip(&values) {
            canvas.text(&bar.label, &fonts.sub, Rect { w: label_width, ..line }, theme.sub, Align::Left);
            let value_slot = Rect { x: line.right() - value_width, w: value_width, ..line };
            canvas.text(value, &fonts.sub, value_slot, theme.sub, Align::Right);

            let bar_height = self.s(BAR_HEIGHT);
            let track = Rect::new(
                line.x + label_width + self.s(10),
                line.y + (line.h - bar_height) / 2,
                line.w - label_width - value_width - self.s(20),
                bar_height,
            );
            canvas.fill_round(track, self.s(2), theme.track);
            if bar.percent > 0 {
                let filled = Rect { w: track.h.max(track.w * bar.percent / 100), ..track };
                canvas.fill_round(filled, self.s(2), theme.bar(bar.percent));
            }
            line.y += self.s(BAR_LINE);
        }
    }

    fn draw_login(&self, canvas: &mut Canvas, label: &str, can_register: bool, slot: Rect, over: bool) {
        let theme = &self.theme;
        let fonts = &self.fonts;
        canvas.stroke(slot, self.s(8), theme.sub, 1, true);
        let pad = self.s(CARD_PAD);
        let size = self.s(AVATAR_SIZE);
        let icon = Rect::new(slot.x + pad, slot.y + (slot.h - size) / 2, size, size);
        canvas.text(glyph::PERSON, &fonts.icon, icon, theme.sub, Align::Center);

        let mut right = slot.right() - pad;
        if can_register {
            let button = self.register_box(slot);
            canvas.fill_round(button, self.s(4), if over { theme.hover } else { theme.card });
            canvas.stroke(button, self.s(4), theme.border, 1, false);
            canvas.text("등록", &fonts.body, button, theme.text, Align::Center);
            right = button.x - self.s(8);
        }

        let x = icon.right() + self.s(10);
        let name_line = Rect::new(x, slot.y + pad, right - x, self.s(NAME_LINE));
        canvas.text("등록 안 된 로그인", &fonts.body, name_line, theme.text, Align::Left);
        let detail_line = Rect::new(x, slot.y + pad + self.s(NAME_LINE), right - x, self.s(DETAIL_LINE));
        canvas.text(label, &fonts.sub, detail_line, theme.sub, Align::Left);
    }

    fn draw_row(&self, canvas: &mut Canvas, row: &PanelRow, slot: Rect, over: bool) {
        let theme = &self.theme;
        let fonts = &self.fonts;
        if over {
            canvas.fill_round(slot, self.s(6), theme.hover);
        }

        let color = if row.danger { theme.danger } else { theme.text };
        let icon = Rect::new(slot.x + self.s(8), slot.y, self.s(AVATAR_SIZE), slot.h);
        canvas.text(row.glyph, &fonts.icon, icon, if row.danger { color } else { theme.sub }, Align::Center);

        let mut right = slot.right() - self.s(CARD_PAD);
        if let Some(on) = row.toggle {
            // 켜면 강조색 바탕에 손잡이가 오른쪽, 끄면 테두리만 있고 손잡이가 왼쪽이다
            let track = Rect::new(right - self.s(36), slot.y + (slot.h - self.s(18)) / 2, self.s(36), self.s(18));
            let knob = self.s(10);
            if on {
                canvas.fill_round(track, track.h / 2, theme.accent);
            } else {
                canvas.stroke(track, track.h / 2, theme.sub, 1, false);
            }
            let knob_x = if on { track.right() - knob - self.s(4) } else { track.x + self.s(4) };
            let knob_color = if on { theme.on_accent } else { theme.sub };
            canvas.fill_ellipse(Rect::new(knob_x, track.y + (track.h - knob) / 2, knob, knob), knob_color);
            right = track.x - self.s(8);
        } else if let Some(value) = &row.value {
            let width = gfx::measure(value, &fonts.sub);
            canvas.text(value, &fonts.sub, Rect::new(right - width, slot.y, width, slot.h), theme.sub, Align::Left);
            right -= width + self.s(8);
        }

        let x = icon.right() + self.s(6);
        canvas.text(&row.text, &fonts.body, Rect::new(x, slot.y, right - x, slot.h), color, Align::Left);
    }

    // ───────────── 마우스 · 키보드 ─────────────

    fn on_screen(&self, zone: &Zone) -> Rect {
        if zone.bottom {
            zone.bounds.moved_y(self.view.1 - self.bottom)
        } else if zone.fixed {
            zone.bounds
        } else {
            zone.bounds.moved_y(self.top - self.scroll)
        }
    }

    /// 그 점에 있는 자리. 뒤에 넣은 자리(카드 안의 버튼)를 먼저 본다.
    pub fn hit(&self, x: i32, y: i32) -> Option<usize> {
        // 본문의 자리는 머리줄과 아래 고정 영역에 가려진 곳에서는 잡히지 않는다
        let in_body = y >= self.top && y < self.view.1 - self.bottom;
        (0..self.zones.len()).rev().find(|&index| {
            let zone = &self.zones[index];
            (zone.fixed || in_body) && self.on_screen(zone).contains(x, y)
        })
    }

    /// 본문의 index 째 항목에 마우스를 올린 것으로 친다. 그리기 확인에 쓴다.
    pub fn set_hot_item(&mut self, index: usize) {
        let owner = Some(Owner { footer: false, index });
        self.hot = self.zones.iter().position(|zone| zone.owner == owner && !zone.inner);
    }

    /// 누를 수 있는 자리만 돌아가며 고른다. 화면 밖이면 보이게 스크롤한다.
    pub fn move_focus(&mut self, step: i32) {
        let count = self.zones.len() as i32;
        let start = match self.focus {
            Some(index) => index as i32,
            None if step > 0 => -1,
            None => 0,
        };
        for i in 1..=count {
            let index = (start + step * i).rem_euclid(count) as usize;
            let zone = &self.zones[index];
            if zone.click.is_none() {
                continue;
            }

            self.focus = Some(index);
            if !zone.fixed && zone.bounds.y < self.scroll {
                self.scroll = zone.bounds.y;
            } else if !zone.fixed && zone.bounds.bottom() > self.scroll + self.body_height() {
                self.scroll = zone.bounds.bottom() - self.body_height();
            }
            self.set_scroll(self.scroll);
            return;
        }
    }
}

// 낱말 사이에서만 줄을 바꾼다. Windows 의 줄바꿈은 한글을 글자 중간에서 자른다.
fn wrap(text: &str, font: &Font, width: i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(' ').filter(|word| !word.is_empty()) {
        let longer = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
        if !line.is_empty() && gfx::measure(&longer, font) > width {
            lines.push(std::mem::replace(&mut line, word.to_owned()));
        } else {
            line = longer;
        }
    }

    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// 창을 띄우지 않고 그림으로 그린다. hot 은 마우스를 올린 것으로 칠 항목의 차례다.
/// height 를 주면 그 높이(배율 100% 기준)까지만 쓰고, scroll 만큼 본문을 내린 모습을 그린다.
pub fn preview(
    page: PanelPage,
    scale: f32,
    theme: Theme,
    hot: Option<usize>,
    height: Option<i32>,
    scroll: i32,
) -> Bitmap {
    let mut layout = Layout::new(page, theme, scale);
    if let Some(limit) = height {
        layout.set_height(layout.full_height().min(layout.s(limit)));
    }
    layout.set_scroll(layout.s(scroll));
    if let Some(index) = hot {
        layout.set_hot_item(index);
    }

    let (width, height) = layout.view();
    let mut canvas = Canvas::new(width, height);
    layout.draw(&mut canvas);
    canvas.to_bitmap()
}
