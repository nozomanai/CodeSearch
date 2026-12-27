//! Read-only search results. Source is always plain text, never parsed as markup.
use super::*;
use crate::probe::results::{Layout, Style};
use windows::Win32::{
    System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    UI::Controls::{EM_SETSEL, RichEdit::*},
};

pub(super) fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    // SAFETY: keep the system rich edit class registered for the process lifetime.
    *AVAILABLE.get_or_init(|| unsafe {
        LoadLibraryExW(w!("msftedit.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).is_ok()
    })
}

fn color(rgb: u32) -> COLORREF {
    COLORREF(rgb.swap_bytes() >> 8)
}

fn character(style: Style, size: i32) -> CHARFORMAT2W {
    use Style::*;
    let (fg, bg, bold) = match style {
        Path => (0x63718b, None, false),
        File => (0x244fc9, None, true),
        Count => (0x006f5f, Some(0xe2f8f2), false),
        Location => (0x2855ce, None, true),
        Number => (0x8491a8, None, false),
        Divider => (0xcbd6e8, None, false),
        Context => (0x63718b, None, false),
        Keyword => (0x703d05, Some(0xffe49c), true),
        Terms => (0x6941bf, None, false),
        Notice => (0x995602, None, false),
        Empty => (0x16223b, None, true),
        Hint => (0x63718b, None, false),
        Gap => (0x16223b, None, false),
    };
    let mut format = CHARFORMAT2W {
        Base: CHARFORMATW {
            cbSize: size_of::<CHARFORMAT2W>() as u32,
            dwMask: CFM_COLOR | CFM_BOLD | CFM_BACKCOLOR,
            crTextColor: color(fg),
            ..Default::default()
        },
        ..Default::default()
    };
    if bold {
        format.Base.dwEffects |= CFE_BOLD;
    }
    if let Some(bg) = bg {
        format.crBackColor = color(bg);
    } else {
        format.Base.dwEffects |= CFE_AUTOBACKCOLOR;
    }
    if matches!(style, Path | File | Count | Notice | Empty | Hint) {
        format.Base.dwMask |= CFM_FACE | CFM_SIZE;
        format.Base.yHeight =
            size * match style {
                Count => 12,
                Path | Hint | Notice => 13,
                Empty => 16,
                _ => 14,
            } / 15;
        for (dst, unit) in format
            .Base
            .szFaceName
            .iter_mut()
            .zip("Microsoft YaHei UI".encode_utf16())
        {
            *dst = unit;
        }
    } else if style == Gap {
        format.Base.dwMask |= CFM_SIZE;
        format.Base.yHeight = size / 2;
    }
    format
}

pub(super) fn apply(hwnd: HWND, layout: &Layout) {
    if !available() {
        return;
    }
    // SAFETY: all ranges refer to the installed text. SendMessageW copies the
    // stack-local formats synchronously. Avoid repainting intermediate selections.
    unsafe {
        SendMessageW(hwnd, WM_SETREDRAW, None, None);
        let mut selection = CHARRANGE::default();
        SendMessageW(
            hwnd,
            EM_EXGETSEL,
            None,
            Some(LPARAM(&raw mut selection as isize)),
        );
        let mut base = CHARFORMAT2W::default();
        base.Base.cbSize = size_of::<CHARFORMAT2W>() as u32;
        SendMessageW(
            hwnd,
            EM_GETCHARFORMAT,
            None,
            Some(LPARAM(&raw mut base as isize)),
        );
        let size = base.Base.yHeight;
        let mut para = PARAFORMAT2 {
            Base: PARAFORMAT {
                cbSize: size_of::<PARAFORMAT2>() as u32,
                dwMask: PFM_SPACEAFTER | PFM_OFFSET | PFM_TABSTOPS | PFM_ALIGNMENT,
                wAlignment: if layout.matches == 0 {
                    PFA_CENTER
                } else {
                    PFA_LEFT
                },
                cTabCount: 32,
                ..Default::default()
            },
            dySpaceAfter: size / 5,
            ..Default::default()
        };
        // Round the 0.55 em Consolas advance to pixels before converting to
        // twips, otherwise a leading tab can stop at the hanging indent.
        let twips = 1440. / GetDpiForWindow(hwnd).max(96) as f32;
        let cell = (size as f32 * 0.55 / twips).round() * twips;
        let indent = layout.gutter as f32 * cell;
        for (i, stop) in para.Base.rgxTabs.iter_mut().enumerate() {
            *stop = (indent + 4. * (i + 1) as f32 * cell).round() as u32;
        }
        for (range, style) in &layout.spans {
            SendMessageW(
                hwnd,
                EM_SETSEL,
                Some(WPARAM(range.start)),
                Some(LPARAM(range.end as isize)),
            );
            let format = character(*style, size);
            SendMessageW(
                hwnd,
                EM_SETCHARFORMAT,
                Some(WPARAM(SCF_SELECTION as usize)),
                Some(LPARAM(&raw const format as isize)),
            );
            if matches!(
                style,
                Style::Divider | Style::Path | Style::Notice | Style::Empty | Style::Hint
            ) {
                para.Base.dxOffset = if *style == Style::Divider {
                    indent.round() as i32
                } else {
                    0
                };
                SendMessageW(
                    hwnd,
                    EM_SETPARAFORMAT,
                    None,
                    Some(LPARAM(&raw const para as isize)),
                );
            }
        }
        SendMessageW(
            hwnd,
            EM_EXSETSEL,
            None,
            Some(LPARAM(&raw const selection as isize)),
        );
        SendMessageW(hwnd, WM_SETREDRAW, Some(WPARAM(1)), None);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}
