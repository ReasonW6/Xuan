//! Drawing surface of the panel. All coordinates are device-independent pixels.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::core::{BOOL, IUnknown, Interface, PCWSTR, w};
use windows_numerics::{Matrix3x2, Vector2};

use super::glass::{Desktop, Lean, Lens, Mapping, Pipeline, overlap};
use super::html::Emphasis;
use super::icons::{self, Icon};
use super::recent::Recent;
use super::theme::Theme;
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
    /// Texts on a page of their own.
    Reading,
    /// A short sentence that has such a page for itself.
    Large,
    /// Names of things, a little stronger than [`Body`](Self::Body).
    Medium,
    /// What a page is about, equally strong in all languages.
    Name,
    /// Text of controls.
    Label,
    LabelMedium,
    Caption,
    Heading,
    Title,
    Code,
    /// Code on a page of its own.
    ReadingCode,
}

const STYLES: [Style; 12] = [
    Style::Body,
    Style::Reading,
    Style::Large,
    Style::Medium,
    Style::Name,
    Style::Label,
    Style::LabelMedium,
    Style::Caption,
    Style::Heading,
    Style::Title,
    Style::Code,
    Style::ReadingCode,
];

impl Style {
    pub fn size(self) -> f32 {
        match self {
            Self::Body | Self::Medium => 14.0,
            Self::Reading | Self::Name => 15.0,
            Self::Large => 20.0,
            Self::Label | Self::LabelMedium | Self::ReadingCode => 13.0,
            Self::Caption | Self::Code => 12.0,
            Self::Heading => 16.0,
            Self::Title => 23.0,
        }
    }

    pub fn line_height(self) -> f32 {
        match self {
            Self::Body | Self::Medium | Self::ReadingCode => 21.0,
            Self::Name => 22.0,
            Self::Reading => 25.0,
            Self::Large => 34.0,
            Self::Label | Self::LabelMedium => 20.0,
            Self::Caption => 16.0,
            Self::Code => 18.0,
            Self::Heading => 24.0,
            Self::Title => 34.0,
        }
    }

    fn weight(self) -> DWRITE_FONT_WEIGHT {
        match self {
            Self::Medium | Self::LabelMedium | Self::Heading => DWRITE_FONT_WEIGHT_MEDIUM,
            Self::Name | Self::Title => DWRITE_FONT_WEIGHT_SEMI_BOLD,
            _ => DWRITE_FONT_WEIGHT_NORMAL,
        }
    }
}

/// Colors of single words within a text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ink {
    Link,
    Keyword,
    String,
    Number,
    Comment,
    /// What was searched for, on a color behind it.
    Found,
}

/// How many there are.
pub const INKS: usize = Ink::Found as usize + 1;

/// Which side of a list fades out.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Edge {
    Top,
    Bottom,
}

/// The zones in which lists fade out: their height and how much of it shows nothing at all.
pub const TOP_FADE: (f32, f32) = (16.0, 0.0);
/// High enough that a line of text is not cut in half.
pub const BOTTOM_FADE: (f32, f32) = (24.0, 0.0);
/// Entries end above a message.
pub const MESSAGE_FADE: (f32, f32) = (96.0, 54.0);

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Start,
    Center,
    End,
}

/// A boundary between characters, in UTF-16 units. Where a line is wrapped, the same boundary is
/// behind its last character and before the first one of the next line.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Place {
    pub unit: usize,
    /// Behind the last character of a wrapped line.
    pub ends_line: bool,
}

impl From<usize> for Place {
    fn from(unit: usize) -> Self {
        Self {
            unit,
            ends_line: false,
        }
    }
}

/// Measured text that can be drawn repeatedly.
#[derive(Clone)]
pub struct Layout {
    pub inner: IDWriteTextLayout,
    /// How much of a text with several lines is shown, in units of UTF-16.
    pub shown: usize,
    pub width: f32,
    pub height: f32,
}

pub type Bitmap = ID2D1Bitmap1;

/// One blurred corner of a rounded rectangle; the other parts of a shadow are made from it.
struct Shadow {
    corner: Bitmap,
    margin: f32,
    size: f32,
    /// Length of one of its pixels.
    pixel: f32,
}

/// What is below everything else on the panel.
#[derive(Clone, Copy, PartialEq)]
pub enum Backdrop {
    /// Lies on the material that Windows draws.
    Color(Color),
    /// The panel is a piece of glass itself, with corners this round.
    Glass(f32),
}

/// The panel as a piece of glass. It can be begun before there is a canvas, and is drawn while the
/// rest of the panel is prepared.
pub struct Pane {
    pipeline: Pipeline,
    surface: IDXGISurface,
}

impl Pane {
    pub fn new(
        mut pipeline: Pipeline,
        desktop: &Desktop,
        lens: &Lens,
        size: (u32, u32),
        scale: f32,
    ) -> Result<Self> {
        let place = Mapping {
            factor: scale,
            x: 0.0,
            y: 0.0,
            clip: whole(size),
            opacity: 1.0,
        };
        let surface = pipeline.make_panel(desktop, lens, &place, size)?;
        Ok(Self { pipeline, surface })
    }
}

pub struct Canvas {
    device: IDXGIDevice,
    context: ID2D1DeviceContext,
    swap_chain: IDXGISwapChain1,
    /// In device pixels.
    size: (u32, u32),
    write: IDWriteFactory,
    formats: HashMap<Style, IDWriteTextFormat>,
    brush: ID2D1SolidColorBrush,
    /// Brushes for each [`Ink`], in its order.
    inks: Vec<ID2D1SolidColorBrush>,
    /// All lines have round ends and corners.
    pen: ID2D1StrokeStyle,
    icons: HashMap<Icon, ID2D1PathGeometry>,
    /// By radius, blur and fineness.
    shadows: HashMap<[u32; 3], Shadow>,
    /// For each edge and the two heights in pixels.
    fades: HashMap<(Edge, u32, u32), Bitmap>,
    /// What is behind everything else, and its color.
    backdrop: Option<(Bitmap, Color)>,
    /// What is not there of a round corner, for each corner, and its radius in pixels.
    corners: Option<([Bitmap; 4], u32)>,
    /// Only while glass is drawn.
    glass: Option<Pipeline>,
    /// The panel as a piece of glass, without anything on it.
    panel: Option<Bitmap>,
    stills: HashMap<u64, Bitmap>,
    /// The surface that is drawn on right now, unless that is something else for a moment.
    content: Option<ID3D11Texture2D>,
    /// Whether what is drawn is kept to be drawn later.
    records: bool,
    /// In device pixels.
    clips: Vec<RECT>,
    layouts: Recent<u64, Layout>,
    pub scale: f32,
    /// Multiplies the opacity of everything drawn.
    pub opacity: f32,
    offset: (f32, f32),
    composition: IDCompositionDevice,
    visual: IDCompositionVisual,
    _target: IDCompositionTarget,
    /// How large and how opaque the whole panel is.
    stance: (f32, f32),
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
            // The panel is most likely on a screen like the main one.
            let family = Family::new(&write, GetDpiForSystem() as f32 / 96.0);
            for style in [Style::Body, Style::Medium, Style::Code] {
                let text: Vec<u16> = "字a".encode_utf16().collect();
                let format = text_format(&write, family, style)?;
                let layout = write.CreateTextLayout(&text, &format, 100.0, 100.0)?;
                let mut metrics = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut metrics)?;
            }
            Ok(())
        }
    }

    /// Creates a surface that covers `window`; where nothing is drawn its backdrop shows.
    pub fn new(device: IDXGIDevice, window: HWND, size: (u32, u32), scale: f32) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let description = DXGI_SWAP_CHAIN_DESC1 {
                Width: size.0,
                Height: size.1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                // Glass shows what has been drawn before it.
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT | DXGI_USAGE_SHADER_INPUT,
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
            let inks = (0..INKS)
                .map(|_| context.CreateSolidColorBrush(&Color::hex(0).d2d(1.0), None))
                .collect::<windows::core::Result<_>>()?;
            let stroke = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                ..Default::default()
            };
            let factory: &ID2D1Factory = &d2d;
            let pen = factory.CreateStrokeStyle(&stroke, None)?;

            let composition: IDCompositionDevice = DCompositionCreateDevice(&device)?;
            let target = composition.CreateTargetForHwnd(window, true)?;
            let visual = composition.CreateVisual()?;
            visual.SetContent(&swap_chain)?;
            target.SetRoot(&visual)?;
            composition.Commit()?;

            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let formats = text_formats(&write, scale)?;
            Ok(Self {
                device,
                context,
                swap_chain,
                size,
                write,
                formats,
                brush,
                inks,
                pen,
                icons: HashMap::new(),
                shadows: HashMap::new(),
                fades: HashMap::new(),
                backdrop: None,
                corners: None,
                glass: None,
                panel: None,
                stills: HashMap::new(),
                content: None,
                records: false,
                clips: Vec::new(),
                layouts: Recent::new(600),
                scale,
                opacity: 1.0,
                offset: (0.0, 0.0),
                composition,
                visual,
                _target: target,
                stance: (1.0, 1.0),
            })
        }
    }

    /// Shows the whole panel smaller and fainter from the next frame on, without drawing it anew.
    pub fn set_stance(&mut self, factor: f32, opacity: f32) -> Result<()> {
        if self.stance == (factor, opacity) {
            return Ok(());
        }
        let [width, height] = [self.size.0, self.size.1].map(|size| size as f32 / 2.0);
        unsafe {
            self.visual.SetTransform2(&Matrix3x2 {
                m11: factor,
                m12: 0.0,
                m21: 0.0,
                m22: factor,
                m31: width * (1.0 - factor),
                m32: height * (1.0 - factor),
            })?;
            let effect = self.composition.CreateEffectGroup()?;
            effect.SetOpacity2(opacity)?;
            self.visual.SetEffect(&effect)?;
            self.composition.Commit()?;
        }
        self.stance = (factor, opacity);
        Ok(())
    }

    /// Adapts to the size of the window in device pixels and to its scale.
    pub fn resize(&mut self, size: (u32, u32), scale: f32) -> Result<()> {
        unsafe {
            if scale != self.scale {
                self.scale = scale;
                self.context.SetDpi(96.0 * scale, 96.0 * scale);
                self.formats = text_formats(&self.write, scale)?;
                self.layouts.clear();
                self.shadows.clear();
                self.fades.clear();
                self.backdrop = None;
                // They are as large as they were at the old scale.
                self.stills.clear();
                if let Some(pipeline) = &mut self.glass {
                    pipeline.forget_stills();
                }
            }
            if size != self.size {
                self.swap_chain.ResizeBuffers(
                    0,
                    size.0,
                    size.1,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
                self.size = size;
            }
            Ok(())
        }
    }

    /// Draws one frame with `backdrop` below it.
    pub fn frame(&mut self, backdrop: Backdrop, draw: impl FnOnce(&mut Self)) -> Result<()> {
        unsafe {
            let surface: IDXGISurface = self.swap_chain.GetBuffer(0)?;
            self.content = Some(surface.cast()?);
            let properties = D2D1_BITMAP_PROPERTIES1 {
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..self.bitmap_properties()
            };
            let target = self
                .context
                .CreateBitmapFromDxgiSurface(&surface, Some(&properties))?;
            self.context.SetTarget(&target);
            self.context.BeginDraw();
            self.context.Clear(None);
            self.opacity = 1.0;
            self.set_offset(0.0, 0.0);
            draw(self);
            // Last and below everything: lists have faded out by being erased until now.
            self.set_offset(0.0, 0.0);
            match (backdrop, &self.panel) {
                (Backdrop::Color(color), _) => self.draw_backdrop(color)?,
                (Backdrop::Glass(radius), Some(panel)) => {
                    self.compose(panel, (0.0, 0.0), D2D1_COMPOSITE_MODE_DESTINATION_OVER);
                    self.round_corners(radius)?;
                }
                _ => {}
            }
            let result = self.context.EndDraw(None, None);
            self.context.SetTarget(None);
            self.content = None;
            result?;
            self.swap_chain.Present(0, DXGI_PRESENT(0)).ok()?;
            if let Some(pipeline) = &mut self.glass {
                pipeline.retain_stills();
                self.stills.retain(|name, _| pipeline.has_still(*name));
            }
            self.layouts.end_frame();
            Ok(())
        }
    }

    /// The last frame.
    #[cfg(test)]
    pub fn shown(&self) -> Pixels {
        unsafe {
            let shown = self.swap_chain.GetBuffer(1).unwrap();
            super::glass::tests::read(&self.device.cast().unwrap(), &shown).unwrap()
        }
    }

    fn draw_backdrop(&mut self, backdrop: Color) -> Result<()> {
        let (width, height) = self.size;
        let fits = |(bitmap, color): &(Bitmap, Color)| {
            let size = unsafe { bitmap.GetPixelSize() };
            *color == backdrop && size.width >= width && size.height >= height
        };
        if !self.backdrop.as_ref().is_some_and(fits) {
            let pixels = paint_backdrop(backdrop, roomy(width), roomy(height));
            self.backdrop = Some((self.create_bitmap(&pixels)?, backdrop));
        }
        if let Some((bitmap, _)) = &self.backdrop {
            self.compose(bitmap, (0.0, 0.0), D2D1_COMPOSITE_MODE_DESTINATION_OVER);
        }
        Ok(())
    }

    /// Makes what is outside of the corners of the panel transparent.
    fn round_corners(&mut self, radius: f32) -> Result<()> {
        let length = (radius * self.scale).round() as u32;
        if length == 0 {
            return Ok(());
        }
        let made = self.corners.as_ref().map(|(_, length)| *length);
        if made != Some(length) {
            let paint = |right, below| self.create_bitmap(&paint_corner(length, right, below));
            let corners = [
                paint(false, false)?,
                paint(true, false)?,
                paint(false, true)?,
                paint(true, true)?,
            ];
            self.corners = Some((corners, length));
        }
        if let Some((corners, _)) = &self.corners {
            let [right, below] =
                [self.size.0, self.size.1].map(|size| (size as f32 - length as f32) / self.scale);
            let places = [(0.0, 0.0), (right, 0.0), (0.0, below), (right, below)];
            for (corner, place) in corners.iter().zip(places) {
                self.compose(corner, place, D2D1_COMPOSITE_MODE_DESTINATION_OUT);
            }
        }
        Ok(())
    }

    /// Makes the panel a piece of glass that lies on the desktop, or stops that.
    pub fn set_panel(&mut self, glass: Option<(&Desktop, &Lens)>) -> Result<()> {
        let Some((desktop, lens)) = glass else {
            (self.panel, self.glass) = (None, None);
            self.stills.clear();
            return Ok(());
        };
        let pipeline = match self.glass.take() {
            Some(pipeline) => pipeline,
            None => Pipeline::new(&self.device)?,
        };
        self.set_pane(Pane::new(pipeline, desktop, lens, self.size, self.scale)?)
    }

    /// Replaces the picture of the panel by one that was painted for the same size.
    pub fn update_panel(&mut self, pixels: &Pixels) {
        if let Some(pipeline) = &mut self.glass
            && (pixels.width, pixels.height) == self.size
        {
            pipeline.update_panel(pixels);
        }
    }

    /// The panel stays as it is now, so what lies on it should fit exactly.
    pub fn settle_panel(&mut self) {
        if let Some(pipeline) = &mut self.glass {
            pipeline.catch_up(self.size);
        }
    }

    pub fn set_pane(&mut self, pane: Pane) -> Result<()> {
        let properties = self.bitmap_properties();
        self.panel = Some(unsafe {
            self.context
                .CreateBitmapFromDxgiSurface(&pane.surface, Some(&properties))?
        });
        self.glass = Some(pane.pipeline);
        Ok(())
    }

    /// Draws a piece of glass over everything drawn so far.
    pub fn glass(&mut self, lens: &Lens) {
        let transform = self.transform();
        let place = Mapping {
            factor: transform.m11 * self.scale,
            x: transform.m31 * self.scale,
            y: transform.m32 * self.scale,
            clip: self.clips.last().copied().unwrap_or(whole(self.size)),
            opacity: self.opacity,
        };
        if let (Some(pipeline), Some(content)) = (&mut self.glass, &self.content) {
            let _ = unsafe { self.context.Flush(None, None) };
            // Without memory nothing else could be drawn either.
            let _ = pipeline.draw(content, self.size, lens, &place);
        }
    }

    /// The same for glass that lies on nothing but the panel, which is only drawn anew when it
    /// changes. `name` tells it apart from others.
    pub fn still_glass(&mut self, name: u64, lens: &Lens) {
        if self.content.is_none() || self.panel.is_none() {
            return;
        }
        let transform = self.transform();
        let place = Mapping {
            factor: transform.m11 * self.scale,
            x: transform.m31 * self.scale,
            y: transform.m32 * self.scale,
            clip: whole(self.size),
            opacity: 1.0,
        };
        let Some(pipeline) = &mut self.glass else {
            return;
        };
        let begin = || {
            let _ = unsafe { self.context.Flush(None, None) };
        };
        let Ok((picture, at)) = pipeline.draw_still(name, lens, &place, self.size, begin) else {
            return;
        };
        if let Some(picture) = picture {
            let properties = self.bitmap_properties();
            let bitmap = unsafe {
                self.context
                    .CreateBitmapFromDxgiSurface(&picture, Some(&properties))
            };
            let Ok(bitmap) = bitmap else { return };
            self.stills.insert(name, bitmap);
        }
        let Some(bitmap) = self.stills.get(&name) else {
            return;
        };
        unsafe {
            let size = bitmap.GetSize();
            let [x, y] = [at.0, at.1].map(|at| at as f32 / self.scale);
            self.context.SetTransform(&Matrix3x2::identity());
            self.context.DrawBitmap(
                bitmap,
                Some(&rect(x, y, size.width, size.height).d2d()),
                self.opacity,
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
                None,
            );
            self.context.SetTransform(&transform);
        }
    }

    /// Bends everything drawn so far.
    pub fn lean(&mut self, lean: &Lean) {
        if let (Some(pipeline), Some(content)) = (&mut self.glass, &self.content) {
            let _ = unsafe { self.context.Flush(None, None) };
            let _ = pipeline.lean(content, self.size, lean, self.scale);
        }
    }

    /// Draws something out of focus. No glass can be in it.
    pub fn blurred(&mut self, blur: f32, draw: impl FnOnce(&mut Self)) {
        if blur * self.scale < 0.2 {
            draw(self);
            return;
        }
        self.draw_apart(blur, None, draw);
    }

    /// The same for something that is only seen in an area with round corners.
    pub fn masked(&mut self, area: Rect, radius: f32, blur: f32, draw: impl FnOnce(&mut Self)) {
        self.draw_apart(blur, Some((area, radius)), draw);
    }

    fn draw_apart(&mut self, blur: f32, mask: Option<(Rect, f32)>, draw: impl FnOnce(&mut Self)) {
        let content = self.content.take();
        let result = unsafe { self.record(draw) }
            .and_then(|list| unsafe { self.draw_record(&list, blur, mask) });
        self.content = content;
        // The rest of the frame is worth more than this part of it.
        let _ = result;
    }

    unsafe fn record(&mut self, draw: impl FnOnce(&mut Self)) -> Result<ID2D1CommandList> {
        unsafe {
            let target = self.context.GetTarget()?;
            let list = self.context.CreateCommandList()?;
            self.context.SetTarget(&list);
            let before = std::mem::replace(&mut self.records, true);
            draw(self);
            self.records = before;
            self.context.SetTarget(&target);
            list.Close()?;
            Ok(list)
        }
    }

    unsafe fn draw_record(
        &mut self,
        list: &ID2D1CommandList,
        blur: f32,
        mask: Option<(Rect, f32)>,
    ) -> Result<()> {
        unsafe {
            let mut image: ID2D1Image = list.cast()?;
            if blur * self.scale >= 0.2 {
                let effect = self.context.CreateEffect(&CLSID_D2D1GaussianBlur)?;
                effect.SetInput(0, list, true);
                effect.SetValue(
                    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                    D2D1_PROPERTY_TYPE_FLOAT,
                    &blur.to_ne_bytes(),
                )?;
                image = effect.GetOutput()?;
            }
            let transform = self.transform();
            let Some((area, radius)) = mask else {
                self.context.SetTransform(&Matrix3x2::identity());
                self.context.DrawImage(
                    &image,
                    None,
                    None,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER,
                );
                self.context.SetTransform(&transform);
                return Ok(());
            };
            // It was recorded where it belongs, while the mask is still to be moved there.
            let area = rect(
                area.x * transform.m11 + transform.m31,
                area.y * transform.m22 + transform.m32,
                area.width * transform.m11,
                area.height * transform.m22,
            );
            let source = D2D1_IMAGE_BRUSH_PROPERTIES {
                sourceRectangle: area.d2d(),
                interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
                ..Default::default()
            };
            let place = D2D1_BRUSH_PROPERTIES {
                opacity: 1.0,
                transform: Matrix3x2 {
                    m31: area.x,
                    m32: area.y,
                    ..Matrix3x2::identity()
                },
            };
            let brush = self
                .context
                .CreateImageBrush(&image, &source, Some(&place))?;
            let radius = radius * transform.m11;
            let shape = D2D1_ROUNDED_RECT {
                rect: area.d2d(),
                radiusX: radius,
                radiusY: radius,
            };
            self.context.SetTransform(&Matrix3x2::identity());
            self.context.FillRoundedRectangle(&shape, &brush);
            self.context.SetTransform(&transform);
            Ok(())
        }
    }

    fn transform(&self) -> Matrix3x2 {
        let mut transform = Matrix3x2::default();
        unsafe { self.context.GetTransform(&mut transform) };
        transform
    }

    fn compose(&self, bitmap: &Bitmap, (x, y): (f32, f32), mode: D2D1_COMPOSITE_MODE) {
        unsafe {
            self.context.DrawImage(
                bitmap,
                Some(&Vector2 { x, y }),
                None,
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                mode,
            );
        }
    }

    /// Lets what was drawn so far fade out within `height` before an `edge` of `area`, the last
    /// part of which is `empty`. `strength` is 0 to 1.
    pub fn fade_edge(
        &mut self,
        area: Rect,
        edge: Edge,
        (height, empty): (f32, f32),
        strength: f32,
    ) {
        if strength <= 0.0 {
            return;
        }
        let width = (area.width * self.scale).ceil() as u32;
        let [rows, empty] = [height, empty].map(|length| (length * self.scale).round() as u32);
        let key = (edge, rows, empty);
        let fits = |fade: &Bitmap| unsafe { fade.GetPixelSize() }.width >= width;
        if !self.fades.get(&key).is_some_and(fits) {
            let Ok(fade) = self.create_bitmap(&paint_fade(edge, roomy(width), rows, empty)) else {
                return;
            };
            self.fades.insert(key, fade);
        }
        // A weaker fade is one that has moved partly out of the area.
        let hidden = height * (1.0 - strength.min(1.0));
        let y = match edge {
            Edge::Top => area.y - hidden,
            Edge::Bottom => area.bottom() - height + hidden,
        };
        // Lists begin within a pixel at some scales, and that one has to fade as well.
        let y = (y * self.scale).floor() / self.scale;
        let fade = &self.fades[&key];
        self.compose(fade, (area.x, y), D2D1_COMPOSITE_MODE_DESTINATION_OUT);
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

    /// Draws enlarged or shrunk around `center`, for things that pop up.
    pub fn zoom(&mut self, factor: f32, center: (f32, f32), draw: impl FnOnce(&mut Self)) {
        self.deform((factor, factor), center, (0.0, 0.0), draw);
    }

    /// The same with a factor for each direction, and moved by `shift`.
    pub fn deform(
        &mut self,
        (across, down): (f32, f32),
        center: (f32, f32),
        shift: (f32, f32),
        draw: impl FnOnce(&mut Self),
    ) {
        if (across, down) == (1.0, 1.0) && shift == (0.0, 0.0) {
            return draw(self);
        }
        let before = self.transform();
        let transform = Matrix3x2 {
            m11: across * before.m11,
            m12: 0.0,
            m21: 0.0,
            m22: down * before.m22,
            m31: (center.0 * (1.0 - across) + shift.0) * before.m11 + before.m31,
            m32: (center.1 * (1.0 - down) + shift.1) * before.m22 + before.m32,
        };
        unsafe { self.context.SetTransform(&transform) };
        draw(self);
        unsafe { self.context.SetTransform(&before) };
    }

    /// Moves the edges of an area to whole device pixels, which keeps thin lines sharp.
    pub fn snap(&self, area: Rect) -> Rect {
        let (x, y) = self.offset;
        let snap = |value: f32, offset: f32| {
            let offset = (offset * self.scale).round() / self.scale;
            ((value + offset) * self.scale).round() / self.scale - offset
        };
        let (left, top) = (snap(area.x, x), snap(area.y, y));
        rect(
            left,
            top,
            snap(area.right(), x) - left,
            snap(area.bottom(), y) - top,
        )
    }

    pub fn set_inks(&self, theme: &Theme) {
        for (brush, color) in self.inks.iter().zip(theme.inks) {
            unsafe { brush.SetColor(&color.d2d(1.0)) };
        }
    }

    fn with_color(&self, color: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&color.d2d(self.opacity)) };
        &self.brush
    }

    pub fn fill(&self, area: Rect, radius: f32, color: Color) {
        let radius = radius.min(area.width / 2.0).min(area.height / 2.0);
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
        let radius = radius.min(area.width / 2.0).min(area.height / 2.0);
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

    /// A line through all points with round ends and corners. Only looks right if it is opaque.
    pub fn line(&self, points: &[(f32, f32)], width: f32, color: Color) {
        let point = |(x, y): (f32, f32)| Vector2 { x, y };
        let brush = self.with_color(color);
        for index in 0..points.len().max(2) - 1 {
            let Some(from) = points.get(index) else {
                return;
            };
            let to = points.get(index + 1).unwrap_or(from);
            unsafe {
                self.context
                    .DrawLine(point(*from), point(*to), brush, width, &self.pen);
            }
        }
    }

    pub fn clip(&mut self, area: Rect, draw: impl FnOnce(&mut Self)) {
        let transform = self.transform();
        let pixel = |value: f32, offset: f32| {
            ((value * transform.m11 + offset) * self.scale).round() as i32
        };
        let inside = RECT {
            left: pixel(area.x, transform.m31),
            top: pixel(area.y, transform.m32),
            right: pixel(area.right(), transform.m31),
            bottom: pixel(area.bottom(), transform.m32),
        };
        let outer = self.clips.last().copied().unwrap_or(whole(self.size));
        self.clips.push(overlap(inside, outer));
        unsafe {
            self.context
                .PushAxisAlignedClip(&area.d2d(), D2D1_ANTIALIAS_MODE_ALIASED)
        };
        draw(self);
        unsafe { self.context.PopAxisAlignedClip() };
        self.clips.pop();
    }

    /// Lays text out with at most `lines` lines; the last one ends in an ellipsis if cut off.
    pub fn layout(&mut self, text: &str, style: Style, width: f32, lines: u32) -> Layout {
        let mut hasher = DefaultHasher::new();
        (text, style, width.to_bits(), lines).hash(&mut hasher);
        let key = hasher.finish();
        if let Some(layout) = self.layouts.get(&key) {
            return layout.clone();
        }
        let layout = self.create_layout(text, style, width, lines, lines > 1);
        self.layouts.insert(key, layout.clone());
        layout
    }

    /// A layout in which some parts, given in UTF-16 units, are what was searched for.
    pub fn layout_with(
        &mut self,
        text: &str,
        style: Style,
        width: f32,
        lines: u32,
        parts: &[(usize, usize)],
    ) -> Layout {
        if parts.is_empty() {
            return self.layout(text, style, width, lines);
        }
        let mut hasher = DefaultHasher::new();
        (text, style, width.to_bits(), lines, parts).hash(&mut hasher);
        let key = hasher.finish();
        if let Some(layout) = self.layouts.get(&key) {
            return layout.clone();
        }
        let layout = self.create_layout(text, style, width, lines, lines > 1);
        for (from, to) in parts {
            self.color_range(&layout, *from, to - from, Ink::Found);
        }
        self.layouts.insert(key, layout.clone());
        layout
    }

    /// Source code with colored words. Its lines are cut off instead of wrapped.
    pub fn code(&mut self, text: &str, width: f32, lines: u32) -> Layout {
        let mut hasher = DefaultHasher::new();
        ("code", text, width.to_bits(), lines).hash(&mut hasher);
        let key = hasher.finish();
        if let Some(layout) = self.layouts.get(&key) {
            return layout.clone();
        }
        let layout = self.create_layout(text, Style::Code, width, lines, false);
        self.colorize(&layout, text);
        self.layouts.insert(key, layout.clone());
        layout
    }

    /// Source code of any length, wrapped, for the preview.
    pub fn code_document(&self, text: &str, width: f32) -> Layout {
        let layout = self.create_layout(text, Style::ReadingCode, width, u32::MAX, true);
        self.colorize(&layout, text);
        layout
    }

    fn colorize(&self, layout: &Layout, text: &str) {
        for (start, length, ink) in super::look::highlight(text) {
            self.color_range(layout, start, length, ink);
        }
    }

    pub fn color_range(&self, layout: &Layout, start: usize, length: usize, ink: Ink) {
        let range = DWRITE_TEXT_RANGE {
            startPosition: start as u32,
            length: length as u32,
        };
        let brush: Option<IUnknown> = self.inks[ink as usize].cast().ok();
        unsafe {
            let _ = layout.inner.SetDrawingEffect(brush.as_ref(), range);
        }
    }

    fn create_layout(
        &self,
        text: &str,
        style: Style,
        width: f32,
        lines: u32,
        wrap: bool,
    ) -> Layout {
        let units: Vec<u16> = text.encode_utf16().collect();
        // Next to normal Chinese, stronger Latin letters would make the end of a name stand out.
        let is_chinese = |character| ('\u{2e80}'..='\u{9fff}').contains(&character);
        let is_mixed = Family::is_yahei(self.scale) && text.contains(is_chinese);
        let style = match style {
            Style::Medium if is_mixed => Style::Body,
            Style::LabelMedium if is_mixed => Style::Label,
            style => style,
        };
        let format = &self.formats[&style];
        let create = |units: &[u16]| unsafe {
            // Fails only without memory, where drawing could not continue anyway.
            let inner = self
                .write
                .CreateTextLayout(units, format, width.max(1.0), f32::MAX)
                .expect("text layout");
            let _ = inner.SetWordWrapping(if wrap {
                DWRITE_WORD_WRAPPING_EMERGENCY_BREAK
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            });
            inner
        };
        unsafe {
            let height = style.line_height() * lines as f32;
            let mut inner = create(&units);
            let mut units_shown = units.len();
            let mut metrics = DWRITE_TEXT_METRICS::default();
            let _ = inner.GetMetrics(&mut metrics);
            // Widths that were measured before may come back with a rounding error.
            let cut = metrics.lineCount > lines || (!wrap && metrics.width > width + 0.05);
            if lines > 1 && metrics.lineCount > lines {
                // Windows adds no ellipsis to a line that ends on its own, as if that was all.
                let mut all = vec![DWRITE_LINE_METRICS::default(); metrics.lineCount as usize];
                let _ = inner.GetLineMetrics(Some(&mut all), &mut 0);
                let shown = all
                    .iter()
                    .take(lines as usize)
                    .map(|line| line.length as usize);
                let mut shown =
                    String::from_utf16_lossy(&units[..shown.sum::<usize>().min(units.len())]);
                loop {
                    // Punctuation of Chinese is as wide as a character, which would leave a gap.
                    // Behind code an ellipsis would look like a part of it.
                    let ends = |end: char| {
                        end.is_whitespace() || (wrap && "，。、；：！？·,;:".contains(end))
                    };
                    shown.truncate(shown.trim_end_matches(ends).len());
                    let ending = if wrap { "…" } else { "" };
                    let whole = format!("{shown}{ending}");
                    inner = create(&whole.encode_utf16().collect::<Vec<_>>());
                    let _ = inner.GetMetrics(&mut metrics);
                    // As much stays as there is room for beside the ellipsis.
                    if metrics.lineCount <= lines || shown.pop().is_none() {
                        break;
                    }
                }
                units_shown = shown.encode_utf16().count();
            }
            if cut && let Ok(sign) = self.write.CreateEllipsisTrimmingSign(format) {
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                };
                let _ = inner.SetTrimming(&trimming, &sign);
                let _ = inner.SetMaxHeight(height);
                if lines == 1 {
                    // What follows the text stands close to the ellipsis.
                    let _ = inner.GetMetrics(&mut metrics);
                }
            }
            Layout {
                inner,
                shown: units_shown,
                width: metrics.width.min(width),
                height: metrics.height.min(height),
            }
        }
    }

    /// Text without trimming that can still be formatted, for the preview.
    pub fn document(&self, text: &str, style: Style, width: f32) -> Layout {
        self.create_layout(text, style, width, u32::MAX, true)
    }

    /// Applies emphasis to a [`document`](Self::document).
    pub fn format(&self, layout: &Layout, runs: &[(usize, usize, Emphasis)]) {
        unsafe {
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
                    self.color_range(layout, *start, *length, Ink::Link);
                }
                if emphasis.heading {
                    let _ = layout.inner.SetFontSize(17.0, range);
                }
            }
        }
    }

    pub fn draw_layout(&self, layout: &Layout, x: f32, y: f32, color: Color) {
        // Direct2D leaves out text that is enlarged and clipped if it draws it later. A layout ends
        // after its last line anyway.
        let mut options = D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT;
        if !self.records {
            options |= D2D1_DRAW_TEXT_OPTIONS_CLIP;
        }
        unsafe {
            for ink in &self.inks {
                ink.SetOpacity(self.opacity);
            }
            self.context.DrawTextLayout(
                Vector2 { x, y },
                &layout.inner,
                self.with_color(color),
                options,
            );
        }
    }

    /// Like [`layout`](Self::layout), with the first `length` units as a heading.
    pub fn headed(
        &mut self,
        text: &str,
        style: Style,
        width: f32,
        lines: u32,
        length: usize,
    ) -> Layout {
        let mut hasher = DefaultHasher::new();
        ("headed", text, style, width.to_bits(), lines, length).hash(&mut hasher);
        let key = hasher.finish();
        if let Some(layout) = self.layouts.get(&key) {
            return layout.clone();
        }
        let layout = self.create_layout(text, style, width, lines, lines > 1);
        let range = DWRITE_TEXT_RANGE {
            startPosition: 0,
            length: length as u32,
        };
        unsafe {
            let _ = layout
                .inner
                .SetFontWeight(DWRITE_FONT_WEIGHT_SEMI_BOLD, range);
        }
        self.layouts.insert(key, layout.clone());
        layout
    }

    /// Marks parts of a text that is drawn at this place, given in UTF-16 units.
    pub fn mark(&self, layout: &Layout, x: f32, y: f32, parts: &[(usize, usize)], color: Color) {
        let visible = rect(0.0, 0.0, layout.width, layout.height);
        for (from, to) in parts {
            for area in layout.areas(*from, *to) {
                let area = area.intersect(&visible);
                if area.width > 0.0 && area.height > 0.0 {
                    // Less high than the line, so that marks above each other stay apart.
                    let less = (area.height * 0.08).max(0.5);
                    let (top, height) = (y + area.y + less, area.height - 2.0 * less);
                    let area = rect(x + area.x - 1.0, top, area.width + 2.0, height);
                    self.fill(self.snap(area), 2.0, color);
                }
            }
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
        // Small characters are blurred between two pixels.
        let x = self.snap(rect(x, 0.0, 0.0, 0.0)).x;
        self.draw_layout(
            &layout,
            x,
            area.y + (area.height - layout.height) / 2.0,
            color,
        );
        layout.width
    }

    /// Draws an icon centered in `area`, `size` pixels large.
    /// The width of a line in whole pixels, which keeps both of its sides sharp.
    pub fn crisp(&self, width: f32) -> f32 {
        (width * self.scale).round().max(1.0) / self.scale
    }

    pub fn icon(&mut self, icon: Icon, size: f32, area: Rect, color: Color) {
        self.draw_icon(icon, size, area, color, (false, 0.0));
    }

    /// An icon of something that is `on` from 0 to 1. It is filled then, and stands upright.
    pub fn switch_icon(
        &mut self,
        icon: Icon,
        size: f32,
        area: Rect,
        [line, fill]: [Color; 2],
        on: f32,
    ) {
        let angle = icon.tilt() * (1.0 - on);
        self.draw_icon(icon, size, area, line, (false, angle));
        if on > 0.0 {
            self.draw_icon(icon, size, area, fill.fade(on), (true, angle));
        }
    }

    /// `angle` is how far it is turned clockwise around its middle, in degrees.
    fn draw_icon(
        &mut self,
        icon: Icon,
        size: f32,
        area: Rect,
        color: Color,
        (filled, angle): (bool, f32),
    ) {
        if !self.icons.contains_key(&icon) {
            let geometry = unsafe {
                self.context
                    .GetFactory()
                    .and_then(|factory| icons::geometry(&factory, icon.path()))
            };
            let Ok(geometry) = geometry else { return };
            self.icons.insert(icon, geometry);
        }
        let geometry = &self.icons[&icon];
        let factor = size / icons::GRID;
        let snap = |value: f32| (value * self.scale).round() / self.scale;
        let mut before = Matrix3x2::default();
        unsafe {
            self.context.GetTransform(&mut before);
            let (x, y) = (
                snap(area.x + (area.width - size) / 2.0),
                snap(area.y + (area.height - size) / 2.0),
            );
            let (sin, cos) = angle.to_radians().sin_cos();
            let (across, down) = (before.m11 * factor, before.m22 * factor);
            let middle = icons::GRID / 2.0;
            let transform = Matrix3x2 {
                m11: across * cos,
                m12: down * sin,
                m21: -across * sin,
                m22: down * cos,
                m31: across * middle * (1.0 - cos + sin) + before.m11 * x + before.m31,
                m32: down * middle * (1.0 - cos - sin) + before.m22 * y + before.m32,
            };
            self.context.SetTransform(&transform);
            let brush = self.with_color(color);
            if filled || icon.is_solid() {
                self.context.FillGeometry(geometry, brush, None);
            }
            if !icon.is_solid() {
                // Lines get thicker more slowly than icons get larger.
                let width = (1.0 + size * 0.03) / factor;
                self.context.DrawGeometry(geometry, brush, width, &self.pen);
            }
            self.context.SetTransform(&before);
        }
    }

    pub fn create_bitmap(&self, pixels: &Pixels) -> Result<Bitmap> {
        self.create_bitmap_with(pixels, self.scale)
    }

    fn create_bitmap_with(&self, pixels: &Pixels, scale: f32) -> Result<Bitmap> {
        let size = D2D_SIZE_U {
            width: pixels.width,
            height: pixels.height,
        };
        let data = Some(pixels.data.as_ptr().cast());
        let properties = D2D1_BITMAP_PROPERTIES1 {
            dpiX: 96.0 * scale,
            dpiY: 96.0 * scale,
            ..self.bitmap_properties()
        };
        Ok(unsafe {
            self.context
                .CreateBitmap(size, data, pixels.width * 4, &properties)?
        })
    }

    /// Draws a picture that fills `area` and may be distorted, with rounded corners.
    pub fn bitmap(&self, bitmap: &Bitmap, area: Rect, radius: f32) {
        self.part(bitmap, area, area, radius);
    }

    /// Draws the middle of a picture so that it fills `area` without being distorted.
    pub fn cover(&self, bitmap: &Bitmap, area: Rect, radius: f32) {
        let size = unsafe { bitmap.GetSize() };
        let factor = (area.width / size.width).max(area.height / size.height);
        let (width, height) = (size.width * factor, size.height * factor);
        let whole = rect(
            area.x + (area.width - width) / 2.0,
            area.y + (area.height - height) / 2.0,
            width,
            height,
        );
        self.part(bitmap, whole, area, radius);
    }

    /// Draws the part `visible` of a picture that covers `area`.
    pub fn part(&self, bitmap: &Bitmap, area: Rect, visible: Rect, radius: f32) {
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
                rect: visible.d2d(),
                radiusX: radius,
                radiusY: radius,
            };
            self.context.FillRoundedRectangle(&shape, &brush);
        }
    }

    /// Soft shadow of a floating surface. `blur` is how far it spreads.
    pub fn shadow(&mut self, area: Rect, radius: f32, blur: f32, strength: f32) {
        self.draw_shadow(area, radius, blur, strength, self.scale);
    }

    /// The same for surfaces that change their size all the time. The shadow is painted with only
    /// as many pixels as its blur needs, and in steps of the radius that nobody can tell apart.
    pub fn moving_shadow(&mut self, area: Rect, radius: f32, blur: f32, strength: f32) {
        const STEP: f32 = 4.0;
        let radius = radius.min(area.width.min(area.height) / 2.0);
        let radius = (radius / STEP).round() * STEP;
        // The bell curve then falls off within a few pixels.
        let scale = self.scale.min(5.0 / blur);
        self.draw_shadow(area, radius, blur, strength, scale);
    }

    /// `fineness` is how many pixels of the shadow there are for one of the user interface.
    fn draw_shadow(&mut self, area: Rect, radius: f32, blur: f32, strength: f32, fineness: f32) {
        let key = [radius, blur, fineness].map(f32::to_bits);
        if !self.shadows.contains_key(&key) {
            let (pixels, margin, size) = paint_shadow(radius, blur, fineness);
            let Ok(corner) = self.create_bitmap_with(&pixels, fineness) else {
                return;
            };
            let shadow = Shadow {
                corner,
                margin,
                size,
                pixel: 1.0 / fineness,
            };
            self.shadows.insert(key, shadow);
        }
        let Shadow {
            corner,
            margin,
            size,
            pixel,
        } = &self.shadows[&key];
        let mode = if fineness == self.scale {
            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR
        } else {
            D2D1_INTERPOLATION_MODE_LINEAR
        };
        let snap = |value: f32| (value * self.scale).round() / self.scale;
        let area = rect(
            snap(area.x),
            snap(area.y),
            snap(area.width),
            snap(area.height),
        )
        .inset(-margin);
        // Small surfaces use less of the corner.
        let (w, h) = (
            size.min(snap(area.width / 2.0)),
            size.min(snap(area.height / 2.0)),
        );
        // Half of an odd number of pixels is rounded up, and the other side gets the rest.
        let (right, below) = (w.min(area.width - w), h.min(area.height - h));
        let columns = [
            (area.x, w, false),
            (area.x + w, area.width - w - right, true),
            (area.right() - right, right, false),
        ];
        let rows = [
            (area.y, h, false),
            (area.y + h, area.height - h - below, true),
            (area.bottom() - below, below, false),
        ];
        let mut before = Matrix3x2::default();
        unsafe { self.context.GetTransform(&mut before) };
        for (row, (y, height, stretch_y)) in rows.into_iter().enumerate() {
            for (column, (x, width, stretch_x)) in columns.into_iter().enumerate() {
                // Less than half a pixel is only a rounding error.
                if width * self.scale < 0.5 || height * self.scale < 0.5 {
                    continue;
                }
                let (w, h) = (
                    if stretch_x { w } else { width },
                    if stretch_y { h } else { height },
                );
                let source = D2D_RECT_F {
                    left: if stretch_x { (w - pixel).max(0.0) } else { 0.0 },
                    top: if stretch_y { (h - pixel).max(0.0) } else { 0.0 },
                    right: w,
                    bottom: h,
                };
                // The other corners are mirrored.
                let (sx, sy) = (
                    if column == 2 { -1.0 } else { 1.0 },
                    if row == 2 { -1.0 } else { 1.0 },
                );
                let transform = Matrix3x2 {
                    m11: before.m11 * sx,
                    m12: 0.0,
                    m21: 0.0,
                    m22: before.m22 * sy,
                    m31: before.m31 + before.m11 * if sx < 0.0 { 2.0 * x + width } else { 0.0 },
                    m32: before.m32 + before.m22 * if sy < 0.0 { 2.0 * y + height } else { 0.0 },
                };
                unsafe {
                    self.context.SetTransform(&transform);
                    self.context.DrawBitmap(
                        corner,
                        Some(&rect(x, y, width, height).d2d()),
                        strength * self.opacity,
                        mode,
                        Some(&source),
                        None,
                    );
                }
            }
        }
        unsafe { self.context.SetTransform(&before) };
    }
}

/// Surfaces are a little larger than necessary, so that few are made while the panel grows.
fn roomy(length: u32) -> u32 {
    length.next_multiple_of(256)
}

fn whole((width, height): (u32, u32)) -> RECT {
    RECT {
        left: 0,
        top: 0,
        right: width as i32,
        bottom: height as i32,
    }
}

/// What is outside of a corner this round.
fn paint_corner(length: u32, right: bool, below: bool) -> Pixels {
    let radius = length as f32;
    let mut data = Vec::with_capacity((length * length) as usize * 4);
    for y in 0..length {
        for x in 0..length {
            // From the middle of the circle.
            let away = |place: u32, mirrored: bool| {
                let place = if mirrored { length - 1 - place } else { place };
                radius - (place as f32 + 0.5)
            };
            let distance = away(x, right).hypot(away(y, below)) - radius;
            let outside = (distance + 0.5).clamp(0.0, 1.0);
            data.extend([0, 0, 0, (outside * 255.0).round() as u8]);
        }
    }
    Pixels {
        width: length,
        height: length,
        data,
    }
}

fn paint_backdrop(color: Color, width: u32, height: u32) -> Pixels {
    let channel = |value: f32| (value * color.a * 255.0).round() as u8;
    let pixel = [color.b, color.g, color.r, 1.0].map(channel);
    Pixels {
        width,
        height,
        data: pixel.repeat(width as usize * height as usize),
    }
}

fn paint_fade(edge: Edge, width: u32, height: u32, empty: u32) -> Pixels {
    let mut data = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        let inside = match edge {
            Edge::Top => y,
            Edge::Bottom => height - 1 - y,
        };
        let inside = (inside as f32 + 0.5 - empty as f32) / (height - empty) as f32;
        let inside = inside.max(0.0);
        let erased = 1.0 - inside * inside * (3.0 - 2.0 * inside);
        for _ in 0..width {
            data.extend([0, 0, 0, (erased * 255.0) as u8]);
        }
    }
    Pixels {
        width,
        height,
        data,
    }
}

/// The top left corner of a blurred rounded rectangle, how far it reaches outside, and its size.
pub fn paint_shadow(radius: f32, blur: f32, scale: f32) -> (Pixels, f32, f32) {
    let sigma = blur / 2.0 * scale;
    let radius = radius * scale;
    let margin = (blur * 1.4 * scale).ceil();
    let length = margin + (radius + blur * scale).ceil();
    // Logistic curve close to the integral of the bell curve.
    let covered = |x: f32| 1.0 / (1.0 + (-1.7 * x / sigma).exp());
    const SAMPLES: i32 = 12;
    let mut data = Vec::with_capacity((length * length) as usize * 4);
    for row in 0..length as u32 {
        for column in 0..length as u32 {
            let (x, y) = (column as f32 + 0.5 - margin, row as f32 + 0.5 - margin);
            let (mut sum, mut total) = (0.0, 0.0);
            for sample in -SAMPLES..=SAMPLES {
                let shift = sample as f32 / SAMPLES as f32 * 2.6 * sigma;
                let weight = (-shift * shift / (2.0 * sigma * sigma)).exp();
                total += weight;
                let line = y + shift;
                if line < 0.0 {
                    continue;
                }
                let rounding = (radius - line).max(0.0);
                let start = radius - (radius * radius - rounding * rounding).max(0.0).sqrt();
                sum += weight * covered(x - start);
            }
            let alpha = sum / total;
            // Slightly blue, which looks lighter than black.
            let tint = |value: f32| (value * alpha * 255.0) as u8;
            data.extend([tint(0.17), tint(0.11), tint(0.07), (alpha * 255.0) as u8]);
        }
    }
    let pixels = Pixels {
        width: length as u32,
        height: length as u32,
        data,
    };
    (pixels, margin / scale, length / scale)
}

/// The font for everything except code.
#[derive(Clone, Copy, PartialEq)]
enum Family {
    /// Newer versions of Windows come with it. Its shapes are softer.
    Noto,
    YaHei,
}

impl Family {
    /// With few pixels, the strokes of dense Chinese characters run together in Noto, while YaHei
    /// is made for that.
    fn new(write: &IDWriteFactory, scale: f32) -> Self {
        if Self::is_yahei(scale) {
            return Self::YaHei;
        }
        let (mut fonts, mut index, mut found) = (None, 0, BOOL(0));
        unsafe {
            let _ = write.GetSystemFontCollection(&mut fonts, false);
            if let Some(fonts) = &fonts {
                let _ = fonts.FindFamilyName(Self::Noto.name(), &mut index, &mut found);
            }
        }
        if found.as_bool() {
            Self::Noto
        } else {
            Self::YaHei
        }
    }

    fn is_yahei(scale: f32) -> bool {
        scale < 1.2
    }

    fn name(self) -> PCWSTR {
        match self {
            Self::Noto => w!("Noto Sans SC"),
            Self::YaHei => w!("Microsoft YaHei UI"),
        }
    }
}

fn text_formats(write: &IDWriteFactory, scale: f32) -> Result<HashMap<Style, IDWriteTextFormat>> {
    let family = Family::new(write, scale);
    let format = |style| Ok((style, text_format(write, family, style)?));
    STYLES.into_iter().map(format).collect()
}

fn text_format(write: &IDWriteFactory, family: Family, style: Style) -> Result<IDWriteTextFormat> {
    let is_code = matches!(style, Style::Code | Style::ReadingCode);
    unsafe {
        let (name, weight) = match (family, style.weight()) {
            // Its normal weight looks bold beside the other fonts.
            _ if is_code => (w!("Cascadia Mono"), DWRITE_FONT_WEIGHT_SEMI_LIGHT),
            (_, DWRITE_FONT_WEIGHT_NORMAL) | (Family::Noto, _) => (family.name(), style.weight()),
            // YaHei has nothing between normal and bold, and small characters in bold are blots.
            // Its Latin letters come from Segoe, which has all weights and takes the closest one
            // of YaHei for Chinese: the normal one here, because that is rather strong already.
            (Family::YaHei, DWRITE_FONT_WEIGHT_MEDIUM) if style.size() < 16.0 => {
                (w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT(540))
            }
            (Family::YaHei, _) => (family.name(), DWRITE_FONT_WEIGHT_BOLD),
        };
        // The Latin letters of YaHei are larger than those of Segoe.
        let is_segoe = family == Family::YaHei && !is_code && weight == DWRITE_FONT_WEIGHT(540);
        let size = style.size() * if is_segoe { 1.08 } else { 1.0 };
        let format = write.CreateTextFormat(
            name,
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("zh-cn"),
        )?;
        // Lines stay equally high when fonts are mixed, with the characters in their middle.
        let height = style.line_height();
        let baseline = height / 2.0 + style.size() * 0.37;
        format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, height, baseline)?;
        if is_code {
            format
                .cast::<IDWriteTextFormat1>()?
                .SetFontFallback(&code_fallback(write, family)?)?;
        }
        Ok(format)
    }
}

/// Chinese within code looks like it does everywhere else. Windows would choose another font.
fn code_fallback(write: &IDWriteFactory, family: Family) -> Result<IDWriteFontFallback> {
    let range = |first, last| DWRITE_UNICODE_RANGE { first, last };
    let chinese = [
        range(0x2e80, 0x9fff),
        range(0xf900, 0xfaff),
        range(0xfe30, 0xfe4f),
        range(0xff00, 0xffef),
    ];
    unsafe {
        let write: IDWriteFactory2 = write.cast()?;
        let builder = write.CreateFontFallbackBuilder()?;
        builder.AddMapping(&chinese, &[family.name().0], None, None, None, 1.0)?;
        builder.AddMappings(&write.GetSystemFontFallback()?)?;
        Ok(builder.CreateFontFallback()?)
    }
}

impl Layout {
    /// Centers a short text within `width` and makes its lines about equally long, so that no
    /// single word is left over for the last one.
    pub fn balance(&mut self, width: f32) {
        self.fit(width);
        // Without spaces to break at, lines would become narrower than their characters.
        let least = unsafe { self.inner.DetermineMinWidth() }.unwrap_or(width);
        let (height, mut least, mut most) = (self.height, least.min(width), width);
        while most - least > 2.0 {
            let middle = (least + most) / 2.0;
            self.fit(middle);
            if self.height > height {
                least = middle;
            } else {
                most = middle;
            }
        }
        self.fit(most);
        unsafe {
            let _ = self.inner.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        }
        self.width = most;
    }

    /// Wraps the lines of a document anew if `width` has changed.
    pub fn fit(&mut self, width: f32) {
        unsafe {
            if self.inner.GetMaxWidth() == width.max(1.0) {
                return;
            }
            let _ = self.inner.SetMaxWidth(width.max(1.0));
        }
        self.measure();
    }

    /// Finds out its size after the text has got another look.
    pub fn measure(&mut self) {
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe {
            let _ = self.inner.GetMetrics(&mut metrics);
        }
        self.width = metrics.width.min(metrics.layoutWidth);
        self.height = metrics.height;
    }

    /// The lengths of all lines, and of the line breaks at their ends, which are a part of them.
    pub fn lines(&self) -> Vec<(usize, usize)> {
        let mut count = 0;
        let mut lines = unsafe {
            // Fails because there is no room for the result, but tells how much is needed.
            let _ = self.inner.GetLineMetrics(None, &mut count);
            vec![DWRITE_LINE_METRICS::default(); count as usize]
        };
        unsafe {
            let _ = self.inner.GetLineMetrics(Some(&mut lines), &mut count);
        }
        let lengths =
            |line: &DWRITE_LINE_METRICS| (line.length as usize, line.newlineLength as usize);
        lines.iter().map(lengths).collect()
    }

    /// Position of a text boundary in pixels.
    pub fn position(&self, place: impl Into<Place>) -> (f32, f32) {
        let place = place.into();
        let is_behind = place.ends_line && place.unit > 0;
        let unit = place.unit - usize::from(is_behind);
        let (mut x, mut y) = (0.0, 0.0);
        let mut metrics = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            let _ = self.inner.HitTestTextPosition(
                unit as u32,
                is_behind,
                &mut x,
                &mut y,
                &mut metrics,
            );
        }
        (x, self.line_around(&metrics).0)
    }

    /// Top and height of the line around some characters, which are less high than it.
    fn line_around(&self, characters: &DWRITE_HIT_TEST_METRICS) -> (f32, f32) {
        let mut method = DWRITE_LINE_SPACING_METHOD::default();
        let (mut height, mut baseline) = (0.0, 0.0);
        unsafe {
            let _ = self
                .inner
                .GetLineSpacing(&mut method, &mut height, &mut baseline);
        }
        let middle = characters.top + characters.height / 2.0;
        ((middle / height).floor() * height, height)
    }

    /// Whether a character ends its line and is not just the last one that fits.
    fn is_line_break(&self, unit: usize) -> bool {
        let mut end = 0;
        self.lines().iter().any(|(length, ending)| {
            end += length;
            (end - ending..end).contains(&unit)
        })
    }

    pub fn place_at(&self, x: f32, y: f32) -> Place {
        let (mut trailing, mut inside) = (BOOL(0), BOOL(0));
        let mut metrics = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            let _ = self
                .inner
                .HitTestPoint(x, y, &mut trailing, &mut inside, &mut metrics);
        }
        let unit = metrics.textPosition as usize;
        let after = unit + metrics.length as usize;
        if !trailing.as_bool() {
            return unit.into();
        }
        // At the end of a line, the position after its last character is in the next one.
        if self.position(after).1 <= metrics.top + metrics.height / 2.0 {
            after.into()
        } else if self.is_line_break(unit) {
            unit.into()
        } else {
            Place {
                unit: after,
                ends_line: true,
            }
        }
    }

    /// The areas that a range of text covers, one or more for each line. In UTF-16 units.
    pub fn areas(&self, from: usize, to: usize) -> Vec<Rect> {
        let (start, length) = (from as u32, to.saturating_sub(from) as u32);
        let mut count = 0;
        unsafe {
            // Fails because there is no room for the result, but tells how much is needed.
            let _ = self
                .inner
                .HitTestTextRange(start, length, 0.0, 0.0, None, &mut count);
            let mut metrics = vec![DWRITE_HIT_TEST_METRICS::default(); count as usize];
            let _ = self.inner.HitTestTextRange(
                start,
                length,
                0.0,
                0.0,
                Some(&mut metrics),
                &mut count,
            );
            metrics
                .iter()
                .map(|area| {
                    let (top, height) = self.line_around(area);
                    rect(area.left, top, area.width, height)
                })
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::create_window;
    use super::*;
    use crate::win::with_private_clipboard;

    const SIZE: (u32, u32) = (300, 200);

    fn canvas(scale: f32) -> Canvas {
        let area = whole(SIZE);
        let device = Canvas::create_device().unwrap();
        Canvas::new(device, create_window(area).unwrap(), SIZE, scale).unwrap()
    }

    /// A panel with a button of glass on it, as it is shown.
    fn draw_button(canvas: &mut Canvas) -> Pixels {
        let (width, height) = SIZE;
        let margin = 64;
        let pixels = Pixels {
            width: width + 2 * margin,
            height: height + 2 * margin,
            data: [40, 90, 200, 255].repeat(((width + 128) * (height + 128)) as usize),
        };
        let area = rect(
            0.0,
            0.0,
            width as f32 / canvas.scale,
            height as f32 / canvas.scale,
        );
        let panel = Lens {
            area,
            ..Lens::CLEAR
        };
        let desktop = Desktop { pixels, margin };
        canvas.set_panel(Some((&desktop, &panel))).unwrap();
        let button = Lens {
            area: rect(50.0, 40.0, 60.0, 30.0),
            radius: 15.0,
            ..Lens::CLEAR
        };
        let draw = |canvas: &mut Canvas| canvas.still_glass(1, &button);
        canvas.frame(Backdrop::Glass(20.0), draw).unwrap();
        canvas.shown()
    }

    #[test]
    fn glass_has_the_right_size_after_a_move_to_a_screen_with_another_scale() {
        with_private_clipboard(|_| {
            let mut moved = canvas(1.0);
            draw_button(&mut moved);
            moved.resize(SIZE, 1.5).unwrap();
            let fresh = draw_button(&mut canvas(1.5));
            assert!(draw_button(&mut moved).data == fresh.data);
        });
    }

    #[test]
    fn text_out_of_focus_is_seen_at_any_size() {
        with_private_clipboard(|_| {
            for scale in [1.0, 1.5] {
                let mut canvas = canvas(scale);
                let mut ink = |factor: f32, blur: f32, is_masked: bool| {
                    let area = rect(20.0, 20.0, 160.0, 40.0);
                    let draw = |canvas: &mut Canvas| {
                        canvas.zoom(factor, (100.0, 40.0), |canvas| {
                            let draw = |canvas: &mut Canvas| {
                                let white = Color::hex(0xffffff);
                                canvas.text("消息 text", Style::Label, area, Align::Start, white);
                            };
                            if is_masked {
                                canvas.masked(area, 4.0, blur, draw);
                            } else {
                                canvas.blurred(blur, draw);
                            }
                        });
                    };
                    let black = Backdrop::Color(Color::hex(0));
                    canvas.frame(black, draw).unwrap();
                    let shown = canvas.shown();
                    shown.data.chunks(4).map(|p| u64::from(p[1])).sum::<u64>()
                };
                let sharp = ink(1.0, 0.0, false);
                assert!(sharp > 0);
                for factor in [0.9, 1.0, 1.003, 1.03] {
                    for (blur, is_masked) in [(3.0, false), (3.0, true), (0.0, true)] {
                        let ink = ink(factor, blur, is_masked);
                        assert!(ink > sharp / 2, "{scale} {factor} {blur}: {ink} of {sharp}");
                    }
                }
            }
        });
    }

    #[test]
    fn what_is_masked_is_only_seen_inside_of_round_corners() {
        with_private_clipboard(|_| {
            for (scale, blur) in [(1.0, 0.0), (1.5, 0.0), (1.0, 3.0)] {
                let mut canvas = canvas(scale);
                let draw = |canvas: &mut Canvas| {
                    canvas.set_offset(10.0, 0.0);
                    canvas.masked(rect(10.0, 20.0, 80.0, 80.0), 40.0, blur, |canvas| {
                        canvas.fill(rect(-50.0, -50.0, 400.0, 400.0), 0.0, Color::hex(0xffffff));
                    });
                    canvas.set_offset(0.0, 0.0);
                };
                canvas
                    .frame(Backdrop::Color(Color::hex(0x204060)), draw)
                    .unwrap();
                let shown = canvas.shown();
                let is_white = |x: f32, y: f32| {
                    let (x, y) = ((x * scale) as u32, (y * scale) as u32);
                    let at = ((y * shown.width + x) * 4) as usize;
                    shown.data[at..at + 3].iter().all(|value| *value > 230)
                };
                // A circle around (60, 60).
                for (x, y) in [(60.0, 60.0), (23.0, 60.0), (60.0, 96.0), (85.0, 85.0)] {
                    assert!(is_white(x, y), "{scale} {blur} {x} {y}");
                }
                for (x, y) in [(23.0, 23.0), (96.0, 96.0), (17.0, 60.0), (60.0, 104.0)] {
                    assert!(!is_white(x, y), "{scale} {blur} {x} {y}");
                }
            }
        });
    }

    #[test]
    fn surfaces_that_change_their_size_leave_few_shadows_behind() {
        with_private_clipboard(|_| {
            let mut canvas = canvas(1.0);
            canvas
                .frame(Backdrop::Color(Color::hex(0)), |canvas| {
                    for step in 0..500 {
                        let area = rect(20.0, 20.0, 252.0, 252.0);
                        canvas.moving_shadow(area, step as f32 * 0.2, 40.0, 0.2);
                        // Never rounder than a half circle.
                        let tip = rect(20.0, 20.0, 60.0, 26.0);
                        canvas.moving_shadow(tip, step as f32, 10.0, 0.2);
                    }
                })
                .unwrap();
            assert!(canvas.shadows.len() < 40, "{}", canvas.shadows.len());
        });
    }

    fn layout(text: &str, style: Style, width: f32) -> Layout {
        let units: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
            let format = text_format(&write, Family::YaHei, style).unwrap();
            let inner = write
                .CreateTextLayout(&units, &format, width, f32::MAX)
                .unwrap();
            Layout {
                inner,
                shown: units.len(),
                width,
                height: 0.0,
            }
        }
    }

    #[test]
    fn positions_in_lines_are_found() {
        let layout = layout("ab\n\ncd\n", Style::Body, 200.0);
        let line = Style::Body.line_height();
        let place = |unit| {
            let (x, y) = layout.position(unit);
            (x, y / line)
        };
        assert_eq!([place(0), place(3)], [(0.0, 0.0), (0.0, 1.0)]);
        // Behind the last line break is one more line.
        assert_eq!(place(7), (0.0, 3.0));
        let at = |x: f32, row: f32| {
            let place = layout.place_at(x, (row + 0.5) * line);
            assert!(!place.ends_line);
            place.unit
        };
        // To the right of a line is its end and not the start of the next one.
        assert_eq!([at(150.0, 0.0), at(150.0, 1.0), at(150.0, 2.0)], [2, 3, 6]);
        assert_eq!([at(0.0, 0.0), at(0.0, 2.0), at(0.0, 3.0)], [0, 4, 7]);
        assert_eq!(layout.areas(0, 5).len(), 3);
        assert!(layout.areas(2, 2).len() <= 1);
    }

    #[test]
    fn places_have_the_height_of_their_line_in_every_font() {
        for style in STYLES {
            let layout = layout("ab 中文\nfn 函数", style, 400.0);
            let line = style.line_height();
            for unit in 0..6 {
                assert_eq!(layout.position(unit).1, 0.0);
                assert_eq!(layout.position(unit + 6).1, line);
            }
            for (from, to, top) in [(0, 2, 0.0), (3, 5, 0.0), (9, 11, line)] {
                let areas = layout.areas(from, to);
                assert!(
                    areas
                        .iter()
                        .all(|area| (area.y, area.height) == (top, line))
                );
            }
        }
    }

    #[test]
    fn wrapped_lines_end_behind_their_last_character() {
        let layout = layout("一二三四五六七八", Style::Body, 60.0);
        let line = Style::Body.line_height();
        let end = layout.place_at(f32::MAX, line / 2.0);
        assert!(end.unit > 1 && end.ends_line);
        // The first character of the next line is at the same boundary.
        let next = layout.place_at(0.0, line * 1.5);
        assert_eq!(next, Place::from(end.unit));
        let ((x, y), (next_x, next_y)) = (layout.position(end), layout.position(next));
        assert!(x > 30.0 && y.abs() < 1.0, "{x} {y}");
        assert!(next_x < 1.0 && (next_y - y - line).abs() < 1.0);
    }
}
