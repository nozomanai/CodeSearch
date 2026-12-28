mod actions;
mod buttons;
mod edits;
mod rich_text;
#[cfg(test)]
mod tests;

use crate::{
    canvas::Surface,
    model::Change,
    probe::{Call, Field},
    shell,
    view::{Action, Page, SettingsDraft, Target, View},
};
use anyhow::{Result, ensure};
use buttons::Buttons;
use codesearch::IndexStatus;
use std::{cell::RefCell, sync::OnceLock};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_SELECTED, WM_MOUSELEAVE},
            HiDpi::*,
            Input::KeyboardAndMouse::*,
            Shell::{DragAcceptFiles, HDROP, NIN_SELECT},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, PCWSTR, w},
};

const TIMER: usize = 1;
const STYLE: WINDOW_STYLE = WS_OVERLAPPEDWINDOW;
const MIN_WIDTH: i32 = 760;
const MIN_HEIGHT: i32 = 540;
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

struct Panel {
    hwnd: HWND,
    icon: HICON,
    view: View,
    buttons: Buttons,
    frame: Option<Surface>,
    dirty: bool,
    interval: u32,
    deferred_error: Option<anyhow::Error>,
}

// All window state belongs to the STA thread. Native dialogs may pump
// messages recursively, so never lend out state across modal operations.
thread_local! {
    static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
}

fn access<T>(f: impl FnOnce(&mut Panel) -> T) -> Option<T> {
    PANEL.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

impl Panel {
    fn visible(&self) -> bool {
        // SAFETY: read-only queries for the panel's live handle on this thread.
        unsafe { IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() }
    }

    fn invalidate(&mut self) {
        self.dirty = true;
        // SAFETY: WM_PAINT owns the entire background and does not need erase.
        unsafe { let _ = InvalidateRect(Some(self.hwnd), None, false); }
    }

    fn schedule(&mut self) {
        let ctrl = &self.view.controller;
        let interval = if ctrl.busy() {
            100
        } else if !self.visible() {
            0
        } else if self.view.probe.busy() {
            30
        } else if matches!(ctrl.status, Some(IndexStatus::Scanning { .. } | IndexStatus::Reading { .. } | IndexStatus::Building { .. })) {
            250
        } else { 1000 };
        if self.interval == interval { return; }
        // SAFETY: the timer targets this window, has no callback, and is
        // destroyed by Windows along with the owning HWND.
        unsafe {
            if interval == 0 {
                let _ = KillTimer(Some(self.hwnd), TIMER);
            } else {
                SetTimer(Some(self.hwnd), TIMER, interval, None);
            }
        }
        self.interval = interval;
    }

    fn tick(&mut self) -> Option<anyhow::Error> {
        let result = self.view.controller.refresh();
        if self.view.saving_settings && !self.view.controller.busy() {
            self.view.saving_settings = false;
            if result.is_ok() && let Some(title) = self.view.draft.as_ref().map(SettingsDraft::title) {
                self.view.close_settings();
                if self.view.controller.problem().is_none() {
                    self.view.notice(format!("{title}已保存"));
                }
            }
        }
        if let Err(e) = result { self.deferred_error = Some(e); }
        self.view.probe.poll();
        self.schedule();
        if !self.visible() {
            self.frame = None;
            self.view.history.clear();
            self.view.hover = None;
            return None;
        }
        if let Some(sample) = shell::memory() { self.view.sample(sample); }
        self.invalidate();
        self.deferred_error.take()
    }

    fn paint(&mut self, dc: HDC, damage: Option<RECT>) -> Result<()> {
        if !self.visible() { return Ok(()); }
        let mut r = RECT::default();
        // SAFETY: the window is alive for this synchronous paint operation.
        let scale = unsafe {
            GetClientRect(self.hwnd, &mut r)?;
            GetDpiForWindow(self.hwnd).max(96) as f32 / 96.
        };
        if r.right < 1 || r.bottom < 1 { return Ok(()); }
        if self.frame.as_ref().is_none_or(|f| f.size != (r.right, r.bottom) || f.scale != scale) {
            self.frame = None;
            self.frame = Some(Surface::new(r.right, r.bottom, scale)?);
            self.dirty = true;
        }
        let frame = self.frame.as_mut().expect("created surface");
        if self.dirty {
            let targets = frame.draw(|c| self.view.render(c));
            self.buttons.update(self.hwnd, scale, targets, self.view.focus)?;
            self.dirty = false;
        }
        let region = damage.unwrap_or(r);
        self.buttons.copy_background(frame, dc, region);
        Ok(())
    }
}

fn tick(hwnd: HWND) {
    if let Some(error) = access(Panel::tick).flatten() {
        shell::error(Some(hwnd), &error);
    }
}

fn show(hwnd: HWND) {
    // SAFETY: this is the main window, and no borrow spans ShowWindow.
    unsafe {
        let mode = if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW };
        let _ = ShowWindow(hwnd, mode);
        let _ = SetForegroundWindow(hwnd);
    }
    tick(hwnd);
}

fn hide(hwnd: HWND) {
    let tray = access(|app| app.view.tray).unwrap_or_default();
    // SAFETY: preserve an accessible taskbar entry when Explorer is down.
    unsafe { let _ = ShowWindow(hwnd, if tray { SW_HIDE } else { SW_MINIMIZE }); }
    tick(hwnd);
}

fn outer_size(w: i32, h: i32, dpi: u32) -> POINT {
    let pixels = |n: i32| (n * dpi as i32 + 48) / 96;
    let mut r = RECT { right: pixels(w), bottom: pixels(h), ..Default::default() };
    // SAFETY: valid output RECT, style matches the top-level window.
    unsafe { let _ = AdjustWindowRectExForDpi(&mut r, STYLE, false, WINDOW_EX_STYLE::default(), dpi); }
    POINT { x: r.right - r.left, y: r.bottom - r.top }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: Windows invokes this procedure with message-specific parameters.
    // Pointer arguments are read only for their documented messages, never
    // stored or used beyond the callback. Mutations run on the UI thread.
    unsafe {
        match message {
            WM_GETMINMAXINFO if lp.0 != 0 => {
                let dpi = GetDpiForWindow(hwnd).max(96);
                let info = &mut *(lp.0 as *mut MINMAXINFO);
                info.ptMinTrackSize = outer_size(MIN_WIDTH, MIN_HEIGHT, dpi);
            }
            WM_DPICHANGED if lp.0 != 0 => {
                let r = *(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE);
                access(Panel::invalidate);
            }
            WM_SIZE => tick(hwnd),
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let result = access(|app| app.paint(dc, Some(ps.rcPaint)));
                let _ = EndPaint(hwnd, &ps);
                if let Some(Err(err)) = result {
                    access(|a| a.deferred_error = Some(err));
                }
            }
            WM_PRINTCLIENT => {
                access(|app| app.paint(HDC(wp.0 as _), None));
            }
            WM_DRAWITEM if lp.0 != 0 && wp.0 != 0 => {
                access(|app| {
                    if let Some(surface) = &app.frame {
                        app.buttons.draw(surface, &*(lp.0 as *const DRAWITEMSTRUCT));
                    }
                });
                return LRESULT(1);
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let dc = HDC(wp.0 as _);
                SetTextColor(dc, COLORREF(0x3b2216));
                SetBkColor(dc, COLORREF(0xffffff));
                return LRESULT(GetStockObject(WHITE_BRUSH).0 as isize);
            }
            WM_SETCURSOR if wp.0 != hwnd.0 as usize && (lp.0 as u32 & 0xffff) == HTCLIENT
                && !matches!(access(|a| a.buttons.action(HWND(wp.0 as _))), Some(Some(Action::Edit(_)))) => {
                if let Ok(cursor) = LoadCursorW(None, IDC_HAND) {
                    SetCursor(Some(cursor));
                    return LRESULT(1);
                }
            }
            WM_COMMAND if lp.0 != 0 && (wp.0 >> 16) == BN_CLICKED as usize => {
                if let Some(action) = access(|a| a.buttons.action(HWND(lp.0 as _))).flatten() {
                    actions::run(hwnd, action);
                }
            }
            WM_COMMAND if lp.0 != 0 => edits::notify(HWND(lp.0 as _), (wp.0 >> 16) as u32),
            WM_CONTEXTMENU => {
                if let Some(action @ Action::Row(_)) = access(|a| a.buttons.action(HWND(wp.0 as _))).flatten() {
                    actions::run(hwnd, action);
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as i16;
                actions::run(hwnd, if delta < 0 { Action::Next } else { Action::Previous });
            }
            WM_DROPFILES => {
                let paths = shell::dropped(HDROP(wp.0 as _));
                if let Err(e) = actions::submit(Change::Add(paths, false)) { shell::error(Some(hwnd), &e); }
            }
            WM_TIMER if wp.0 == TIMER => tick(hwnd),
            WM_CLOSE => hide(hwnd),
            shell::RESTORE => show(hwnd),
            shell::TRAY => {
                let event = (lp.0 as u32) & 0xffff;
                match event {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK | NIN_SELECT => show(hwnd),
                    n if n == NIN_SELECT + 1 => show(hwnd), // NIN_KEYSELECT
                    WM_CONTEXTMENU | WM_RBUTTONUP => {
                        if let Err(e) = actions::service_menu(hwnd, None) { shell::error(Some(hwnd), &e); }
                    }
                    _ => {}
                }
            }
            WM_ENDSESSION if wp.0 != 0 => { let _ = DestroyWindow(hwnd); }
            WM_DESTROY => {
                access(|app| { shell::notify(hwnd, app.icon, false); });
                PostQuitMessage(0);
            }
            m if m != 0 && TASKBAR_CREATED.get() == Some(&m) => {
                let restore = access(|app| {
                    app.view.tray = shell::notify(hwnd, app.icon, true);
                    !app.view.tray && !app.visible()
                });
                if restore == Some(true) { show(hwnd); }
            }
            _ => return DefWindowProcW(hwnd, message, wp, lp),
        }
        LRESULT(0)
    }
}

pub fn run() -> Result<()> {
    let Some(_instance) = shell::Instance::acquire()? else { return Ok(()) };
    // SAFETY: register one class in the executable's module. LR_SHARED icons
    // belong to Windows. All HWNDs and the message loop live on this thread.
    unsafe {
        TASKBAR_CREATED.get_or_init(|| RegisterWindowMessageW(w!("TaskbarCreated")));
        let module = HINSTANCE(GetModuleHandleW(None)?.0);
        let dpi = GetDpiForSystem().max(96);
        let icon = |metric| -> Result<HICON> {
            let size = GetSystemMetricsForDpi(metric, dpi);
            let id = PCWSTR(std::ptr::without_provenance(1)); // MAKEINTRESOURCE(1)
            Ok(HICON(LoadImageW(Some(module), id, IMAGE_ICON, size, size, LR_SHARED)?.0))
        };
        let small = icon(SM_CXSMICON)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(procedure),
            hInstance: module,
            hIcon: icon(SM_CXICON)?,
            hIconSm: small,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: shell::CLASS,
            ..Default::default()
        };
        ensure!(RegisterClassExW(&class) != 0, "无法注册控制面板窗口。");
        let mut area = RECT::default();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((&raw mut area).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default())?;
        let (w, h) = (area.right - area.left, area.bottom - area.top);
        let desired = outer_size(1050, 690, dpi);
        let min = outer_size(MIN_WIDTH, MIN_HEIGHT, dpi);
        let width = desired.x.min((w - 40).max(min.x)).min(w);
        let height = desired.y.min((h - 40).max(min.y)).min(h);
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE::default(), shell::CLASS, &shell::title(), STYLE,
            area.left + (w - width) / 2, area.top + (h - height) / 2, width, height, None, None, Some(module), None)?;
        let view = View { tray: shell::notify(hwnd, small, true), ..Default::default() };
        PANEL.with(|cell| cell.replace(Some(Panel {
            hwnd, icon: small, view, buttons: Buttons::default(), frame: None, dirty: true,
            interval: 0, deferred_error: None,
        })));
        DragAcceptFiles(hwnd, true);
        actions::submit(Change::Restore)?;
        show(hwnd);
        let _ = UpdateWindow(hwnd);
        let mut msg = MSG::default();
        loop {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                -1 => return Err(windows::core::Error::from_thread().into()),
                0 => break,
                _ if buttons::preprocess(hwnd, &msg) => continue,
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        PANEL.with(|cell| cell.take());
    }
    Ok(())
}
