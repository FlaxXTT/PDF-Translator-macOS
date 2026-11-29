use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, INVALID_HANDLE_VALUE, LPARAM},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
    },
    UI::{
        Controls::Dialogs::{
            CommDlgExtendedError, GetSaveFileNameW, OFN_ENABLESIZING, OFN_EXPLORER,
            OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
        },
        Shell::ShellExecuteW,
        WindowsAndMessaging::{
            EnumWindows, FlashWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
            MB_ICONERROR, MessageBoxW, PostMessageW, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL,
            SetForegroundWindow, ShowWindowAsync, WM_CLOSE,
        },
    },
};

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

pub(crate) fn show_error(text: &str) {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(text.as_ref()).as_ptr(),
            wide(crate::APP_NAME.as_ref()).as_ptr(),
            MB_ICONERROR,
        );
    }
}

/// Prompt for a destination with the suggested file name, preserving Unicode and
/// allowing the system to confirm replacements and remember the last directory.
pub(crate) fn save_path(owner: HWND, name: &OsStr) -> io::Result<Option<PathBuf>> {
    let mut buffer = wide(name);
    buffer.resize(32_768, 0);
    let extension = Path::new(name).extension().map(wide);
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFile: buffer.as_mut_ptr(),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: extension
            .as_ref()
            .map_or(std::ptr::null(), |ext| ext.as_ptr()),
        Flags: OFN_EXPLORER
            | OFN_ENABLESIZING
            | OFN_OVERWRITEPROMPT
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetSaveFileNameW(&mut dialog) } != 0 {
        let end = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());
        return Ok(Some(PathBuf::from(OsString::from_wide(&buffer[..end]))));
    }
    let error = unsafe { CommDlgExtendedError() };
    if error == 0 {
        Ok(None)
    } else {
        Err(io::Error::other(format!(
            "无法打开文件保存窗口（{error:#x}）。"
        )))
    }
}

pub(crate) fn open(path: &OsStr) -> io::Result<()> {
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            wide(OsStr::new("open")).as_ptr(),
            wide(path).as_ptr(),
            null_mut(),
            null_mut(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize > 32 {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Windows could not open this file or URL ({})",
            result as isize
        )))
    }
}

pub(crate) fn reveal(path: &Path) {
    let mut argument = OsString::from("/select,");
    argument.push(path);
    let _ = std::process::Command::new("explorer.exe")
        .arg(argument)
        .spawn();
}

pub(crate) fn process_exe(pid: u32) -> Option<PathBuf> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) };
    unsafe { CloseHandle(process) };
    (ok != 0).then(|| PathBuf::from(OsString::from_wide(&path[..len as usize])))
}

pub(crate) fn processes_named(name: &str) -> io::Result<Vec<u32>> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut row: PROCESSENTRY32W = std::mem::zeroed();
        row.dwSize = std::mem::size_of_val(&row) as u32;
        let mut result = Vec::new();
        let mut next = Process32FirstW(snapshot, &mut row);
        while next != 0 {
            let len = row
                .szExeFile
                .iter()
                .position(|&ch| ch == 0)
                .unwrap_or(row.szExeFile.len());
            if String::from_utf16_lossy(&row.szExeFile[..len]).eq_ignore_ascii_case(name) {
                result.push(row.th32ProcessID);
            }
            next = Process32NextW(snapshot, &mut row);
        }
        CloseHandle(snapshot);
        Ok(result)
    }
}

fn visible_windows(pid: u32) -> Vec<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, state: LPARAM) -> i32 {
        let (pid, windows) = unsafe { &mut *(state as *mut (u32, Vec<HWND>)) };
        let mut owner = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut owner);
            if owner == *pid && IsWindowVisible(hwnd) != 0 {
                windows.push(hwnd);
            }
        }
        1
    }
    let mut state: (u32, Vec<HWND>) = (pid, Vec::new());
    unsafe { EnumWindows(Some(collect), (&mut state as *mut _) as LPARAM) };
    state.1
}

pub(crate) fn close_windows(pid: u32) {
    for hwnd in visible_windows(pid) {
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    }
}

pub(crate) fn activate(pid: u32) -> bool {
    let Some(hwnd) = visible_windows(pid).into_iter().next() else {
        return false;
    };
    unsafe {
        ShowWindowAsync(
            hwnd,
            if IsIconic(hwnd) != 0 {
                SW_RESTORE
            } else {
                SW_SHOW
            },
        );
        if SetForegroundWindow(hwnd) == 0 {
            FlashWindow(hwnd, 1);
        }
    }
    true
}
