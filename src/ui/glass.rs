//! Liquid glass: rounded pieces that bend, blur and light what was drawn below them.
//!
//! Direct2D cannot do that, so the processor paints them (`optics.rs`) into the same surface. What
//! they look like is written down as shaders (`glass.hlsl`). These and the values here come from
//! Liquid Glass UI (https://github.com/bilalgursen/liquid-glass), MIT License, Copyright (c) 2026 Bilal Abdullah Gürşen, see LICENSES.md.

use std::collections::{HashMap, HashSet};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};
use windows::core::Interface;

use super::canvas::{Color, Rect, rect};
use super::optics::{Below, Glass, Shape};
use crate::image::Pixels;
use crate::win::Result;

/// Controls are designed this high.
pub const DESIGN_HEIGHT: f32 = 120.0;

/// Each level of what lies below is half as large as the one before.
const LEVELS: u32 = 5;
/// Areas begin and end at whole pixels of the smallest level.
const COARSE: i32 = 1 << (LEVELS - 1);

/// How far around it glass mirrors, as a share of its height, and its limits in pixels.
const REACH: (f32, f32, f32) = (0.55, 24.0, 96.0);

/// Less than this makes no pixel any brighter.
const LEAST_LIGHT: f32 = 0.002;

/// How bright red, green and blue are, as in `glass.hlsl`.
pub const GRAY: [f32; 3] = [0.2126, 0.7152, 0.0722];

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
    pub fn extent(&self) -> Rect {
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
    pub fn beyond(&self) -> f32 {
        let (across, down) = self.radial;
        (across - self.area.width)
            .max(down - self.area.height)
            .max(0.0)
    }

    /// Everything that decides what it looks like at `place`.
    pub fn numbers(&self, place: &Mapping) -> [f32; NUMBERS] {
        // It consists of nothing else.
        unsafe { std::mem::transmute(Constants::new(self, place)) }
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
    pub fn pixels(&self, area: Rect) -> RECT {
        RECT {
            left: (area.x * self.factor + self.x).floor() as i32,
            top: (area.y * self.factor + self.y).floor() as i32,
            right: (area.right() * self.factor + self.x).ceil() as i32,
            bottom: (area.bottom() * self.factor + self.y).ceil() as i32,
        }
    }
}

const NUMBERS: usize = size_of::<Constants>() / size_of::<f32>();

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
    pub is_on_panel: f32,
    pub unused2: [f32; 3],
}

impl Constants {
    pub fn new(lens: &Lens, place: &Mapping) -> Self {
        // As in the original, one of its pixels is one at a scale of 100 %.
        let unit = lens.unit.max(1e-3);
        let device = unit * place.factor;
        let (width, height) = (lens.area.width / 2.0, lens.area.height / 2.0);
        let least = width.min(height);
        let strength = lens.strength;
        let line = |line: Option<Line>| {
            line.map_or(([0.0; 4], 0.0), |line| {
                let Color { r, g, b, a } = line.color;
                ([r, g, b, a], line.width / unit)
            })
        };
        let light = |light: Light| {
            // Where it is still going to can make no difference then.
            if light.amount < LEAST_LIGHT {
                return [0.0, 0.0, 1.0, 0.0];
            }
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
    /// The color of the panel.
    pub surface: Color,
}

impl Lean {
    pub fn numbers(&self) -> [f32; 12] {
        let Color { r, g, b, .. } = self.surface;
        let (front, width, strength) = self.crest;
        [
            self.point.0,
            self.point.1,
            self.span,
            self.pull,
            self.haze,
            front,
            width,
            strength,
            self.corner,
            r,
            g,
            b,
        ]
    }
}

struct Surface {
    texture: ID3D11Texture2D,
    target: ID3D11RenderTargetView,
    size: (u32, u32),
}

pub struct Pipeline {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// From which the processor can read what was drawn.
    copy: Option<(ID3D11Texture2D, (u32, u32))>,
    stills: HashMap<u64, Still>,
    /// Of the pieces of glass in the last frame, and whether each one is still used.
    shapes: Vec<(Shape, bool)>,
    /// Memory for what lies below the next one.
    pixels: Pixels,
    below: Below,
}

/// Glass that lies on nothing but the panel. It is kept as long as it looks the same, because most
/// of it does not change from one frame to the next.
struct Still {
    surface: Surface,
    state: Constants,
}

impl Pipeline {
    pub fn new(device: &IDXGIDevice) -> Result<Self> {
        let device: ID3D11Device = device.cast()?;
        Ok(Self {
            context: unsafe { device.GetImmediateContext()? },
            device,
            copy: None,
            stills: HashMap::new(),
            shapes: Vec::new(),
            pixels: Pixels::default(),
            below: Below::default(),
        })
    }

    /// Draws `lens` over the panel alone into a picture of its own, unless that was done before.
    /// Returns the picture if it is a new one, and where it belongs. `begin` is called before
    /// anything is drawn.
    pub fn draw_still(
        &mut self,
        name: u64,
        lens: &Lens,
        place: &Mapping,
        begin: impl FnOnce(),
    ) -> Result<(Option<IDXGISurface>, (i32, i32))> {
        let area = place.pixels(lens.drawn());
        let at = (area.left, area.top);
        let needed = (
            (area.right - area.left) as u32,
            (area.bottom - area.top) as u32,
        );
        // Everything is seen from the corner of the picture.
        let place = Mapping {
            x: place.x - at.0 as f32,
            y: place.y - at.1 as f32,
            clip: whole(needed),
            opacity: 1.0,
            ..*place
        };
        // Below it is the same color everywhere, which looks the same blurred, and in a mirror.
        let state = Constants {
            is_on_panel: 1.0,
            frost_blur: 0.0,
            mirror: [0.0; 4],
            ..Constants::new(lens, &place)
        };
        let before = self.stills.remove(&name);
        if let Some(still) = before.as_ref().filter(|still| still.state == state) {
            debug_assert!(fits(still.surface.size, needed));
            self.stills.extend(before.map(|still| (name, still)));
            return Ok((None, at));
        }
        begin();
        let before = before.filter(|still| fits(still.surface.size, needed));
        let is_new = before.is_none();
        let surface = match before {
            Some(still) => still.surface,
            None => Surface::new(&self.device, needed)?,
        };
        let target = &surface.target;
        unsafe { self.context.ClearRenderTargetView(target, &[0.0; 4]) };
        let mut pixels = Pixels {
            width: needed.0,
            height: needed.1,
            data: vec![0; needed.0 as usize * needed.1 as usize * 4],
        };
        let shape = Shape::new(state, false, place.clip);
        Glass::new(state, &shape, (0, 0), None).paint(&mut pixels, (0, 0));
        self.write(&surface.texture, &pixels, (0, 0), place.clip);
        let picture = is_new.then(|| surface.texture.cast()).transpose()?;
        self.stills.insert(name, Still { surface, state });
        Ok((picture, at))
    }

    pub fn forget_stills(&mut self) {
        self.stills.clear();
    }

    /// Forgets all pictures but these.
    pub fn retain_stills(&mut self, names: &HashSet<u64>) {
        self.stills.retain(|name, _| names.contains(name));
    }

    /// What it can change on a surface of this size, and what has to be drawn before because it can
    /// be seen in it.
    pub fn reach(lens: &Lens, place: &Mapping, size: (u32, u32)) -> (RECT, Option<RECT>) {
        let all = whole(size);
        let drawn = overlap(overlap(place.pixels(lens.drawn()), place.clip), all);
        let is_clear = lens.is_clear && !is_empty(drawn);
        // One pixel of the smallest level more, because pixels are read together with others.
        let coarse = |value: i32, more: i32| (value.div_euclid(COARSE) + more) * COARSE;
        let seen = place.pixels(lens.seen());
        let seen = RECT {
            left: coarse(seen.left, -1),
            top: coarse(seen.top, -1),
            right: coarse(seen.right, 2),
            bottom: coarse(seen.bottom, 2),
        };
        (drawn, is_clear.then_some(overlap(seen, all)))
    }

    /// Draws `lens` on `content`, which has this size.
    pub fn draw(
        &mut self,
        content: &ID3D11Texture2D,
        size: (u32, u32),
        lens: &Lens,
        place: &Mapping,
    ) -> Result<()> {
        let (area, seen) = Self::reach(lens, place, size);
        if is_empty(area) || place.opacity <= 0.0 {
            return Ok(());
        }
        let constants = Constants::new(lens, place);
        let around = seen.map_or(area, |seen| RECT {
            left: area.left.min(seen.left),
            top: area.top.min(seen.top),
            right: area.right.max(seen.right),
            bottom: area.bottom.max(seen.bottom),
        });
        let around = RECT {
            left: around.left.div_euclid(COARSE) * COARSE,
            top: around.top.div_euclid(COARSE) * COARSE,
            ..around
        };
        // What lies below is still being drawn meanwhile.
        self.ask(content, size, around)?;
        let (shape, away) = self.shape(constants, seen.is_some(), area);
        let mut pixels = std::mem::take(&mut self.pixels);
        self.answer(around, &mut pixels)?;
        let corner = (around.left, around.top);
        let below = seen.is_some().then(|| {
            self.below.set(&pixels, corner, constants.surface);
            &self.below
        });
        let shape = &self.shapes[shape].0;
        Glass::new(constants, shape, away, below).paint(&mut pixels, corner);
        self.write(content, &pixels, corner, area);
        self.pixels = pixels;
        Ok(())
    }

    /// Which of the shapes is that of this glass, and how far it is away from there.
    fn shape(&mut self, constants: Constants, has_below: bool, area: RECT) -> (usize, (i32, i32)) {
        for (index, (shape, is_used)) in self.shapes.iter_mut().enumerate() {
            if let Some(away) = shape.distance(&constants, has_below, area) {
                *is_used = true;
                return (index, away);
            }
        }
        let index = match self.shapes.iter().position(|(_, is_used)| !is_used) {
            Some(index) => index,
            None => {
                self.shapes.push((Shape::default(), true));
                self.shapes.len() - 1
            }
        };
        let (shape, is_used) = &mut self.shapes[index];
        shape.set(constants, has_below, area);
        *is_used = true;
        (index, (0, 0))
    }

    /// Forgets the shapes that were not needed since the last time.
    pub fn end_frame(&mut self) {
        self.shapes.retain(|(_, is_used)| *is_used);
        if self.shapes.is_empty() {
            (self.pixels, self.below) = Default::default();
        }
        for (_, is_used) in &mut self.shapes {
            *is_used = false;
        }
    }

    /// Reads the pixels in a part of a texture of this size.
    pub fn read(
        &mut self,
        texture: &ID3D11Texture2D,
        size: (u32, u32),
        area: RECT,
        pixels: &mut Pixels,
    ) -> Result<()> {
        self.ask(texture, size, area)?;
        self.answer(area, pixels)
    }

    /// Lets a part of a texture of this size be copied to where [`answer`](Self::answer) can read it.
    /// That takes until everything on it has been drawn.
    fn ask(&mut self, texture: &ID3D11Texture2D, size: (u32, u32), area: RECT) -> Result<()> {
        let copy = match self.copy.take().filter(|(_, length)| fits(*length, size)) {
            Some(copy) => copy,
            None => {
                let size = roomy(size);
                (create_copy(&self.device, size)?, size)
            }
        };
        unsafe {
            copy_area(&self.context, &copy.0, texture, &area);
            self.context.Flush();
        }
        self.copy = Some(copy);
        Ok(())
    }

    fn answer(&self, area: RECT, pixels: &mut Pixels) -> Result<()> {
        let (copy, _) = self.copy.as_ref().ok_or("无法读取图面")?;
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        (pixels.width, pixels.height) = (width as u32, height as u32);
        let data = &mut pixels.data;
        data.clear();
        data.reserve(width as usize * height as usize * 4);
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            for row in area.top..area.bottom {
                let start = row as usize * mapped.RowPitch as usize + area.left as usize * 4;
                let line = mapped.pData.cast::<u8>().add(start);
                data.extend_from_slice(std::slice::from_raw_parts(line, width as usize * 4));
            }
            self.context.Unmap(copy, 0);
        }
        Ok(())
    }

    /// Puts `area` of `pixels`, which begin at `corner`, into a texture.
    pub fn write(
        &self,
        texture: &ID3D11Texture2D,
        pixels: &Pixels,
        corner: (i32, i32),
        area: RECT,
    ) {
        let row = pixels.width as usize * 4;
        let start = (area.top - corner.1) as usize * row + (area.left - corner.0) as usize * 4;
        let data = pixels.data[start..].as_ptr().cast();
        let part = part_of(&area);
        unsafe {
            self.context
                .UpdateSubresource(texture, 0, Some(&part), data, row as u32, 0);
        }
    }
}

impl Surface {
    /// A little larger than necessary, so that few are made while the panel grows.
    fn new(device: &ID3D11Device, size: (u32, u32)) -> Result<Self> {
        let size = roomy(size);
        let texture = create_texture(device, size, 1)?;
        let mut target = None;
        unsafe { device.CreateRenderTargetView(&texture, None, Some(&mut target))? };
        Ok(Self {
            target: target.ok_or("无法创建图面")?,
            texture,
            size,
        })
    }
}

/// A texture that only passes on what was copied into it.
pub fn create_copy(device: &ID3D11Device, (width, height): (u32, u32)) -> Result<ID3D11Texture2D> {
    let description = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..Default::default()
    };
    let mut texture = None;
    unsafe { device.CreateTexture2D(&description, None, Some(&mut texture))? };
    Ok(texture.ok_or("无法创建图面")?)
}

fn part_of(area: &RECT) -> D3D11_BOX {
    D3D11_BOX {
        left: area.left as u32,
        top: area.top as u32,
        front: 0,
        right: area.right as u32,
        bottom: area.bottom as u32,
        back: 1,
    }
}

/// Copies the same part of one texture to another.
pub unsafe fn copy_area(
    context: &ID3D11DeviceContext,
    to: &ID3D11Texture2D,
    from: &ID3D11Texture2D,
    area: &RECT,
) {
    let part = part_of(area);
    let (x, y) = (part.left, part.top);
    unsafe { context.CopySubresourceRegion(to, 0, x, y, 0, from, 0, Some(&part)) };
}

pub fn create_texture(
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

pub fn rgb(color: Color) -> [f32; 3] {
    [color.r, color.g, color.b]
}

pub fn roomy((width, height): (u32, u32)) -> (u32, u32) {
    (width.next_multiple_of(256), height.next_multiple_of(256))
}

pub fn fits((width, height): (u32, u32), needed: (u32, u32)) -> bool {
    width >= needed.0 && height >= needed.1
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
    use super::super::optics::Upright;
    use super::super::shades::Shades;
    use super::*;
    use crate::image::Pixels;

    const SIZE: (u32, u32) = (200, 160);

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

    fn pixel(pixels: &Pixels, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * pixels.width + x) * 4) as usize;
        [0, 1, 2, 3].map(|channel| pixels.data[at + channel])
    }

    fn fill(pipeline: &Pipeline, content: &ID3D11Texture2D, pixels: &Pixels) {
        let (data, row) = (pixels.data.as_ptr().cast(), pixels.width * 4);
        let context = &pipeline.context;
        unsafe { context.UpdateSubresource(content, 0, None, data, row, 0) };
    }

    /// What `lens` should look like above these pixels.
    fn shade_over(
        shades: &mut Shades,
        pipeline: &mut Pipeline,
        pixels: &Pixels,
        lens: &Lens,
        place: &Mapping,
    ) -> Pixels {
        let size = (pixels.width, pixels.height);
        let content = create_texture(&pipeline.device, size, 1).unwrap();
        fill(pipeline, &content, pixels);
        shades.draw(&content, size, lens, place).unwrap();
        let mut pixels = Pixels::default();
        pipeline
            .read(&content, size, whole(size), &mut pixels)
            .unwrap();
        pixels
    }

    /// What `lens` looks like above these pixels.
    fn draw_over(pipeline: &mut Pipeline, pixels: &Pixels, lens: &Lens, place: &Mapping) -> Pixels {
        let size = (pixels.width, pixels.height);
        let content = create_texture(&pipeline.device, size, 1).unwrap();
        fill(pipeline, &content, pixels);
        pipeline.draw(&content, size, lens, place).unwrap();
        read(&pipeline.device, &content).unwrap()
    }

    #[test]
    fn glass_on_an_empty_panel_is_as_clear_as_its_tint_says() {
        let device = Canvas::create_device().unwrap();
        let mut pipeline = Pipeline::new(&device).unwrap();
        let empty = Pixels {
            width: SIZE.0,
            height: SIZE.1,
            data: vec![0; (SIZE.0 * SIZE.1 * 4) as usize],
        };
        for (tint, alpha) in [(0.0, 0u8), (0.6, 153), (1.0, 255)] {
            let shown = draw_over(&mut pipeline, &empty, &pane(tint), &place());
            let [blue, green, red, found] = pixel(&shown, 100, 80);
            // Light can make it a little less clear.
            assert!(found >= alpha && found - alpha < 32, "{tint}: {found}");
            assert!(blue <= found && green <= found && red <= found);
            assert!(green >= alpha.saturating_sub(32), "{tint}: {green}");
        }
    }

    /// Text in black on white, white in the dark, and large areas in strong colors.
    fn colorful((width, height): (u32, u32)) -> Pixels {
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
        Pixels {
            width,
            height,
            data: places.flat_map(|(x, y)| color(x, y)).collect(),
        }
    }

    /// Everything between the layers of a panel is what the compositor makes of them.
    #[test]
    fn a_panel_painted_without_shaders_looks_the_same() {
        use super::super::live::{Painter, paint_veil};
        use super::super::theme::Theme;
        use crate::settings::{Material, Settings, Theme as Choice};
        let device = Canvas::create_device().unwrap();
        let mut pipeline = Pipeline::new(&device).unwrap();
        let mut shades = Shades::new(&device).unwrap();
        let looks = [
            (1.0, Choice::Light, 0.6),
            (1.0, Choice::Dark, 0.0),
            (1.5, Choice::Light, 0.0),
            (2.0, Choice::Dark, 0.3),
        ];
        let both = [false, true];
        let all = both.map(|is_whole| looks.map(|look| (look, is_whole)));
        for ((scale, theme, tint), is_whole) in all.into_iter().flatten() {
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
            let expected = shade_over(&mut shades, &mut pipeline, &desktop, &lens, &place);
            // What the compositor shows: blurred and colored in the same way, but not bent.
            let flat = Lens {
                radial: (0.0, 0.0),
                border: None,
                outline: None,
                ..lens
            };
            let below = shade_over(&mut shades, &mut pipeline, &desktop, &flat, &place);
            let mut painter = if is_whole {
                Painter::of_all(&lens, scale, size)
            } else {
                Painter::new(&lens, scale, size)
            };
            assert!(painter.look(&desktop));
            let rim = painter.paint();
            assert!(!painter.look(&desktop));
            // Nothing blurs what is behind all of it.
            let mut painted = if is_whole {
                desktop.data.clone()
            } else {
                below.data
            };
            let mut cover = |over: &[u8], at: usize| {
                let left = 255 - u32::from(over[3]);
                for channel in 0..3 {
                    let below = u32::from(painted[at + channel]);
                    let value = u32::from(over[channel]) + (below * left + 127) / 255;
                    painted[at + channel] = value.min(255) as u8;
                }
            };
            for (area, pixels) in &rim.sides {
                let row = (area.right - area.left).max(1) as usize;
                for (index, pixel) in pixels.chunks_exact(4).enumerate() {
                    let x = area.left as usize + index % row;
                    let y = area.top as usize + index / row;
                    cover(pixel, (y * size.0 as usize + x) * 4);
                }
            }
            let veil = paint_veil(&lens, 0.0, scale, size);
            for (index, pixel) in veil.data.chunks_exact(4).enumerate() {
                cover(pixel, index * 4);
            }
            let painted = Pixels {
                data: painted,
                ..desktop
            };
            // Its corners are cut off later.
            let corner = (lens.radius * scale).ceil() as u32;
            let is_corner =
                |x: u32, y: u32| x.min(size.0 - 1 - x) < corner && y.min(size.1 - 1 - y) < corner;
            // Its edge is soft, and beyond it is the color of the panel. The shader is told of the
            // desktop there, which makes up this part of the outermost pixels.
            const BEYOND: f32 = 2.0 / 27.0;
            let [red, green, blue] = [lens.color.r, lens.color.g, lens.color.b];
            let color = [blue, green, red].map(|value| value * 255.0);
            let is_outermost =
                |x: u32, y: u32| x.min(size.0 - 1 - x).min(y).min(size.1 - 1 - y) == 0;
            let expected_at = |x: u32, y: u32, channel: usize| {
                let share = if is_outermost(x, y) { BEYOND } else { 0.0 };
                let desktop = f32::from(pixel(&desktop, x, y)[channel]);
                let shaded = f32::from(pixel(&expected, x, y)[channel]);
                (shaded + (color[channel] - desktop) * share).round() as u8
            };
            let (mut sum, mut most, mut at) = (0u64, 0, (0, 0));
            let mut lighter = Vec::new();
            let places = (0..size.1).flat_map(|y| (0..size.0).map(move |x| (x, y)));
            for (x, y) in places.filter(|(x, y)| !is_corner(*x, *y)) {
                for channel in 0..3 {
                    let (one, other) = (expected_at(x, y, channel), pixel(&painted, x, y)[channel]);
                    let differs = one.abs_diff(other);
                    sum += u64::from(differs);
                    if differs > most {
                        (most, at) = (differs, (x, y));
                    }
                    if is_outermost(x, y) {
                        lighter.push(f32::from(other) - f32::from(one));
                    }
                }
            }
            let average = sum as f32 / (size.0 * size.1 * 3) as f32;
            let lighter = lighter.iter().sum::<f32>() / lighter.len() as f32;
            println!(
                "{scale} {tint} {is_whole}: {average} on average, {most} at {at:?}, edge {lighter}"
            );
            assert!(average < 1.6 && most < 24, "{average} {most} at {at:?}");
            assert!(lighter.abs() < 1.0, "{lighter} at the edge");
        }
    }

    #[test]
    fn glass_painted_without_shaders_looks_the_same() {
        let device = Canvas::create_device().unwrap();
        let mut pipeline = Pipeline::new(&device).unwrap();
        let mut shades = Shades::new(&device).unwrap();
        let slip = Lens {
            area: rect(12.0, 60.0, 356.0, 100.0),
            radius: 14.0,
            unit: 0.35,
            bevel: 48.0,
            band: 19.5,
            refraction: 33.0,
            tint: 0.0,
            shadow: 0.12,
            shadow_softness: 30.6,
            shadow_offset: 19.8,
            surface: Color::hex(0x202020),
            color: Color::hex(0x555963),
            color_edge: Color::hex(0x555963),
            aim: (0.6, -0.8),
            ..Lens::CLEAR
        };
        let button = Lens {
            area: rect(80.0, 90.0, 120.0, 32.0),
            radius: 16.0,
            unit: 32.0 / 120.0,
            band: 0.0,
            bevel: 50.4,
            refraction: 44.0,
            tint: 0.3,
            ..slip
        };
        let light = |x, radius, amount| Light {
            x,
            y: 4.0,
            radius,
            amount,
        };
        let line = |color, width| Some(Line { color, width });
        // As menus and messages are, see `Theme::floating`.
        let sheet = |area: Rect, radius| Lens {
            area,
            radius,
            unit: 1.0,
            radial: (24.7, 36.4),
            frost_blur: 10.25,
            frost_mix: 0.94,
            saturation: 1.5,
            bend_curve: 12.0,
            bend_depth: 0.7,
            tint: 0.7,
            strength: 0.0,
            rim: 0.0,
            mirror: 0.0,
            shadow: 0.0,
            border: line(Color::hex(0xffffff).alpha(0.12), 1.0),
            outline: line(Color::hex(0xffffff).alpha(0.6), 0.4),
            ..slip
        };
        let lenses = [
            ("slip", slip),
            (
                "slip on its way",
                Lens {
                    tint: 0.45,
                    blur: (2.0, 3.2),
                    strength: 0.7,
                    mirror: 0.7,
                    ..slip
                },
            ),
            ("button", button),
            (
                "pill that magnifies",
                Lens {
                    magnify: 0.12,
                    ..button
                },
            ),
            (
                "colored button",
                Lens {
                    is_clear: false,
                    color: Color::hex(0x0a84ff),
                    ..button
                },
            ),
            (
                "pressed button",
                Lens {
                    glow: light(20.0, 30.0, 1.2),
                    light: light(-10.0, 60.0, 0.3),
                    ..button
                },
            ),
            (
                "light glass with lines",
                Lens {
                    surface: Color::hex(0xf4f4f6),
                    border: line(Color::hex(0xffffff).alpha(0.7), 1.0),
                    outline: line(Color::hex(0).alpha(0.13), 0.85),
                    is_flush: true,
                    saturation: 2.0,
                    ..button
                },
            ),
            (
                "droplet",
                Lens {
                    droplet: Some(Droplet {
                        x: 82.0,
                        radius: 14.0,
                        bridge: 8.0,
                    }),
                    ..button
                },
            ),
            ("menu", sheet(rect(60.0, 50.0, 180.0, 130.0), 18.0)),
            ("message", sheet(rect(40.0, 100.0, 300.0, 40.0), 20.0)),
        ];
        let size = (380, 240);
        let mut content = colorful(size);
        // Some of the panel can be seen.
        for (index, pixel) in content.data.chunks_exact_mut(4).enumerate() {
            if (index / 50) % 3 == 0 {
                pixel.copy_from_slice(&[0, 0, 0, 0]);
            } else if (index / 50) % 3 == 1 {
                pixel.iter_mut().for_each(|part| *part /= 2);
            }
        }
        for scale in [1.0, 1.5] {
            for (name, lens) in lenses {
                let place = Mapping {
                    factor: scale,
                    clip: whole(size),
                    y: -60.0 * (scale - 1.0),
                    ..place()
                };
                let expected = shade_over(&mut shades, &mut pipeline, &content, &lens, &place);
                let painted = draw_over(&mut pipeline, &content, &lens, &place);
                let (mut sum, mut most, mut at) = (0u64, 0, 0);
                let mut changed = 0;
                let bytes = expected.data.iter().zip(&painted.data).zip(&content.data);
                for (index, ((one, other), before)) in bytes.enumerate() {
                    let differs = one.abs_diff(*other);
                    sum += u64::from(differs);
                    changed += u64::from(one != before);
                    if differs > most {
                        (most, at) = (differs, index);
                    }
                }
                let average = sum as f32 / changed.max(1) as f32;
                let (x, y) = (at / 4 % size.0 as usize, at / 4 / size.0 as usize);
                println!("{scale} {name}: {average} on average, {most} at {x} {y}");
                assert!(
                    average < 0.7 && most < 32,
                    "{scale} {name}: {average} {most}"
                );
            }
        }
    }

    #[test]
    fn a_panel_leans_without_shaders_as_it_does_with_them() {
        let device = Canvas::create_device().unwrap();
        let mut pipeline = Pipeline::new(&device).unwrap();
        let mut shades = Shades::new(&device).unwrap();
        for (scale, size) in [(1.0, (380, 560)), (1.5, (570, 840))] {
            let pixels = colorful(size);
            let mut upright = Upright::of(pixels.clone(), Color::hex(0x202020));
            for (pull, front, strength) in [(1.0, 0.0, 0.0), (0.3, 90.0, 0.9), (0.0, 170.0, 0.7)] {
                let lean = Lean {
                    point: (190.0, 528.0),
                    span: 420.0,
                    pull,
                    haze: 24.0 * pull,
                    crest: (front, 28.0, strength),
                    corner: 26.0,
                    surface: Color::hex(0x202020),
                };
                let content = create_texture(&pipeline.device, size, 1).unwrap();
                fill(&pipeline, &content, &pixels);
                shades.lean(&content, size, &lean, scale).unwrap();
                let mut expected = Pixels::default();
                pipeline
                    .read(&content, size, whole(size), &mut expected)
                    .unwrap();
                let painted = upright.lean(&lean, scale);
                let bytes = expected.data.iter().zip(&painted.data).zip(&pixels.data);
                let (mut sum, mut most, mut changed) = (0u64, 0, 0u64);
                for ((one, other), before) in bytes {
                    let differs = one.abs_diff(*other);
                    sum += u64::from(differs);
                    changed += u64::from(one != before);
                    most = most.max(differs);
                }
                let average = sum as f32 / changed.max(1) as f32;
                println!("{scale} {pull} {front}: {average} on average, {most}");
                assert!(changed > 10_000);
                // The shader mixes 16 places and leaves some of the pattern, which is as fine as it can
                // be. Here it is blurred evenly.
                assert!(average < 4.5, "{scale} {pull} {front}: {average} {most}");
            }
        }
    }

    #[test]
    fn light_that_has_gone_out_changes_nothing() {
        let lens = |radius: f32, amount: f32| Lens {
            glow: Light {
                x: 3.0,
                y: 0.0,
                radius,
                amount,
            },
            ..pane(0.4)
        };
        let numbers = |lens: Lens| lens.numbers(&place());
        assert!(numbers(lens(100.0, 0.0)) == numbers(lens(180.0, 0.001)));
        assert!(numbers(lens(100.0, 0.5)) != numbers(lens(180.0, 0.5)));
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
        let (width, height) = (380, 560);
        // Gray with a white rim of three pixels.
        let is_rim = |x: u32, y: u32| x.min(width - 1 - x).min(y).min(height - 1 - y) < 3;
        let data: Vec<u8> = (0..width * height)
            .flat_map(|at| match is_rim(at % width, at / width) {
                true => [255; 4],
                false => [90, 90, 90, 255],
            })
            .collect();
        let gray = Pixels {
            width,
            height,
            data,
        };
        let mut upright = Upright::of(gray, Color::hex(0x5a5a5a));
        for (pull, front, strength) in [(1.0, 0.0, 0.0), (0.3, 90.0, 0.9), (0.0, 170.0, 0.7)] {
            let lean = Lean {
                point: (190.0, 528.0),
                span: 420.0,
                pull,
                haze: 24.0 * pull,
                crest: (front, 28.0, strength),
                corner: 26.0,
                surface: Color::hex(0x5a5a5a),
            };
            let shown = upright.lean(&lean, 1.0);
            for y in 40..height - 40 {
                for x in [8, 12, 20, 30, width - 9, width - 13, width - 21, width - 31] {
                    let [blue, ..] = pixel(shown, x, y);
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
        let button = Lens {
            area: rect(60.0, 60.0, 80.0, 30.0),
            radius: 15.0,
            ..Lens::CLEAR
        };
        let is_drawn = |pipeline: &mut Pipeline, lens: &Lens, place: &Mapping| {
            let mut drawn = false;
            pipeline
                .draw_still(1, lens, place, || drawn = true)
                .unwrap();
            drawn
        };
        assert!(is_drawn(&mut pipeline, &button, &place()));
        assert!(!is_drawn(&mut pipeline, &button, &place()));
        // It is the same in every place.
        let moved = Mapping { x: 7.0, ..place() };
        assert!(!is_drawn(&mut pipeline, &button, &moved));
        let lit = Lens {
            aim: (1.0, 0.0),
            ..button
        };
        assert!(is_drawn(&mut pipeline, &lit, &place()));
        assert!(!is_drawn(&mut pipeline, &lit, &place()));
        // It was not needed for a frame.
        pipeline.retain_stills(&HashSet::new());
        assert!(is_drawn(&mut pipeline, &lit, &place()));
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
