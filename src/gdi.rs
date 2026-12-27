//! Camada fina sobre GDI+ para desenhar o overlay em um bitmap PARGB
//! (32 bits, alpha pré-multiplicado) usado por UpdateLayeredWindow.
//! Texto com contorno grosso + preenchimento, gráfico de linhas e botão.

use std::ffi::c_void;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, HDC, HBITMAP, HGDIOBJ, SelectObject,
};
use windows_sys::Win32::Graphics::GdiPlus::*;

const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E_200B; // PixelFormat32bppPARGB = 925707
const ARGB_BLACK_OUTLINE: u32 = 0xEB00_0000;
const ARGB_SHADOW: u32 = 0x9600_0000;

/// Inicializa o GDI+ uma única vez por processo; o token fica vivo até o fim.
pub fn init() -> bool {
    use std::sync::OnceLock;
    static TOKEN: OnceLock<usize> = OnceLock::new();
    let tok = TOKEN.get_or_init(|| unsafe {
        let mut input: GdiplusStartupInput = std::mem::zeroed();
        input.GdiplusVersion = 1; // sem isso o startup falha com InvalidParameter
        let mut token: usize = 0;
        let mut output: GdiplusStartupOutput = std::mem::zeroed();
        let st = GdiplusStartup(&mut token, &input, &mut output);
        if st == 0 { token } else { 0 }
    });
    *tok != 0
}

#[inline]
fn rgb(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | b as u32
}

pub fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    ((a as u32) << 24) | rgb(r, g, b)
}

pub const WHITE: u32 = 0xFFFF_FFFF;
pub const FPS_RED: u32 = 0xFFFF_3030;
pub const GRAPH_FILL: u32 = 0x30FF_3030;

struct FontGuard(*mut GpFont);
impl Drop for FontGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { GdipDeleteFont(self.0) };
        }
    }
}

struct BrushGuard(*mut GpSolidFill);
impl Drop for BrushGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { GdipDeleteBrush(self.0 as *mut GpBrush) };
        }
    }
}

struct PenGuard(*mut GpPen);
impl Drop for PenGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { GdipDeletePen(self.0) };
        }
    }
}

struct PathGuard(*mut GpPath);
impl Drop for PathGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { GdipDeletePath(self.0) };
        }
    }
}

static FAIL_STAGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub fn fail_stage() -> usize { FAIL_STAGE.load(std::sync::atomic::Ordering::Relaxed) }
fn mark(n: usize) { FAIL_STAGE.store(n, std::sync::atomic::Ordering::Relaxed); }

/// Bitmap PARGB ligado a um DIB section: o GDI+ desenha direto na memória
/// que o UpdateLayeredWindow usa.
pub struct Canvas {
    pub width: i32,
    pub height: i32,
    pub dc: HDC,
    bits: *mut c_void,
    dib: HBITMAP,
    old: HGDIOBJ,
    bitmap: *mut GpBitmap,
    g: *mut GpGraphics,
    family: *mut GpFontFamily,
    fmt: *mut GpStringFormat,
    line_r: f32,
    line_b: f32,
}

impl Canvas {
    pub fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 { mark(1); return None; }
        if !init() { mark(2); return None; }
        unsafe {
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(std::ptr::null_mut(), &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if dib.is_null() || bits.is_null() { mark(3); return None; }
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() { mark(4); DeleteObject(dib); return None; }
            let old = SelectObject(dc, dib);
            let mut bitmap: *mut GpBitmap = std::ptr::null_mut();
            let st = GdipCreateBitmapFromScan0(width, height, width * 4, PIXEL_FORMAT_32BPP_PARGB, bits as *const u8, &mut bitmap);
            if st != 0 || bitmap.is_null() {
                mark(5); SelectObject(dc, old); DeleteObject(dib); DeleteDC(dc); return None;
            }
            let mut g: *mut GpGraphics = std::ptr::null_mut();
            let st = GdipGetImageGraphicsContext(bitmap as *mut GpImage, &mut g);
            if st != 0 || g.is_null() {
                mark(6);
                GdipDisposeImage(bitmap as *mut GpImage);
                SelectObject(dc, old);
                DeleteObject(dib);
                DeleteDC(dc);
                return None;
            }
            GdipSetPageUnit(g, UnitPixel);
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            GdipSetInterpolationMode(g, InterpolationModeHighQualityBicubic);
            GdipSetPixelOffsetMode(g, PixelOffsetModeHighQuality);
            GdipSetCompositingQuality(g, CompositingQualityHighQuality);
            GdipSetTextRenderingHint(g, TextRenderingHintAntiAlias);

            let fam_name = crate::win::wide("Segoe UI");
            let mut family: *mut GpFontFamily = std::ptr::null_mut();
            let mut st = GdipCreateFontFamilyFromName(fam_name.as_ptr(), std::ptr::null_mut(), &mut family);
            if st != 0 || family.is_null() {
                let alt = crate::win::wide("Arial");
                st = GdipCreateFontFamilyFromName(alt.as_ptr(), std::ptr::null_mut(), &mut family);
                if st != 0 || family.is_null() {
                    mark(7);
                    GdipDeleteGraphics(g);
                    GdipDisposeImage(bitmap as *mut GpImage);
                    SelectObject(dc, old);
                    DeleteObject(dib);
                    DeleteDC(dc);
                    return None;
                }
            }
            // GenericTypographic: sem wrap, sem clip, medindo espaços finais.
            let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
            GdipCreateStringFormat(
                (StringFormatFlagsNoWrap | StringFormatFlagsNoClip | StringFormatFlagsMeasureTrailingSpaces) as i32,
                0,
                &mut fmt,
            );
            GdipSetStringFormatAlign(fmt, StringAlignmentNear);
            GdipSetStringFormatLineAlign(fmt, StringAlignmentNear);

            let canvas = Self {
                width, height, dc, bits, dib, old, bitmap, g, family, fmt,
                line_r: 0.0, line_b: 0.0,
            };
            canvas.clear();
            Some(canvas)
        }
    }

    pub fn clear(&self) {
        unsafe {
            GdipGraphicsClear(self.g, 0x0000_0000);
        }
    }

    fn make_font(&self, size: f32) -> Option<FontGuard> {
        if size <= 0.5 {
            return None;
        }
        let mut f: *mut GpFont = std::ptr::null_mut();
        let st = unsafe { GdipCreateFont(self.family, size, FontStyleBold as i32, UnitPixel, &mut f) };
        if st == 0 && !f.is_null() { Some(FontGuard(f)) } else { None }
    }

    /// Mede largura e altura (px) do texto com a fonte em negrito.
    pub fn measure(&self, size: f32, text: &str) -> (f32, f32) {
        if text.is_empty() {
            return (0.0, size * 1.25);
        }
        let Some(font) = self.make_font(size) else {
            return (text.chars().count() as f32 * size * 0.6, size * 1.3);
        };
        let w = crate::win::wide_no_nul(text);
        let rect = RectF { X: 0.0, Y: 0.0, Width: 8000.0, Height: 2000.0 };
        let mut bounds = RectF { X: 0.0, Y: 0.0, Width: 0.0, Height: 0.0 };
        let st = unsafe {
            GdipMeasureString(self.g, w.as_ptr(), w.len() as i32, font.0, &rect, self.fmt, &mut bounds, std::ptr::null_mut(), std::ptr::null_mut())
        };
        if st == 0 {
            (bounds.Width, bounds.Height)
        } else {
            (text.chars().count() as f32 * size * 0.6, size * 1.3)
        }
    }

    /// Texto negrito com sombra, contorno preto grosso e preenchimento colorido.
    pub fn outlined_text(&self, text: &str, size: f32, x: f32, y: f32, fill: u32) {
        if text.is_empty() {
            return;
        }
        unsafe {
            let mut path: *mut GpPath = std::ptr::null_mut();
            if GdipCreatePath(FillModeWinding, &mut path) != 0 || path.is_null() {
                return;
            }
            let path = PathGuard(path);
            let w = crate::win::wide_no_nul(text);
            let layout = RectF { X: x, Y: y, Width: 8000.0, Height: 2000.0 };
            let st = GdipAddPathString(path.0, w.as_ptr(), w.len() as i32, self.family, FontStyleBold as i32, size, &layout, self.fmt);
            if st != 0 {
                return;
            }
            let outline = (size * 0.095).max(1.6);
            let shadow = (size * 0.06).max(1.0);

            // Sombra deslocada (translada o mundo antes de preencher o caminho).
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(ARGB_SHADOW, &mut brush) == 0 && !brush.is_null() {
                let b = BrushGuard(brush);
                GdipTranslateWorldTransform(self.g, shadow, shadow, MatrixOrderAppend);
                GdipFillPath(self.g, b.0 as *mut GpBrush, path.0);
                GdipTranslateWorldTransform(self.g, -shadow, -shadow, MatrixOrderAppend);
            }

            // Contorno.
            let mut pen: *mut GpPen = std::ptr::null_mut();
            if GdipCreatePen1(ARGB_BLACK_OUTLINE, outline * 2.0, UnitPixel, &mut pen) == 0 && !pen.is_null() {
                let p = PenGuard(pen);
                GdipSetPenLineJoin(pen, LineJoinRound);
                GdipDrawPath(self.g, p.0, path.0);
            }

            // Preenchimento.
            let mut fill_brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(fill, &mut fill_brush) == 0 && !fill_brush.is_null() {
                let b = BrushGuard(fill_brush);
                GdipFillPath(self.g, b.0 as *mut GpBrush, path.0);
            }
            let _ = (&self.line_r, &self.line_b, &self.bits);
        }
    }

    pub fn fill_rect(&self, x: f32, y: f32, w: f32, h: f32, argb_color: u32) {
        unsafe {
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(argb_color, &mut brush) == 0 && !brush.is_null() {
                let b = BrushGuard(brush);
                GdipFillRectangle(self.g, b.0 as *mut GpBrush, x, y, w, h);
            }
        }
    }

    pub fn fill_circle(&self, x: f32, y: f32, d: f32, argb_color: u32) {
        unsafe {
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(argb_color, &mut brush) == 0 && !brush.is_null() {
                let b = BrushGuard(brush);
                GdipFillEllipse(self.g, b.0 as *mut GpBrush, x, y, d, d);
            }
        }
    }

    pub fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, argb_color: u32) {
        unsafe {
            let mut pen: *mut GpPen = std::ptr::null_mut();
            if GdipCreatePen1(argb_color, width, UnitPixel, &mut pen) == 0 && !pen.is_null() {
                let p = PenGuard(pen);
                GdipSetPenStartCap(pen, LineCapRound);
                GdipSetPenEndCap(pen, LineCapRound);
                GdipDrawLine(self.g, p.0, x1, y1, x2, y2);
            }
        }
    }

    pub fn circle_outline(&self, x: f32, y: f32, d: f32, width: f32, argb_color: u32) {
        unsafe {
            let mut pen: *mut GpPen = std::ptr::null_mut();
            if GdipCreatePen1(argb_color, width, UnitPixel, &mut pen) == 0 && !pen.is_null() {
                let p = PenGuard(pen);
                GdipDrawEllipse(self.g, p.0, x, y, d, d);
            }
        }
    }

    /// Polígono preenchido (usado na sombra suave do gráfico).
    pub fn fill_polygon(&self, pts: &[PointF], argb_color: u32) {
        if pts.len() < 3 {
            return;
        }
        unsafe {
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(argb_color, &mut brush) == 0 && !brush.is_null() {
                let b = BrushGuard(brush);
                GdipFillPolygon(self.g, b.0 as *mut GpBrush, pts.as_ptr(), pts.len() as i32, FillModeWinding);
            }
        }
    }

    /// Linha poligonal (gráfico de FPS).
    pub fn polyline(&self, pts: &[PointF], width: f32, argb_color: u32) {
        if pts.len() < 2 {
            return;
        }
        unsafe {
            let mut pen: *mut GpPen = std::ptr::null_mut();
            if GdipCreatePen1(argb_color, width, UnitPixel, &mut pen) == 0 && !pen.is_null() {
                let p = PenGuard(pen);
                GdipSetPenStartCap(pen, LineCapRound);
                GdipSetPenEndCap(pen, LineCapRound);
                GdipSetPenLineJoin(pen, LineJoinRound);
                GdipDrawLines(self.g, p.0, pts.as_ptr(), pts.len() as i32);
            }
        }
    }

    /// Garante que todo o desenho foi materializado na memória do DIB.
    pub fn flush(&self) {
        unsafe {
            GdipFlush(self.g, FlushIntentionSync);
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            if !self.fmt.is_null() {
                GdipDeleteStringFormat(self.fmt);
            }
            if !self.family.is_null() {
                GdipDeleteFontFamily(self.family);
            }
            if !self.g.is_null() {
                GdipDeleteGraphics(self.g);
            }
            if !self.bitmap.is_null() {
                GdipDisposeImage(self.bitmap as *mut GpImage);
            }
            SelectObject(self.dc, self.old);
            DeleteObject(self.dib);
            DeleteDC(self.dc);
        }
    }
}
