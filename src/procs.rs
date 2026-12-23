//! 실행 중인 프로세스를 찾고, 기다리고, 끝내는 공통 부분.

use std::collections::{HashMap, HashSet};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{FILETIME, HWND, LPARAM};
use windows_sys::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindow, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, GWL_STYLE,
    GW_OWNER, WM_CLOSE, WS_DISABLED,
};

use crate::win::{from_wide, Handle};

// 실행 ID 를 받는 버퍼 크기. Windows 가 정한 최대 길이(130)보다 넉넉하게 잡는다.
const APP_ID_CAPACITY: usize = 512;
const PATH_CAPACITY: usize = 4096;

/// 프로세스 목록의 한 줄.
#[derive(Debug, Clone)]
pub struct Entry {
    pub pid: u32,
    pub parent: u32,
    /// 폴더 없이 실행 파일 이름만.
    pub exe: String,
}

pub fn current_pid() -> u32 {
    std::process::id()
}

/// 지금 실행 중인 모든 프로세스.
pub fn snapshot() -> Vec<Entry> {
    let mut found = Vec::new();
    // SAFETY: 스냅숏 핸들은 Handle 이 닫고, 구조체에는 제 크기를 적어 넘긴다
    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if raw as isize == -1 {
            return found;
        }
        let Some(snapshot) = Handle::new(raw) else {
            return found;
        };

        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot.0, &mut entry) != 0;
        while more {
            found.push(Entry {
                pid: entry.th32ProcessID,
                parent: entry.th32ParentProcessID,
                exe: from_wide(&entry.szExeFile),
            });
            more = Process32NextW(snapshot.0, &mut entry) != 0;
        }
    }
    found
}

/// 프로세스마다 그 부모.
pub fn parent_ids(entries: &[Entry]) -> HashMap<u32, u32> {
    entries.iter().map(|e| (e.pid, e.parent)).collect()
}

// 조상을 거슬러 오르는 최대 단계. 프로세스 ID 재사용으로 고리가 생겨도 멈춘다.
const MAX_ANCESTORS: usize = 32;

/// `id` 의 조상 가운데 `ancestors` 에 든 것이 있는지.
pub fn has_ancestor(mut id: u32, ancestors: &HashSet<u32>, parents: &HashMap<u32, u32>) -> bool {
    for _ in 0..MAX_ANCESTORS {
        match parents.get(&id) {
            Some(&parent) if parent != 0 => {
                if ancestors.contains(&parent) {
                    return true;
                }
                id = parent;
            }
            _ => break,
        }
    }
    false
}

fn open(pid: u32, access: u32) -> Option<Handle> {
    // SAFETY: 받은 핸들은 Handle 이 닫는다
    Handle::new(unsafe { OpenProcess(access, 0, pid) })
}

/// 실행 파일의 전체 경로. 읽을 수 없는 프로세스(서비스 등)는 None.
pub fn path_of(pid: u32) -> Option<String> {
    let handle = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut buffer = vec![0u16; PATH_CAPACITY];
    let mut size = buffer.len() as u32;
    // SAFETY: 살아 있는 핸들과 크기를 맞춘 버퍼
    let ok = unsafe { QueryFullProcessImageNameW(handle.0, 0, buffer.as_mut_ptr(), &mut size) };
    (ok != 0).then(|| String::from_utf16_lossy(&buffer[..size as usize]))
}

/// 스토어 앱 프로세스의 실행 ID. 스토어 앱이 아니거나 읽을 수 없으면 None.
pub fn read_app_id(pid: u32) -> Option<String> {
    let handle = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut buffer = vec![0u16; APP_ID_CAPACITY];
    let mut length = buffer.len() as u32;
    // SAFETY: 살아 있는 핸들과 크기를 맞춘 버퍼
    let result = unsafe { GetApplicationUserModelId(handle.0, &mut length, buffer.as_mut_ptr()) };
    Some(from_wide(&buffer)).filter(|id| result == 0 && !id.is_empty())
}

fn created_at(handle: &Handle) -> Option<u64> {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: 살아 있는 핸들과 받을 자리 넷
    let ok = unsafe { GetProcessTimes(handle.0, &mut created, &mut exited, &mut kernel, &mut user) };
    (ok != 0).then_some((created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64)
}

/// 찾아낸 프로세스 하나. 핸들을 쥐고 있어 ID 가 다른 프로세스에 다시 쓰여도 엉뚱한 것을 끝내지 않는다.
pub struct Proc {
    pub pid: u32,
    pub path: String,
    handle: Option<Handle>,
}

impl Proc {
    pub fn open(pid: u32, path: String) -> Self {
        // 권한이 없어 못 여는 프로세스는 끝낼 수도 없다. 남았는지는 부른 쪽이 다시 훑어 확인한다.
        let handle = open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE);
        Self { pid, path, handle }
    }

    pub fn has_exited(&self) -> bool {
        self.handle.as_ref().is_some_and(|h| h.wait(0))
    }

    /// 끝나면 true, 시간이 다 되면 false.
    pub fn wait(&self, milliseconds: u32) -> bool {
        self.handle.as_ref().is_some_and(|h| h.wait(milliseconds))
    }

    pub fn kill(&self) {
        if let Some(handle) = &self.handle {
            // SAFETY: 살아 있는 핸들
            unsafe { TerminateProcess(handle.0, 1) };
        }
    }

    /// 이 프로세스와 그 아래에서 뜬 프로세스를 모두 끝낸다.
    pub fn kill_tree(&self) {
        // 더 띄우지 못하게 본체부터 끝낸다
        let entries = snapshot();
        let created = self.handle.as_ref().and_then(created_at);
        self.kill();

        let own = current_pid();
        let mut seen = HashSet::from([self.pid, own, 0]);
        let mut pending = vec![(self.pid, created)];
        while let Some((parent, parent_created)) = pending.pop() {
            for entry in entries.iter().filter(|e| e.parent == parent) {
                if !seen.insert(entry.pid) {
                    continue;
                }
                let Some(handle) = open(entry.pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE) else {
                    continue;
                };

                // 부모보다 먼저 만들어졌으면 부모의 ID 를 물려받은 남의 프로세스다
                let child_created = created_at(&handle);
                if matches!((parent_created, child_created), (Some(parent), Some(child)) if child < parent) {
                    continue;
                }
                // SAFETY: 방금 연 핸들
                unsafe { TerminateProcess(handle.0, 1) };
                pending.push((entry.pid, child_created));
            }
        }
    }

    /// 주 창에 닫기를 요청한다. 창이 없거나 요청을 받을 수 없으면 false.
    pub fn close_main_window(&self) -> bool {
        let Some(window) = main_window(self.pid) else {
            return false;
        };
        // SAFETY: 방금 찾은 창 핸들. 그사이 사라졌으면 실패할 뿐이다.
        unsafe {
            if GetWindowLongPtrW(window, GWL_STYLE) as u32 & WS_DISABLED != 0 {
                return false;
            }
            PostMessageW(window, WM_CLOSE, 0, 0) != 0
        }
    }
}

struct WindowSearch {
    pid: u32,
    found: HWND,
}

// 그 프로세스의, 주인 창이 없고 보이는 맨 위 창
fn main_window(pid: u32) -> Option<HWND> {
    unsafe extern "system" fn visit(window: HWND, param: LPARAM) -> i32 {
        let search = &mut *(param as *mut WindowSearch);
        let mut owner = 0u32;
        GetWindowThreadProcessId(window, &mut owner);
        if owner == search.pid && IsWindowVisible(window) != 0 && GetWindow(window, GW_OWNER).is_null() {
            search.found = window;
            return 0;
        }
        1
    }

    let mut search = WindowSearch { pid, found: null_mut() };
    // SAFETY: 콜백은 이 호출이 끝나기 전에만 불리고, 그동안 search 는 살아 있다
    unsafe { EnumWindows(Some(visit), &mut search as *mut WindowSearch as LPARAM) };
    (!search.found.is_null()).then_some(search.found)
}

/// 경로에서 폴더를 뺀 파일 이름.
pub fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// 대소문자를 가리지 않고 들어 있는지.
pub fn contains_ignore_case(text: &str, part: &str) -> bool {
    text.to_lowercase().contains(&part.to_lowercase())
}

/// 프로그램을 띄운다. 띄우지 못하면 false.
pub fn start(file: &str, arguments: &[&str]) -> bool {
    std::process::Command::new(file).args(arguments).spawn().is_ok()
}
