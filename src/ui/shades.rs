//! The shaders in `glass.hlsl`, which say what glass has to look like. The program itself does not use
//! them any more, because `optics.rs` does the same in much less time.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::Interface;

use super::canvas::Color;
use super::glass::*;
use crate::win::Result;

const LEVELS: u32 = 5;

struct Surface {
    target: ID3D11RenderTargetView,
    view: ID3D11ShaderResourceView,
    size: (u32, u32),
}

struct Levels {
    all: ID3D11ShaderResourceView,
    /// To draw into a level and to read only from it.
    each: Vec<(ID3D11RenderTargetView, ID3D11ShaderResourceView)>,
    size: (u32, u32),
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

pub struct Shades {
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
    frosted: Option<Surface>,
}

macro_rules! shader {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".cso"))
    };
}

impl Shades {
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
                // Glass replaces what it shows bent, also where it is not opaque.
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC1_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC1_ALPHA,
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
                frosted: None,
                context,
                device,
            })
        }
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
        let (area, seen) = Pipeline::reach(lens, place, size);
        if is_empty(area) || place.opacity <= 0.0 {
            return Ok(());
        }
        let mut constants = Constants::new(lens, place);
        let target = target_view(&self.device, content, None)?;
        constants.bounds = [0.0, 0.0, size.0 as f32, size.1 as f32];
        let Some(seen) = seen else {
            self.pass(&self.lens, &target, size, area, &[], &constants, true);
            self.release();
            return Ok(());
        };
        self.look_below(content, size, seen, lens.surface)?;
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
        self.look_below(content, size, whole(size), lean.surface)?;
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
            surface: rgb(lean.surface),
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

    /// Puts together what was drawn so far in `area` and the color of the panel, in all levels.
    fn look_below(
        &mut self,
        content: &ID3D11Texture2D,
        size: (u32, u32),
        area: RECT,
        surface: Color,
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
        let area = overlap(area, whole(levels.size));
        let constants = Constants {
            bounds: [0.0, 0.0, size.0 as f32, size.1 as f32],
            surface: rgb(surface),
            ..Default::default()
        };
        let views = [Some(texture_view(&self.device, content, None)?)];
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
            size,
        })
    }
}

impl Levels {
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
            size,
        })
    }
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

fn inverse((width, height): (u32, u32)) -> [f32; 2] {
    [1.0 / width as f32, 1.0 / height as f32]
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
