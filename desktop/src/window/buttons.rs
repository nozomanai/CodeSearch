//! A normal Win32 button for each visible command and directory. Screen
//! readers get real control names, and native button behavior handles capture,
//! pressed state, Space, focus and accessibility invocations.
use super::*;

#[derive(Default)]
pub(super) struct Buttons {
    handles: Vec<HWND>,
    targets: Vec<Target>,
    scale: f32,
    keyboard: bool,
}

impl Buttons {
    pub fn update(&mut self, hwnd: HWND, scale: f32, targets: Vec<Target>) -> Result<()> {
        if self.targets == targets && self.scale == scale { return Ok(()); }
        // SAFETY: all control handles belong to the current thread. Native
        // BUTTON windows copy captions, and are owned by their parent.
        unsafe {
            while self.handles.len() > targets.len() {
                let _ = DestroyWindow(self.handles.pop().unwrap());
            }
            for (i, target) in targets.iter().enumerate() {
                let r = target.area.pixels(scale);
                let (w, h) = (r.right - r.left, r.bottom - r.top);
                if let Some(&button) = self.handles.get(i) {
                    if self.targets.get(i).is_none_or(|old| old.label != target.label) {
                        SetWindowTextW(button, &HSTRING::from(&target.label))?;
                    }
                    if self.scale != scale || self.targets.get(i).is_none_or(|old| old.area != target.area) {
                        SetWindowPos(button, None, r.left, r.top, w, h,
                            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW)?;
                    }
                } else {
                    let id = HMENU(std::ptr::without_provenance_mut(i + 1));
                    let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32);
                    let button = CreateWindowExW(WINDOW_EX_STYLE::default(), w!("BUTTON"),
                        &HSTRING::from(&target.label), style, r.left, r.top, w, h,
                        Some(hwnd), Some(id), None, None)?;
                    self.handles.push(button);
                }
            }
        }
        self.scale = scale;
        self.targets = targets;
        Ok(())
    }

    pub fn action(&self, hwnd: HWND) -> Option<Action> {
        let i = self.handles.iter().position(|&h| h == hwnd)?;
        Some(self.targets.get(i)?.action)
    }

    pub fn anchor(&self, action: Action) -> Option<POINT> {
        let i = self.targets.iter().position(|t| t.action == action)?;
        let mut r = RECT::default();
        // SAFETY: the output rect is live and the handle belongs to this UI.
        unsafe { GetWindowRect(*self.handles.get(i)?, &mut r).ok()?; }
        let y = if matches!(action, Action::Row(_)) { (r.top + r.bottom) / 2 + 8 } else { r.bottom + 3 };
        Some(POINT { x: r.right - 4, y })
    }

    pub fn draw(&self, surface: &Surface, item: &DRAWITEMSTRUCT) {
        let Some(i) = (item.CtlID as usize).checked_sub(1) else { return };
        let Some(target) = self.targets.get(i) else { return };
        let r = target.area.pixels(self.scale);
        surface.copy_to(item.hDC, r, 0, 0);
        if (self.keyboard && item.itemState.0 & ODS_FOCUS.0 != 0) || item.itemState.0 & ODS_SELECTED.0 != 0 {
            let r = RECT { left: 3, top: 3, right: r.right - r.left - 3, bottom: r.bottom - r.top - 3 };
            // SAFETY: the borrowed drawing DC remains live during WM_DRAWITEM.
            unsafe { let _ = DrawFocusRect(item.hDC, &r); }
        }
    }

    fn next(&mut self, backwards: bool) -> Option<HWND> {
        self.keyboard = true;
        // SAFETY: GetFocus only returns a handle for the calling thread.
        let current = unsafe { GetFocus() };
        let index = self.handles.iter().position(|&h| h == current);
        let n = self.handles.len();
        if n == 0 { return None; }
        let i = if backwards { (index.unwrap_or(0) + n - 1) % n }
            else { index.map_or(0, |i| (i + 1) % n) };
        Some(self.handles[i])
    }
}

pub(super) fn preprocess(hwnd: HWND, msg: &MSG) -> bool {
    match msg.message {
        WM_MOUSEMOVE | WM_MOUSELEAVE => {
            let changed = access(|app| {
                let current = app.buttons.action(msg.hwnd);
                let hover = if msg.message == WM_MOUSELEAVE {
                    if app.view.hover != current { return false; }
                    None
                } else { current };
                if hover == app.view.hover { return false; }
                app.view.hover = hover;
                app.invalidate();
                hover.is_some()
            });
            if changed == Some(true) {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE,
                    hwndTrack: msg.hwnd, ..Default::default()
                };
                // SAFETY: TRACKMOUSEEVENT points to live stack data for this call.
                unsafe { let _ = TrackMouseEvent(&mut track); }
            }
        }
        WM_LBUTTONDOWN => { access(|app| app.buttons.keyboard = false); }
        WM_KEYDOWN => {
            let key = VIRTUAL_KEY(msg.wParam.0 as u16);
            // SAFETY: key state is queried for the GUI thread's input queue.
            let down = |v: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(v.0)) < 0 };
            let action = match key {
                VK_TAB => {
                    let next = access(|app| app.buttons.next(down(VK_SHIFT))).flatten();
                    if let Some(next) = next {
                        // SAFETY: do not borrow window state across focus callbacks.
                        unsafe { let _ = SetFocus(Some(next)); }
                    }
                    return true;
                }
                VK_RETURN => access(|app| app.buttons.action(msg.hwnd)).flatten(),
                VK_O if down(VK_CONTROL) => Some(Action::Pick(down(VK_SHIFT))),
                VK_1 if down(VK_CONTROL) => Some(Action::Page(Page::Index)),
                VK_2 if down(VK_CONTROL) => Some(Action::Page(Page::Resources)),
                VK_3 if down(VK_CONTROL) => Some(Action::Page(Page::Connection)),
                VK_F5 => Some(Action::Rebuild),
                VK_PRIOR => Some(Action::Previous),
                VK_NEXT => Some(Action::Next),
                VK_ESCAPE => {
                    hide(hwnd);
                    return true;
                }
                _ => None,
            };
            if let Some(action) = action {
                actions::run(hwnd, action);
                return true;
            }
        }
        _ => {}
    }
    false
}
