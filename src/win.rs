//! Windows API 를 감싼 작은 도우미들. 암호화, 폴더, 레지스트리, 핸들.

use std::ffi::{c_void, OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Cryptography::{
    BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDecrypt, BCryptDestroyHash, BCryptDestroyKey, BCryptEncrypt,
    BCryptFinishHash, BCryptGenRandom, BCryptGenerateSymmetricKey, BCryptHashData, BCryptOpenAlgorithmProvider,
    BCryptSetProperty, CryptProtectData, CryptUnprotectData, BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO,
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows_sys::Win32::System::Com::{CoCreateGuid, CoTaskMemFree};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_RoamingAppData, SHGetKnownFolderPath, ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

// 핸들이 신호를 받기를 기다릴 권한
const SYNCHRONIZE: u32 = 0x0010_0000;

// ───────────── 글자 ─────────────

/// Windows API 에 넘길, 0 으로 끝나는 UTF-16 글.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn wide_os(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

/// 0 이 나오기 전까지를 글로 바꾼다.
pub fn from_wide(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

/// 0 으로 끝나는 UTF-16 글을 가리키는 포인터에서 읽는다.
///
/// # Safety
/// `pointer` 는 0 으로 끝나는 UTF-16 글을 가리켜야 한다.
pub unsafe fn from_wide_ptr(pointer: *const u16) -> OsString {
    if pointer.is_null() {
        return OsString::new();
    }
    let mut length = 0;
    while *pointer.add(length) != 0 {
        length += 1;
    }
    OsString::from_wide(std::slice::from_raw_parts(pointer, length))
}

pub fn last_error() -> io::Error {
    io::Error::last_os_error()
}

/// 대문자 16진수.
pub fn hex_upper(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// 소문자 16진수.
pub fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 하이픈 없는 32글자 식별자. .NET 의 `Guid.NewGuid().ToString("N")` 과 같은 모양이다.
pub fn new_id() -> String {
    let mut guid = GUID { data1: 0, data2: 0, data3: 0, data4: [0; 8] };
    // SAFETY: 받을 자리를 넘긴다
    if unsafe { CoCreateGuid(&mut guid) } < 0 {
        let mut bytes = [0u8; 16];
        random(&mut bytes);
        return hex_lower(&bytes);
    }
    format!("{:08x}{:04x}{:04x}{}", guid.data1, guid.data2, guid.data3, hex_lower(&guid.data4))
}

/// `new_id` 가 만든 모양인지.
pub fn is_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn random(buffer: &mut [u8]) {
    // SAFETY: 버퍼와 그 길이를 넘긴다
    unsafe {
        BCryptGenRandom(null_mut(), buffer.as_mut_ptr(), buffer.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG);
    }
}

// ───────────── base64 ─────────────

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64_encode(bytes: &[u8], table: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n =
            (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        out.push(table[(n >> 18) as usize & 63] as char);
        out.push(table[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(table[(n >> 6) as usize & 63] as char);
        } else if pad {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(table[n as usize & 63] as char);
        } else if pad {
            out.push('=');
        }
    }
    out
}

fn b64_decode(text: &str, table: &[u8; 64]) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=').as_bytes();
    if text.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    for chunk in text.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= (table.iter().position(|&t| t == c)? as u32) << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    Some(out)
}

pub fn base64_encode(bytes: &[u8]) -> String {
    b64_encode(bytes, B64, true)
}

pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    b64_decode(text.trim(), B64)
}

pub fn base64url_encode(bytes: &[u8]) -> String {
    b64_encode(bytes, B64_URL, false)
}

pub fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    b64_decode(text, B64_URL)
}

// ───────────── SHA-256 ─────────────

const NT_SUCCESS_MIN: i32 = 0;

struct Algorithm(*mut c_void);

impl Algorithm {
    fn open(name: &str) -> io::Result<Self> {
        let mut handle = null_mut();
        // SAFETY: 받을 자리와 0 으로 끝나는 이름을 넘긴다
        let status = unsafe { BCryptOpenAlgorithmProvider(&mut handle, wide(name).as_ptr(), null(), 0) };
        nt(status)?;
        Ok(Self(handle))
    }
}

impl Drop for Algorithm {
    fn drop(&mut self) {
        // SAFETY: open 에서 받은 핸들
        unsafe { BCryptCloseAlgorithmProvider(self.0, 0) };
    }
}

fn nt(status: i32) -> io::Result<()> {
    if status >= NT_SUCCESS_MIN {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidData, format!("암호화 실패 (0x{status:08X})")))
    }
}

/// 조금씩 넣어 가며 계산하는 SHA-256.
pub struct Sha256 {
    _algorithm: Algorithm,
    hash: *mut c_void,
}

impl Sha256 {
    pub fn new() -> Self {
        let algorithm = Algorithm::open("SHA256").expect("SHA-256 을 쓸 수 없습니다");
        let mut hash = null_mut();
        // SAFETY: 받을 자리를 넘긴다. 해시 객체의 메모리는 Windows 가 잡는다.
        let status = unsafe { BCryptCreateHash(algorithm.0, &mut hash, null_mut(), 0, null(), 0, 0) };
        nt(status).expect("SHA-256 을 시작할 수 없습니다");
        Self { _algorithm: algorithm, hash }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        // 한 번에 넘길 수 있는 길이는 u32 까지다
        for chunk in bytes.chunks(1 << 30) {
            // SAFETY: 살아 있는 해시 핸들과 버퍼
            unsafe { BCryptHashData(self.hash, chunk.as_ptr(), chunk.len() as u32, 0) };
        }
    }

    pub fn finish(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        // SAFETY: 살아 있는 해시 핸들과 32바이트 버퍼
        unsafe { BCryptFinishHash(self.hash, out.as_mut_ptr(), out.len() as u32, 0) };
        out
    }
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        // SAFETY: new 에서 받은 핸들
        unsafe { BCryptDestroyHash(self.hash) };
    }
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(bytes);
    hash.finish()
}

// ───────────── AES-256-GCM ─────────────

struct GcmKey {
    _algorithm: Algorithm,
    key: *mut c_void,
}

impl GcmKey {
    fn new(key: &[u8]) -> io::Result<Self> {
        let algorithm = Algorithm::open("AES")?;
        let mode = wide("ChainingModeGCM");
        let mut handle = null_mut();
        // SAFETY: 살아 있는 핸들, 0 으로 끝나는 글, 길이를 맞춘 버퍼
        unsafe {
            nt(BCryptSetProperty(
                algorithm.0,
                wide("ChainingMode").as_ptr(),
                mode.as_ptr().cast(),
                (mode.len() * 2) as u32,
                0,
            ))?;
            nt(BCryptGenerateSymmetricKey(algorithm.0, &mut handle, null_mut(), 0, key.as_ptr(), key.len() as u32, 0))?;
        }
        Ok(Self { _algorithm: algorithm, key: handle })
    }

    fn info(nonce: &[u8], tag: &mut [u8]) -> BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
        // SAFETY: 숫자와 포인터만 든 구조체라 0 으로 채워도 된다
        let mut info: BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32;
        info.dwInfoVersion = 1;
        info.pbNonce = nonce.as_ptr().cast_mut();
        info.cbNonce = nonce.len() as u32;
        info.pbTag = tag.as_mut_ptr();
        info.cbTag = tag.len() as u32;
        info
    }
}

impl Drop for GcmKey {
    fn drop(&mut self) {
        // SAFETY: new 에서 받은 핸들
        unsafe { BCryptDestroyKey(self.key) };
    }
}

/// 꼬리표가 맞지 않으면(값이 바뀌었으면) 오류.
pub fn aes_gcm_decrypt(key: &[u8], nonce: &[u8], cipher: &[u8], tag: &[u8]) -> io::Result<Vec<u8>> {
    let key = GcmKey::new(key)?;
    let mut tag = tag.to_vec();
    let info = GcmKey::info(nonce, &mut tag);
    let mut plain = vec![0u8; cipher.len()];
    let mut written = 0u32;
    // SAFETY: 길이를 맞춘 버퍼들과 살아 있는 열쇠
    let status = unsafe {
        BCryptDecrypt(
            key.key,
            cipher.as_ptr(),
            cipher.len() as u32,
            (&info as *const BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO).cast(),
            null_mut(),
            0,
            plain.as_mut_ptr(),
            plain.len() as u32,
            &mut written,
            0,
        )
    };
    nt(status)?;
    plain.truncate(written as usize);
    Ok(plain)
}

/// 암호문과 16바이트 꼬리표를 돌려준다.
pub fn aes_gcm_encrypt(key: &[u8], nonce: &[u8], plain: &[u8]) -> io::Result<(Vec<u8>, [u8; 16])> {
    let key = GcmKey::new(key)?;
    let mut tag = [0u8; 16];
    let info = GcmKey::info(nonce, &mut tag);
    let mut cipher = vec![0u8; plain.len()];
    let mut written = 0u32;
    // SAFETY: 길이를 맞춘 버퍼들과 살아 있는 열쇠
    let status = unsafe {
        BCryptEncrypt(
            key.key,
            plain.as_ptr(),
            plain.len() as u32,
            (&info as *const BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO).cast(),
            null_mut(),
            0,
            cipher.as_mut_ptr(),
            cipher.len() as u32,
            &mut written,
            0,
        )
    };
    nt(status)?;
    Ok((cipher, tag))
}

// ───────────── DPAPI ─────────────

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr().cast_mut() }
}

fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    // SAFETY: Windows 가 LocalAlloc 으로 잡아 돌려준 버퍼다. 베낀 뒤 돌려준다.
    unsafe {
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        bytes
    }
}

/// Windows 사용자 계정으로만 풀리게 잠근다.
pub fn protect(plain: &[u8], entropy: Option<&[u8]>) -> io::Result<Vec<u8>> {
    let input = blob(plain);
    let salt = entropy.map(blob);
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    // SAFETY: 살아 있는 버퍼를 가리키는 구조체들과 받을 자리
    let ok = unsafe {
        CryptProtectData(
            &input,
            null(),
            salt.as_ref().map_or(null(), |s| s as *const _),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    Ok(take(out))
}

/// 다른 사용자나 다른 PC 에서 잠근 값이면 오류.
pub fn unprotect(locked: &[u8], entropy: Option<&[u8]>) -> io::Result<Vec<u8>> {
    let input = blob(locked);
    let salt = entropy.map(blob);
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    // SAFETY: 살아 있는 버퍼를 가리키는 구조체들과 받을 자리
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            null_mut(),
            salt.as_ref().map_or(null(), |s| s as *const _),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("잠긴 값을 풀지 못했습니다: {}", last_error())));
    }
    Ok(take(out))
}

// ───────────── 폴더 ─────────────

fn known_folder(id: &GUID) -> PathBuf {
    let mut pointer = null_mut();
    // SAFETY: 받을 자리를 넘기고, 받은 글은 베낀 뒤 돌려준다
    unsafe {
        let result = SHGetKnownFolderPath(id, 0, null_mut(), &mut pointer);
        let path = if result >= 0 { PathBuf::from(from_wide_ptr(pointer)) } else { PathBuf::new() };
        CoTaskMemFree(pointer.cast());
        path
    }
}

/// 사용자 폴더(`C:\Users\이름`).
pub fn profile_dir() -> PathBuf {
    known_folder(&FOLDERID_Profile)
}

pub fn local_app_data() -> PathBuf {
    known_folder(&FOLDERID_LocalAppData)
}

pub fn roaming_app_data() -> PathBuf {
    known_folder(&FOLDERID_RoamingAppData)
}

/// 비어 있지 않은 환경 변수.
pub fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

// ───────────── 레지스트리 (현재 사용자) ─────────────

pub fn reg_read_string(subkey: &str, name: &str) -> Option<String> {
    let mut size = 0u32;
    let (subkey, name) = (wide(subkey), wide(name));
    // SAFETY: 0 으로 끝나는 글들과 크기를 맞춘 버퍼
    unsafe {
        if RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut size,
        ) != ERROR_SUCCESS
        {
            return None;
        }
        let mut buffer = vec![0u16; size as usize / 2 + 1];
        let mut size = (buffer.len() * 2) as u32;
        if RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        ) != ERROR_SUCCESS
        {
            return None;
        }
        Some(from_wide(&buffer))
    }
}

pub fn reg_read_u32(subkey: &str, name: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut size = 4u32;
    // SAFETY: 0 으로 끝나는 글들과 4바이트 자리
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(subkey).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        )
    };
    (result == ERROR_SUCCESS).then_some(value)
}

fn reg_open_for_write(subkey: &str) -> io::Result<HKEY> {
    let mut key: HKEY = null_mut();
    // SAFETY: 0 으로 끝나는 글과 받을 자리
    let result = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide(subkey).as_ptr(),
            0,
            null(),
            0,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        )
    };
    if result == ERROR_SUCCESS {
        Ok(key)
    } else {
        Err(io::Error::from_raw_os_error(result as i32))
    }
}

pub fn reg_write_string(subkey: &str, name: &str, value: &str) -> io::Result<()> {
    let key = reg_open_for_write(subkey)?;
    let data = wide(value);
    // SAFETY: 연 키, 0 으로 끝나는 글, 바이트 길이를 맞춘 버퍼
    let result = unsafe {
        let result = RegSetValueExW(key, wide(name).as_ptr(), 0, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32);
        RegCloseKey(key);
        result
    };
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32))
    }
}

/// 값이 없어도 성공이다.
pub fn reg_delete_value(subkey: &str, name: &str) -> io::Result<()> {
    let key = reg_open_for_write(subkey)?;
    // SAFETY: 연 키와 0 으로 끝나는 글
    let result = unsafe {
        let result = RegDeleteValueW(key, wide(name).as_ptr());
        RegCloseKey(key);
        result
    };
    if result == ERROR_SUCCESS || result == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32))
    }
}

// ───────────── 핸들 ─────────────

/// 닫아야 하는 커널 핸들. 다른 스레드로 넘겨도 된다.
pub struct Handle(pub HANDLE);

// SAFETY: 커널 핸들은 어느 스레드에서 써도 된다
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Handle {
    /// 0 이면 None.
    pub fn new(handle: HANDLE) -> Option<Self> {
        (!handle.is_null()).then_some(Self(handle))
    }

    /// 신호가 오면 true, 시간이 다 되면 false.
    pub fn wait(&self, milliseconds: u32) -> bool {
        // SAFETY: 살아 있는 핸들
        unsafe { WaitForSingleObject(self.0, milliseconds) == WAIT_OBJECT_0 }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: 이 구조체가 가진 핸들
        unsafe { CloseHandle(self.0) };
    }
}

/// 이름 붙은 뮤텍스를 만든다. 둘째 값은 이 프로세스가 처음 만들었는지다.
pub fn create_mutex(name: &str) -> Option<(Handle, bool)> {
    const ERROR_ALREADY_EXISTS: u32 = 183;
    // SAFETY: 0 으로 끝나는 이름
    unsafe {
        let handle = CreateMutexW(null(), 1, wide(name).as_ptr());
        let first = GetLastError() != ERROR_ALREADY_EXISTS;
        Handle::new(handle).map(|h| (h, first))
    }
}

/// 손으로 되돌리는, 꺼진 채로 시작하는 이름 붙은 이벤트.
pub fn create_event(name: &str) -> io::Result<Handle> {
    // SAFETY: 0 으로 끝나는 이름
    Handle::new(unsafe { CreateEventW(null(), 1, 0, wide(name).as_ptr()) }).ok_or_else(last_error)
}

/// 이미 있는 이벤트를 켠다. 그런 이벤트가 없으면 false.
pub fn signal_event(name: &str) -> bool {
    // SAFETY: 0 으로 끝나는 이름
    let Some(event) = Handle::new(unsafe { OpenEventW(EVENT_MODIFY_STATE | SYNCHRONIZE, 0, wide(name).as_ptr()) })
    else {
        return false;
    };
    // SAFETY: 방금 연 핸들
    unsafe { SetEvent(event.0) != 0 }
}

// ───────────── 열기 ─────────────

/// 폴더나 주소를 Windows 에 연결된 프로그램으로 연다.
pub fn shell_open(target: &str) -> io::Result<()> {
    // SAFETY: 0 으로 끝나는 글들
    let result = unsafe {
        ShellExecuteW(null_mut(), wide("open").as_ptr(), wide(target).as_ptr(), null(), null(), SW_SHOWNORMAL)
    };
    // 32 이하는 실패다
    if result as usize > 32 {
        Ok(())
    } else {
        Err(last_error())
    }
}

pub fn path_wide(path: &Path) -> Vec<u16> {
    wide_os(path.as_os_str())
}
