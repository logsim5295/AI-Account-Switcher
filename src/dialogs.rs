//! 묻고 알리는 창들. 트레이 프로그램은 주 창이 없어 창이 뒤에 깔리기 쉬우므로 모두 맨 위에 띄운다.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DialogBoxIndirectParamW, EndDialog, GetDlgItem, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW,
    MessageBoxW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW, DLGTEMPLATE, GWLP_USERDATA,
    IDCANCEL, IDOK, IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONQUESTION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO,
    WM_COMMAND, WM_INITDIALOG, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_TABSTOP,
    WS_VISIBLE,
};

use crate::gfx::message_font_family;
use crate::win::{from_wide, wide};

fn message(title: &str, text: &str, style: u32) -> i32 {
    // SAFETY: 0 으로 끝나는 글들
    unsafe { MessageBoxW(null_mut(), wide(text).as_ptr(), wide(title).as_ptr(), style | MB_TOPMOST | MB_SETFOREGROUND) }
}

/// 예 · 아니요로 묻는다.
pub fn confirm(title: &str, text: &str) -> bool {
    message(title, text, MB_YESNO | MB_ICONQUESTION) == IDYES
}

/// 예 · 아니요로 묻되, 그냥 Enter 를 누르면 아니요가 되게 한다.
pub fn confirm_default_no(title: &str, text: &str) -> bool {
    message(title, text, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) == IDYES
}

pub fn error(title: &str, text: &str) {
    message(title, text, MB_OK | MB_ICONERROR);
}

pub fn info(title: &str, text: &str) {
    message(title, text, MB_OK);
}

// ───────────── 글 한 줄 받기 ─────────────

const DS_SETFONT: u32 = 0x40;
const DS_MODALFRAME: u32 = 0x80;
const DS_CENTER: u32 = 0x800;
const SS_NOPREFIX: u32 = 0x80;
const ES_AUTOHSCROLL: u32 = 0x80;
const BS_DEFPUSHBUTTON: u32 = 0x1;
const EM_SETSEL: u32 = 0xB1;

// 미리 정해진 컨트롤 종류
const CLASS_BUTTON: u16 = 0x80;
const CLASS_EDIT: u16 = 0x81;
const CLASS_STATIC: u16 = 0x82;

const ID_LABEL: u16 = 100;
const ID_EDIT: u16 = 101;

// 치수는 대화 상자 단위다. 글꼴 크기와 화면 배율을 Windows 가 맞춰 준다.
const MARGIN: i16 = 7;
const WIDTH: i16 = 204;
const LABEL_HEIGHT: i16 = 10;
const EDIT_HEIGHT: i16 = 14;
const BUTTON_WIDTH: i16 = 50;
const BUTTON_HEIGHT: i16 = 14;
const FONT_POINTS: u16 = 9;

struct PromptData {
    value: Vec<u16>,
    result: Option<String>,
}

struct Template(Vec<u16>);

impl Template {
    fn word(&mut self, value: u16) {
        self.0.push(value);
    }

    fn dword(&mut self, value: u32) {
        self.0.push(value as u16);
        self.0.push((value >> 16) as u16);
    }

    fn text(&mut self, text: &str) {
        self.0.extend(wide(text));
    }

    fn item(&mut self, class: u16, id: u16, style: u32, ex_style: u32, rect: (i16, i16, i16, i16), text: &str) {
        // 항목은 4바이트 경계에서 시작한다
        if self.0.len() % 2 == 1 {
            self.word(0);
        }
        self.dword(style | WS_CHILD | WS_VISIBLE);
        self.dword(ex_style);
        for value in [rect.0, rect.1, rect.2, rect.3] {
            self.word(value as u16);
        }
        self.word(id);
        self.word(0xFFFF);
        self.word(class);
        self.text(text);
        self.word(0);
    }
}

/// 글 한 줄을 받는다. 취소했거나 빈 글이면 None.
pub fn prompt(caption: &str, label: &str, value: &str) -> Option<String> {
    let edit_top = MARGIN + LABEL_HEIGHT + 4;
    let button_top = edit_top + EDIT_HEIGHT + 8;
    let height = button_top + BUTTON_HEIGHT + MARGIN;
    let inner = WIDTH - MARGIN * 2;

    let mut template = Template(Vec::new());
    template.dword(DS_SETFONT | DS_MODALFRAME | DS_CENTER | WS_POPUP | WS_CAPTION | WS_SYSMENU);
    template.dword(WS_EX_TOPMOST);
    template.word(4);
    for value in [0, 0, WIDTH, height] {
        template.word(value as u16);
    }
    template.word(0);
    template.word(0);
    template.text(caption);
    template.word(FONT_POINTS);
    template.text(&message_font_family());

    template.item(CLASS_STATIC, ID_LABEL, SS_NOPREFIX, 0, (MARGIN, MARGIN, inner, LABEL_HEIGHT), label);
    template.item(
        CLASS_EDIT,
        ID_EDIT,
        ES_AUTOHSCROLL | WS_TABSTOP,
        WS_EX_CLIENTEDGE,
        (MARGIN, edit_top, inner, EDIT_HEIGHT),
        "",
    );
    let cancel_left = WIDTH - MARGIN - BUTTON_WIDTH;
    let ok_left = cancel_left - 4 - BUTTON_WIDTH;
    template.item(
        CLASS_BUTTON,
        IDOK as u16,
        BS_DEFPUSHBUTTON | WS_TABSTOP,
        0,
        (ok_left, button_top, BUTTON_WIDTH, BUTTON_HEIGHT),
        "확인",
    );
    template.item(
        CLASS_BUTTON,
        IDCANCEL as u16,
        WS_TABSTOP,
        0,
        (cancel_left, button_top, BUTTON_WIDTH, BUTTON_HEIGHT),
        "취소",
    );

    let mut data = PromptData { value: wide(value), result: None };
    // SAFETY: 본보기와 data 는 창이 닫힐 때까지 살아 있다
    unsafe {
        DialogBoxIndirectParamW(
            GetModuleHandleW(null()),
            template.0.as_ptr().cast::<DLGTEMPLATE>(),
            null_mut(),
            Some(prompt_proc),
            &mut data as *mut PromptData as LPARAM,
        );
    }
    data.result.map(|text| text.trim().to_owned()).filter(|text| !text.is_empty())
}

unsafe extern "system" fn prompt_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    match message {
        WM_INITDIALOG => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, lparam);
            // SAFETY: prompt 가 넘긴, 창이 닫힐 때까지 살아 있는 값
            let data = &*(lparam as *const PromptData);
            let edit = GetDlgItem(hwnd, ID_EDIT as i32);
            SetWindowTextW(edit, data.value.as_ptr());
            SendMessageW(edit, EM_SETSEL, 0, -1);
            SetForegroundWindow(hwnd);
            1
        }
        WM_COMMAND => {
            match (wparam & 0xFFFF) as i32 {
                IDOK => {
                    let edit = GetDlgItem(hwnd, ID_EDIT as i32);
                    let mut buffer = vec![0u16; GetWindowTextLengthW(edit) as usize + 1];
                    GetWindowTextW(edit, buffer.as_mut_ptr(), buffer.len() as i32);
                    // SAFETY: WM_INITDIALOG 에서 넣어 둔 포인터
                    if let Some(data) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PromptData).as_mut() {
                        data.result = Some(from_wide(&buffer));
                    }
                    EndDialog(hwnd, 1);
                }
                IDCANCEL => {
                    EndDialog(hwnd, 0);
                }
                _ => return 0,
            }
            1
        }
        _ => 0,
    }
}
