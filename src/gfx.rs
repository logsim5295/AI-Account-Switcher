//! 그리기 도우미. 도형은 GDI+ 로, 글자는 GDI 로 그린다.

use std::ffi::c_void;
use std::io;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW, GetTextFaceW,
    SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, HBITMAP, HDC, HFONT, HGDIOBJ, SRCCOPY,
    TRANSPARENT,
};
use windows_sys::Win32::Graphics::GdiPlus::{
    FillModeAlternate, FlushIntentionSync, GdipAddPathArcI, GdipAddPathRectangleI, GdipClosePathFigure,
    GdipCreateBitmapFromScan0, GdipCreateFromHDC, GdipCreatePath, GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush,
    GdipDeleteGraphics, GdipDeletePath, GdipDeletePen, GdipDisposeImage, GdipDrawPath, GdipFillEllipseI, GdipFillPath,
    GdipFillRectangleI, GdipFlush, GdipGraphicsClear, GdipSaveImageToFile, GdipSetPenDashArray, GdipSetSmoothingMode,
    GdiplusStartup, GdiplusStartupInput, GpBitmap, GpBrush, GpGraphics, GpPath, SmoothingModeAntiAlias, UnitPixel,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS};

use crate::win::{from_wide, path_wide, wide};

const PIXEL_FORMAT_32BPP_RGB: i32 = 0x0002_2009;

const FONT_NORMAL: i32 = 400;
const FONT_BOLD: i32 = 700;
const DEFAULT_CHARSET: u32 = 1;
const CLEARTYPE_QUALITY: u32 = 5;

// ───────────── 색 · 네모 ─────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const WHITE: Self = Self::rgb(0xFF_FFFF);
    pub const BLACK: Self = Self::rgb(0x00_0000);

    /// 0xRRGGBB.
    pub const fn rgb(value: u32) -> Self {
        Self { r: (value >> 16) as u8, g: (value >> 8) as u8, b: value as u8, a: 0xFF }
    }

    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    /// GDI+ 가 받는 0xAARRGGBB.
    pub const fn argb(self) -> u32 {
        (self.a as u32) << 24 | self.to_rgb()
    }

    pub const fn to_rgb(self) -> u32 {
        (self.r as u32) << 16 | (self.g as u32) << 8 | self.b as u32
    }

    /// GDI 가 받는 0x00BBGGRR.
    pub const fn colorref(self) -> u32 {
        (self.b as u32) << 16 | (self.g as u32) << 8 | self.r as u32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn right(&self) -> i32 {
        self.x + self.w
    }

    pub const fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub const fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub const fn at_y(self, y: i32) -> Self {
        Self { y, ..self }
    }

    pub const fn moved_y(self, by: i32) -> Self {
        Self { y: self.y + by, ..self }
    }

    fn to_win(self) -> RECT {
        RECT { left: self.x, top: self.y, right: self.right(), bottom: self.bottom() }
    }
}

// ───────────── GDI+ ─────────────

fn gdiplus() {
    static STARTED: OnceLock<usize> = OnceLock::new();
    STARTED.get_or_init(|| {
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 0,
        };
        let mut token = 0usize;
        // SAFETY: 채운 구조체와 받을 자리. 프로그램이 끝날 때까지 켜 둔다.
        unsafe { GdiplusStartup(&mut token, &input, null_mut()) };
        token
    });
}

struct Brush(*mut GpBrush);

impl Brush {
    fn new(color: Color) -> Self {
        let mut brush = null_mut();
        // SAFETY: 받을 자리
        unsafe { GdipCreateSolidFill(color.argb(), &mut brush) };
        Self(brush.cast())
    }
}

impl Drop for Brush {
    fn drop(&mut self) {
        // SAFETY: new 에서 받은 것
        unsafe { GdipDeleteBrush(self.0) };
    }
}

struct RoundPath(*mut GpPath);

impl RoundPath {
    fn new(rect: Rect, radius: i32) -> Self {
        let mut path = null_mut();
        let d = (radius * 2).min(rect.w.min(rect.h));
        // SAFETY: 받을 자리와 방금 만든 경로
        unsafe {
            GdipCreatePath(FillModeAlternate, &mut path);
            if d <= 0 {
                GdipAddPathRectangleI(path, rect.x, rect.y, rect.w, rect.h);
            } else {
                GdipAddPathArcI(path, rect.x, rect.y, d, d, 180.0, 90.0);
                GdipAddPathArcI(path, rect.right() - d, rect.y, d, d, 270.0, 90.0);
                GdipAddPathArcI(path, rect.right() - d, rect.bottom() - d, d, d, 0.0, 90.0);
                GdipAddPathArcI(path, rect.x, rect.bottom() - d, d, d, 90.0, 90.0);
                GdipClosePathFigure(path);
            }
        }
        Self(path)
    }
}

impl Drop for RoundPath {
    fn drop(&mut self) {
        // SAFETY: new 에서 받은 것
        unsafe { GdipDeletePath(self.0) };
    }
}

unsafe fn fill_round(graphics: *mut GpGraphics, rect: Rect, radius: i32, color: Color) {
    let path = RoundPath::new(rect, radius);
    let brush = Brush::new(color);
    GdipFillPath(graphics, brush.0, path.0);
}

// ───────────── 글꼴 ─────────────

pub struct Font(HFONT);

impl Font {
    /// pixels 는 글자 높이다.
    pub fn new(face: &str, pixels: f32, bold: bool) -> Self {
        let height = -(pixels.round() as i32).max(1);
        let weight = if bold { FONT_BOLD } else { FONT_NORMAL };
        // SAFETY: 0 으로 끝나는 이름
        let font = unsafe {
            CreateFontW(
                height,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                0,
                0,
                CLEARTYPE_QUALITY,
                0,
                wide(face).as_ptr(),
            )
        };
        Self(font)
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        // SAFETY: new 에서 받은 것
        unsafe { DeleteObject(self.0) };
    }
}

// 글자 너비를 잴 때 쓰는, 화면에 맞춘 DC. 스레드마다 하나를 끝까지 둔다.
fn scratch_dc() -> HDC {
    thread_local! {
        // SAFETY: 화면에 맞춘 메모리 DC 를 만든다
        static DC: HDC = unsafe { CreateCompatibleDC(null_mut()) };
    }
    DC.with(|dc| *dc)
}

const PLAIN: u32 = DT_SINGLELINE | DT_NOPREFIX;

/// 한 줄로 적었을 때의 너비.
pub fn measure(text: &str, font: &Font) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let dc = scratch_dc();
    let text: Vec<u16> = text.encode_utf16().collect();
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: 살아 있는 DC 와 글꼴, 길이를 맞춘 글
    unsafe {
        let old = SelectObject(dc, font.0);
        DrawTextW(dc, text.as_ptr(), text.len() as i32, &mut rect, PLAIN | DT_CALCRECT);
        SelectObject(dc, old);
    }
    rect.right - rect.left
}

/// 그 이름의 글꼴이 깔려 있는지.
pub fn has_font(name: &str) -> bool {
    let font = Font::new(name, 16.0, false);
    let dc = scratch_dc();
    let mut face = [0u16; 64];
    // SAFETY: 살아 있는 DC 와 글꼴, 길이를 맞춘 버퍼
    unsafe {
        let old = SelectObject(dc, font.0);
        GetTextFaceW(dc, face.len() as i32, face.as_mut_ptr());
        SelectObject(dc, old);
    }
    from_wide(&face).eq_ignore_ascii_case(name)
}

/// Windows 가 메시지 창에 쓰는 글꼴의 이름.
pub fn message_font_family() -> String {
    // SAFETY: 숫자와 글자 배열만 든 구조체라 0 으로 채워도 된다. 크기를 적어 넘긴다.
    unsafe {
        let mut metrics: NONCLIENTMETRICSW = std::mem::zeroed();
        metrics.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
        let ok = SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            metrics.cbSize,
            (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
            0,
        );
        let name = from_wide(&metrics.lfMessageFont.lfFaceName);
        if ok != 0 && !name.is_empty() {
            name
        } else {
            "Segoe UI".to_owned()
        }
    }
}

// ───────────── 그림판 ─────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
    Center,
}

/// 메모리에 둔 그림판. 다 그린 뒤 창에 옮기거나 그림으로 꺼낸다.
pub struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    width: i32,
    height: i32,
    graphics: *mut GpGraphics,
}

impl Canvas {
    pub fn new(width: i32, height: i32) -> Self {
        gdiplus();
        let (width, height) = (width.max(1), height.max(1));
        // SAFETY: 숫자만 든 구조체라 0 으로 채워도 된다
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        // 음수면 첫 줄이 맨 위다
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;

        let mut bits: *mut c_void = null_mut();
        // SAFETY: 채운 구조체와 받을 자리. 만든 것들은 drop 에서 지운다.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT as i32);

            let mut graphics = null_mut();
            GdipCreateFromHDC(dc, &mut graphics);
            GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            Self { dc, bitmap, old, bits: bits.cast(), width, height, graphics }
        }
    }

    pub fn width(&self) -> i32 {
        self.width
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    pub fn clear(&mut self, color: Color) {
        // SAFETY: 살아 있는 그래픽스
        unsafe { GdipGraphicsClear(self.graphics, color.argb()) };
    }

    pub fn fill_rect(&mut self, rect: Rect, color: Color) {
        let brush = Brush::new(color);
        // SAFETY: 살아 있는 그래픽스와 붓
        unsafe { GdipFillRectangleI(self.graphics, brush.0, rect.x, rect.y, rect.w, rect.h) };
    }

    pub fn fill_round(&mut self, rect: Rect, radius: i32, color: Color) {
        // SAFETY: 살아 있는 그래픽스
        unsafe { fill_round(self.graphics, rect, radius, color) };
    }

    pub fn fill_ellipse(&mut self, rect: Rect, color: Color) {
        let brush = Brush::new(color);
        // SAFETY: 살아 있는 그래픽스와 붓
        unsafe { GdipFillEllipseI(self.graphics, brush.0, rect.x, rect.y, rect.w, rect.h) };
    }

    /// 선이 칸 밖으로 나가지 않게 굵기만큼 안쪽에 그린다.
    pub fn stroke(&mut self, rect: Rect, radius: i32, color: Color, width: i32, dashed: bool) {
        let width = width.max(1);
        let inside = Rect::new(rect.x + width / 2, rect.y + width / 2, rect.w - width, rect.h - width);
        let path = RoundPath::new(inside, radius);
        // SAFETY: 살아 있는 그래픽스와 방금 만든 펜 · 경로
        unsafe {
            let mut pen = null_mut();
            GdipCreatePen1(color.argb(), width as f32, UnitPixel, &mut pen);
            if dashed {
                let pattern = [4.0f32, 3.0];
                GdipSetPenDashArray(pen, pattern.as_ptr(), pattern.len() as i32);
            }
            GdipDrawPath(self.graphics, pen, path.0);
            GdipDeletePen(pen);
        }
    }

    /// 한 줄 글. 칸의 세로 가운데에 놓고, 넘치면 끝을 … 로 줄인다.
    pub fn text(&mut self, text: &str, font: &Font, rect: Rect, color: Color, align: Align) {
        if text.is_empty() || rect.w <= 0 {
            return;
        }
        let format = PLAIN
            | DT_VCENTER
            | match align {
                Align::Left => DT_LEFT | DT_END_ELLIPSIS,
                Align::Right => DT_RIGHT | DT_END_ELLIPSIS,
                Align::Center => DT_CENTER,
            };
        let text: Vec<u16> = text.encode_utf16().collect();
        let mut rect = rect.to_win();
        // SAFETY: 살아 있는 DC · 그래픽스 · 글꼴, 길이를 맞춘 글
        unsafe {
            // 도형을 다 옮긴 뒤에 글자를 얹는다
            GdipFlush(self.graphics, FlushIntentionSync);
            let old = SelectObject(self.dc, font.0);
            SetTextColor(self.dc, color.colorref());
            DrawTextW(self.dc, text.as_ptr(), text.len() as i32, &mut rect, format);
            SelectObject(self.dc, old);
        }
    }

    /// 창의 DC 에 그대로 옮긴다.
    pub(crate) fn blit_to(&self, target: HDC) {
        // SAFETY: 살아 있는 DC 들
        unsafe {
            GdipFlush(self.graphics, FlushIntentionSync);
            BitBlt(target, 0, 0, self.width, self.height, self.dc, 0, 0, SRCCOPY);
        }
    }

    pub fn to_bitmap(&self) -> Bitmap {
        // SAFETY: bits 는 width * height 개의 점을 가리킨다
        let pixels = unsafe {
            GdipFlush(self.graphics, FlushIntentionSync);
            std::slice::from_raw_parts(self.bits, (self.width * self.height) as usize).to_vec()
        };
        Bitmap { width: self.width, height: self.height, pixels }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: new 에서 만든 것들
        unsafe {
            GdipDeleteGraphics(self.graphics);
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

/// 다 그린 그림.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitmap {
    pub width: i32,
    pub height: i32,
    pixels: Vec<u32>,
}

impl Bitmap {
    /// 그 자리의 색(0xRRGGBB).
    pub fn pixel(&self, x: i32, y: i32) -> u32 {
        self.pixels[(y * self.width + x) as usize] & 0xFF_FFFF
    }

    pub fn save_png(&self, path: &Path) -> io::Result<()> {
        const PNG_ENCODER: GUID = GUID {
            data1: 0x557C_F406,
            data2: 0x1A04,
            data3: 0x11D3,
            data4: [0x9A, 0x73, 0x00, 0x00, 0xF8, 0x1E, 0xF3, 0x2E],
        };
        gdiplus();
        let mut image: *mut GpBitmap = null_mut();
        // SAFETY: pixels 는 width * height 개의 32비트 점이고, 저장이 끝날 때까지 살아 있다
        let status = unsafe {
            GdipCreateBitmapFromScan0(
                self.width,
                self.height,
                self.width * 4,
                PIXEL_FORMAT_32BPP_RGB,
                self.pixels.as_ptr().cast(),
                &mut image,
            );
            let status = GdipSaveImageToFile(image.cast(), path_wide(path).as_ptr(), &PNG_ENCODER, null());
            GdipDisposeImage(image.cast());
            status
        };
        if status == 0 {
            Ok(())
        } else {
            Err(io::Error::other(format!("그림을 저장하지 못했습니다 ({status})")))
        }
    }
}
