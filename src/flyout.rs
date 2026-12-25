//! 알림 영역 아이콘 곁에 뜨는 패널 창. 받은 화면을 그리고, 누른 자리의 할 일을 알린다.

use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ScreenToClient, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_BAR_CLASSES, INITCOMMONCONTROLSEX, TTF_IDISHWND, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_POP,
    TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_SPACE,
    VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW, IsWindowVisible, LoadCursorW,
    RegisterClassExW, SendMessageW, SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    GWLP_USERDATA, HTCLIENT, HWND_TOPMOST, IDC_ARROW, IDC_HAND, SWP_NOACTIVATE, SWP_NOSIZE, SW_HIDE, SW_SHOW,
    WM_ACTIVATE, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_SETCURSOR, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::gfx::{Canvas, Rect};
use crate::panel::{Cmd, Layout, PanelPage, Theme, SCREEN_GAP, WHEEL_STEP};
use crate::win::wide;

const CLASS_NAME: &str = "AIAccountSwitcher.Flyout";
const WINDOW_TITLE: &str = "AI 계정 전환";

const CS_DROPSHADOW: u32 = 0x0002_0000;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WA_INACTIVE: usize = 0;

const DWM_CORNER_PREFERENCE: u32 = 33;
const DWM_BORDER_COLOR: u32 = 34;
const DWM_ROUND: i32 = 2;

const DEFAULT_DPI: f32 = 96.0;

struct State {
    layout: Option<Layout>,

    // 누르기 시작한 자리
    pressed: Option<usize>,

    // 패널을 붙일 화면과 자리
    area: Rect,
    anchor: i32,
    from_bottom: bool,

    // 마우스가 창을 떠나는 것을 알려 달라고 해 뒀는지
    tracking: bool,
}

// 패널의 한 자리를 눌렀을 때 부르는 것
type Handler = Rc<dyn Fn(Cmd)>;

pub struct Flyout {
    hwnd: HWND,
    tooltip: HWND,
    state: RefCell<State>,
    handler: RefCell<Option<Handler>>,
    hidden_at: Cell<u64>,
}

impl Flyout {
    pub fn new() -> Rc<Self> {
        let class = wide(CLASS_NAME);
        // SAFETY: 0 으로 끝나는 글들과 채운 구조체. 창은 drop 에서 없앤다.
        let (hwnd, tooltip) = unsafe {
            let instance = GetModuleHandleW(null());
            let mut info: WNDCLASSEXW = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
            info.style = CS_DROPSHADOW;
            info.lpfnWndProc = Some(window_proc);
            info.hInstance = instance;
            info.lpszClassName = class.as_ptr();
            // 이미 등록했으면 실패하지만 그대로 쓰면 된다
            RegisterClassExW(&info);

            // Alt+Tab 목록에 나오지 않게 한다
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class.as_ptr(),
                wide(WINDOW_TITLE).as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );

            // 풍선말 컨트롤이 든 공용 컨트롤을 불러 둔다
            let controls = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_BAR_CLASSES,
            };
            InitCommonControlsEx(&controls);
            let tooltip = CreateWindowExW(
                WS_EX_TOPMOST,
                wide("tooltips_class32").as_ptr(),
                null(),
                WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX,
                0,
                0,
                0,
                0,
                hwnd,
                null_mut(),
                instance,
                null(),
            );
            (hwnd, tooltip)
        };

        let flyout = Rc::new(Self {
            hwnd,
            tooltip,
            state: RefCell::new(State {
                layout: None,
                pressed: None,
                area: Rect::default(),
                anchor: 0,
                from_bottom: true,
                tracking: false,
            }),
            handler: RefCell::new(None),
            hidden_at: Cell::new(0),
        });

        // SAFETY: Rc 가 살아 있는 동안 주소가 바뀌지 않고, drop 에서 창을 먼저 없앤다
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::as_ptr(&flyout) as isize);
            let mut tool = flyout.tool(null_mut());
            SendMessageW(tooltip, TTM_ADDTOOLW, 0, &mut tool as *mut TTTOOLINFOW as LPARAM);
        }
        flyout
    }

    /// 누른 자리의 할 일을 받을 곳.
    pub fn set_handler(&self, handler: impl Fn(Cmd) + 'static) {
        *self.handler.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn is_visible(&self) -> bool {
        // SAFETY: 이 구조체가 가진 창
        unsafe { IsWindowVisible(self.hwnd) != 0 }
    }

    /// 패널이 마지막으로 닫힌 때(GetTickCount64).
    pub fn hidden_at(&self) -> u64 {
        self.hidden_at.get()
    }

    // ───────────── 열기 · 바꾸기 ─────────────

    /// cursor 곁에 화면을 띄운다.
    pub fn show_at(&self, page: PanelPage, theme: Theme, cursor: (i32, i32)) {
        let area = work_area(cursor);
        {
            let mut state = self.state.borrow_mut();
            state.layout = None;
            state.area = area;
            state.anchor = cursor.0;
            state.from_bottom = cursor.1 >= area.y + area.h / 2;
        }

        // 배율은 창이 놓인 모니터를 따른다. 그래서 크기를 재기 전에 그 모니터로 먼저 옮긴다.
        // SAFETY: 이 구조체가 가진 창
        unsafe { SetWindowPos(self.hwnd, null_mut(), area.x, area.y, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE) };
        self.apply(page, theme, true);
        // SAFETY: 이 구조체가 가진 창
        unsafe {
            ShowWindow(self.hwnd, SW_SHOW);
            SetForegroundWindow(self.hwnd);
        }
        self.track_cursor();
    }

    /// 떠 있으면 화면을 새 내용으로 다시 그린다. reset 이면 스크롤과 고른 자리를 처음으로 돌린다.
    pub fn fill(&self, page: PanelPage, theme: Theme, reset: bool) {
        if self.is_visible() {
            self.apply(page, theme, reset);
            self.track_cursor();
        }
    }

    pub fn hide(&self) {
        if !self.is_visible() {
            return;
        }

        // SAFETY: 이 구조체가 가진 창
        unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        // SAFETY: 인자가 없는 함수
        self.hidden_at.set(unsafe { GetTickCount64() });
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.pressed = None;
            if let Some(layout) = &mut state.layout {
                layout.focus = None;
                layout.hot = None;
            }
        }
        self.set_tip(None);
    }

    // 화면을 놓고, 창을 그 크기로 옮긴다
    fn apply(&self, page: PanelPage, theme: Theme, reset: bool) {
        // SAFETY: 이 구조체가 가진 창
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        let scale = if dpi > 0 { dpi as f32 / DEFAULT_DPI } else { 1.0 };

        let bounds = {
            let mut state = self.state.borrow_mut();
            let mut layout = Layout::new(page, theme, scale);
            let kept = state.layout.as_ref().filter(|_| !reset).map(|old| (old.focus, old.scroll()));

            // 화면 아래쪽 아이콘이면 아래 끝에, 위쪽이면 위 끝에 붙인다. 길면 화면 높이까지만 쓰고 스크롤한다.
            let area = state.area;
            let gap = layout.s(SCREEN_GAP);
            let width = layout.width();
            let height = layout.full_height().min(area.h - gap * 2);
            let left = area.x + gap;
            let x = (state.anchor - width / 2).clamp(left, left.max(area.right() - gap - width));
            let y = if state.from_bottom { area.bottom() - gap - height } else { area.y + gap };
            layout.set_height(height);

            // 스크롤은 높이를 정한 뒤에 옮긴다. 그 전에는 본문이 다 보이는 것으로 쳐서 0 으로 돌아간다.
            if let Some((focus, scroll)) = kept {
                // 자리가 줄었으면 사라진 자리를 가리키지 않게 한다
                layout.focus = focus.filter(|&index| index < layout.zones().len());
                layout.set_scroll(scroll);
            }
            state.layout = Some(layout);
            Rect::new(x, y, width, height)
        };

        // SAFETY: 이 구조체가 가진 창과, 길이를 맞춘 값들
        unsafe {
            SetWindowPos(self.hwnd, HWND_TOPMOST, bounds.x, bounds.y, bounds.w, bounds.h, SWP_NOACTIVATE);

            // 창 모서리를 둥글게 하고 테두리 색을 맞춘다. Windows 10 에서는 아무 일도 하지 않는다.
            if Theme::rounds_windows() {
                DwmSetWindowAttribute(self.hwnd, DWM_CORNER_PREFERENCE, (&DWM_ROUND as *const i32).cast(), 4);
                let border = theme.border.colorref();
                DwmSetWindowAttribute(self.hwnd, DWM_BORDER_COLOR, (&border as *const u32).cast(), 4);
            }
            InvalidateRect(self.hwnd, null(), 0);
        }
    }

    // 마우스가 지금 있는 자리를 올라간 자리로 삼는다
    fn track_cursor(&self) {
        let mut point = POINT { x: 0, y: 0 };
        // SAFETY: 받을 자리와 이 구조체가 가진 창
        unsafe {
            GetCursorPos(&mut point);
            ScreenToClient(self.hwnd, &mut point);
        }
        let hit = if self.is_visible() { self.hit(point.x, point.y) } else { None };
        self.set_hot(hit);
    }

    fn hit(&self, x: i32, y: i32) -> Option<usize> {
        self.state.try_borrow().ok()?.layout.as_ref()?.hit(x, y)
    }

    fn set_hot(&self, index: Option<usize>) {
        let tip = {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                return;
            };
            let Some(layout) = &mut state.layout else {
                return;
            };
            if layout.hot == index {
                return;
            }
            layout.hot = index;
            index.and_then(|index| layout.zones()[index].tip)
        };
        self.set_tip(tip);
        self.invalidate();
    }

    fn invalidate(&self) {
        // SAFETY: 이 구조체가 가진 창
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
    }

    fn tool(&self, text: *mut u16) -> TTTOOLINFOW {
        // SAFETY: 숫자와 포인터만 든 구조체라 0 으로 채워도 된다
        let mut tool: TTTOOLINFOW = unsafe { std::mem::zeroed() };
        tool.cbSize = std::mem::size_of::<TTTOOLINFOW>() as u32;
        tool.uFlags = TTF_IDISHWND | TTF_SUBCLASS;
        tool.hwnd = self.hwnd;
        tool.uId = self.hwnd as usize;
        tool.lpszText = text;
        tool
    }

    fn set_tip(&self, tip: Option<&str>) {
        let mut text = wide(tip.unwrap_or(""));
        let mut tool = self.tool(text.as_mut_ptr());
        // SAFETY: 살아 있는 창들과, 부르는 동안 살아 있는 글
        unsafe {
            SendMessageW(self.tooltip, TTM_POP, 0, 0);
            SendMessageW(self.tooltip, TTM_UPDATETIPTEXTW, 0, &mut tool as *mut TTTOOLINFOW as LPARAM);
        }
    }

    // ───────────── 마우스 · 키보드 ─────────────

    fn run(&self, command: Option<Cmd>) {
        let handler = self.handler.borrow().clone();
        if let (Some(command), Some(handler)) = (command, handler) {
            handler(command);
        }
    }

    fn command_at(&self, index: Option<usize>) -> Option<Cmd> {
        let state = self.state.try_borrow().ok()?;
        state.layout.as_ref()?.zones().get(index?)?.click.clone()
    }

    fn on_paint(&self) {
        // SAFETY: 이 구조체가 가진 창과 받을 자리
        unsafe {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(self.hwnd, &mut paint);
            if let Ok(state) = self.state.try_borrow() {
                if let Some(layout) = &state.layout {
                    let (width, height) = layout.view();
                    let mut canvas = Canvas::new(width, height);
                    layout.draw(&mut canvas);
                    canvas.blit_to(dc);
                }
            }
            EndPaint(self.hwnd, &paint);
        }
    }

    fn on_mouse_move(&self, x: i32, y: i32) {
        let arm = self.state.try_borrow_mut().is_ok_and(|mut state| !std::mem::replace(&mut state.tracking, true));
        if arm {
            let mut track = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: 채운 구조체
            unsafe { TrackMouseEvent(&mut track) };
        }
        self.set_hot(self.hit(x, y));
    }

    fn on_mouse_leave(&self) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.tracking = false;
        }
        self.set_hot(None);
    }

    fn on_button_down(&self, pressed: Option<usize>) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.pressed = pressed;
        }
    }

    fn on_left_up(&self, x: i32, y: i32) {
        let index = self.hit(x, y);
        let pressed = self.state.try_borrow_mut().ok().and_then(|mut state| state.pressed.take());
        if index.is_some() && index == pressed {
            self.run(self.command_at(index));
        }
    }

    fn on_wheel(&self, delta: i32, screen: POINT) {
        let moved = {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                return;
            };
            let Some(layout) = &mut state.layout else {
                return;
            };
            let before = layout.scroll();
            layout.set_scroll(before - delta.signum() * layout.s(WHEEL_STEP));
            layout.scroll() != before
        };
        if !moved {
            return;
        }

        let mut point = screen;
        // SAFETY: 이 구조체가 가진 창과 받을 자리
        unsafe { ScreenToClient(self.hwnd, &mut point) };
        self.set_hot(self.hit(point.x, point.y));
        self.invalidate();
    }

    // 처리했으면 true
    fn on_key(&self, key: u16) -> bool {
        // SAFETY: 인자가 숫자뿐인 함수
        let shift = unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
        match key {
            VK_ESCAPE => {
                let can_go_back =
                    self.state.try_borrow().is_ok_and(|s| s.layout.as_ref().is_some_and(|l| l.page().can_go_back));
                if can_go_back {
                    self.run(Some(Cmd::Home));
                } else {
                    self.hide();
                }
            }
            VK_DOWN | VK_UP | VK_TAB => {
                let step = if key == VK_UP || (key == VK_TAB && shift) { -1 } else { 1 };
                if let Ok(mut state) = self.state.try_borrow_mut() {
                    if let Some(layout) = &mut state.layout {
                        layout.move_focus(step);
                    }
                }
                self.invalidate();
            }
            VK_RETURN | VK_SPACE => {
                let focus = self.state.try_borrow().ok().and_then(|s| s.layout.as_ref().and_then(|l| l.focus));
                if focus.is_none() {
                    return false;
                }
                self.run(self.command_at(focus));
            }
            _ => return false,
        }
        true
    }

    // 다른 모니터로 옮겨 배율이 바뀌면 같은 화면을 새 배율로 다시 놓는다
    fn on_dpi_changed(&self) {
        let current =
            self.state.try_borrow().ok().and_then(|s| s.layout.as_ref().map(|l| (l.page().clone(), *l.theme())));
        if let Some((page, theme)) = current.filter(|_| self.is_visible()) {
            self.apply(page, theme, false);
        }
    }

    fn on_set_cursor(&self) {
        let clickable = self
            .state
            .try_borrow()
            .ok()
            .and_then(|s| {
                s.layout.as_ref().and_then(|l| l.hot.and_then(|index| l.zones().get(index).map(|z| z.click.is_some())))
            })
            .unwrap_or(false);
        // SAFETY: Windows 가 가진 기본 커서
        unsafe { SetCursor(LoadCursorW(null_mut(), if clickable { IDC_HAND } else { IDC_ARROW })) };
    }
}

impl Drop for Flyout {
    fn drop(&mut self) {
        // SAFETY: 이 구조체가 가진 창. 창 프로시저가 사라진 구조체를 보지 않게 먼저 끊는다.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.tooltip);
            DestroyWindow(self.hwnd);
        }
    }
}

fn work_area(point: (i32, i32)) -> Rect {
    // SAFETY: 받을 자리에 크기를 적어 넘긴다
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: point.0, y: point.1 }, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut info);
        let RECT { left, top, right, bottom } = info.rcWork;
        Rect::new(left, top, right - left, bottom - top)
    }
}

fn point_of(lparam: LPARAM) -> (i32, i32) {
    ((lparam & 0xFFFF) as i16 as i32, ((lparam >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let flyout = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Flyout;
    // SAFETY: new 에서 넣은 포인터이고, 구조체가 사라지기 전에 0 으로 되돌린다
    let Some(flyout) = flyout.as_ref() else {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    };

    let (x, y) = point_of(lparam);
    match message {
        WM_PAINT => flyout.on_paint(),
        WM_ERASEBKGND => return 1,
        WM_MOUSEMOVE => flyout.on_mouse_move(x, y),
        WM_MOUSELEAVE => flyout.on_mouse_leave(),
        WM_LBUTTONDOWN => flyout.on_button_down(flyout.hit(x, y)),
        WM_RBUTTONDOWN | WM_MBUTTONDOWN => flyout.on_button_down(None),
        WM_LBUTTONUP => flyout.on_left_up(x, y),
        WM_MOUSEWHEEL => flyout.on_wheel(((wparam >> 16) & 0xFFFF) as i16 as i32, POINT { x, y }),
        WM_KEYDOWN => {
            if !flyout.on_key(wparam as u16) {
                return DefWindowProcW(hwnd, message, wparam, lparam);
            }
        }

        // 다른 창을 누르면 닫는다
        WM_ACTIVATE => {
            if wparam & 0xFFFF == WA_INACTIVE {
                flyout.hide();
            }
        }
        WM_DPICHANGED => flyout.on_dpi_changed(),
        WM_SETCURSOR => {
            if (lparam & 0xFFFF) as u32 != HTCLIENT {
                return DefWindowProcW(hwnd, message, wparam, lparam);
            }
            flyout.on_set_cursor();
            return 1;
        }
        _ => return DefWindowProcW(hwnd, message, wparam, lparam),
    }
    0
}
