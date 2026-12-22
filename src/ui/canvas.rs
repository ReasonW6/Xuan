//! Drawing surface of the panel. All coordinates are device-independent pixels.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{BOOL, IUnknown, Interface, w};
use windows_numerics::{Matrix3x2, Vector2};

use super::html::Emphasis;
use crate::image::Pixels;
use crate::win::Result;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

pub const fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub fn contains(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub fn inset(&self, amount: f32) -> Self {
        rect(
            self.x + amount,
            self.y + amount,
            self.width - 2.0 * amount,
            self.height - 2.0 * amount,
        )
    }

    pub fn offset(&self, x: f32, y: f32) -> Self {
        rect(self.x + x, self.y + y, self.width, self.height)
    }

    pub fn intersect(&self, other: &Self) -> Self {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        rect(
            x,
            y,
            (self.right().min(other.right()) - x).max(0.0),
            (self.bottom().min(other.bottom()) - y).max(0.0),
        )
    }

    fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.right(),
            bottom: self.bottom(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn hex(value: u32) -> Self {
        Self {
            r: (value >> 16 & 0xff) as f32 / 255.0,
            g: (value >> 8 & 0xff) as f32 / 255.0,
            b: (value & 0xff) as f32 / 255.0,
            a: 1.0,
        }
    }

    pub const fn alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    /// The same color with its opacity multiplied.
    pub fn fade(self, factor: f32) -> Self {
        Self {
            a: self.a * factor,
            ..self
        }
    }

    pub fn mix(self, other: Self, amount: f32) -> Self {
        let mix = |from: f32, to: f32| from + (to - from) * amount;
        Self {
            r: mix(self.r, other.r),
            g: mix(self.g, other.g),
            b: mix(self.b, other.b),
            a: mix(self.a, other.a),
        }
    }

    fn d2d(self, opacity: f32) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: self.r,
            g: self.g,
            b: self.b,
            a: self.a * opacity,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Style {
    Body,
    Strong,
    Caption,
    Title,
    Icon,
    SmallIcon,
    LargeIcon,
}

const STYLES: [Style; 7] = [
    Style::Body,
    Style::Strong,
    Style::Caption,
    Style::Title,
    Style::Icon,
    Style::SmallIcon,
    Style::LargeIcon,
];

impl Style {
    fn size(self) -> f32 {
        match self {
            Self::Body | Self::Strong => 14.0,
            Self::Caption | Self::SmallIcon => 12.0,
            Self::Title => 20.0,
            Self::Icon => 16.0,
            Self::LargeIcon => 40.0,
        }
    }

    pub fn line_height(self) -> f32 {
        match self {
            Self::Body | Self::Strong => 20.0,
            Self::Caption => 16.0,
            Self::Title => 28.0,
            Self::Icon | Self::SmallIcon | Self::LargeIcon => self.size(),
        }
    }

    fn is_icon(self) -> bool {
        matches!(self, Self::Icon | Self::SmallIcon | Self::LargeIcon)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Start,
    Center,
    End,
}

/// Measured text that can be drawn repeatedly.
#[derive(Clone)]
pub struct Layout {
    pub inner: IDWriteTextLayout,
    pub width: f32,
    pub height: f32,
}

pub type Bitmap = ID2D1Bitmap1;

pub struct Canvas {
    context: ID2D1DeviceContext,
    swap_chain: IDXGISwapChain1,
    write: IDWriteFactory,
    formats: HashMap<Style, IDWriteTextFormat>,
    brush: ID2D1SolidColorBrush,
    layouts: HashMap<u64, Layout>,
    scale: f32,
    /// Multiplies the opacity of everything drawn.
    pub opacity: f32,
    offset: (f32, f32),
    _composition: IDCompositionDevice,
    _target: IDCompositionTarget,
}

impl Canvas {
    /// The first step, which needs no window yet.
    pub fn create_device() -> Result<IDXGIDevice> {
        unsafe {
            // Software rendering, see docs/adr/0002.
            let mut device = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
            Ok(device.ok_or("无法创建绘图设备")?.cast()?)
        }
    }

    /// Loads the fonts into the factory that the whole process shares.
    pub fn load_fonts() -> Result<()> {
        unsafe {
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            for (style, text) in [
                (Style::Body, "字a"),
                (Style::Strong, "字a"),
                (Style::Icon, "\u{e713}"),
            ] {
                let text: Vec<u16> = text.encode_utf16().collect();
                let format = text_format(&write, style)?;
                let layout = write.CreateTextLayout(&text, &format, 100.0, 100.0)?;
                let mut metrics = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut metrics)?;
            }
            Ok(())
        }
    }

    /// Creates a surface that covers `window`; where nothing is drawn its backdrop shows.
    pub fn new(
        device: IDXGIDevice,
        window: HWND,
        (width, height): (u32, u32),
        scale: f32,
    ) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let description = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            let swap_chain = factory.CreateSwapChainForComposition(&device, &description, None)?;
            let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let context = d2d
                .CreateDevice(&device)?
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            context.SetDpi(96.0 * scale, 96.0 * scale);
            // Colored edges would show on a translucent background.
            context.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = context.CreateSolidColorBrush(&Color::hex(0).d2d(1.0), None)?;

            let composition: IDCompositionDevice = DCompositionCreateDevice(&device)?;
            let target = composition.CreateTargetForHwnd(window, true)?;
            let visual = composition.CreateVisual()?;
            visual.SetContent(&swap_chain)?;
            target.SetRoot(&visual)?;
            composition.Commit()?;

            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut formats = HashMap::new();
            for style in STYLES {
                formats.insert(style, text_format(&write, style)?);
            }
            Ok(Self {
                context,
                swap_chain,
                write,
                formats,
                brush,
                layouts: HashMap::new(),
                scale,
                opacity: 1.0,
                offset: (0.0, 0.0),
                _composition: composition,
                _target: target,
            })
        }
    }

    /// Draws one frame on top of `background`.
    pub fn frame(&mut self, background: Color, draw: impl FnOnce(&mut Self)) -> Result<()> {
        unsafe {
            let surface: IDXGISurface = self.swap_chain.GetBuffer(0)?;
            let properties = D2D1_BITMAP_PROPERTIES1 {
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..self.bitmap_properties()
            };
            let target = self
                .context
                .CreateBitmapFromDxgiSurface(&surface, Some(&properties))?;
            self.context.SetTarget(&target);
            self.context.BeginDraw();
            self.context.Clear(Some(&background.d2d(1.0)));
            self.opacity = 1.0;
            self.set_offset(0.0, 0.0);
            draw(self);
            let result = self.context.EndDraw(None, None);
            self.context.SetTarget(None);
            result?;
            self.swap_chain.Present(0, DXGI_PRESENT(0)).ok()?;
            if self.layouts.len() > 600 {
                self.layouts.clear();
            }
            Ok(())
        }
    }

    fn bitmap_properties(&self) -> D2D1_BITMAP_PROPERTIES1 {
        D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0 * self.scale,
            dpiY: 96.0 * self.scale,
            ..Default::default()
        }
    }

    /// Moves everything drawn from now on, including clips.
    pub fn set_offset(&mut self, x: f32, y: f32) {
        self.offset = (x, y);
        // Whole device pixels keep text sharp.
        let snap = |value: f32| (value * self.scale).round() / self.scale;
        let transform = Matrix3x2 {
            m31: snap(x),
            m32: snap(y),
            ..Matrix3x2::identity()
        };
        unsafe { self.context.SetTransform(&transform) };
    }

    pub fn offset(&self) -> (f32, f32) {
        self.offset
    }

    fn with_color(&self, color: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&color.d2d(self.opacity)) };
        &self.brush
    }

    pub fn fill(&self, area: Rect, radius: f32, color: Color) {
        let shape = D2D1_ROUNDED_RECT {
            rect: area.d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.context
                .FillRoundedRectangle(&shape, self.with_color(color))
        };
    }

    /// Outline that lies completely inside `area`.
    pub fn stroke(&self, area: Rect, radius: f32, color: Color, width: f32) {
        let shape = D2D1_ROUNDED_RECT {
            rect: area.inset(width / 2.0).d2d(),
            radiusX: radius - width / 2.0,
            radiusY: radius - width / 2.0,
        };
        unsafe {
            self.context
                .DrawRoundedRectangle(&shape, self.with_color(color), width, None)
        };
    }

    pub fn clip(&mut self, area: Rect, draw: impl FnOnce(&mut Self)) {
        unsafe {
            self.context
                .PushAxisAlignedClip(&area.d2d(), D2D1_ANTIALIAS_MODE_ALIASED)
        };
        draw(self);
        unsafe { self.context.PopAxisAlignedClip() };
    }

    /// Lays text out with at most `lines` lines; the last one ends in an ellipsis if cut off.
    pub fn layout(&mut self, text: &str, style: Style, width: f32, lines: u32) -> Layout {
        let mut hasher = DefaultHasher::new();
        (text, style, width.to_bits(), lines).hash(&mut hasher);
        let key = hasher.finish();
        if let Some(layout) = self.layouts.get(&key) {
            return layout.clone();
        }
        let layout = self.create_layout(text, style, width, lines);
        self.layouts.insert(key, layout.clone());
        layout
    }

    fn create_layout(&self, text: &str, style: Style, width: f32, lines: u32) -> Layout {
        let units: Vec<u16> = text.encode_utf16().collect();
        let format = &self.formats[&style];
        unsafe {
            // Fails only without memory, where drawing could not continue anyway.
            let height = style.line_height() * lines as f32;
            let inner = self
                .write
                .CreateTextLayout(&units, format, width.max(1.0), f32::MAX)
                .expect("text layout");
            if lines == 1 {
                let _ = inner.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            } else {
                let _ = inner.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK);
            }
            let mut metrics = DWRITE_TEXT_METRICS::default();
            let _ = inner.GetMetrics(&mut metrics);
            let cut = metrics.lineCount > lines || (lines == 1 && metrics.width > width);
            if cut && let Ok(sign) = self.write.CreateEllipsisTrimmingSign(format) {
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                };
                let _ = inner.SetTrimming(&trimming, &sign);
                let _ = inner.SetMaxHeight(height);
            }
            Layout {
                inner,
                width: metrics.width.min(width),
                height: metrics.height.min(height),
            }
        }
    }

    /// Text without trimming that can still be formatted, for the preview.
    pub fn document(&self, text: &str, width: f32) -> Layout {
        self.create_layout(text, Style::Body, width, u32::MAX)
    }

    /// Applies emphasis to a [`document`](Self::document).
    pub fn format(&self, layout: &Layout, runs: &[(usize, usize, Emphasis)], accent: Color) {
        unsafe {
            let link = self.context.CreateSolidColorBrush(&accent.d2d(1.0), None);
            let link: Option<IUnknown> = link.and_then(|brush| brush.cast()).ok();
            for (start, length, emphasis) in runs {
                let range = DWRITE_TEXT_RANGE {
                    startPosition: *start as u32,
                    length: *length as u32,
                };
                if emphasis.bold {
                    let _ = layout
                        .inner
                        .SetFontWeight(DWRITE_FONT_WEIGHT_SEMI_BOLD, range);
                }
                if emphasis.italic {
                    let _ = layout.inner.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, range);
                }
                if emphasis.link {
                    let _ = layout.inner.SetDrawingEffect(link.as_ref(), range);
                }
                if emphasis.heading {
                    let _ = layout.inner.SetFontSize(15.5, range);
                }
            }
        }
    }

    pub fn draw_layout(&self, layout: &Layout, x: f32, y: f32, color: Color) {
        unsafe {
            self.context.DrawTextLayout(
                Vector2 { x, y },
                &layout.inner,
                self.with_color(color),
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
    }

    /// One line of text, centered vertically in `area`. Returns its width.
    pub fn text(
        &mut self,
        text: &str,
        style: Style,
        area: Rect,
        align: Align,
        color: Color,
    ) -> f32 {
        let layout = self.layout(text, style, area.width, 1);
        let x = match align {
            Align::Start => area.x,
            Align::Center => area.x + (area.width - layout.width) / 2.0,
            Align::End => area.right() - layout.width,
        };
        self.draw_layout(
            &layout,
            x,
            area.y + (area.height - layout.height) / 2.0,
            color,
        );
        layout.width
    }

    pub fn icon(&mut self, icon: char, style: Style, area: Rect, color: Color) {
        debug_assert!(style.is_icon());
        self.text(
            icon.encode_utf8(&mut [0; 4]),
            style,
            area,
            Align::Center,
            color,
        );
    }

    pub fn create_bitmap(&self, pixels: &Pixels) -> Result<Bitmap> {
        let size = D2D_SIZE_U {
            width: pixels.width,
            height: pixels.height,
        };
        let data = Some(pixels.data.as_ptr().cast());
        let properties = self.bitmap_properties();
        Ok(unsafe {
            self.context
                .CreateBitmap(size, data, pixels.width * 4, &properties)?
        })
    }

    /// Draws a picture that fills `area`, with rounded corners.
    pub fn bitmap(&self, bitmap: &Bitmap, area: Rect, radius: f32) {
        unsafe {
            let size = bitmap.GetSize();
            let (x, y) = (area.width / size.width, area.height / size.height);
            let transform = Matrix3x2 {
                m11: x,
                m12: 0.0,
                m21: 0.0,
                m22: y,
                m31: area.x,
                m32: area.y,
            };
            let bitmap_brush = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
            };
            let brush = D2D1_BRUSH_PROPERTIES {
                opacity: self.opacity,
                transform,
            };
            let Ok(brush) =
                self.context
                    .CreateBitmapBrush(bitmap, Some(&bitmap_brush), Some(&brush))
            else {
                return;
            };
            let shape = D2D1_ROUNDED_RECT {
                rect: area.d2d(),
                radiusX: radius,
                radiusY: radius,
            };
            self.context.FillRoundedRectangle(&shape, &brush);
        }
    }

    /// Soft shadow around a floating surface, built from nested outlines.
    pub fn shadow(&self, area: Rect, radius: f32, strength: f32) {
        for step in (1..=10).rev() {
            let spread = step as f32 * 1.6;
            let grown = area.inset(-spread).offset(0.0, 3.0);
            self.fill(grown, radius + spread, Color::hex(0).alpha(strength / 10.0));
        }
    }
}

fn text_format(write: &IDWriteFactory, style: Style) -> Result<IDWriteTextFormat> {
    unsafe {
        let family = if style.is_icon() {
            w!("Segoe Fluent Icons")
        } else {
            w!("Segoe UI Variable")
        };
        let weight = match style {
            Style::Strong | Style::Title => DWRITE_FONT_WEIGHT_SEMI_BOLD,
            _ => DWRITE_FONT_WEIGHT_NORMAL,
        };
        let format = write.CreateTextFormat(
            family,
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            style.size(),
            w!("zh-cn"),
        )?;
        if !style.is_icon() {
            // Lines stay equally high when Chinese and Latin fonts are mixed.
            let height = style.line_height();
            format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, height, height * 0.77)?;
        }
        Ok(format)
    }
}

/// Position of text boundaries, in UTF-16 units and pixels.
impl Layout {
    pub fn position(&self, unit: usize) -> (f32, f32) {
        let (mut x, mut y) = (0.0, 0.0);
        let mut metrics = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            let _ =
                self.inner
                    .HitTestTextPosition(unit as u32, false, &mut x, &mut y, &mut metrics);
        }
        (x, y)
    }

    pub fn unit_at(&self, x: f32, y: f32) -> usize {
        let (mut trailing, mut inside) = (BOOL(0), BOOL(0));
        let mut metrics = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            let _ = self
                .inner
                .HitTestPoint(x, y, &mut trailing, &mut inside, &mut metrics);
        }
        let after = if trailing.as_bool() {
            metrics.length
        } else {
            0
        };
        (metrics.textPosition + after) as usize
    }
}
