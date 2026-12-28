//! Windows shell integration. These functions run on the window thread.
use crate::view::Memory;
use anyhow::{Result, ensure};
use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::{Path, PathBuf}, time::Duration};
use windows::{
    Win32::{
        Foundation::*,
        System::{
            Com::*, ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
            Threading::{CreateMutexW, GetCurrentProcess},
        },
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::{HRESULT, HSTRING, PCWSTR, w},
};

pub const CLASS: PCWSTR = w!("CodeSearch.Panel.Window.v1");
const TITLE: &str = concat!("CodeSearch 控制面板 v", env!("CARGO_PKG_VERSION"));
pub const TRAY: u32 = WM_APP + 1;
pub const RESTORE: u32 = WM_APP + 2;

pub fn title() -> HSTRING {
    HSTRING::from(TITLE)
}

pub struct Instance(HANDLE);

impl Instance {
    pub fn acquire() -> Result<Option<Self>> {
        // SAFETY: use the kernel object's lifetime only. The named mutex
        // is never acquired and this process owns exactly one handle to it.
        unsafe {
            let guard = Self(CreateMutexW(None, false, w!("Local\\CodeSearch.Panel.v1"))?);
            if GetLastError() != ERROR_ALREADY_EXISTS {
                return Ok(Some(guard));
            }
            for _ in 0..40 {
                if let Ok(hwnd) = FindWindowW(CLASS, None) {
                    let mut pid = 0;
                    GetWindowThreadProcessId(hwnd, Some(&mut pid));
                    let _ = AllowSetForegroundWindow(pid);
                    PostMessageW(Some(hwnd), RESTORE, WPARAM(0), LPARAM(0))?;
                    return Ok(None);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            anyhow::bail!("另一个 CodeSearch 面板正在启动，请稍后重试。")
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the handle comes from the successful CreateMutexW above.
        unsafe { let _ = CloseHandle(self.0); }
    }
}

pub fn memory() -> Option<Memory> {
    let len = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX { cb: len, ..Default::default() };
    // SAFETY: PROCESS_MEMORY_COUNTERS_EX starts with PROCESS_MEMORY_COUNTERS.
    // The API uses the supplied byte count to select the extended format.
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), len).ok()?; }
    Some(Memory { working: counters.WorkingSetSize, private: counters.PrivateUsage })
}

pub fn notify(hwnd: HWND, icon: HICON, add: bool) -> bool {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_SHOWTIP,
        uCallbackMessage: TRAY,
        hIcon: icon,
        ..Default::default()
    };
    let mut tip = [0u16; 128];
    let tooltip = TITLE.encode_utf16().chain(" · 单击打开，右键查看菜单".encode_utf16());
    let max_len = tip.len() - 1; // Reserve the terminating NUL.
    for (dst, src) in tip.iter_mut().zip(tooltip.take(max_len)) {
        *dst = src;
    }
    data.szTip = tip;
    // SAFETY: Explorer copies the fully initialized structure synchronously.
    // Both window and LR_SHARED icon live until the icon is removed.
    unsafe {
        if !add { return Shell_NotifyIconW(NIM_DELETE, &data).as_bool(); }
        if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() && !Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() {
            return false;
        }
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
    }
    true
}

pub fn error(hwnd: Option<HWND>, error: &anyhow::Error) {
    let message = HSTRING::from(format!("{error:#}"));
    // SAFETY: all strings live throughout the modal dialog.
    unsafe { MessageBoxW(hwnd, &message, &title(), MB_OK | MB_ICONWARNING); }
}

pub fn confirm(hwnd: HWND, text: &str) -> bool {
    let message = HSTRING::from(text);
    // SAFETY: the message and title are both null-terminated and borrowed.
    unsafe { MessageBoxW(Some(hwnd), &message, &title(), MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION) == IDYES }
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: only created after a successful initialization on this thread.
        unsafe { CoUninitialize(); }
    }
}

pub fn choose_folders(hwnd: HWND, engine: bool) -> Result<Vec<PathBuf>> {
    // SAFETY: the COM dialog and all returned items stay on the STA and
    // are released before it is uninitialized. Each display name is freed once.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
        let _apartment = Apartment;
        let picker: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        picker.SetOptions(picker.GetOptions()? | FOS_ALLOWMULTISELECT | FOS_PICKFOLDERS
            | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR | FOS_DONTADDTORECENT)?;
        picker.SetTitle(if engine { w!("选择引擎源码目录（可多选）") } else { w!("选择项目源码目录（可多选）") })?;
        picker.SetOkButtonLabel(w!("创建索引"))?;
        if let Err(err) = picker.Show(Some(hwnd)) {
            if err.code() == HRESULT::from_win32(ERROR_CANCELLED.0) { return Ok(Vec::new()); }
            return Err(err.into());
        }
        let items = picker.GetResults()?;
        let mut dirs = Vec::new();
        for i in 0..items.GetCount()? {
            let item = items.GetItemAt(i)?;
            let path = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            dirs.push(PathBuf::from(OsString::from_wide(path.as_wide())));
            CoTaskMemFree(Some(path.0.cast()));
        }
        Ok(dirs)
    }
}

pub fn dropped(files: HDROP) -> Vec<PathBuf> {
    // SAFETY: called exactly once for each WM_DROPFILES. Query the actual
    // lengths rather than using MAX_PATH to avoid truncating long paths.
    unsafe {
        let mut result = Vec::new();
        for i in 0..DragQueryFileW(files, u32::MAX, None) {
            let len = DragQueryFileW(files, i, None);
            let mut buf = vec![0; len as usize + 1];
            let written = DragQueryFileW(files, i, Some(&mut buf));
            if written != 0 {
                result.push(PathBuf::from(OsString::from_wide(&buf[..written as usize])));
            }
        }
        DragFinish(files);
        result
    }
}

pub fn explore(hwnd: HWND, path: &Path) -> Result<()> {
    ensure!(path.is_dir(), "无法打开目录。\n{}", path.display());
    let name = HSTRING::from(path);
    // SAFETY: path is a directory, passed directly as a wide string to the
    // shell's folder verb. It is never parsed as a command line.
    let result = unsafe { ShellExecuteW(Some(hwnd), w!("explore"), &name, None, None, SW_SHOWNORMAL) };
    ensure!((result.0 as isize) > 32, "无法打开目录。\n{}", path.display());
    Ok(())
}

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: TrackPopupMenu has returned and the menu is not attached.
        unsafe { let _ = DestroyMenu(self.0); }
    }
}

/// Empty strings are separators. Zero means that the menu was dismissed.
pub fn popup(hwnd: HWND, anchor: Option<POINT>, entries: &[(usize, &str)]) -> Result<i32> {
    // SAFETY: menu and wide strings remain valid until the native menu API
    // has copied them. Return the command to the caller instead of re-entering it.
    unsafe {
        let menu = Menu(CreatePopupMenu()?);
        for &(id, label) in entries {
            let flags = if label.is_empty() { MF_SEPARATOR } else { MF_STRING };
            AppendMenuW(menu.0, flags, id, &HSTRING::from(label))?;
        }
        let mut point = anchor.unwrap_or_default();
        if anchor.is_none() { GetCursorPos(&mut point)?; }
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu.0, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_RIGHTALIGN,
            point.x, point.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        Ok(cmd.0)
    }
}
