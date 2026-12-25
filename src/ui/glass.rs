//! Liquid glass: rounded pieces that bend, blur and light what was drawn below them.
//!
//! Direct2D cannot do that, so shaders draw them (`glass.hlsl`) into the same surface. The shaders
//! and the values here come from Liquid Glass UI (https://github.com/bilalgursen/liquid-glass),
//! MIT License, Copyright (c) 2026 Bilal Abdullah Gürşen, see LICENSES.md.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIResource1, IDXGISurface};
use windows::core::Interface;

use super::canvas::{Color, Rect, rect};
use crate::image::Pixels;
use crate::win::Result;

/// Controls are designed this high.
pub const DESIGN_HEIGHT: f32 = 120.0;

/// Each level of what lies below is half as large as the one before.
const LEVELS: u32 = 5;
/// Areas begin and end at whole pixels of the smallest level.
const COARSE: i32 = 1 << (LEVELS - 1);

/// How far the panel may be from what glass on it shows of it, of 255, and the time between two
/// corrections while it changes. Most of that glass is colored, so much less can be seen of it.
const LAG: u8 = 3;
const BETWEEN_STILLS: Duration = Duration::from_millis(150);
/// Distance of the pixels that are compared for that.
const SAMPLES: usize = 16;

/// How far around it glass mirrors, as a share of its height, and its limits in pixels.
const REACH: (f32, f32, f32) = (0.55, 24.0, 96.0);

/// Light that comes up where something was pressed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Light {
    /// From the middle of the glass, in pixels.
    pub x: f32,
    pub y: f32,
    pub radius: f32,
    pub amount: f32,
}

/// A line along the rim.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub color: Color,
    pub width: f32,
}

/// A round part that has come off the body, or is about to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Droplet {
    /// From the middle of the body.
    pub x: f32,
    pub radius: f32,
    /// How softly the two melt into each other.
    pub bridge: f32,
}

/// One piece of glass. Lengths are pixels, and design units where it says so.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lens {
    pub area: Rect,
    pub radius: f32,
    /// Pixels in one design unit.
    pub unit: f32,
    pub droplet: Option<Droplet>,
    /// How wide the edge is that curves down, in design units.
    pub bevel: f32,
    /// How deep glass with square corners bends, in design units.
    pub band: f32,

    /// Shows what is below it. Otherwise it is colored through and through.
    pub is_clear: bool,
    pub refraction: f32,
    pub magnify: f32,
    pub dispersion: f32,
    /// In the middle and at the edge, as levels of the original size.
    pub blur: (f32, f32),
    pub bend_curve: f32,
    pub bend_depth: f32,
    /// Bends towards the middle by this many pixels each way, instead of along the rim.
    pub radial: (f32, f32),
    pub frost_blur: f32,
    pub frost_mix: f32,
    pub saturation: f32,

    /// How much of its own color covers what is below.
    pub tint: f32,
    pub color: Color,
    pub color_edge: Color,
    /// The color of the page around it.
    pub surface: Color,

    /// Multiplies all light and shading.
    pub strength: f32,
    pub rim: f32,
    pub inner: f32,
    pub reflection: f32,
    pub caustic: f32,
    pub mirror: f32,
    /// In design units.
    pub shadow: f32,
    pub shadow_softness: f32,
    pub shadow_offset: f32,
    /// The shadow begins right at the glass.
    pub is_flush: bool,

    pub border: Option<Line>,
    pub outline: Option<Line>,
    pub glow: Light,
    pub light: Light,
    /// The direction to the mouse, and how much the light on the rim follows it.
    pub aim: (f32, f32),
}

impl Lens {
    /// A button of clear glass at rest.
    pub const CLEAR: Self = Self {
        area: rect(0.0, 0.0, 0.0, 0.0),
        radius: 0.0,
        unit: 1.0,
        droplet: None,
        bevel: 50.4,
        band: 0.0,
        is_clear: true,
        refraction: 44.0,
        magnify: 0.0,
        dispersion: 0.12,
        blur: (0.35, 2.2),
        bend_curve: 1.6,
        bend_depth: 1.0,
        radial: (0.0, 0.0),
        frost_blur: 0.0,
        frost_mix: 1.0,
        saturation: 1.0,
        tint: 0.6,
        color: Color::hex(0xffffff),
        color_edge: Color::hex(0xffffff),
        surface: Color::hex(0xffffff),
        strength: 1.0,
        rim: 1.0,
        inner: 1.0,
        reflection: 1.0,
        caustic: 1.0,
        mirror: 1.0,
        shadow: 0.12 * 0.55,
        shadow_softness: 34.0 * 0.6,
        shadow_offset: 22.0 * 0.5,
        is_flush: false,
        border: None,
        outline: None,
        glow: Light {
            x: 0.0,
            y: 0.0,
            radius: 0.0,
            amount: 0.0,
        },
        light: Light {
            x: 0.0,
            y: 0.0,
            radius: 0.0,
            amount: 0.0,
        },
        aim: (0.0, 0.0),
    };

    /// How far around it glass of its height mirrors.
    fn reach(&self) -> f32 {
        if self.is_clear && self.mirror > 0.0 {
            (self.area.height * REACH.0).clamp(REACH.1, REACH.2)
        } else {
            0.0
        }
    }

    /// The body and what has come off it.
    fn extent(&self) -> Rect {
        let Some(droplet) = self.droplet else {
            return self.area;
        };
        let middle = self.area.x + self.area.width / 2.0 + droplet.x;
        let left = self.area.x.min(middle - droplet.radius);
        let right = self.area.right().max(middle + droplet.radius);
        rect(left, self.area.y, right - left, self.area.height)
    }

    /// Everything it draws, with its shadow.
    fn drawn(&self) -> Rect {
        let extent = self.extent();
        if self.shadow <= 0.0 {
            return extent.inset(-1.0);
        }
        let soft = self.shadow_softness * 1.5 * self.unit + 1.0;
        let below = self.shadow_offset * 1.6 * self.unit;
        rect(
            extent.x - soft,
            extent.y - soft,
            extent.width + 2.0 * soft,
            extent.height + 2.0 * soft + below,
        )
    }

    /// What its rim shows lies further inside, and beyond the opposite edge if it is low.
    fn beyond(&self) -> f32 {
        let (across, down) = self.radial;
        (across - self.area.width)
            .max(down - self.area.height)
            .max(0.0)
    }

    /// Everything that can be seen in it.
    fn seen(&self) -> Rect {
        let around = (self.reach() * 1.2).max(self.frost_blur * 1.5).max(4.0);
        self.extent().inset(-around - self.beyond())
    }
}

/// How the coordinates of the canvas become pixels of its surface.
#[derive(Clone, Copy)]
pub struct Mapping {
    pub factor: f32,
    pub x: f32,
    pub y: f32,
    /// Everything outside of it is left as it is.
    pub clip: RECT,
    pub opacity: f32,
}

impl Mapping {
    fn pixels(&self, area: Rect) -> RECT {
        RECT {
            left: (area.x * self.factor + self.x).floor() as i32,
            top: (area.y * self.factor + self.y).floor() as i32,
            right: (area.right() * self.factor + self.x).ceil() as i32,
            bottom: (area.bottom() * self.factor + self.y).ceil() as i32,
        }
    }
}

/// `Lens` in `glass.hlsl`.
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Constants {
    pub center: [f32; 2],
    pub unit: f32,
    pub device_pixel: f32,
    pub half: [f32; 2],
    pub radius: f32,
    pub bevel: f32,
    pub droplet: [f32; 3],
    pub light_mix: f32,
    pub band: f32,
    pub refraction: f32,
    pub magnify: f32,
    pub dispersion: f32,
    pub blur: [f32; 2],
    pub blur_shift: f32,
    pub tint: f32,
    pub frost_blur: f32,
    pub frost_mix: f32,
    pub bend_curve: f32,
    pub edge_band: f32,
    pub radial: [f32; 2],
    pub saturation: f32,
    pub is_clear: f32,
    pub rim: f32,
    pub rim_width: f32,
    pub fresnel: f32,
    pub inner: f32,
    pub caustic: f32,
    pub top_reflection: f32,
    pub top_base: f32,
    pub edge_clear: f32,
    pub shadow: f32,
    pub shadow_softness: f32,
    pub shadow_offset: f32,
    pub shadow_flush: f32,
    pub surface: [f32; 3],
    pub css_pixel: f32,
    pub color: [f32; 3],
    pub opacity: f32,
    pub color_edge: [f32; 3],
    pub unused: f32,
    pub border: [f32; 4],
    pub outline: [f32; 4],
    pub border_width: f32,
    pub outline_width: f32,
    pub light_direction: [f32; 2],
    pub glow: [f32; 4],
    pub light: [f32; 4],
    pub mirror: [f32; 4],
    pub reach: f32,
    pub softness: f32,
    pub below_offset: [f32; 2],
    pub below_scale: [f32; 2],
    pub frost_scale: [f32; 2],
    pub bounds: [f32; 4],
    pub frost_offset: [f32; 2],
    pub unused2: [f32; 2],
}

impl Constants {
    pub fn new(lens: &Lens, place: &Mapping) -> Self {
        // As in the original, one of its pixels is one at a scale of 100 %.
        let unit = lens.unit.max(1e-3);
        let device = unit * place.factor;
        let (width, height) = (lens.area.width / 2.0, lens.area.height / 2.0);
        let least = width.min(height);
        let strength = lens.strength;
        let rgb = |color: Color| [color.r, color.g, color.b];
        let line = |line: Option<Line>| {
            line.map_or(([0.0; 4], 0.0), |line| {
                let Color { r, g, b, a } = line.color;
                ([r, g, b, a], line.width / unit)
            })
        };
        let light = |light: Light| {
            [
                light.x / unit,
                light.y / unit,
                (light.radius / unit).max(1e-3),
                light.amount.max(0.0),
            ]
        };
        let (border, border_width) = line(lens.border);
        let (outline, outline_width) = line(lens.outline);
        let reach = lens.reach();
        let mirror = if reach > 0.0 { lens.mirror } else { 0.0 };
        let (aim_x, aim_y) = lens.aim;
        let far = aim_x.hypot(aim_y);
        Self {
            center: [
                (lens.area.x + width) * place.factor + place.x,
                (lens.area.y + height) * place.factor + place.y,
            ],
            unit: device,
            device_pixel: 1.0 / device,
            half: [(width / unit).max(0.5), (height / unit).max(0.5)],
            radius: lens.radius.min(least - 0.5).max(0.0) / unit,
            bevel: lens.bevel.max(2.0),
            droplet: lens.droplet.map_or([0.0; 3], |droplet| {
                [droplet.x, droplet.radius, droplet.bridge].map(|length| length / unit)
            }),
            light_mix: if far > 0.0 { far.min(1.0) } else { 0.0 },
            band: lens.band,
            refraction: lens.refraction,
            magnify: lens.magnify,
            dispersion: lens.dispersion,
            blur: [lens.blur.0, lens.blur.1],
            blur_shift: (device / 2.27).max(1e-3).log2(),
            tint: lens.tint,
            frost_blur: lens.frost_blur / unit,
            frost_mix: lens.frost_mix,
            bend_curve: lens.bend_curve,
            edge_band: 0.35 * lens.bend_depth.max(0.05),
            radial: [lens.radial.0 / unit, lens.radial.1 / unit],
            saturation: lens.saturation,
            is_clear: f32::from(lens.is_clear),
            rim: 0.55 * strength * lens.rim,
            rim_width: 1.0,
            fresnel: 0.02 * lens.rim,
            inner: 0.1 * strength * lens.inner,
            caustic: 0.08 * strength * lens.caustic,
            top_reflection: 0.3 * strength * lens.reflection,
            top_base: 0.02 * strength * lens.reflection,
            edge_clear: 0.2,
            shadow: lens.shadow,
            shadow_softness: lens.shadow_softness,
            shadow_offset: lens.shadow_offset,
            shadow_flush: f32::from(lens.is_flush),
            surface: rgb(lens.surface),
            css_pixel: 1.0 / unit,
            color: rgb(lens.color),
            opacity: place.opacity,
            color_edge: rgb(lens.color_edge),
            unused: 0.0,
            border,
            outline,
            // As much of the border as the outline covers is added to it.
            border_width: border_width
                + if border_width > 0.0 {
                    outline_width
                } else {
                    0.0
                },
            outline_width,
            light_direction: if far > 0.0 {
                [aim_x / far, aim_y / far]
            } else {
                [0.0, -1.0]
            },
            glow: light(lens.glow),
            light: light(lens.light),
            mirror: [
                mirror,
                0.7 * mirror,
                // Behind the bevel the glass is flat, so it would end there all at once.
                (0.58 * least.min(reach).max(1.0) / unit).min(lens.bevel),
                0.65,
            ],
            reach: reach / unit,
            softness: reach / unit,
            ..Default::default()
        }
    }
}

/// `Lean` in `glass.hlsl`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct LeanConstants {
    point: [f32; 2],
    reach: f32,
    scale: f32,
    span: f32,
    pull: f32,
    haze: f32,
    crest_front: f32,
    crest_width: f32,
    crest_strength: f32,
    unit: f32,
    corner: f32,
    texture: [f32; 2],
    unused2: [f32; 2],
}

/// How the whole panel leans in to a point, in pixels of the canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Lean {
    pub point: (f32, f32),
    /// How far it can be felt.
    pub span: f32,
    /// How much is drawn towards the point, 0 to 1.
    pub pull: f32,
    /// How blurred it is around the point.
    pub haze: f32,
    /// How far the ripple has come, how wide and how strong it is.
    pub crest: (f32, f32, f32),
    /// How round the panel is.
    pub corner: f32,
}

struct Surface {
    texture: ID3D11Texture2D,
    target: ID3D11RenderTargetView,
    view: ID3D11ShaderResourceView,
    size: (u32, u32),
}

struct Levels {
    texture: ID3D11Texture2D,
    all: ID3D11ShaderResourceView,
    /// To draw into a level and to read only from it.
    each: Vec<(ID3D11RenderTargetView, ID3D11ShaderResourceView)>,
    size: (u32, u32),
}

/// What is on the screen below the panel, with some of what is around it.
pub struct Desktop {
    pub pixels: Pixels,
    /// How far the panel is inside of it, in pixels.
    pub margin: u32,
}

pub struct Pipeline {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    cover: ID3D11VertexShader,
    merge: ID3D11PixelShader,
    halve: ID3D11PixelShader,
    frost: ID3D11PixelShader,
    lens: ID3D11PixelShader,
    lean: ID3D11PixelShader,
    constants: ID3D11Buffer,
    lean_constants: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    over: ID3D11BlendState,
    clipped: ID3D11RasterizerState,
    below: Option<Levels>,
    desktop: Option<Levels>,
    frosted: Option<Surface>,
    /// The panel itself without anything on it, and how often it was made.
    panel: Option<Levels>,
    panels: u32,
    /// Some pixels of the panel as it was when `panels` was counted last, and when that was.
    samples: Vec<u8>,
    sampled: Instant,
    /// The panel has changed since then.
    lags: bool,
    stills: HashMap<u64, Still>,
}

/// Glass that lies on nothing but the panel. It is kept as long as it looks the same, because most
/// of it does not change from one frame to the next.
struct Still {
    surface: Surface,
    state: (Constants, u32),
    /// Another frame has been drawn since it was used.
    is_old: bool,
}

macro_rules! shader {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".cso"))
    };
}

impl Pipeline {
    pub fn new(device: &IDXGIDevice) -> Result<Self> {
        let device: ID3D11Device = device.cast()?;
        unsafe {
            let context = device.GetImmediateContext()?;
            let pixel = |code: &[u8]| {
                let mut shader = None;
                device.CreatePixelShader(code, None, Some(&mut shader))?;
                Ok::<_, crate::win::Error>(shader.ok_or("无法创建着色器")?)
            };
            let mut cover = None;
            device.CreateVertexShader(shader!("cover"), None, Some(&mut cover))?;
            let buffer = |size: usize| {
                let description = D3D11_BUFFER_DESC {
                    ByteWidth: size as u32,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                };
                let mut buffer = None;
                device.CreateBuffer(&description, None, Some(&mut buffer))?;
                Ok::<_, crate::win::Error>(buffer.ok_or("无法创建着色器")?)
            };
            let description = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: D3D11_FLOAT32_MAX,
                ..Default::default()
            };
            let mut sampler = None;
            device.CreateSamplerState(&description, Some(&mut sampler))?;
            let mut description = D3D11_BLEND_DESC::default();
            description.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut over = None;
            device.CreateBlendState(&description, Some(&mut over))?;
            let description = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: true.into(),
                ScissorEnable: true.into(),
                ..Default::default()
            };
            let mut clipped = None;
            device.CreateRasterizerState(&description, Some(&mut clipped))?;
            Ok(Self {
                cover: cover.ok_or("无法创建着色器")?,
                merge: pixel(shader!("merge"))?,
                halve: pixel(shader!("halve"))?,
                frost: pixel(shader!("frost"))?,
                lens: pixel(shader!("lens"))?,
                lean: pixel(shader!("lean"))?,
                constants: buffer(size_of::<Constants>())?,
                lean_constants: buffer(size_of::<LeanConstants>())?,
                sampler: sampler.ok_or("无法创建着色器")?,
                over: over.ok_or("无法创建着色器")?,
                clipped: clipped.ok_or("无法创建着色器")?,
                below: None,
                desktop: None,
                frosted: None,
                panel: None,
                panels: 0,
                samples: Vec::new(),
                sampled: Instant::now(),
                lags: false,
                stills: HashMap::new(),
                context,
                device,
            })
        }
    }

    /// Makes the picture of the panel itself: `lens` over the desktop. Returns it for Direct2D.
    pub fn make_panel(
        &mut self,
        desktop: &Desktop,
        lens: &Lens,
        place: &Mapping,
        (width, height): (u32, u32),
    ) -> Result<IDXGISurface> {
        let pixels = &desktop.pixels;
        let size = (pixels.width, pixels.height);
        if !self
            .desktop
            .as_ref()
            .is_some_and(|levels| fits(levels.size, size))
        {
            self.desktop = Some(Levels::new(&self.device, size)?);
        }
        if !self
            .panel
            .as_ref()
            .is_some_and(|panel| fits(panel.size, (width, height)))
        {
            self.panel = Some(Levels::new(&self.device, (width, height))?);
        }
        let (Some(levels), Some(panel)) = (self.desktop.take(), self.panel.take()) else {
            unreachable!("made above");
        };
        let source = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: size.0,
            bottom: size.1,
            back: 1,
        };
        unsafe {
            self.context.UpdateSubresource(
                &levels.texture,
                0,
                Some(&source),
                pixels.data.as_ptr().cast(),
                size.0 * 4,
                0,
            );
        }
        self.shrink(&levels, whole(size), size);
        let margin = desktop.margin as f32;
        let mut constants = Constants::new(lens, place);
        constants.below_offset = [margin; 2];
        constants.bounds = [
            -margin,
            -margin,
            size.0 as f32 - margin,
            size.1 as f32 - margin,
        ];
        let area = whole((width, height));
        let result = self.draw_lens(lens, &levels, &panel, area, constants);
        self.shrink(&panel, area, (width, height));
        self.panels += 1;
        (self.samples, self.lags) = (Vec::new(), false);
        let surface = panel.surface();
        (self.desktop, self.panel) = (Some(levels), Some(panel));
        self.release();
        result?;
        surface
    }

    /// Replaces the picture of the panel by another one of the same size. Glass that lies on it is
    /// not drawn anew for changes that can hardly be seen in it, or more often than would be
    /// noticed. [`catch_up`](Self::catch_up) does that for the last one.
    pub fn update_panel(&mut self, pixels: &Pixels) {
        let size = (pixels.width, pixels.height);
        let Some(panel) = self.panel.as_ref().filter(|panel| fits(panel.size, size)) else {
            return;
        };
        let area = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: size.0,
            bottom: size.1,
            back: 1,
        };
        unsafe {
            let data = pixels.data.as_ptr().cast();
            self.context
                .UpdateSubresource(&panel.texture, 0, Some(&area), data, size.0 * 4, 0);
        }
        let row = size.0 as usize * 4;
        let lines = pixels.data.chunks_exact(row).skip(SAMPLES / 2);
        let samples = lines.step_by(SAMPLES).flat_map(|line| {
            let pixels = line.chunks_exact(4).skip(SAMPLES / 2);
            pixels.step_by(SAMPLES).flat_map(|pixel| &pixel[..3])
        });
        let samples: Vec<u8> = samples.copied().collect();
        let differs = |(one, other): (&u8, &u8)| one.abs_diff(*other) > LAG;
        let is_far =
            samples.len() != self.samples.len() || samples.iter().zip(&self.samples).any(differs);
        self.lags |= samples != self.samples;
        if is_far && self.sampled.elapsed() >= BETWEEN_STILLS {
            self.samples = samples;
            self.renew_stills(size);
        }
    }

    /// Lets all glass that lies on the panel show it as it is now.
    pub fn catch_up(&mut self, size: (u32, u32)) {
        if self.lags {
            self.samples.clear();
            self.renew_stills(size);
        }
    }

    fn renew_stills(&mut self, size: (u32, u32)) {
        if let Some(panel) = self.panel.take() {
            self.shrink(&panel, whole(size), size);
            self.panel = Some(panel);
            self.release();
        }
        self.panels += 1;
        (self.sampled, self.lags) = (Instant::now(), false);
    }

    fn draw_lens(
        &mut self,
        lens: &Lens,
        levels: &Levels,
        panel: &Levels,
        area: RECT,
        mut constants: Constants,
    ) -> Result<()> {
        let Color { r, g, b, .. } = lens.color;
        unsafe {
            self.context
                .ClearRenderTargetView(&panel.each[0].0, &[r, g, b, 1.0]);
        }
        self.draw_frost(lens, levels, panel.size, area, &mut constants)?;
        constants.below_scale = inverse(levels.size);
        let views = [Some(levels.all.clone()), self.frost_view()];
        let target = &panel.each[0].0;
        self.pass(
            &self.lens, target, panel.size, area, &views, &constants, true,
        );
        Ok(())
    }

    /// Draws `lens` over the panel alone into a picture of its own, unless that was done before.
    /// Returns the picture if it is a new one, and where it belongs. `begin` is called before
    /// anything is drawn.
    pub fn draw_still(
        &mut self,
        name: u64,
        lens: &Lens,
        place: &Mapping,
        size: (u32, u32),
        begin: impl FnOnce(),
    ) -> Result<(Option<IDXGISurface>, (i32, i32))> {
        let area = place.pixels(lens.drawn());
        let (left, top) = (area.left, area.top);
        let needed = ((area.right - left) as u32, (area.bottom - top) as u32);
        let mut constants = Constants::new(lens, place);
        constants.opacity = 1.0;
        constants.bounds = [0.0, 0.0, size.0 as f32, size.1 as f32];
        let state = (constants, self.panels);
        let at = (left, top);
        if let Some(still) = self.stills.get_mut(&name)
            && still.state == state
        {
            still.is_old = false;
            return Ok((None, at));
        }
        let Some(panel) = self.panel.take() else {
            return Ok((None, at));
        };
        begin();
        let before = self.stills.remove(&name);
        let before = before.filter(|still| fits(still.surface.size, needed));
        let is_new = before.is_none();
        let surface = match before {
            Some(still) => still.surface,
            None => Surface::new(&self.device, needed)?,
        };
        let body = overlap(place.pixels(lens.extent().inset(-2.0)), whole(size));
        let result = if lens.is_clear {
            self.draw_frost(lens, &panel, size, body, &mut constants)
        } else {
            Ok(())
        };
        // From here on, everything is seen from the corner of the picture.
        let [x, y] = [left as f32, top as f32];
        constants.center = [constants.center[0] - x, constants.center[1] - y];
        constants.bounds = [-x, -y, size.0 as f32 - x, size.1 as f32 - y];
        constants.below_offset = [x, y];
        constants.frost_offset = [x, y];
        constants.below_scale = inverse(panel.size);
        let views = [Some(panel.all.clone()), self.frost_view()];
        unsafe {
            self.context
                .ClearRenderTargetView(&surface.target, &[0.0; 4]);
        }
        let target = &surface.target;
        self.pass(
            &self.lens,
            target,
            surface.size,
            whole(needed),
            &views,
            &constants,
            true,
        );
        self.release();
        self.panel = Some(panel);
        let picture = is_new.then(|| surface.texture.cast()).transpose()?;
        let is_old = false;
        self.stills.insert(
            name,
            Still {
                surface,
                state,
                is_old,
            },
        );
        result?;
        Ok((picture, at))
    }

    pub fn has_still(&self, name: u64) -> bool {
        self.stills.contains_key(&name)
    }

    pub fn forget_stills(&mut self) {
        self.stills.clear();
    }

    /// Forgets pictures that were not used for a frame.
    pub fn retain_stills(&mut self) {
        self.stills
            .retain(|_, still| !std::mem::replace(&mut still.is_old, true));
    }

    /// Draws `lens` on `target`, which has this size and can be read as `content`.
    pub fn draw(
        &mut self,
        content: &ID3D11Texture2D,
        size: (u32, u32),
        lens: &Lens,
        place: &Mapping,
    ) -> Result<()> {
        let all = whole(size);
        let area = overlap(overlap(place.pixels(lens.drawn()), place.clip), all);
        if is_empty(area) || place.opacity <= 0.0 {
            return Ok(());
        }
        let target = target_view(&self.device, content, None)?;
        let mut constants = Constants::new(lens, place);
        constants.bounds = [0.0, 0.0, size.0 as f32, size.1 as f32];
        if !lens.is_clear {
            self.pass(&self.lens, &target, size, area, &[], &constants, true);
            self.release();
            return Ok(());
        }
        self.look_below(content, size, place.pixels(lens.seen()))?;
        let Some(levels) = self.below.take() else {
            return Ok(());
        };
        let body = lens.extent().inset(-2.0 - lens.beyond());
        let body = overlap(place.pixels(body), all);
        let frost = self.draw_frost(lens, &levels, size, body, &mut constants);
        constants.below_scale = inverse(levels.size);
        let views = [Some(levels.all.clone()), self.frost_view()];
        self.pass(&self.lens, &target, size, area, &views, &constants, true);
        self.below = Some(levels);
        self.release();
        frost
    }

    /// Bends the whole panel with everything on it.
    pub fn lean(
        &mut self,
        content: &ID3D11Texture2D,
        size: (u32, u32),
        lean: &Lean,
        scale: f32,
    ) -> Result<()> {
        let target = target_view(&self.device, content, None)?;
        self.look_below(content, size, whole(size))?;
        let Some(levels) = &self.below else {
            return Ok(());
        };
        let (front, width, strength) = lean.crest;
        let constants = LeanConstants {
            point: [lean.point.0 * scale, lean.point.1 * scale],
            reach: lean.span * 1.15 * scale,
            scale: (lean.span / 600.0).clamp(0.25, 1.0),
            span: lean.span * scale,
            pull: lean.pull,
            haze: lean.haze * scale,
            crest_front: front * scale,
            crest_width: width * scale,
            crest_strength: strength,
            unit: scale,
            corner: lean.corner * scale,
            texture: inverse(levels.size),
            ..Default::default()
        };
        unsafe {
            let data = (&raw const constants).cast();
            self.context
                .UpdateSubresource(&self.lean_constants, 0, None, data, 0, 0);
            self.context
                .PSSetConstantBuffers(1, Some(&[Some(self.lean_constants.clone())]));
        }
        let bounds = Constants {
            bounds: [0.0, 0.0, size.0 as f32, size.1 as f32],
            ..Default::default()
        };
        let views = [Some(levels.all.clone())];
        self.pass(
            &self.lean,
            &target,
            size,
            whole(size),
            &views,
            &bounds,
            true,
        );
        self.release();
        Ok(())
    }

    /// Puts together what was drawn so far and the panel, at least in `area`, in all levels.
    fn look_below(
        &mut self,
        content: &ID3D11Texture2D,
        size: (u32, u32),
        area: RECT,
    ) -> Result<()> {
        if !self
            .below
            .as_ref()
            .is_some_and(|levels| fits(levels.size, size))
        {
            self.below = Some(Levels::new(&self.device, size)?);
        }
        let Some(levels) = self.below.take() else {
            return Ok(());
        };
        // One pixel of the smallest level more, because pixels are read together with others.
        let coarse = |value: i32, more: i32| (value.div_euclid(COARSE) + more) * COARSE;
        let area = overlap(
            RECT {
                left: coarse(area.left, -1),
                top: coarse(area.top, -1),
                right: coarse(area.right, 2),
                bottom: coarse(area.bottom, 2),
            },
            whole(levels.size),
        );
        let constants = Constants {
            bounds: [0.0, 0.0, size.0 as f32, size.1 as f32],
            ..Default::default()
        };
        let views = [
            Some(texture_view(&self.device, content, None)?),
            self.panel.as_ref().map(|panel| panel.each[0].1.clone()),
        ];
        let target = &levels.each[0].0;
        self.pass(
            &self.merge,
            target,
            levels.size,
            area,
            &views,
            &constants,
            false,
        );
        self.shrink(&levels, area, size);
        self.below = Some(levels);
        Ok(())
    }

    /// Fills the smaller levels within `area`. The picture has this `length` and is in the corner
    /// of a texture that may be larger.
    fn shrink(&self, levels: &Levels, area: RECT, length: (u32, u32)) {
        for level in 1..levels.each.len() {
            let size = (levels.size.0 >> level, levels.size.1 >> level);
            // One more pixel, because it is read together with the last one of the picture.
            let part = RECT {
                left: area.left >> level,
                top: area.top >> level,
                right: ((area.right + (1 << level) - 1) >> level) + 1,
                bottom: ((area.bottom + (1 << level) - 1) >> level) + 1,
            };
            let part = overlap(part, whole(size));
            let filled = |length: u32| length.div_ceil(1 << (level - 1)) as f32;
            let constants = Constants {
                below_scale: inverse((2 * size.0, 2 * size.1)),
                bounds: [0.0, 0.0, filled(length.0), filled(length.1)],
                ..Default::default()
            };
            let views = [Some(levels.each[level - 1].1.clone())];
            let target = &levels.each[level].0;
            self.pass(&self.halve, target, size, part, &views, &constants, false);
        }
    }

    /// Blurs what is below in `area` if the glass is frosted, at a lower resolution.
    fn draw_frost(
        &mut self,
        lens: &Lens,
        levels: &Levels,
        size: (u32, u32),
        area: RECT,
        constants: &mut Constants,
    ) -> Result<()> {
        if lens.frost_blur <= 0.0 || is_empty(area) {
            constants.frost_blur = 0.0;
            return Ok(());
        }
        if !self
            .frosted
            .as_ref()
            .is_some_and(|surface| fits(surface.size, size))
        {
            self.frosted = Some(Surface::new(&self.device, size)?);
        }
        let Some(frosted) = &self.frosted else {
            return Ok(());
        };
        // Nothing smaller than the blur is left to see.
        let factor = if constants.frost_blur * constants.unit > 6.0 {
            4
        } else {
            2
        };
        let part = RECT {
            left: area.left.div_euclid(factor) - 1,
            top: area.top.div_euclid(factor) - 1,
            right: area.right.div_euclid(factor) + 2,
            bottom: area.bottom.div_euclid(factor) + 2,
        };
        let part = overlap(part, whole(frosted.size));
        constants.below_scale = inverse(levels.size);
        constants.frost_scale = [factor as f32; 2];
        let views = [Some(levels.all.clone())];
        self.pass(
            &self.frost,
            &frosted.target,
            frosted.size,
            part,
            &views,
            constants,
            false,
        );
        let [x, y] = inverse(frosted.size);
        constants.frost_scale = [x / factor as f32, y / factor as f32];
        Ok(())
    }

    fn frost_view(&self) -> Option<ID3D11ShaderResourceView> {
        self.frosted.as_ref().map(|surface| surface.view.clone())
    }

    /// Runs `shader` for every pixel of `area`. Direct2D uses the same context, so nothing that was
    /// set before can be relied on.
    #[expect(clippy::too_many_arguments)]
    fn pass(
        &self,
        shader: &ID3D11PixelShader,
        target: &ID3D11RenderTargetView,
        size: (u32, u32),
        area: RECT,
        views: &[Option<ID3D11ShaderResourceView>],
        constants: &Constants,
        blends: bool,
    ) {
        if is_empty(area) {
            return;
        }
        let context = &self.context;
        let viewport = D3D11_VIEWPORT {
            Width: size.0 as f32,
            Height: size.1 as f32,
            MaxDepth: 1.0,
            ..Default::default()
        };
        unsafe {
            context.PSSetShaderResources(0, Some(&[None, None]));
            let data = (&raw const *constants).cast();
            context.UpdateSubresource(&self.constants, 0, None, data, 0, 0);
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.cover, None);
            context.GSSetShader(None, None);
            context.HSSetShader(None, None);
            context.DSSetShader(None, None);
            context.PSSetShader(shader, None);
            context.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            context.RSSetState(&self.clipped);
            context.RSSetViewports(Some(&[viewport]));
            context.RSSetScissorRects(Some(&[area]));
            context.OMSetDepthStencilState(None, 0);
            let blend = blends.then_some(&self.over);
            context.OMSetBlendState(blend, None, u32::MAX);
            context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            if !views.is_empty() {
                context.PSSetShaderResources(0, Some(views));
            }
            context.Draw(3, 0);
        }
    }

    /// Lets go of everything that Direct2D may use next.
    fn release(&self) {
        unsafe {
            self.context.PSSetShaderResources(0, Some(&[None, None]));
            self.context.OMSetRenderTargets(None, None);
        }
    }
}

impl Surface {
    /// A little larger than necessary, so that few are made while the panel grows.
    fn new(device: &ID3D11Device, size: (u32, u32)) -> Result<Self> {
        let size = roomy(size);
        let texture = create_texture(device, size, 1)?;
        Ok(Self {
            target: target_view(device, &texture, None)?,
            view: texture_view(device, &texture, None)?,
            texture,
            size,
        })
    }
}

impl Levels {
    fn surface(&self) -> Result<IDXGISurface> {
        // One with several levels is not a surface, but its first level is one.
        let resource: IDXGIResource1 = self.texture.cast()?;
        Ok(unsafe { resource.CreateSubresourceSurface(0)? }.cast()?)
    }

    fn new(device: &ID3D11Device, size: (u32, u32)) -> Result<Self> {
        let size = roomy(size);
        let texture = create_texture(device, size, LEVELS)?;
        let each = (0..LEVELS)
            .map(|level| {
                let target = target_view(device, &texture, Some(level))?;
                Ok((target, texture_view(device, &texture, Some(level))?))
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            all: texture_view(device, &texture, None)?,
            each,
            texture,
            size,
        })
    }
}

fn create_texture(
    device: &ID3D11Device,
    (width, height): (u32, u32),
    levels: u32,
) -> Result<ID3D11Texture2D> {
    let description = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: levels,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
        ..Default::default()
    };
    let mut texture = None;
    unsafe { device.CreateTexture2D(&description, None, Some(&mut texture))? };
    Ok(texture.ok_or("无法创建图面")?)
}

fn target_view(
    device: &ID3D11Device,
    texture: &ID3D11Texture2D,
    level: Option<u32>,
) -> Result<ID3D11RenderTargetView> {
    let description = level.map(|level| D3D11_RENDER_TARGET_VIEW_DESC {
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_RTV { MipSlice: level },
        },
    });
    let mut view = None;
    unsafe {
        let description = description.as_ref().map(std::ptr::from_ref);
        device.CreateRenderTargetView(texture, description, Some(&mut view))?;
    }
    Ok(view.ok_or("无法创建图面")?)
}

fn texture_view(
    device: &ID3D11Device,
    texture: &ID3D11Texture2D,
    level: Option<u32>,
) -> Result<ID3D11ShaderResourceView> {
    let description = level.map(|level| D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_SRV {
                MostDetailedMip: level,
                MipLevels: 1,
            },
        },
    });
    let mut view = None;
    unsafe {
        let description = description.as_ref().map(std::ptr::from_ref);
        device.CreateShaderResourceView(texture, description, Some(&mut view))?;
    }
    Ok(view.ok_or("无法创建图面")?)
}

fn roomy((width, height): (u32, u32)) -> (u32, u32) {
    (width.next_multiple_of(256), height.next_multiple_of(256))
}

fn fits((width, height): (u32, u32), needed: (u32, u32)) -> bool {
    width >= needed.0 && height >= needed.1
}

fn inverse((width, height): (u32, u32)) -> [f32; 2] {
    [1.0 / width as f32, 1.0 / height as f32]
}

pub fn whole((width, height): (u32, u32)) -> RECT {
    RECT {
        left: 0,
        top: 0,
        right: width as i32,
        bottom: height as i32,
    }
}

pub fn overlap(a: RECT, b: RECT) -> RECT {
    RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    }
}

pub fn is_empty(area: RECT) -> bool {
    area.right <= area.left || area.bottom <= area.top
}

#[cfg(test)]
pub mod tests {
    use super::super::canvas::{Canvas, rect};
    use super::*;

    const SIZE: (u32, u32) = (200, 160);
    const MARGIN: u32 = 64;

    /// Red on the left and blue on the right.
    fn desktop() -> Desktop {
        let (width, height) = (SIZE.0 + 2 * MARGIN, SIZE.1 + 2 * MARGIN);
        let row = (0..width).flat_map(|x| {
            if x < width / 2 {
                [0, 0, 255, 255]
            } else {
                [255, 0, 0, 255]
            }
        });
        let row: Vec<u8> = row.collect();
        Desktop {
            pixels: Pixels {
                width,
                height,
                data: row.repeat(height as usize),
            },
            margin: MARGIN,
        }
    }

    fn place() -> Mapping {
        Mapping {
            factor: 1.0,
            x: 0.0,
            y: 0.0,
            clip: whole(SIZE),
            opacity: 1.0,
        }
    }

    fn pane(tint: f32) -> Lens {
        Lens {
            area: rect(0.0, 0.0, SIZE.0 as f32, SIZE.1 as f32),
            radius: 26.0,
            color: Color::hex(0x00ff00),
            tint,
            ..Lens::CLEAR
        }
    }

    fn pixel(pixels: &Pixels, x: u32, y: u32) -> [u8; 3] {
        let at = ((y * pixels.width + x) * 4) as usize;
        [0, 1, 2].map(|channel| pixels.data[at + channel])
    }

    #[test]
    fn the_desktop_shows_through_glass_until_its_tint_hides_it() {
        let device = Canvas::create_device().unwrap();
        let mut pipeline = Pipeline::new(&device).unwrap();
        for (tint, shows) in [(0.0, true), (1.0, false)] {
            let lens = pane(tint);
            pipeline
                .make_panel(&desktop(), &lens, &place(), SIZE)
                .unwrap();
            let panel = pipeline.panel.as_ref().unwrap();
            let pixels = read(&pipeline.device, &panel.texture).unwrap();
            let [left, right] = [50, 150].map(|x| pixel(&pixels, x, 80));
            if shows {
                assert!(left[2] > 150 && left[0] < 60, "{left:?}");
                assert!(right[0] > 150 && right[2] < 60, "{right:?}");
            } else {
                assert_eq!(left, right);
                assert!(left[1] > 150 && left[0] < 60 && left[2] < 60, "{left:?}");
            }
        }
    }

    /// Text in black on white, white in the dark, and large areas in strong colors.
    fn colorful(size: (u32, u32)) -> Desktop {
        let (width, height) = (size.0 + 2 * MARGIN, size.1 + 2 * MARGIN);
        let color = |x: u32, y: u32| {
            let is_ink = (x / 3 + y / 5) & 1 == 0 && y % 20 < 13;
            match (x / 90 + y / 70) % 5 {
                0 if is_ink => [20, 20, 20, 255],
                0 => [255, 255, 255, 255],
                1 if is_ink => [230, 230, 230, 255],
                1 => [30, 24, 20, 255],
                2 => [0, 0, 255, 255],
                3 => [255, 120, 0, 255],
                _ => [10, 210, 60, 255],
            }
        };
        let places = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
        let data = places.flat_map(|(x, y)| color(x, y)).collect();
        Desktop {
            pixels: Pixels {
                width,
                height,
                data,
            },
            margin: MARGIN,
        }
    }

    #[test]
    fn a_panel_painted_without_shaders_looks_the_same() {
        use super::super::live::Painter;
        use super::super::theme::Theme;
        use crate::settings::{Material, Settings, Theme as Choice};
        let device = Canvas::create_device().unwrap();
        let mut pipeline = Pipeline::new(&device).unwrap();
        for (scale, theme, tint) in [
            (1.0, Choice::Light, 0.6),
            (1.0, Choice::Dark, 0.0),
            (1.5, Choice::Light, 0.0),
            (2.0, Choice::Dark, 0.3),
        ] {
            let settings = Settings {
                material: Material::Glass,
                theme,
                ..Default::default()
            };
            let size = [380.0, 560.0].map(|length: f32| (length * scale) as u32);
            let size = (size[0], size[1]);
            let lens = Theme::new(&settings).panel(rect(0.0, 0.0, 380.0, 560.0), tint);
            let desktop = colorful(size);
            let place = Mapping {
                factor: scale,
                clip: whole(size),
                ..place()
            };
            pipeline.make_panel(&desktop, &lens, &place, size).unwrap();
            let panel = pipeline.panel.as_ref().unwrap();
            let expected = read(&pipeline.device, &panel.texture).unwrap();
            let mut painter = Painter::new(&lens, scale, size, MARGIN);
            assert!(painter.look(&desktop));
            let painted = painter.paint();
            assert!(!painter.look(&desktop));
            let (mut sum, mut most, mut at) = (0u64, 0, (0, 0));
            for y in 0..size.1 {
                for x in 0..size.0 {
                    let (one, other) = (pixel(&expected, x, y), pixel(&painted, x, y));
                    for channel in 0..3 {
                        let differs = one[channel].abs_diff(other[channel]);
                        sum += u64::from(differs);
                        if differs > most {
                            (most, at) = (differs, (x, y));
                        }
                    }
                }
            }
            let average = sum as f32 / (size.0 * size.1 * 3) as f32;
            assert!(average < 1.6 && most < 20, "{average} {most} at {at:?}");
        }
    }

    #[test]
    fn nothing_from_beyond_the_desktop_shows_at_the_edges() {
        let device = Canvas::create_device().unwrap();
        let mut pipeline = Pipeline::new(&device).unwrap();
        let make = |pipeline: &mut Pipeline| {
            pipeline
                .make_panel(&desktop(), &pane(0.0), &place(), SIZE)
                .unwrap();
            let panel = pipeline.panel.as_ref().unwrap();
            read(&pipeline.device, &panel.texture).unwrap()
        };
        let fresh = make(&mut pipeline);
        // The same textures were filled by a larger panel before.
        let size = (SIZE.0 + 50, SIZE.1 + 50);
        let (width, height) = (size.0 + 2 * MARGIN, size.1 + 2 * MARGIN);
        let larger = Desktop {
            pixels: Pixels {
                width,
                height,
                data: [0, 255, 0, 255].repeat((width * height) as usize),
            },
            margin: MARGIN,
        };
        pipeline
            .make_panel(&larger, &pane(0.0), &place(), size)
            .unwrap();
        let again = make(&mut pipeline);
        for (x, y) in [(199, 80), (190, 80), (100, 159), (100, 150), (180, 140)] {
            assert_eq!(pixel(&again, x, y), pixel(&fresh, x, y), "{x} {y}");
        }
    }

    #[test]
    fn what_glass_mirrors_ends_before_its_flat_part() {
        for (height, bevel) in [(30.0, 40.0), (94.0, 16.8), (300.0, 16.8)] {
            let lens = Lens {
                area: rect(0.0, 0.0, 350.0, height),
                is_clear: true,
                mirror: 1.0,
                unit: 1.0,
                bevel,
                ..Lens::CLEAR
            };
            let constants = Constants::new(&lens, &place());
            assert!(constants.mirror[0] > 0.0);
            assert!(constants.mirror[2] > 0.0 && constants.mirror[2] <= bevel);
        }
    }

    #[test]
    fn the_rim_of_the_panel_stays_where_it_is_when_it_leans() {
        let device = Canvas::create_device().unwrap();
        let mut pipeline = Pipeline::new(&device).unwrap();
        let (width, height) = (380, 560);
        // Gray with a white rim of three pixels.
        let is_rim = |x: u32, y: u32| x.min(width - 1 - x).min(y).min(height - 1 - y) < 3;
        let data: Vec<u8> = (0..width * height)
            .flat_map(|at| match is_rim(at % width, at / width) {
                true => [255; 4],
                false => [90, 90, 90, 255],
            })
            .collect();
        let content = create_texture(&pipeline.device, (width, height), 1).unwrap();
        for (pull, front, strength) in [(1.0, 0.0, 0.0), (0.3, 90.0, 0.9), (0.0, 170.0, 0.7)] {
            unsafe {
                let data = data.as_ptr().cast();
                let context = &pipeline.context;
                context.UpdateSubresource(&content, 0, None, data, width * 4, 0);
            }
            let lean = Lean {
                point: (190.0, 528.0),
                span: 420.0,
                pull,
                haze: 24.0 * pull,
                crest: (front, 28.0, strength),
                corner: 26.0,
            };
            pipeline
                .lean(&content, (width, height), &lean, 1.0)
                .unwrap();
            let shown = read(&pipeline.device, &content).unwrap();
            for y in 40..height - 40 {
                for x in [8, 12, 20, 30, width - 9, width - 13, width - 21, width - 31] {
                    let [blue, ..] = pixel(&shown, x, y);
                    assert!(blue < 110, "{pull} {front} at {x} {y}: {blue}");
                }
            }
        }
    }

    #[test]
    fn low_glass_on_a_high_panel_shows_nothing_that_was_there_before() {
        let device = Canvas::create_device().unwrap();
        let size = (420, 1376);
        let lens = |area: Rect| Lens {
            radial: (0.065 * size.0 as f32, 0.065 * size.1 as f32),
            frost_blur: 10.25,
            frost_mix: 0.94,
            bend_curve: 12.0,
            bend_depth: 0.7,
            unit: 1.0,
            ..Lens {
                area,
                radius: 20.0,
                ..pane(0.0)
            }
        };
        let place = Mapping {
            clip: whole(size),
            ..place()
        };
        let draw = |is_used: bool| {
            let mut pipeline = Pipeline::new(&device).unwrap();
            let content = create_texture(&pipeline.device, size, 1).unwrap();
            let fill = |pipeline: &Pipeline, color: [u8; 4]| unsafe {
                let data = color.repeat((size.0 * size.1) as usize);
                let data = data.as_ptr().cast();
                let context = &pipeline.context;
                context.UpdateSubresource(&content, 0, None, data, size.0 * 4, 0);
            };
            if is_used {
                fill(&pipeline, [20, 120, 250, 255]);
                let all = rect(0.0, 0.0, size.0 as f32, size.1 as f32);
                pipeline.draw(&content, size, &lens(all), &place).unwrap();
            }
            fill(&pipeline, [90, 90, 90, 255]);
            let low = rect(130.0, 1324.0, 160.0, 40.0);
            pipeline.draw(&content, size, &lens(low), &place).unwrap();
            read(&pipeline.device, &content).unwrap()
        };
        let (new, used) = (draw(false), draw(true));
        let most = new.data.iter().zip(&used.data);
        let most = most.map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(most <= 1, "{most}");
    }

    #[test]
    fn glass_on_the_panel_is_only_drawn_again_when_it_changes() {
        let device = Canvas::create_device().unwrap();
        let mut pipeline = Pipeline::new(&device).unwrap();
        pipeline
            .make_panel(&desktop(), &pane(0.0), &place(), SIZE)
            .unwrap();
        let button = Lens {
            area: rect(60.0, 60.0, 80.0, 30.0),
            radius: 15.0,
            ..Lens::CLEAR
        };
        let is_drawn = |pipeline: &mut Pipeline, lens: &Lens| {
            let mut drawn = false;
            pipeline
                .draw_still(1, lens, &place(), SIZE, || drawn = true)
                .unwrap();
            pipeline.retain_stills();
            drawn
        };
        assert!(is_drawn(&mut pipeline, &button));
        assert!(!is_drawn(&mut pipeline, &button));
        let lit = Lens {
            aim: (1.0, 0.0),
            ..button
        };
        assert!(is_drawn(&mut pipeline, &lit));
        assert!(!is_drawn(&mut pipeline, &lit));
        // The panel below it looks different.
        pipeline
            .make_panel(&desktop(), &pane(0.5), &place(), SIZE)
            .unwrap();
        assert!(is_drawn(&mut pipeline, &lit));
        // It was not needed for a frame.
        pipeline.retain_stills();
        assert!(!pipeline.has_still(1));
    }

    /// The pixels of a texture.
    pub fn read(device: &ID3D11Device, texture: &ID3D11Texture2D) -> Result<Pixels> {
        unsafe {
            let mut description = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut description);
            description.Usage = D3D11_USAGE_STAGING;
            description.BindFlags = 0;
            description.MiscFlags = 0;
            description.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut copy = None;
            device.CreateTexture2D(&description, None, Some(&mut copy))?;
            let copy = copy.ok_or("no texture")?;
            let context = device.GetImmediateContext()?;
            context.CopyResource(&copy, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let (width, height) = (description.Width, description.Height);
            let rows = (0..height as usize).flat_map(|row| {
                let start = mapped
                    .pData
                    .cast::<u8>()
                    .add(row * mapped.RowPitch as usize);
                std::slice::from_raw_parts(start, width as usize * 4)
            });
            let data = rows.copied().collect();
            context.Unmap(&copy, 0);
            Ok(Pixels {
                width,
                height,
                data,
            })
        }
    }
}
