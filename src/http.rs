//! HTTPS 로 받아 오기. Windows 의 WinHTTP 를 쓴다.

use std::ffi::c_void;
use std::io;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_COOKIES, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE,
    WINHTTP_INTERNET_SCHEME_HTTPS, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_RETRY_AFTER, WINHTTP_QUERY_STATUS_CODE,
};

use crate::win::{from_wide, last_error, wide};

/// 응답의 머리. 몸은 조각으로 따로 넘어온다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResponseHead {
    pub status: u16,
    /// 서버가 초로 알려 준, 다시 묻기까지 기다릴 시간.
    pub retry_after: Option<Duration>,
}

impl ResponseHead {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// 몸의 조각을 받는 쪽. false 를 돌려주면 받기를 그만둔다.
pub type Sink<'a> = dyn FnMut(&ResponseHead, &[u8]) -> bool + 'a;

/// GET 요청 하나. 테스트에서는 가짜로 바꿔 끼운다.
pub trait Http: Send + Sync {
    /// 서버에 닿지 못했거나 `sink` 가 그만두게 했으면 오류다. 상태 코드가 실패여도 응답을 받았으면 성공이다.
    fn get(&self, url: &str, headers: &[(&str, &str)], sink: &mut Sink<'_>) -> io::Result<ResponseHead>;
}

/// 응답의 몸을 `max` 바이트까지 모아 받는다. 그보다 크면 오류다.
pub fn get_bytes(
    http: &dyn Http,
    url: &str,
    headers: &[(&str, &str)],
    max: usize,
) -> io::Result<(ResponseHead, Vec<u8>)> {
    let mut body = Vec::new();
    let head = http.get(url, headers, &mut |_, chunk| {
        body.extend_from_slice(chunk);
        body.len() <= max
    })?;
    Ok((head, body))
}

struct Internet(*mut c_void);

impl Internet {
    fn new(handle: *mut c_void) -> io::Result<Self> {
        if handle.is_null() {
            Err(last_error())
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for Internet {
    fn drop(&mut self) {
        // SAFETY: WinHTTP 에서 받은 핸들
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

pub struct WinHttp {
    session: Option<Internet>,
    follow_redirects: bool,
    cookies: bool,
    timeout: Duration,
}

// SAFETY: WinHTTP 의 세션 핸들은 여러 스레드에서 함께 써도 된다
unsafe impl Send for WinHttp {}
unsafe impl Sync for WinHttp {}

impl WinHttp {
    /// timeout 은 요청 하나를 끝까지 받는 데 주는 시간이다.
    pub fn new(agent: &str, follow_redirects: bool, timeout: Duration) -> Self {
        // SAFETY: 0 으로 끝나는 글
        let session =
            unsafe { WinHttpOpen(wide(agent).as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0) };
        Self { session: Internet::new(session).ok(), follow_redirects, cookies: true, timeout }
    }

    /// 쿠키를 받아 두지도 보내지도 않는다.
    pub fn without_cookies(mut self) -> Self {
        self.cookies = false;
        self
    }
}

fn invalid(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text)
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(last_error())
    } else {
        Ok(())
    }
}

impl Http for WinHttp {
    fn get(&self, url: &str, headers: &[(&str, &str)], sink: &mut Sink<'_>) -> io::Result<ResponseHead> {
        let session = self.session.as_ref().ok_or_else(|| io::Error::other("WinHTTP 를 쓸 수 없습니다"))?;
        let deadline = Instant::now() + self.timeout;

        // #01. 주소를 나눈다. https 만 받는다.
        let url_wide = wide(url);
        let mut host = vec![0u16; url_wide.len()];
        let mut path = vec![0u16; url_wide.len()];
        let mut extra = vec![0u16; url_wide.len()];
        // SAFETY: 숫자와 포인터만 든 구조체라 0 으로 채워도 된다
        let mut parts: URL_COMPONENTS = unsafe { std::mem::zeroed() };
        parts.dwStructSize = std::mem::size_of::<URL_COMPONENTS>() as u32;
        parts.lpszHostName = host.as_mut_ptr();
        parts.dwHostNameLength = host.len() as u32;
        parts.lpszUrlPath = path.as_mut_ptr();
        parts.dwUrlPathLength = path.len() as u32;
        parts.lpszExtraInfo = extra.as_mut_ptr();
        parts.dwExtraInfoLength = extra.len() as u32;
        // SAFETY: 0 으로 끝나는 글과, 길이를 적어 둔 버퍼들
        check(unsafe { WinHttpCrackUrl(url_wide.as_ptr(), 0, 0, &mut parts) })?;
        if parts.nScheme != WINHTTP_INTERNET_SCHEME_HTTPS {
            return Err(invalid("https 주소만 열 수 있습니다"));
        }
        let object = wide(&format!("{}{}", from_wide(&path), from_wide(&extra)));

        // #02. 머리 줄을 만든다. 줄바꿈이 든 값은 다른 머리 줄을 끼워 넣을 수 있으므로 보내지 않는다.
        let mut lines = String::new();
        for (name, value) in headers {
            if name.chars().chain(value.chars()).any(|c| c == '\r' || c == '\n') {
                return Err(invalid("머리 줄에 쓸 수 없는 글자가 있습니다"));
            }
            lines.push_str(&format!("{name}: {value}\r\n"));
        }
        let lines_wide: Vec<u16> = lines.encode_utf16().collect();

        // SAFETY: 살아 있는 핸들, 0 으로 끝나는 글, 길이를 맞춘 버퍼만 넘긴다
        unsafe {
            // #03. 요청을 보낸다
            let connection = Internet::new(WinHttpConnect(session.0, host.as_ptr(), parts.nPort, 0))?;
            let request = Internet::new(WinHttpOpenRequest(
                connection.0,
                wide("GET").as_ptr(),
                object.as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ))?;

            let mut disabled = 0u32;
            if !self.follow_redirects {
                disabled |= WINHTTP_DISABLE_REDIRECTS;
            }
            if !self.cookies {
                disabled |= WINHTTP_DISABLE_COOKIES;
            }
            if disabled != 0 {
                check(WinHttpSetOption(
                    request.0,
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    (&disabled as *const u32).cast(),
                    4,
                ))?;
            }

            let step = self.timeout.as_millis().min(i32::MAX as u128) as i32;
            check(WinHttpSetTimeouts(request.0, step, step, step, step))?;

            let (header_pointer, header_length) =
                if lines_wide.is_empty() { (null(), 0) } else { (lines_wide.as_ptr(), lines_wide.len() as u32) };
            check(WinHttpSendRequest(request.0, header_pointer, header_length, null(), 0, 0, 0))?;
            check(WinHttpReceiveResponse(request.0, null_mut()))?;

            // #04. 응답의 머리를 읽는다
            let mut status = 0u32;
            let mut size = 4u32;
            check(WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&mut status as *mut u32).cast(),
                &mut size,
                null_mut(),
            ))?;

            let mut text = [0u16; 64];
            let mut size = (text.len() * 2) as u32;
            let retry_after = (WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_RETRY_AFTER,
                null(),
                text.as_mut_ptr().cast(),
                &mut size,
                null_mut(),
            ) != 0)
                .then(|| from_wide(&text).trim().parse::<u64>().ok())
                .flatten()
                .map(Duration::from_secs);
            let head = ResponseHead { status: status as u16, retry_after };

            // #05. 몸을 조각으로 받아 넘긴다
            let mut buffer = vec![0u8; 81920];
            loop {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "응답을 기다리다 시간이 다 됐습니다"));
                }

                let mut read = 0u32;
                check(WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut read))?;
                if read == 0 {
                    return Ok(head);
                }
                if !sink(&head, &buffer[..read as usize]) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "응답 받기를 그만뒀습니다"));
                }
            }
        }
    }
}
