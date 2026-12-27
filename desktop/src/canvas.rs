//! The only backing store is one Windows top-down DIB. Vector paths draw
//! straight into it and GDI draws system-font text in a final pass.
use crate::logo;
use anyhow::{Result, ensure};
use std::ptr;
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, PixmapMut, Stroke, Transform};
use windows::{
    Win32::{Foundation::{COLORREF, RECT}, Graphics::Gdi::*},
    core::w,
};

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

impl Rect {
    pub fn inset(self, x: f32, y: f32) -> Self {
        rect(self.x + x, self.y + y, self.w - 2. * x, self.h - 2. * y)
    }

    pub fn pixels(self, scale: f32) -> RECT {
        let px = |x: f32| (x * scale).round() as i32;
        RECT { left: px(self.x), top: px(self.y), right: px(self.x + self.w), bottom: px(self.y + self.h) }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Font {
    Ui(i32),
    Bold(i32),
    Number(i32),
    Mono(i32),
}

impl Font {
    pub fn create(self, scale: f32) -> HFONT {
        let (size, weight, face) = match self {
            Self::Ui(n) => (n, 400, w!("Microsoft YaHei UI")),
            Self::Bold(n) => (n, 700, w!("Microsoft YaHei UI")),
            Self::Number(n) => (n, 600, w!("Segoe UI Semibold")),
            Self::Mono(n) => (n, 400, w!("Consolas")),
        };
        // SAFETY: face is a static, null-terminated UTF-16 string. The font
        // is cached only by its owning Surface and deselected before deletion.
        unsafe {
            CreateFontW(-(size as f32 * scale).round() as i32, 0, 0, 0, weight, 0, 0, 0,
                DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
                DEFAULT_PITCH.0.into(), face)
        }
    }
}

#[derive(Clone, Copy)]
pub enum Align { Left, Center, Right, Path, Wrap }

struct Label {
    area: RECT,
    text: Vec<u16>,
    font: Font,
    rgb: u32,
    align: Align,
}

pub struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u8,
    pub size: (i32, i32),
    pub scale: f32,
    fonts: Vec<(Font, HFONT)>,
}

impl Surface {
    pub fn new(width: i32, height: i32, scale: f32) -> Result<Self> {
        ensure!(width > 0 && height > 0 && i64::from(width) * i64::from(height) < i64::from(i32::MAX) / 4);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = ptr::null_mut();
        // SAFETY: the DIB is owned by this surface, selected into one memory
        // DC, and never shared across threads. Failure paths free the bitmap.
        unsafe {
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() || bits.is_null() {
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(dc);
                anyhow::bail!("无法创建绘图缓冲区。");
            }
            let previous = SelectObject(dc, bitmap.into());
            SetBkMode(dc, TRANSPARENT);
            Ok(Self { dc, bitmap, previous, bits: bits.cast(), size: (width, height), scale, fonts: Vec::new() })
        }
    }

    pub fn draw<T>(&mut self, render: impl FnOnce(&mut Canvas<'_>) -> T) -> T {
        let (w, h) = self.size;
        // SAFETY: the 32-bit DIB has exactly width * 4 bytes per row. Drain
        // outstanding GDI writes before taking exclusive CPU access to it.
        let data = unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (w * h * 4) as usize)
        };
        let mut canvas = Canvas {
            image: PixmapMut::from_bytes(data, w as u32, h as u32).expect("valid DIB"),
            scale: self.scale,
            labels: Vec::new(),
        };
        let result = render(&mut canvas);
        let Canvas { labels, .. } = canvas;
        for label in labels {
            self.draw_text(label);
        }
        result
    }

    fn draw_text(&mut self, mut label: Label) {
        let font = if let Some((_, handle)) = self.fonts.iter().find(|(key, _)| *key == label.font) {
            *handle
        } else {
            let handle = label.font.create(self.scale);
            self.fonts.push((label.font, handle));
            handle
        };
        let align = match label.align {
            Align::Left | Align::Wrap => DT_LEFT,
            Align::Center => DT_CENTER,
            Align::Right => DT_RIGHT,
            Align::Path => DT_PATH_ELLIPSIS,
        };
        let mut flags = DT_NOPREFIX | DT_END_ELLIPSIS | align;
        // SAFETY: both the text slice and rect are valid for the call.
        // No DT_MODIFYSTRING, so DrawText cannot write beyond the text.
        unsafe {
            let old = SelectObject(self.dc, font.into());
            SetTextColor(self.dc, COLORREF(label.rgb.swap_bytes() >> 8));
            if matches!(label.align, Align::Wrap) {
                let mut bounds = label.area;
                DrawTextW(self.dc, &mut label.text, &mut bounds, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
                label.area.top += (label.area.bottom - bounds.bottom).max(0) / 2;
                flags |= DT_WORDBREAK;
            } else {
                flags |= DT_VCENTER | DT_SINGLELINE;
            }
            DrawTextW(self.dc, &mut label.text, &mut label.area, flags);
            SelectObject(self.dc, old);
        }
    }

    pub fn copy_to(&self, target: HDC, region: RECT, x: i32, y: i32) {
        // SAFETY: used synchronously with the DC from WM_PAINT/WM_DRAWITEM.
        unsafe {
            let _ = BitBlt(target, x, y, region.right - region.left, region.bottom - region.top,
                Some(self.dc), region.left, region.top, SRCCOPY);
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: only this instance owns these resources. Deselect the DIB
        // and destroy the memory DC before deleting all owned GDI objects.
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bitmap.into());
            for (_, font) in &self.fonts {
                let _ = DeleteObject((*font).into());
            }
        }
    }
}

pub struct Canvas<'a> {
    image: PixmapMut<'a>,
    scale: f32,
    labels: Vec<Label>,
}

impl Canvas<'_> {
    pub fn size(&self) -> (f32, f32) {
        (self.image.width() as f32 / self.scale, self.image.height() as f32 / self.scale)
    }

    pub fn text(&mut self, area: Rect, text: impl AsRef<str>, font: Font, rgb: u32, align: Align) {
        if area.w > 0. && area.h > 0. && !text.as_ref().is_empty() {
            self.labels.push(Label {
                area: area.pixels(self.scale), text: text.as_ref().encode_utf16().collect(),
                font, rgb, align,
            });
        }
    }

    pub fn clear(&mut self, rgb: u32) {
        self.image.fill(logo::color(rgb));
    }

    pub fn logo(&mut self, x: f32, y: f32, size: f32) {
        logo::paint(&mut self.image, x * self.scale, y * self.scale, size * self.scale);
    }

    fn paint(rgb: u32) -> Paint<'static> {
        let mut paint = Paint::default();
        paint.set_color(logo::color(rgb));
        paint
    }

    pub fn fill(&mut self, r: Rect, radius: f32, rgb: u32) {
        if r.w <= 0. || r.h <= 0. { return; }
        if radius <= 0. {
            let b = r.pixels(self.scale);
            if let Some(rect) = tiny_skia::Rect::from_ltrb(b.left as f32, b.top as f32, b.right as f32, b.bottom as f32) {
                self.image.fill_rect(rect, &Self::paint(rgb), Transform::identity(), None);
            }
        } else {
            self.path(&logo::rounded(r.x, r.y, r.w, r.h, radius), rgb, 0.);
        }
    }

    pub fn border(&mut self, r: Rect, radius: f32, color: u32, outline: u32) {
        self.fill(r, radius, outline);
        let edge = 1. / self.scale;
        self.fill(r.inset(edge, edge), radius - edge, color);
    }

    pub fn dot(&mut self, x: f32, y: f32, r: f32, color: u32) {
        if let Some(circle) = PathBuilder::from_circle(x, y, r) {
            self.path(&circle, color, 0.);
        }
    }

    pub fn line(&mut self, points: &[(f32, f32)], rgb: u32, width: f32) {
        if let Some((&(x, y), rest)) = points.split_first() {
            let mut path = PathBuilder::new();
            path.move_to(x, y);
            for &(x, y) in rest {
                path.line_to(x, y);
            }
            if let Some(path) = path.finish() {
                self.path(&path, rgb, width);
            }
        }
    }

    pub fn path(&mut self, path: &Path, rgb: u32, width: f32) {
        let t = Transform::from_scale(self.scale, self.scale);
        let paint = Self::paint(rgb);
        if width == 0. {
            self.image.fill_path(path, &paint, FillRule::Winding, t, None);
        } else {
            let stroke = Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
            self.image.stroke_path(path, &paint, &stroke, t, None);
        }
    }
}
