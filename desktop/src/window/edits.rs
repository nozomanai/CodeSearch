//! Native edits provide IME support, text selection, scrolling and clipboard shortcuts.
use super::*;
use crate::canvas::Font;
use windows::Win32::UI::Controls::{
    EM_SETCUEBANNER, EM_SETLIMITTEXT, EM_SETSEL, RichEdit::MSFTEDIT_CLASS,
};

pub(super) struct Fonts {
    input: HFONT,
    code: HFONT,
}

impl Fonts {
    pub fn new(scale: f32) -> Self {
        Self {
            input: Font::Ui(14).create(scale),
            code: Font::Mono(15).create(scale),
        }
    }

    pub fn apply(&self, edit: HWND, field: Field) {
        let font = if field == Field::Output {
            self.code
        } else {
            self.input
        };
        // SAFETY: the controls borrow these fonts until a DPI change or destruction.
        unsafe {
            SendMessageW(
                edit,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        // SAFETY: on replacement all surviving edits have switched to new fonts.
        unsafe {
            let _ = DeleteObject(self.input.into());
            let _ = DeleteObject(self.code.into());
        }
    }
}

pub(super) fn create(
    parent: HWND,
    id: HMENU,
    r: RECT,
    field: Field,
    target: &Target,
) -> Result<HWND> {
    let flags = if field == Field::Output {
        WS_VSCROLL
            | WINDOW_STYLE((ES_READONLY | ES_MULTILINE | ES_AUTOVSCROLL | ES_NOHIDESEL) as u32)
    } else if field.is_setting() {
        WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32)
    } else {
        WINDOW_STYLE(ES_AUTOHSCROLL as u32)
    };
    let hint = match field {
        Field::Query => w!("输入关键词，按 Enter 搜索"),
        Field::Path => w!("相对路径，可留空"),
        Field::Limit => w!("1–50"),
        Field::PerFile => w!("自动"),
        Field::Context => w!("0–3"),
        Field::Cursor => w!("留空从头搜索，翻页自动填写"),
        Field::Output | Field::Extensions | Field::IgnoreDirs | Field::IgnorePatterns => {
            PCWSTR::null()
        }
    };
    // SAFETY: the parent owns the HWND and copies the initial UTF-16 text.
    // The cue banners are static strings, and all messages are synchronous.
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            if target.layout.is_some() && rich_text::available() {
                MSFTEDIT_CLASS
            } else {
                w!("EDIT")
            },
            &HSTRING::from(&target.label),
            WS_CHILD | WS_TABSTOP | WS_VISIBLE | flags,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            Some(parent),
            Some(id),
            None,
            None,
        )?;
        SendMessageW(hwnd, EM_SETLIMITTEXT, Some(WPARAM(1 << 20)), None);
        if !hint.is_null() {
            SendMessageW(
                hwnd,
                EM_SETCUEBANNER,
                Some(WPARAM(1)),
                Some(LPARAM(hint.as_ptr() as isize)),
            );
        }
        Ok(hwnd)
    }
}

pub(super) fn text(hwnd: HWND) -> String {
    // SAFETY: same-thread edit, space includes the terminating NUL.
    unsafe {
        let mut buf = vec![0; GetWindowTextLengthW(hwnd) as usize + 1];
        let len = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

pub(super) fn select_all(hwnd: HWND) {
    // SAFETY: EM_SETSEL takes integer offsets, -1 denotes the end.
    unsafe {
        SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
    }
}

pub(super) fn notify(hwnd: HWND, event: u32) {
    access(|app| {
        let Some(Action::Edit(field)) = app.buttons.action(hwnd) else {
            return;
        };
        match event {
            EN_CHANGE if field.is_setting() => match (field, app.view.draft.as_mut()) {
                (Field::Extensions, Some(SettingsDraft::Extensions(value))) => *value = text(hwnd),
                (Field::IgnoreDirs, Some(SettingsDraft::Ignore { directories, .. })) => {
                    *directories = text(hwnd)
                }
                (Field::IgnorePatterns, Some(SettingsDraft::Ignore { patterns, .. })) => {
                    *patterns = text(hwnd)
                }
                _ => return,
            },
            EN_CHANGE if field != Field::Output => {
                app.view.probe.input(field, text(hwnd));
                app.schedule();
            }
            EN_SETFOCUS => app.view.focus = Some(field),
            EN_KILLFOCUS => app.view.focus = None,
            _ => return,
        }
        app.invalidate();
    });
}
