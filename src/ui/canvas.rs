//! Drawing surface of the panel. All coordinates are device-independent pixels.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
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

use super::blur::{self, Blur};
use super::glass::{
    Lean, Lens, Mapping, Pipeline, copy_area, create_copy, create_texture, is_empty, overlap, whole,
};
use super::html::Emphasis;
use super::icons::{self, Icon};
use super::live::{Rim, paint_veil};
use super::optics::Upright;
use super::recent::Recent;
use super::record::{self, EVERYWHERE, Shape, Step};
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

#[derive(Clone, Copy, Debug, Default, PartialEq)]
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

/// The panel as a piece of glass. All of it comes from `scene`, or what is behind it from the compositor
/// of Windows and only the bent rim from `live`. The lines around it are drawn with everything that lies
/// on it.
struct Sheet {
    look: (Lens, (u32, u32), f32, bool),
    /// Without it, glass that is not painted as a whole is as opaque as anything else.
    blur: Option<Blur>,
    /// All of the glass is painted and shown like the rim, so nothing else is behind it.
    is_painted: bool,
    rim: Option<Border>,
    lines: Bitmap,
}

impl Sheet {
    fn is_see_through(&self) -> bool {
        self.blur.is_some() || self.is_painted
    }
}

/// Where the rim of a panel of glass is shown, below everything that is drawn.
struct Border {
    swap_chain: IDXGISwapChain1,
    visual: IDCompositionVisual,
    shown: Rim,
}

/// What the last frame looks like. The next one only changes some of it.
struct Page {
    texture: ID3D11Texture2D,
    bitmap: Bitmap,
    /// From which its pixels can be read, once that was asked for.
    copy: Option<ID3D11Texture2D>,
}

pub struct Canvas {
    device: IDXGIDevice,
    factory: IDXGIFactory2,
    /// Of the same device: to copy, and for everything else.
    copier: ID3D11DeviceContext,
    context: ID2D1DeviceContext,
    swap_chain: IDXGISwapChain1,
    window: HWND,
    /// In device pixels.
    size: (u32, u32),
    page: Option<Page>,
    /// What the frame consists of that is made right now, and what the last one did.
    steps: RefCell<Vec<Step>>,
    before: Vec<Step>,
    /// The next frame has nothing in common with the last one.
    is_stale: bool,
    /// Where the surface that is shown next is older than the last frame.
    behind: Vec<RECT>,
    /// What has changed since the pixels were read.
    unread: Vec<RECT>,
    /// The last frame before the panel leant in, if it did. Below that, mostly nothing changes.
    upright: Option<Upright>,
    write: IDWriteFactory,
    formats: HashMap<Style, IDWriteTextFormat>,
    /// Texts and icons look like those of Windows.
    is_fluent: bool,
    /// The font with the icons of Windows, once it was needed. There may be none.
    symbols: Option<Option<IDWriteFontFace>>,
    /// Icons from there, some of them filled.
    glyphs: HashMap<(Icon, bool), Option<ID2D1PathGeometry>>,
    brush: ID2D1SolidColorBrush,
    /// Brushes for each [`Ink`], in its order.
    inks: Vec<ID2D1SolidColorBrush>,
    ink_colors: [Color; INKS],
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
    sheet: Option<Sheet>,
    stills: HashMap<u64, Bitmap>,
    /// Whether what is drawn is a part of something that is drawn as a whole.
    is_apart: bool,
    /// Where everything goes that is drawn.
    transform: Matrix3x2,
    /// In device pixels.
    clips: Vec<RECT>,
    layouts: Recent<u64, Layout>,
    pub scale: f32,
    /// Multiplies the opacity of everything drawn.
    pub opacity: f32,
    offset: (f32, f32),
    composition: IDCompositionDevice,
    /// The panel, and what is drawn of it.
    root: IDCompositionVisual,
    visual: IDCompositionVisual,
    _target: IDCompositionTarget,
    /// How large and how opaque the whole panel is.
    stance: (f32, f32),
}

/// What a canvas draws with that has nothing to do with its window. It takes most of the time to make.
pub struct Tools {
    device: IDXGIDevice,
    factory: IDXGIFactory2,
    context: ID2D1DeviceContext,
    brush: ID2D1SolidColorBrush,
    inks: Vec<ID2D1SolidColorBrush>,
    pen: ID2D1StrokeStyle,
    composition: IDCompositionDevice,
    swap_chain: IDXGISwapChain1,
    size: (u32, u32),
}

// They belong to no thread, but only one may use them at a time. All of them are handed over at once.
unsafe impl Send for Tools {}

impl Tools {
    /// `size` is asked for the size of the window in device pixels when nothing else is left to do. It
    /// may not be known before.
    pub fn new(size: impl FnOnce() -> Option<(u32, u32)>) -> Result<Self> {
        unsafe {
            let device = Canvas::create_device()?;
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let context = d2d
                .CreateDevice(&device)?
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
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
            let pen = d2d
                .cast::<ID2D1Factory>()?
                .CreateStrokeStyle(&stroke, None)?;
            let composition = DCompositionCreateDevice(&device)?;
            let size = size().ok_or("没有窗口")?;
            let swap_chain = create_swap_chain(&factory, &device, size)?;
            Ok(Self {
                device,
                factory,
                context,
                brush,
                inks,
                pen,
                composition,
                swap_chain,
                size,
            })
        }
    }
}

impl Canvas {
    pub fn create_device() -> Result<IDXGIDevice> {
        unsafe {
            // Software rendering, see docs/adr/0002.
            let mut device = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT
                    | D3D11_CREATE_DEVICE_SINGLETHREADED
                    // Its threads would wait for each other most of the time, and use the processor
                    // for that. What is drawn at once is too little to be shared.
                    | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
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
            let family = Family::new(&write, GetDpiForSystem() as f32 / 96.0, false);
            Self::load_family(&write, family)
        }
    }

    /// The same for those that look like Windows.
    pub fn load_fluent_fonts() -> Result<()> {
        unsafe {
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            if let Some(face) = symbol_face(&write) {
                let _ = face.GetGlyphCount();
            }
            Self::load_family(&write, Family::YaHei)
        }
    }

    fn load_family(write: &IDWriteFactory, family: Family) -> Result<()> {
        unsafe {
            for style in [Style::Body, Style::Medium, Style::Code] {
                let text: Vec<u16> = "字a".encode_utf16().collect();
                let format = text_format(write, family, style)?;
                let layout = write.CreateTextLayout(&text, &format, 100.0, 100.0)?;
                let mut metrics = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut metrics)?;
            }
            Ok(())
        }
    }

    /// Creates a surface that covers `window`; where nothing is drawn its backdrop shows.
    pub fn new(tools: Tools, window: HWND, scale: f32) -> Result<Self> {
        let Tools {
            device,
            factory,
            context,
            brush,
            inks,
            pen,
            composition,
            swap_chain,
            size,
        } = tools;
        unsafe {
            context.SetDpi(96.0 * scale, 96.0 * scale);
            let target = composition.CreateTargetForHwnd(window, true)?;
            let root = composition.CreateVisual()?;
            let visual = composition.CreateVisual()?;
            visual.SetContent(&swap_chain)?;
            root.AddVisual(&visual, true, None)?;
            target.SetRoot(&root)?;
            composition.Commit()?;

            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let formats = text_formats(&write, scale, false)?;
            let copier = device.cast::<ID3D11Device>()?.GetImmediateContext()?;
            Ok(Self {
                device,
                factory,
                copier,
                context,
                swap_chain,
                window,
                size,
                page: None,
                steps: RefCell::new(Vec::new()),
                before: Vec::new(),
                is_stale: true,
                behind: Vec::new(),
                unread: Vec::new(),
                upright: None,
                write,
                formats,
                is_fluent: false,
                symbols: None,
                glyphs: HashMap::new(),
                brush,
                inks,
                ink_colors: [Color::hex(0); INKS],
                pen,
                icons: HashMap::new(),
                shadows: HashMap::new(),
                fades: HashMap::new(),
                backdrop: None,
                corners: None,
                glass: None,
                sheet: None,
                stills: HashMap::new(),
                is_apart: false,
                transform: Matrix3x2::identity(),
                clips: Vec::new(),
                layouts: Recent::new(600),
                scale,
                opacity: 1.0,
                offset: (0.0, 0.0),
                composition,
                root,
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
            self.root.SetTransform2(&Matrix3x2 {
                m11: factor,
                m12: 0.0,
                m21: 0.0,
                m22: factor,
                m31: width * (1.0 - factor),
                m32: height * (1.0 - factor),
            })?;
            let effect = self.composition.CreateEffectGroup()?;
            effect.SetOpacity2(opacity)?;
            self.root.SetEffect(&effect)?;
            self.composition.Commit()?;
        }
        if let Some(blur) = self.sheet.as_mut().and_then(|sheet| sheet.blur.as_mut()) {
            blur.set_stance(factor, opacity)?;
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
                self.formats = text_formats(&self.write, scale, self.is_fluent)?;
                self.layouts.clear();
                self.shadows.clear();
                self.fades.clear();
                (self.backdrop, self.corners) = (None, None);
                // They are as large as they were at the old scale.
                self.stills.clear();
                if let Some(pipeline) = &mut self.glass {
                    pipeline.forget_stills();
                }
                (self.page, self.is_stale) = (None, true);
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
                // They are areas of the page that is gone, and the next one may be smaller.
                (self.behind, self.unread) = (Vec::new(), Vec::new());
                (self.page, self.is_stale) = (None, true);
            }
            Ok(())
        }
    }

    #[cfg(test)]
    pub fn frame(&mut self, backdrop: Backdrop, draw: impl FnOnce(&mut Self)) -> Result<()> {
        self.frame_after(backdrop, draw, || ())
    }

    /// Draws one frame with `backdrop` below it. Only what differs from the last one costs time. If
    /// anything does, `before` is called when the screen is about to show it.
    pub fn frame_after(
        &mut self,
        backdrop: Backdrop,
        draw: impl FnOnce(&mut Self),
        before: impl FnOnce(),
    ) -> Result<()> {
        self.steps.get_mut().clear();
        self.clips.clear();
        self.opacity = 1.0;
        self.set_offset(0.0, 0.0);
        draw(self);
        // Last and below everything: lists have faded out by being erased until now.
        self.set_offset(0.0, 0.0);
        self.opacity = 1.0;
        match backdrop {
            Backdrop::Color(color) => self.add_backdrop(color)?,
            Backdrop::Glass(radius) => {
                self.add_lines(radius);
                self.round_corners(radius)?;
            }
        }
        let steps = std::mem::take(self.steps.get_mut());
        let all = whole(self.size);
        let areas = if self.is_stale {
            // The same steps can look different now, and the panel may have another size.
            self.upright = None;
            vec![all]
        } else {
            record::changed(&self.before, &steps, all)
        };
        // Until this has worked, nobody knows what the page looks like.
        self.is_stale = true;
        if !areas.is_empty() {
            unsafe {
                self.draw_steps(&steps, &areas)?;
                before();
                self.present(areas)?;
            }
        }
        self.is_stale = false;
        let names = steps.iter().filter_map(|step| match step.shape {
            Shape::Still(name, ..) => Some(name),
            _ => None,
        });
        let names: HashSet<u64> = names.collect();
        if let Some(pipeline) = &mut self.glass {
            pipeline.retain_stills(&names);
            pipeline.end_frame();
        }
        self.stills.retain(|name, _| names.contains(name));
        self.before = steps;
        self.layouts.end_frame();
        Ok(())
    }

    /// Draws these areas of the page anew.
    unsafe fn draw_steps(&mut self, steps: &[Step], areas: &[RECT]) -> Result<()> {
        unsafe {
            if self.page.is_none() {
                let texture = create_texture(&self.device.cast()?, self.size, 1)?;
                let properties = D2D1_BITMAP_PROPERTIES1 {
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    ..self.bitmap_properties()
                };
                let surface: IDXGISurface = texture.cast()?;
                let bitmap = self
                    .context
                    .CreateBitmapFromDxgiSurface(&surface, Some(&properties))?;
                self.page = Some(Page {
                    texture,
                    bitmap,
                    copy: None,
                });
            }
            let Some(page) = &self.page else {
                unreachable!("made above");
            };
            self.context.SetTarget(&page.bitmap);
            self.context.BeginDraw();
            let leans = |step: &Step| matches!(step.shape, Shape::Lean(..));
            let lean = steps.iter().position(leans);
            if let Some(index) = lean.filter(|_| *areas == [whole(self.size)]) {
                let result = self.draw_leaning(steps, index);
                let ended = self.context.EndDraw(None, None);
                self.context.SetTarget(None);
                return result.and(Ok(ended?));
            }
            self.upright = None;
            for area in areas {
                self.push_clip(*area);
                self.context.Clear(None);
                self.context.PopAxisAlignedClip();
                self.draw_all(steps, *area);
            }
            let result = self.context.EndDraw(None, None);
            self.context.SetTarget(None);
            Ok(result?)
        }
    }

    /// Draws a frame in which the step with this `index` bends everything before it.
    unsafe fn draw_leaning(&mut self, steps: &[Step], index: usize) -> Result<()> {
        let all = whole(self.size);
        let (below, above) = (&steps[..index], &steps[index + 1..]);
        let mut upright = self.upright.take();
        let before = self.before.get(..=index).filter(|_| upright.is_some());
        let is_same = before.is_some_and(|before| {
            before[..index] == *below && matches!(before[index].shape, Shape::Lean(..))
        });
        unsafe {
            if !is_same {
                self.context.Clear(None);
                self.draw_all(below, all);
            }
            self.context.Flush(None, None)?;
            if let (Some(pipeline), Some(page), Shape::Lean(lean)) =
                (&mut self.glass, &self.page, &steps[index].shape)
            {
                let upright = upright.get_or_insert_default();
                if !is_same {
                    pipeline.read(&page.texture, self.size, all, &mut upright.pixels)?;
                    upright.set(lean.surface);
                }
                let pixels = upright.lean(lean, self.scale);
                pipeline.write(&page.texture, pixels, (0, 0), all);
            }
            self.draw_all(above, all);
        }
        self.upright = upright;
        Ok(())
    }

    /// Shows the page, on which these areas have changed.
    unsafe fn present(&mut self, areas: Vec<RECT>) -> Result<()> {
        unsafe {
            let Some(page) = &self.page else {
                return Ok(());
            };
            let buffer: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
            // The surfaces take turns, so this one lacks what has changed last time as well.
            let behind = record::joined(areas.iter().chain(&self.behind));
            for area in &behind {
                copy_area(&self.copier, &buffer, &page.texture, area);
            }
            present(&self.swap_chain, &areas, self.size)?;
            self.unread = record::joined(self.unread.iter().chain(&areas));
            self.behind = areas;
            Ok(())
        }
    }

    /// Whether something was drawn since the pixels were read.
    pub fn is_unread(&self) -> bool {
        !self.unread.is_empty()
    }

    /// Brings pixels that were read before up to date with the last frame.
    pub fn read_page(&mut self, pixels: &mut Pixels) -> Result<()> {
        let Some(page) = &mut self.page else {
            return Err("没有内容".into());
        };
        let (width, height) = self.size;
        if (pixels.width, pixels.height) != self.size {
            *pixels = Pixels {
                width,
                height,
                data: vec![0; width as usize * height as usize * 4],
            };
            self.unread = vec![whole(self.size)];
        }
        unsafe {
            let copy = match page.copy.take() {
                Some(copy) => copy,
                None => create_copy(&self.device.cast()?, self.size)?,
            };
            for area in &self.unread {
                copy_area(&self.copier, &copy, &page.texture, area);
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.copier
                .Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            for area in self.unread.drain(..) {
                let start = area.left as usize * 4;
                let length = (area.right - area.left) as usize * 4;
                for row in area.top as usize..area.bottom as usize {
                    let from = mapped.pData.cast::<u8>();
                    let from = from.add(row * mapped.RowPitch as usize + start);
                    let to = row * width as usize * 4 + start;
                    let from = std::slice::from_raw_parts(from, length);
                    pixels.data[to..to + length].copy_from_slice(from);
                }
            }
            self.copier.Unmap(&copy, 0);
            page.copy = Some(copy);
        }
        Ok(())
    }

    /// Has all of the next frame drawn.
    #[cfg(test)]
    pub fn forget_page(&mut self) {
        self.is_stale = true;
    }

    /// The last frame.
    #[cfg(test)]
    pub fn shown(&self) -> Pixels {
        unsafe {
            let shown = self.swap_chain.GetBuffer(1).unwrap();
            super::glass::tests::read(&self.device.cast().unwrap(), &shown).unwrap()
        }
    }

    /// The lines around a panel of glass, and its color if there is nothing behind that.
    fn add_lines(&self, radius: f32) {
        let Some(sheet) = &self.sheet else { return };
        let all = whole(self.size);
        let add = |clip: RECT| {
            let shape = Shape::Under(sheet.lines.clone());
            self.add_within(shape, self.transform, clip, clip, None);
        };
        if !sheet.is_see_through() {
            return add(all);
        }
        // Most of the panel is further inside.
        let edge = (radius * self.scale).ceil() as i32 + 1;
        let (above, below) = (edge.min(all.bottom), (all.bottom - edge).max(edge));
        let (left, right) = (edge.min(all.right), (all.right - edge).max(edge));
        let area = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        add(area(0, 0, all.right, above));
        add(area(0, below, all.right, all.bottom));
        add(area(0, above, left, below));
        add(area(right, above, all.right, below));
    }

    fn add_backdrop(&mut self, backdrop: Color) -> Result<()> {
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
            self.add(Shape::Under(bitmap.clone()), whole(self.size), None);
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
                self.erase(corner, place);
            }
        }
        Ok(())
    }

    /// Makes the panel a piece of glass that lies on the desktop, or stops that. If it `is_painted`, all
    /// of it is given to [`show_rim`](Self::show_rim) right after this, and only its rim otherwise.
    pub fn set_panel(&mut self, lens: Option<&Lens>, is_painted: bool) -> Result<()> {
        let Some(lens) = lens else {
            if let Some(border) = self.sheet.take().and_then(|sheet| sheet.rim) {
                self.remove(border)?;
            }
            self.glass = None;
            self.stills.clear();
            return Ok(());
        };
        let look = (*lens, self.size, self.scale, is_painted);
        let before = self.sheet.take();
        if before.as_ref().is_some_and(|sheet| sheet.look == look) {
            self.sheet = before;
            return Ok(());
        }
        if self.glass.is_none() {
            self.glass = Some(Pipeline::new(&self.device)?);
        }
        let had_all = before.as_ref().map(|sheet| sheet.is_painted);
        let (blur, mut rim) = before.map_or((None, None), |sheet| (sheet.blur, sheet.rim));
        // A rim does not cover the middle that was painted before, and nothing behind that is seen.
        if had_all.is_some_and(|had_all| had_all != is_painted)
            && let Some(border) = rim.take()
        {
            self.remove(border)?;
        }
        // Nobody would see it, but it would cost time all the same.
        let blur = if is_painted {
            None
        } else {
            blur.or_else(|| Blur::new(self.window).ok())
        };
        let shape = blur::Shape {
            size: self.size,
            radius: lens.radius * self.scale,
            blur: lens.frost_blur * self.scale,
            saturation: lens.saturation,
            tint: lens.tint,
            color: lens.color,
        };
        let (factor, opacity) = self.stance;
        let set = |mut blur: Blur| {
            blur.set_shape(shape).ok()?;
            blur.set_stance(factor, opacity).ok()?;
            Some(blur)
        };
        let blur = blur.and_then(set);
        // Without the compositor there is nothing to see through it.
        let opacity = if blur.is_some() || is_painted {
            0.0
        } else {
            1.0
        };
        let color = paint_veil(lens, opacity, self.scale, self.size);
        self.sheet = Some(Sheet {
            look,
            blur,
            is_painted,
            rim: None,
            lines: self.create_bitmap(&color)?,
        });
        // Until there is a new one, the one before has to do.
        if let Some(border) = rim {
            let fitted = (!is_painted).then(|| border.shown.fitted(self.size));
            if let Some(sheet) = &mut self.sheet {
                sheet.rim = Some(border);
            }
            if let Some(fitted) = fitted {
                self.show_rim(fitted)?;
            }
        }
        Ok(())
    }

    fn remove(&self, border: Border) -> Result<()> {
        unsafe {
            self.root.RemoveVisual(&border.visual)?;
            self.composition.Commit()?;
        }
        Ok(())
    }

    /// What the last rim, or all of the glass, looks like where it is shown.
    #[cfg(test)]
    pub fn shown_rim(&self) -> Pixels {
        let border = self.sheet.as_ref().and_then(|sheet| sheet.rim.as_ref());
        unsafe {
            let shown = border.unwrap().swap_chain.GetBuffer(1).unwrap();
            super::glass::tests::read(&self.device.cast().unwrap(), &shown).unwrap()
        }
    }

    /// Shows the rim of the panel of glass, whatever is drawn on it. Returns the one before.
    pub fn show_rim(&mut self, rim: Rim) -> Result<Option<Rim>> {
        let size = self.size;
        // It was painted before the size has changed.
        if rim.size != size {
            return Ok(None);
        }
        let Some(sheet) = self.sheet.as_mut().filter(|sheet| sheet.is_see_through()) else {
            return Ok(None);
        };
        unsafe {
            let is_new = sheet
                .rim
                .as_ref()
                .is_none_or(|border| border.shown.size != size);
            let mut before = None;
            let border = match sheet.rim.take() {
                Some(mut border) => {
                    if is_new {
                        let (format, flags) = (DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0));
                        border
                            .swap_chain
                            .ResizeBuffers(0, size.0, size.1, format, flags)?;
                    }
                    before = Some(std::mem::replace(&mut border.shown, rim));
                    border
                }
                None => {
                    let swap_chain = create_swap_chain(&self.factory, &self.device, size)?;
                    let visual = self.composition.CreateVisual()?;
                    visual.SetContent(&swap_chain)?;
                    self.root.AddVisual(&visual, false, &self.visual)?;
                    Border {
                        swap_chain,
                        visual,
                        shown: rim,
                    }
                }
            };
            let buffer: ID3D11Texture2D = border.swap_chain.GetBuffer(0)?;
            for (area, data) in &border.shown.sides {
                let part = D3D11_BOX {
                    left: area.left as u32,
                    top: area.top as u32,
                    front: 0,
                    right: area.right as u32,
                    bottom: area.bottom as u32,
                    back: 1,
                };
                let row = (part.right - part.left) * 4;
                if row > 0 && part.bottom > part.top {
                    let data = data.as_ptr().cast();
                    self.copier
                        .UpdateSubresource(&buffer, 0, Some(&part), data, row, 0);
                }
            }
            let areas: Vec<RECT> = if is_new {
                vec![whole(size)]
            } else {
                let sides = border.shown.sides.iter().map(|(area, _)| *area);
                sides.filter(|area| !is_empty(*area)).collect()
            };
            present(&border.swap_chain, &areas, size)?;
            if is_new {
                self.composition.Commit()?;
            }
            sheet.rim = Some(border);
            Ok(before)
        }
    }

    /// Whether what is behind the panel can be seen in it.
    pub fn is_see_through(&self) -> bool {
        self.sheet.as_ref().is_some_and(Sheet::is_see_through)
    }

    /// How glass would be drawn now.
    fn mapping(&self) -> Mapping {
        Mapping {
            factor: self.transform.m11 * self.scale,
            x: self.transform.m31 * self.scale,
            y: self.transform.m32 * self.scale,
            clip: self.clip_now(),
            opacity: self.opacity,
        }
    }

    /// Draws a piece of glass over everything drawn so far.
    pub fn glass(&mut self, lens: &Lens) {
        if self.glass.is_some() && !self.is_apart {
            let place = self.mapping();
            let (area, needs) = Pipeline::reach(lens, &place, self.size);
            // Nothing is seen in colored glass, but it is painted as a whole all the same.
            let needs = needs.or(Some(area));
            self.add(Shape::Glass(*lens, place), area, needs);
        }
    }

    /// The same for glass that lies on nothing but the panel, which is only drawn anew when it
    /// changes. `name` tells it apart from others.
    pub fn still_glass(&mut self, name: u64, lens: &Lens) {
        if self.glass.is_some() && !self.is_apart {
            let place = Mapping {
                clip: whole(self.size),
                opacity: 1.0,
                ..self.mapping()
            };
            let (area, _) = Pipeline::reach(lens, &place, self.size);
            self.add(Shape::Still(name, *lens, place), area, None);
        }
    }

    unsafe fn draw_still(&mut self, name: u64, lens: &Lens, place: &Mapping) -> Result<()> {
        let Some(pipeline) = &mut self.glass else {
            return Ok(());
        };
        let begin = || {
            let _ = unsafe { self.context.Flush(None, None) };
        };
        let (picture, at) = pipeline.draw_still(name, lens, place, begin)?;
        unsafe {
            if let Some(picture) = picture {
                let properties = self.bitmap_properties();
                let bitmap = self
                    .context
                    .CreateBitmapFromDxgiSurface(&picture, Some(&properties))?;
                self.stills.insert(name, bitmap);
            }
            let Some(bitmap) = self.stills.get(&name) else {
                return Ok(());
            };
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
        }
        Ok(())
    }

    /// Bends everything drawn so far.
    pub fn lean(&mut self, lean: &Lean) {
        if self.glass.is_some() && !self.is_apart {
            let all = whole(self.size);
            self.add(Shape::Lean(*lean), all, Some(all));
        }
    }

    // ---- what a frame consists of ----

    fn clip_now(&self) -> RECT {
        // What is drawn as a whole can be seen beyond the clip of its parts.
        let outside = if self.is_apart {
            EVERYWHERE
        } else {
            whole(self.size)
        };
        self.clips.last().copied().unwrap_or(outside)
    }

    /// The device pixels that something can cover, and some more on each side.
    fn covered(&self, area: Rect, more: f32) -> RECT {
        let Matrix3x2 {
            m11, m22, m31, m32, ..
        } = self.transform;
        let across = |x: f32| (x * m11 + m31) * self.scale;
        let down = |y: f32| (y * m22 + m32) * self.scale;
        // Conversions end at the limits of their type.
        RECT {
            left: (across(area.x) - more).floor() as i32,
            top: (down(area.y) - more).floor() as i32,
            right: (across(area.right()) + more).ceil() as i32,
            bottom: (down(area.bottom()) + more).ceil() as i32,
        }
    }

    /// Adds a step to the frame that can change `area`.
    fn add(&self, shape: Shape, area: RECT, needs: Option<RECT>) {
        self.add_within(shape, self.transform, self.clip_now(), area, needs);
    }

    fn add_within(
        &self,
        shape: Shape,
        transform: Matrix3x2,
        clip: RECT,
        area: RECT,
        needs: Option<RECT>,
    ) {
        if !is_empty(overlap(area, clip)) {
            let step = Step::new(shape, transform, self.opacity, clip, area, needs);
            self.steps.borrow_mut().push(step);
        }
    }

    /// Takes away what was drawn so far where `bitmap` is opaque.
    fn erase(&self, bitmap: &Bitmap, place: (f32, f32)) {
        let size = unsafe { bitmap.GetSize() };
        let area = self.covered(rect(place.0, place.1, size.width, size.height), 1.0);
        self.add(Shape::Erase(bitmap.clone(), place), area, None);
    }

    // ---- drawing it ----

    unsafe fn push_clip(&self, clip: RECT) {
        let length = |pixels: i32| pixels as f32 / self.scale;
        let area = D2D_RECT_F {
            left: length(clip.left),
            top: length(clip.top),
            right: length(clip.right),
            bottom: length(clip.bottom),
        };
        unsafe {
            self.context.SetTransform(&Matrix3x2::identity());
            self.context
                .PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_ALIASED);
        }
    }

    /// Draws the parts of all steps that are in `area`.
    unsafe fn draw_all(&mut self, steps: &[Step], area: RECT) {
        let mut pushed: Option<RECT> = None;
        for step in steps {
            if is_empty(overlap(step.area, area)) {
                continue;
            }
            let clip = overlap(step.clip, area);
            // Shaders have their own clip, and everything else has to be done before them.
            let is_other = matches!(
                step.shape,
                Shape::Glass(..) | Shape::Lean(..) | Shape::Apart(..)
            );
            let wanted = (!is_other && clip != EVERYWHERE).then_some(clip);
            unsafe {
                if pushed != wanted {
                    if pushed.is_some() {
                        self.context.PopAxisAlignedClip();
                    }
                    if let Some(clip) = wanted {
                        self.push_clip(clip);
                    }
                    pushed = wanted;
                }
                // The rest of the frame is worth more than this part of it.
                let _ = self.draw_step(step, clip);
            }
        }
        if pushed.is_some() {
            unsafe { self.context.PopAxisAlignedClip() };
        }
    }

    unsafe fn draw_step(&mut self, step: &Step, clip: RECT) -> Result<()> {
        self.opacity = step.opacity;
        unsafe {
            self.context.SetTransform(&step.transform);
            match &step.shape {
                Shape::Fill(area, radius, color) => {
                    let shape = D2D1_ROUNDED_RECT {
                        rect: area.d2d(),
                        radiusX: *radius,
                        radiusY: *radius,
                    };
                    self.context
                        .FillRoundedRectangle(&shape, self.with_color(*color));
                }
                Shape::Stroke(area, radius, color, width) => {
                    let shape = D2D1_ROUNDED_RECT {
                        rect: area.inset(width / 2.0).d2d(),
                        radiusX: radius - width / 2.0,
                        radiusY: radius - width / 2.0,
                    };
                    let brush = self.with_color(*color);
                    self.context
                        .DrawRoundedRectangle(&shape, brush, *width, None);
                }
                Shape::Line(points, color, width) => {
                    let point = |(x, y): (f32, f32)| Vector2 { x, y };
                    let brush = self.with_color(*color);
                    for index in 0..points.len().max(2) - 1 {
                        let Some(from) = points.get(index) else {
                            break;
                        };
                        let to = points.get(index + 1).unwrap_or(from);
                        self.context
                            .DrawLine(point(*from), point(*to), brush, *width, &self.pen);
                    }
                }
                Shape::Text(layout, (x, y), color) => {
                    // Direct2D leaves out text that is enlarged and clipped if it draws it later.
                    // A layout ends after its last line anyway.
                    let mut options = D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT;
                    if !self.is_apart {
                        options |= D2D1_DRAW_TEXT_OPTIONS_CLIP;
                    }
                    for ink in &self.inks {
                        ink.SetOpacity(self.opacity);
                    }
                    let brush = self.with_color(*color);
                    let place = Vector2 { x: *x, y: *y };
                    self.context
                        .DrawTextLayout(place, &layout.inner, brush, options);
                }
                Shape::Icon(geometry, color, width) => {
                    let brush = self.with_color(*color);
                    match width {
                        Some(width) => {
                            self.context
                                .DrawGeometry(geometry, brush, *width, &self.pen);
                        }
                        None => self.context.FillGeometry(geometry, brush, None),
                    }
                }
                Shape::Picture(bitmap, [area, visible], radius, stands_in) => {
                    self.draw_picture(bitmap, *area, *visible, *radius, *stands_in)?;
                }
                Shape::Shadow(key, area, strength) => {
                    self.draw_shadow(step.transform, key, *area, *strength);
                }
                Shape::Erase(bitmap, place) => {
                    self.compose(bitmap, *place, D2D1_COMPOSITE_MODE_DESTINATION_OUT);
                }
                Shape::Under(bitmap) => {
                    self.compose(bitmap, (0.0, 0.0), D2D1_COMPOSITE_MODE_DESTINATION_OVER);
                }
                Shape::Apart(steps, blur, mask) => {
                    let list = self.draw_list(steps)?;
                    self.push_clip(overlap(clip, whole(self.size)));
                    let result = self.draw_record(&list, *blur, *mask, step.transform);
                    self.context.PopAxisAlignedClip();
                    result?;
                }
                Shape::Glass(lens, place) => {
                    if let (Some(pipeline), Some(page)) = (&mut self.glass, &self.page) {
                        self.context.Flush(None, None)?;
                        pipeline.draw(&page.texture, self.size, lens, place)?;
                    }
                }
                Shape::Still(name, lens, place) => self.draw_still(*name, lens, place)?,
                Shape::Lean(lean) => {
                    if let (Some(pipeline), Some(page)) = (&mut self.glass, &self.page) {
                        self.context.Flush(None, None)?;
                        let all = whole(self.size);
                        let mut upright = Upright::default();
                        pipeline.read(&page.texture, self.size, all, &mut upright.pixels)?;
                        upright.set(lean.surface);
                        let pixels = upright.lean(lean, self.scale);
                        pipeline.write(&page.texture, pixels, (0, 0), all);
                    }
                }
            }
        }
        Ok(())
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
        let clip = self.clip_now();
        let steps = std::mem::take(self.steps.get_mut());
        let clips = std::mem::take(&mut self.clips);
        let (is_apart, opacity) = (std::mem::replace(&mut self.is_apart, true), self.opacity);
        draw(self);
        (self.is_apart, self.opacity) = (is_apart, opacity);
        self.clips = clips;
        let parts = std::mem::replace(self.steps.get_mut(), steps);
        let Some(mut area) = parts.iter().map(|step| step.area).reduce(record::around) else {
            return;
        };
        // Further away nothing is left of it.
        let more = (3.0 * blur * self.scale).ceil() as i32 + 2;
        area = RECT {
            left: area.left.saturating_sub(more),
            top: area.top.saturating_sub(more),
            right: area.right.saturating_add(more),
            bottom: area.bottom.saturating_add(more),
        };
        if let Some((mask, _)) = mask {
            area = overlap(area, self.covered(mask, 1.0));
        }
        let shape = Shape::Apart(parts, blur, mask);
        self.add_within(shape, self.transform, clip, area, None);
    }

    /// Draws something that is needed as a whole. Nothing may be clipped right now.
    unsafe fn draw_list(&mut self, steps: &[Step]) -> Result<ID2D1CommandList> {
        unsafe {
            let target = self.context.GetTarget()?;
            let list = self.context.CreateCommandList()?;
            self.context.SetTarget(&list);
            let before = std::mem::replace(&mut self.is_apart, true);
            self.draw_all(steps, EVERYWHERE);
            self.is_apart = before;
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
        transform: Matrix3x2,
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
            self.context.SetTransform(&Matrix3x2::identity());
            let Some((area, radius)) = mask else {
                self.context.DrawImage(
                    &image,
                    None,
                    None,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER,
                );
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
            self.context.FillRoundedRectangle(&shape, &brush);
            Ok(())
        }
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
        self.erase(&self.fades[&key], (area.x, y));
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
        self.transform = Matrix3x2 {
            m31: snap(x),
            m32: snap(y),
            ..Matrix3x2::identity()
        };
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
        let before = self.transform;
        self.transform = Matrix3x2 {
            m11: across * before.m11,
            m12: 0.0,
            m21: 0.0,
            m22: down * before.m22,
            m31: (center.0 * (1.0 - across) + shift.0) * before.m11 + before.m31,
            m32: (center.1 * (1.0 - down) + shift.1) * before.m22 + before.m32,
        };
        draw(self);
        self.transform = before;
    }

    /// Device pixels for each pixel of the panel.
    pub fn scale(&self) -> f32 {
        self.scale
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

    /// Changes to the fonts and icons of Windows, or back.
    pub fn set_fluent(&mut self, is_fluent: bool) -> Result<()> {
        if self.is_fluent != is_fluent {
            self.formats = text_formats(&self.write, self.scale, is_fluent)?;
            self.layouts.clear();
            (self.is_fluent, self.is_stale) = (is_fluent, true);
        }
        Ok(())
    }

    pub fn set_inks(&mut self, theme: &Theme) {
        if self.ink_colors == theme.inks {
            return;
        }
        for (brush, color) in self.inks.iter().zip(theme.inks) {
            unsafe { brush.SetColor(&color.d2d(1.0)) };
        }
        // Texts only know which brush they use.
        (self.ink_colors, self.is_stale) = (theme.inks, true);
    }

    fn with_color(&self, color: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&color.d2d(self.opacity)) };
        &self.brush
    }

    pub fn fill(&self, area: Rect, radius: f32, color: Color) {
        let radius = radius.min(area.width / 2.0).min(area.height / 2.0);
        self.add(
            Shape::Fill(area, radius, color),
            self.covered(area, 1.0),
            None,
        );
    }

    /// Outline that lies completely inside `area`.
    pub fn stroke(&self, area: Rect, radius: f32, color: Color, width: f32) {
        let radius = radius.min(area.width / 2.0).min(area.height / 2.0);
        self.add(
            Shape::Stroke(area, radius, color, width),
            self.covered(area, 1.0),
            None,
        );
    }

    /// A line through all points with round ends and corners. Only looks right if it is opaque.
    pub fn line(&self, points: &[(f32, f32)], width: f32, color: Color) {
        let areas = points.iter().map(|(x, y)| {
            let area = rect(*x, *y, 0.0, 0.0).inset(-width / 2.0);
            self.covered(area, 1.0)
        });
        if let Some(area) = areas.reduce(record::around) {
            self.add(Shape::Line(points.to_vec(), color, width), area, None);
        }
    }

    pub fn clip(&mut self, area: Rect, draw: impl FnOnce(&mut Self)) {
        let transform = self.transform;
        let pixel = |value: f32, offset: f32| {
            ((value * transform.m11 + offset) * self.scale).round() as i32
        };
        let inside = RECT {
            left: pixel(area.x, transform.m31),
            top: pixel(area.y, transform.m32),
            right: pixel(area.right(), transform.m31),
            bottom: pixel(area.bottom(), transform.m32),
        };
        self.clips.push(overlap(inside, self.clip_now()));
        draw(self);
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
        let is_yahei = self.is_fluent || Family::is_yahei(self.scale);
        let is_mixed = is_yahei && text.contains(is_chinese);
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
        // Letters can reach out of their line, though not above the first one or before its start.
        let more = 8.0;
        let width = layout.width_drawn();
        let area = rect(
            x - more,
            y - more,
            width + 2.0 * more,
            layout.height + 2.0 * more,
        );
        let area = self.covered(area, 1.0);
        let mut clip = self.clip_now();
        if !self.is_apart {
            // Some languages pile up marks without end, and what is left out here would stay.
            clip = overlap(clip, area);
        }
        let shape = Shape::Text(layout.clone(), (x, y), color);
        self.add_within(shape, self.transform, clip, area, None);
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
        // Those of Windows do not turn, and one replaces the other.
        if self.is_fluent && icon.symbols().is_some() {
            self.draw_icon(icon, size, area, line.fade(1.0 - on), (false, 0.0));
            self.draw_icon(icon, size, area, fill.fade(on), (true, 0.0));
            return;
        }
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
        if color.a == 0.0 {
            return;
        }
        if self.is_fluent
            && let Some(geometry) = self.glyph(icon, filled)
        {
            return self.draw_glyph(geometry, icons::symbol_size(size), area, color);
        }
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
        let before = self.transform;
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
        // Its corners are further out while it is turned.
        let area = rect(x, y, size, size).inset(-size * 0.25 - 1.0);
        let area = self.covered(area, 1.0);
        let add = |width| {
            let shape = Shape::Icon(geometry.clone(), color, width);
            self.add_within(shape, transform, self.clip_now(), area, None);
        };
        if filled || icon.is_solid() {
            add(None);
        }
        if !icon.is_solid() {
            // Lines get thicker more slowly than icons get larger.
            add(Some((1.0 + size * 0.03) / factor));
        }
    }

    /// An icon from the font of Windows, on the same grid as the others.
    fn glyph(&mut self, icon: Icon, filled: bool) -> Option<ID2D1PathGeometry> {
        if let Some(glyph) = self.glyphs.get(&(icon, filled)) {
            return glyph.clone();
        }
        let write = &self.write;
        let face = self.symbols.get_or_insert_with(|| symbol_face(write));
        let glyph = face.as_ref().zip(icon.symbols());
        let glyph = glyph.and_then(|(face, symbols)| unsafe {
            let factory = self.context.GetFactory().ok()?;
            let symbol = if filled { symbols.1 } else { symbols.0 };
            icons::glyph(&factory, face, symbol).ok()?
        });
        self.glyphs.insert((icon, filled), glyph.clone());
        glyph
    }

    fn draw_glyph(&self, geometry: ID2D1PathGeometry, size: f32, area: Rect, color: Color) {
        let factor = size / icons::GRID;
        let snap = |value: f32| (value * self.scale).round() / self.scale;
        let before = self.transform;
        let x = snap(area.x + (area.width - size) / 2.0);
        let y = snap(area.y + (area.height - size) / 2.0);
        let transform = Matrix3x2 {
            m11: before.m11 * factor,
            m22: before.m22 * factor,
            m31: before.m11 * x + before.m31,
            m32: before.m22 * y + before.m32,
            ..before
        };
        let covered = self.covered(rect(x, y, size, size), 2.0);
        let shape = Shape::Icon(geometry, color, None);
        self.add_within(shape, transform, self.clip_now(), covered, None);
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
        self.part(bitmap, [area, area], radius, false);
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
        self.part(bitmap, [whole, area], radius, false);
    }

    /// Draws the part `visible` of a picture that covers `area`. If it only `stands_in` until there is
    /// one in the right size, it is scaled quickly.
    pub fn part(&self, bitmap: &Bitmap, [area, visible]: [Rect; 2], radius: f32, stands_in: bool) {
        self.add(
            Shape::Picture(bitmap.clone(), [area, visible], radius, stands_in),
            self.covered(visible, 1.0),
            None,
        );
    }

    /// How a picture that is moved like that has to be scaled. The best way takes many times as long as
    /// the others, too long for one that only `stands_in`.
    unsafe fn scaling(
        &self,
        bitmap: &Bitmap,
        transform: &Matrix3x2,
        stands_in: bool,
    ) -> D2D1_INTERPOLATION_MODE {
        let mut outer = Matrix3x2::default();
        let (size, pixels) = unsafe {
            self.context.GetTransform(&mut outer);
            (bitmap.GetSize(), bitmap.GetPixelSize())
        };
        let ends = |length: f32, (inner, first): (f32, f32), (outer, offset): (f32, f32)| {
            [0.0, length].map(|at| ((at * inner + first) * outer + offset) * self.scale)
        };
        let across = ends(
            size.width,
            (transform.m11, transform.m31),
            (outer.m11, outer.m31),
        );
        let down = ends(
            size.height,
            (transform.m22, transform.m32),
            (outer.m22, outer.m32),
        );
        let lines = [(across, pixels.width as f32), (down, pixels.height as f32)];
        let is_unscaled = |([start, end], count): ([f32; 2], f32)| {
            (start - start.round()).abs() < 0.01 && (end - start - count).abs() < 0.01
        };
        if lines.into_iter().all(is_unscaled) {
            // Nearly all of them were made as large as they are shown.
            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR
        } else if stands_in {
            D2D1_INTERPOLATION_MODE_MULTI_SAMPLE_LINEAR
        } else {
            D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC
        }
    }

    unsafe fn draw_picture(
        &self,
        bitmap: &Bitmap,
        area: Rect,
        visible: Rect,
        radius: f32,
        stands_in: bool,
    ) -> Result<()> {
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
                interpolationMode: self.scaling(bitmap, &transform, stands_in),
            };
            let brush = D2D1_BRUSH_PROPERTIES {
                opacity: self.opacity,
                transform,
            };
            let brush =
                self.context
                    .CreateBitmapBrush(bitmap, Some(&bitmap_brush), Some(&brush))?;
            let shape = D2D1_ROUNDED_RECT {
                rect: visible.d2d(),
                radiusX: radius,
                radiusY: radius,
            };
            self.context.FillRoundedRectangle(&shape, &brush);
            Ok(())
        }
    }

    /// Soft shadow of a floating surface. `blur` is how far it spreads.
    pub fn shadow(&mut self, area: Rect, radius: f32, blur: f32, strength: f32) {
        self.add_shadow(area, radius, blur, strength, self.scale);
    }

    /// The same for surfaces that change their size all the time. The shadow is painted with only
    /// as many pixels as its blur needs, and in steps of the radius that nobody can tell apart.
    pub fn moving_shadow(&mut self, area: Rect, radius: f32, blur: f32, strength: f32) {
        const STEP: f32 = 4.0;
        let radius = radius.min(area.width.min(area.height) / 2.0);
        let radius = (radius / STEP).round() * STEP;
        // The bell curve then falls off within a few pixels.
        let scale = self.scale.min(5.0 / blur);
        self.add_shadow(area, radius, blur, strength, scale);
    }

    /// `fineness` is how many pixels of the shadow there are for one of the user interface.
    fn add_shadow(&mut self, area: Rect, radius: f32, blur: f32, strength: f32, fineness: f32) {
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
        let covered = self.covered(area.inset(-self.shadows[&key].margin), 2.0);
        self.add(Shape::Shadow(key, area, strength), covered, None);
    }

    unsafe fn draw_shadow(&self, before: Matrix3x2, key: &[u32; 3], area: Rect, strength: f32) {
        let Shadow {
            corner,
            margin,
            size,
            pixel,
        } = &self.shadows[key];
        let fineness = f32::from_bits(key[2]);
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
    }
}

fn create_swap_chain(
    factory: &IDXGIFactory2,
    device: &IDXGIDevice,
    size: (u32, u32),
) -> Result<IDXGISwapChain1> {
    let description = DXGI_SWAP_CHAIN_DESC1 {
        Width: size.0,
        Height: size.1,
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
    Ok(unsafe { factory.CreateSwapChainForComposition(device, &description, None)? })
}

/// Shows the next surface, which differs from the one before in these areas.
fn present(swap_chain: &IDXGISwapChain1, areas: &[RECT], size: (u32, u32)) -> Result<()> {
    let mut areas = areas.to_vec();
    // Without any, all of it is new.
    if areas.contains(&whole(size)) {
        areas.clear();
    }
    let parameters = DXGI_PRESENT_PARAMETERS {
        DirtyRectsCount: areas.len() as u32,
        pDirtyRects: areas.as_mut_ptr(),
        ..Default::default()
    };
    Ok(unsafe { swap_chain.Present1(0, DXGI_PRESENT(0), &parameters) }.ok()?)
}

/// Surfaces are a little larger than necessary, so that few are made while the panel grows.
fn roomy(length: u32) -> u32 {
    length.next_multiple_of(256)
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
    /// Windows itself always uses YaHei.
    fn new(write: &IDWriteFactory, scale: f32, is_fluent: bool) -> Self {
        if is_fluent || Self::is_yahei(scale) {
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

/// The font that the icons of Windows 11 come from.
fn symbol_face(write: &IDWriteFactory) -> Option<IDWriteFontFace> {
    let (mut fonts, mut index, mut found) = (None, 0, BOOL(0));
    unsafe {
        write.GetSystemFontCollection(&mut fonts, false).ok()?;
        let fonts = fonts?;
        let name = w!("Segoe Fluent Icons");
        fonts.FindFamilyName(name, &mut index, &mut found).ok()?;
        if !found.as_bool() {
            return None;
        }
        let (weight, stretch) = (DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STRETCH_NORMAL);
        let family = fonts.GetFontFamily(index).ok()?;
        let font = family.GetFirstMatchingFont(weight, stretch, DWRITE_FONT_STYLE_NORMAL);
        font.ok()?.CreateFontFace().ok()
    }
}

fn text_formats(
    write: &IDWriteFactory,
    scale: f32,
    is_fluent: bool,
) -> Result<HashMap<Style, IDWriteTextFormat>> {
    let family = Family::new(write, scale, is_fluent);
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
    /// How much room its lines take up, also behind text that was made stronger later.
    fn width_drawn(&self) -> f32 {
        let is_line = unsafe { self.inner.GetWordWrapping() } == DWRITE_WORD_WRAPPING_NO_WRAP;
        if is_line {
            self.width * 1.1
        } else {
            self.width.max(unsafe { self.inner.GetMaxWidth() })
        }
    }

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
        canvas_of(SIZE, scale)
    }

    fn canvas_of(size: (u32, u32), scale: f32) -> Canvas {
        let tools = Tools::new(move || Some(size)).unwrap();
        let window = create_window(whole(size)).unwrap();
        Canvas::new(tools, window, scale).unwrap()
    }

    /// The last frame as it is kept for the next one. Much of it may not have been shown.
    fn kept(canvas: &mut Canvas) -> Pixels {
        let mut pixels = Pixels::default();
        canvas.read_page(&mut pixels).unwrap();
        pixels
    }

    fn most_between(one: &Pixels, other: &Pixels) -> u8 {
        assert_eq!((one.width, one.height), (other.width, other.height));
        let differs = one.data.iter().zip(&other.data);
        differs.map(|(a, b)| a.abs_diff(*b)).max().unwrap()
    }

    /// The compositor could not be seen behind it.
    #[test]
    fn nothing_stays_of_glass_that_was_painted_as_a_whole() {
        use super::super::live::Painter;
        with_private_clipboard(|_| {
            crate::win::initialize_com();
            let mut canvas = super::super::app::tests::hidden_canvas();
            let (width, height) = canvas.size;
            let settings = crate::settings::Settings {
                material: crate::settings::Material::Glass,
                ..Default::default()
            };
            let area = rect(0.0, 0.0, width as f32, height as f32);
            let lens = super::super::theme::Theme::new(&settings).panel(area, 0.6);
            let desktop = Pixels {
                width,
                height,
                data: vec![90; (width * height * 4) as usize],
            };
            let middle = |canvas: &Canvas| {
                let shown = canvas.shown_rim();
                let at = ((height / 2 * width + width / 2) * 4) as usize;
                shown.data[at..at + 4].to_vec()
            };
            let mut show = |mut painter: Painter, is_painted: bool| {
                canvas.set_panel(Some(&lens), is_painted).unwrap();
                // Both surfaces.
                for _ in 0..2 {
                    painter.look(&desktop);
                    canvas.show_rim(painter.paint()).unwrap();
                }
                middle(&canvas)
            };
            let all = || Painter::of_all(&lens, 1.0, (width, height));
            assert_eq!(show(all(), true)[3], 255);
            let rim = Painter::new(&lens, 1.0, (width, height));
            assert_eq!(show(rim, false), [0; 4]);
            assert_eq!(show(all(), true)[3], 255);
            drop(canvas);
            blur::end_queue();
        });
    }

    /// A panel with a button of glass on it, as it is shown, without what is behind it.
    fn draw_button(canvas: &mut Canvas) -> Pixels {
        let (width, height) = canvas.size;
        let panel = Lens {
            area: rect(
                0.0,
                0.0,
                width as f32 / canvas.scale,
                height as f32 / canvas.scale,
            ),
            color: Color::hex(0x285ac8),
            ..Lens::CLEAR
        };
        canvas.set_panel(Some(&panel), false).unwrap();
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

    /// Several things above each other, which are moved by `shift` and are not all there.
    fn draw_things(canvas: &mut Canvas, shift: f32, count: usize) {
        let place = rect(20.0, 20.0 + shift, 200.0, 40.0);
        let (white, blue) = (Color::hex(0xffffff), Color::hex(0x3070f0));
        let draw = |canvas: &mut Canvas| {
            canvas.clip(rect(0.0, 10.0, 260.0, 150.0), |canvas| {
                canvas.shadow(place, 12.0, 14.0, 0.5);
                canvas.fill(place, 12.0, blue.alpha(0.6));
                canvas.text("列表 text", Style::Body, place, Align::Center, white);
                for index in 0..count {
                    let area = rect(30.0 + 50.0 * index as f32, 100.0, 40.0, 30.0);
                    canvas.stroke(area, 6.0, white, 1.0);
                    canvas.icon(Icon::Search, 16.0, area, white);
                }
                canvas.fade_edge(rect(0.0, 10.0, 260.0, 150.0), Edge::Top, TOP_FADE, 1.0);
            });
            canvas.blurred(2.0, |canvas| {
                let area = rect(180.0, 120.0 + shift, 60.0, 20.0);
                canvas.text("模糊", Style::Body, area, Align::Start, white);
            });
            canvas.still_glass(1, &button(rect(230.0, 150.0, 50.0, 30.0)));
            // The shadow of the first one is below the second one, which is colored.
            canvas.glass(&Lens {
                aim: (0.6, 0.2),
                ..button(rect(120.0, 90.0 + shift * 0.5, 60.0, 30.0))
            });
            let colored = rect(50.0, 85.0, 64.0, 30.0);
            canvas.glass(&Lens {
                is_clear: false,
                color: blue,
                ..button(colored)
            });
            canvas.text("彩色 text", Style::Label, colored, Align::Center, white);
        };
        canvas.frame(Backdrop::Glass(20.0), draw).unwrap();
    }

    fn button(area: Rect) -> Lens {
        Lens {
            area,
            radius: 15.0,
            ..Lens::CLEAR
        }
    }

    #[test]
    fn a_frame_that_is_only_drawn_where_it_changes_looks_like_a_new_one() {
        with_private_clipboard(|_| {
            for scale in [1.0, 1.5] {
                let mut used = canvas(scale);
                draw_button(&mut used);
                for (shift, count) in [(0.0, 2), (0.0, 3), (7.0, 3), (7.4, 1), (0.0, 1), (0.0, 1)] {
                    draw_things(&mut used, shift, count);
                    let mut fresh = canvas(scale);
                    draw_button(&mut fresh);
                    fresh.forget_page();
                    draw_things(&mut fresh, shift, count);
                    let shown = most_between(&used.shown(), &fresh.shown());
                    let kept = most_between(&kept(&mut used), &kept(&mut fresh));
                    assert!(
                        (shown, kept) == (0, 0),
                        "{scale} {shift} {count}: {shown} {kept}"
                    );
                }
            }
        });
    }

    /// Smaller each way, larger again, and as large as before.
    const SIZES: [(u32, u32); 5] = [(260, 200), (210, 130), (320, 240), (210, 130), SIZE];

    #[test]
    fn a_panel_with_another_size_looks_like_a_new_one() {
        with_private_clipboard(|_| {
            for (scale, is_glass) in [(1.0, false), (1.0, true), (1.5, true)] {
                let draw = |canvas: &mut Canvas, count: usize| {
                    if is_glass {
                        draw_things(canvas, 0.0, count);
                    } else {
                        draw_rows(canvas, count, None);
                    }
                };
                let begin = |canvas: &mut Canvas| {
                    if is_glass {
                        draw_button(canvas);
                    }
                    draw(canvas, 1);
                };
                let mut used = canvas(scale);
                begin(&mut used);
                for size in SIZES {
                    used.resize(size, scale).unwrap();
                    let mut fresh = canvas_of(size, scale);
                    begin(&mut used);
                    begin(&mut fresh);
                    // The surfaces take turns, and only some of each is drawn.
                    for count in [2, 3] {
                        draw(&mut used, count);
                        draw(&mut fresh, count);
                        let shown = most_between(&used.shown(), &fresh.shown());
                        let kept = most_between(&kept(&mut used), &kept(&mut fresh));
                        assert!(
                            (shown, kept) == (0, 0),
                            "{scale} {is_glass} {size:?} {count}: {shown} {kept}"
                        );
                    }
                }
            }
        });
    }

    #[test]
    fn what_was_read_is_brought_up_to_date_after_another_size() {
        with_private_clipboard(|_| {
            let mut used = canvas(1.0);
            let mut pixels = Pixels::default();
            draw_rows(&mut used, 1, None);
            used.read_page(&mut pixels).unwrap();
            for between in [(340, 260), (220, 140)] {
                used.resize(between, 1.0).unwrap();
                draw_rows(&mut used, 2, None);
                used.resize(SIZE, 1.0).unwrap();
                draw_rows(&mut used, 3, None);
                used.read_page(&mut pixels).unwrap();
                let mut fresh = canvas(1.0);
                draw_rows(&mut fresh, 3, None);
                assert_eq!(most_between(&pixels, &kept(&mut fresh)), 0, "{between:?}");
            }
        });
    }

    /// Rows that are the same steps at every size, and how far a ripple has come.
    fn draw_rows(canvas: &mut Canvas, count: usize, front: Option<f32>) {
        let lean = |front| Lean {
            point: (150.0, 100.0),
            span: 420.0,
            pull: 0.5,
            haze: 12.0,
            crest: (front, 28.0, 0.8),
            corner: 8.0,
            surface: Color::hex(0x202020),
        };
        let draw = |canvas: &mut Canvas| {
            canvas.clip(rect(0.0, 0.0, 130.0, 80.0), |canvas| {
                for index in 0..count {
                    let row = rect(10.0, 10.0 + 24.0 * index as f32, 100.0, 20.0);
                    canvas.fill(row, 6.0, Color::hex(0x3478f6));
                }
            });
            if let Some(front) = front {
                canvas.lean(&lean(front));
            }
        };
        canvas
            .frame(Backdrop::Color(Color::hex(0x202020)), draw)
            .unwrap();
    }

    #[test]
    fn a_panel_leans_in_at_the_size_that_it_has_now() {
        with_private_clipboard(|_| {
            let mut used = canvas(1.0);
            draw_button(&mut used);
            for (step, size) in SIZES.into_iter().enumerate() {
                used.resize(size, 1.0).unwrap();
                let mut fresh = canvas_of(size, 1.0);
                draw_button(&mut fresh);
                for canvas in [&mut used, &mut fresh] {
                    draw_rows(canvas, 3, Some(20.0 + step as f32));
                }
                let most = most_between(&used.shown(), &fresh.shown());
                assert_eq!(most, 0, "{size:?}");
            }
        });
    }

    #[test]
    fn a_panel_that_leans_in_shows_what_is_on_it_now() {
        with_private_clipboard(|_| {
            let draw = |canvas: &mut Canvas, count: usize, front: Option<f32>| {
                let lean = |front| Lean {
                    point: (150.0, 100.0),
                    span: 420.0,
                    pull: 0.5,
                    haze: 12.0,
                    crest: (front, 28.0, 0.8),
                    corner: 8.0,
                    surface: Color::hex(0x202020),
                };
                let draw = |canvas: &mut Canvas| {
                    for index in 0..count {
                        let row = rect(20.0, 20.0 + 30.0 * index as f32, 200.0, 24.0);
                        canvas.fill(row, 6.0, Color::hex(0x3478f6));
                    }
                    if let Some(front) = front {
                        canvas.lean(&lean(front));
                    }
                    canvas.fill(rect(40.0, 60.0, 60.0, 20.0), 4.0, Color::hex(0xff0000));
                };
                canvas.frame(Backdrop::Glass(8.0), draw).unwrap();
            };
            let mut used = canvas(1.0);
            draw_button(&mut used);
            for (count, front) in [
                (3, None),
                (3, Some(20.0)),
                (3, Some(30.0)),
                (2, Some(40.0)),
                (2, Some(50.0)),
                (2, None),
                (4, Some(60.0)),
            ] {
                draw(&mut used, count, front);
                let mut fresh = canvas(1.0);
                draw_button(&mut fresh);
                fresh.forget_page();
                draw(&mut fresh, count, front);
                assert!(used.shown().data == fresh.shown().data, "{count} {front:?}");
            }
        });
    }

    #[test]
    fn a_picture_in_its_own_size_is_shown_as_it_is() {
        with_private_clipboard(|_| {
            for scale in [1.0, 1.25, 1.5] {
                let mut canvas = canvas(scale);
                let (width, height) = (60, 40);
                let color = |index: u32| {
                    let (x, y) = (index % width, index / width);
                    [
                        (x * 37 % 256) as u8,
                        (y * 91 % 256) as u8,
                        (x * y % 256) as u8,
                        255,
                    ]
                };
                let pixels = Pixels {
                    width,
                    height,
                    data: (0..width * height).flat_map(color).collect(),
                };
                let bitmap = canvas.create_bitmap(&pixels).unwrap();
                let area = |left: f32, factor: f32| {
                    let size = [width, height].map(|length| length as f32 * factor / scale);
                    rect(left / scale, 20.0 / scale, size[0], size[1])
                };
                let black = Backdrop::Color(Color::hex(0));
                let draw = |canvas: &mut Canvas| canvas.bitmap(&bitmap, area(30.0, 1.0), 0.0);
                canvas.frame(black, draw).unwrap();
                let shown = canvas.shown();
                for y in 0..height {
                    let row = |pixels: &Pixels, x: u32, y: u32| {
                        let start = ((y * pixels.width + x) * 4) as usize;
                        pixels.data[start..start + 4 * width as usize].to_vec()
                    };
                    assert!(row(&shown, 30, y + 20) == row(&pixels, 0, y), "{scale} {y}");
                }
                // Between two pixels, or larger, it has to be mixed.
                for (left, factor) in [(30.5, 1.0), (30.0, 1.1)] {
                    let transform = Matrix3x2 {
                        m11: factor,
                        m12: 0.0,
                        m21: 0.0,
                        m22: factor,
                        m31: left / scale,
                        m32: 20.0 / scale,
                    };
                    let scaling = unsafe { canvas.scaling(&bitmap, &transform, false) };
                    assert_eq!(scaling, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC);
                }
            }
        });
    }

    #[test]
    fn nothing_is_drawn_while_nothing_changes() {
        with_private_clipboard(|_| {
            let mut canvas = canvas(1.0);
            let count = |canvas: &Canvas| unsafe { canvas.swap_chain.GetLastPresentCount() };
            draw_button(&mut canvas);
            draw_things(&mut canvas, 0.0, 2);
            let before = count(&canvas).unwrap();
            draw_things(&mut canvas, 0.0, 2);
            assert_eq!(count(&canvas).unwrap(), before);
            draw_things(&mut canvas, 0.0, 3);
            assert_eq!(count(&canvas).unwrap(), before + 1);
        });
    }

    #[test]
    fn it_is_told_before_the_screen_shows_something_else() {
        with_private_clipboard(|_| {
            let mut canvas = canvas(1.0);
            let swap_chain = canvas.swap_chain.clone();
            let count = || unsafe { swap_chain.GetLastPresentCount() }.unwrap();
            let start = count();
            let mut told = Vec::new();
            for width in [20.0, 20.0, 30.0] {
                let area = rect(10.0, 10.0, width, 20.0);
                let draw = |canvas: &mut Canvas| canvas.fill(area, 0.0, Color::hex(0xffffff));
                let black = Backdrop::Color(Color::hex(0));
                let tell = || told.push(count() - start);
                canvas.frame_after(black, draw, tell).unwrap();
            }
            // The second one looks like the first one.
            assert_eq!((told, count() - start), (vec![0, 1], 2));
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
