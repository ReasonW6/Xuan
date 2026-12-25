//! What is behind a panel of glass, blurred by the compositor of Windows.
//!
//! It is as live as the windows themselves, and this process has nothing to do for it. Why it is done
//! like that is in docs/adr/0007.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::Foundation::AsyncStatus;
use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::Effects::*;
use windows::System::{DispatcherQueue, DispatcherQueueController};
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;
use windows::Win32::Foundation::{E_BOUNDS, E_INVALIDARG, HWND};
use windows::Win32::Graphics::Direct2D::{CLSID_D2D1ColorMatrix, CLSID_D2D1GaussianBlur};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::Graphics::Direct2D::*;
use windows::Win32::System::WinRT::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{GUID, HSTRING, Interface, PCWSTR, h, implement};
use windows_numerics::{Vector2, Vector3};

use super::canvas::Color;
use super::glass::GRAY;
use crate::win::Result;

/// In device pixels.
#[derive(Clone, Copy, PartialEq)]
pub struct Shape {
    pub size: (u32, u32),
    pub radius: f32,
    /// How far it is blurred, as a standard deviation.
    pub blur: f32,
    /// How much stronger colors are, 1 to 2.
    pub saturation: f32,
    /// How much of the glass covers that, and in which color.
    pub tint: f32,
    pub color: Color,
}

pub struct Blur {
    compositor: Compositor,
    target: DesktopWindowTarget,
    sheet: SpriteVisual,
    clip: RectangleClip,
    shape: Option<Shape>,
    stance: (f32, f32),
}

/// A setting of an effect of Direct2D.
enum Property {
    Number(f32),
    Choice(u32),
    Switch(bool),
    /// What becomes of red, green, blue and alpha, and what is added.
    Matrix([[f32; 4]; 5]),
}

/// Only used by the thread that made it.
struct Bound<T>(T);

unsafe impl<T> Send for Bound<T> {}
unsafe impl<T> Sync for Bound<T> {}

/// Tells the compositor which effect of Direct2D to use.
#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct Effect {
    id: GUID,
    /// In the order in which Direct2D numbers them.
    properties: Vec<Property>,
    source: Bound<IGraphicsEffectSource>,
}

impl IGraphicsEffect_Impl for Effect_Impl {
    fn Name(&self) -> windows::core::Result<HSTRING> {
        Ok(HSTRING::new())
    }

    fn SetName(&self, _: &HSTRING) -> windows::core::Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectSource_Impl for Effect_Impl {}

impl IGraphicsEffectD2D1Interop_Impl for Effect_Impl {
    fn GetEffectId(&self) -> windows::core::Result<GUID> {
        Ok(self.id)
    }

    fn GetNamedPropertyMapping(
        &self,
        _: &PCWSTR,
        _: *mut u32,
        _: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> windows::core::Result<()> {
        // Nothing is animated.
        Err(E_INVALIDARG.into())
    }

    fn GetPropertyCount(&self) -> windows::core::Result<u32> {
        Ok(self.properties.len() as u32)
    }

    fn GetProperty(&self, index: u32) -> windows::core::Result<IPropertyValue> {
        match self.properties.get(index as usize).ok_or(E_BOUNDS)? {
            Property::Number(value) => PropertyValue::CreateSingle(*value)?.cast(),
            Property::Choice(value) => PropertyValue::CreateUInt32(*value)?.cast(),
            Property::Switch(value) => PropertyValue::CreateBoolean(*value)?.cast(),
            Property::Matrix(rows) => PropertyValue::CreateSingleArray(rows.as_flattened())?.cast(),
        }
    }

    fn GetSource(&self, _: u32) -> windows::core::Result<IGraphicsEffectSource> {
        Ok(self.source.0.clone())
    }

    fn GetSourceCount(&self) -> windows::core::Result<u32> {
        Ok(1)
    }
}

fn effect(
    id: GUID,
    properties: Vec<Property>,
    source: IGraphicsEffectSource,
) -> Result<IGraphicsEffectSource> {
    let effect: IGraphicsEffect = Effect {
        id,
        properties,
        source: Bound(source),
    }
    .into();
    Ok(effect.cast()?)
}

/// Makes colors stronger, and then covers them with the color of the glass. The strongest are brighter
/// than white between the two, so they are only half as bright there. None becomes darker than black.
fn matrices(shape: Shape) -> [[[f32; 4]; 5]; 2] {
    const HALF: f32 = 0.5;
    let (mut strong, mut tinted) = ([[0.0; 4]; 5], [[0.0; 4]; 5]);
    let Color { r, g, b, .. } = shape.color;
    for (from, color) in [r, g, b].into_iter().enumerate() {
        strong[from][..3].fill(GRAY[from] * (1.0 - shape.saturation) * HALF);
        strong[from][from] += shape.saturation * HALF;
        tinted[from][from] = (1.0 - shape.tint) / HALF;
        tinted[4][from] = color * shape.tint;
    }
    (strong[3][3], tinted[3][3]) = (1.0, 1.0);
    [strong, tinted]
}

thread_local! {
    static QUEUE: RefCell<Option<DispatcherQueueController>> = const { RefCell::new(None) };
}

/// Has to be called at the end of a thread that has made a [`Blur`], once that is gone. Windows ends
/// the process with an error if there is still something in the queue by then.
pub fn end_queue() {
    let Some(queue) = QUEUE.take() else {
        return;
    };
    let Ok(ending) = queue.ShutdownQueueAsync() else {
        return;
    };
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut message = MSG::default();
    while ending.Status().is_ok_and(|it| it == AsyncStatus::Started) && Instant::now() < deadline {
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
            MsgWaitForMultipleObjects(None, false, 5, QS_ALLINPUT);
        }
    }
}

/// The compositor does its work from a queue of the thread, of which there can only be one.
fn ensure_queue() -> Result<()> {
    if DispatcherQueue::GetForCurrentThread().is_ok() {
        return Ok(());
    }
    let options = DispatcherQueueOptions {
        dwSize: size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_CURRENT,
        apartmentType: DQTAT_COM_NONE,
    };
    let queue = unsafe { CreateDispatcherQueueController(options)? };
    QUEUE.set(Some(queue));
    Ok(())
}

impl Blur {
    /// Lies below everything else in `window`, which has to be transparent.
    pub fn new(window: HWND) -> Result<Self> {
        ensure_queue()?;
        // Nothing else would report that, and there would be nothing behind the panel at all.
        let effects = CompositionCapabilities::GetForCurrentView()
            .and_then(|capabilities| capabilities.AreEffectsSupported());
        if effects == Ok(false) {
            return Err("无法显示玻璃效果".into());
        }
        let compositor = Compositor::new()?;
        let desktop: ICompositorDesktopInterop = compositor.cast()?;
        let target = unsafe { desktop.CreateDesktopWindowTarget(window, false)? };
        let sheet = compositor.CreateSpriteVisual()?;
        let clip = compositor.CreateRectangleClip()?;
        sheet.SetClip(&clip)?;
        target.SetRoot(&sheet)?;
        Ok(Self {
            compositor,
            target,
            sheet,
            clip,
            shape: None,
            stance: (1.0, 1.0),
        })
    }

    pub fn set_shape(&mut self, shape: Shape) -> Result<()> {
        if self.shape == Some(shape) {
            return Ok(());
        }
        let look = |shape: Shape| Shape {
            size: (0, 0),
            radius: 0.0,
            ..shape
        };
        if self.shape.map(look) != Some(look(shape)) {
            self.sheet.SetBrush(&self.brush(shape)?)?;
        }
        let [width, height] = [shape.size.0, shape.size.1].map(|length| length as f32);
        self.sheet.SetSize(Vector2 {
            x: width,
            y: height,
        })?;
        self.sheet.SetCenterPoint(Vector3 {
            x: width / 2.0,
            y: height / 2.0,
            z: 0.0,
        })?;
        self.clip.SetRight(width)?;
        self.clip.SetBottom(height)?;
        let round = Vector2 {
            x: shape.radius,
            y: shape.radius,
        };
        self.clip.SetTopLeftRadius(round)?;
        self.clip.SetTopRightRadius(round)?;
        self.clip.SetBottomLeftRadius(round)?;
        self.clip.SetBottomRightRadius(round)?;
        self.shape = Some(shape);
        Ok(())
    }

    fn brush(&self, shape: Shape) -> Result<CompositionEffectBrush> {
        // Where the window is transparent, this is what lies behind it, as sharp as on the screen.
        let behind = self.compositor.CreateBackdropBrush()?;
        let name = h!("behind");
        let source = CompositionEffectSourceParameter::Create(name)?.cast()?;
        // Between fast and exact, and as if the pixels at the edges went on beyond them.
        let (balanced, hard) = (Property::Choice(1), Property::Choice(1));
        let properties = vec![Property::Number(shape.blur), balanced, hard];
        let blurred = effect(CLSID_D2D1GaussianBlur, properties, source)?;
        let recolored = |source, rows| {
            let (straight, ends) = (Property::Choice(2), Property::Switch(true));
            let properties = vec![Property::Matrix(rows), straight, ends];
            effect(CLSID_D2D1ColorMatrix, properties, source)
        };
        let [strong, tinted] = matrices(shape);
        let glass = recolored(recolored(blurred, strong)?, tinted)?;
        let glass: IGraphicsEffect = glass.cast()?;
        let brush = self.compositor.CreateEffectFactory(&glass)?.CreateBrush()?;
        brush.SetSourceParameter(name, &behind)?;
        Ok(brush)
    }

    /// Shows it smaller and fainter, like the rest of the panel.
    pub fn set_stance(&mut self, factor: f32, opacity: f32) -> Result<()> {
        if self.stance == (factor, opacity) {
            return Ok(());
        }
        self.sheet.SetScale(Vector3 {
            x: factor,
            y: factor,
            z: 1.0,
        })?;
        self.sheet.SetOpacity(opacity)?;
        self.stance = (factor, opacity);
        Ok(())
    }
}

impl Drop for Blur {
    fn drop(&mut self) {
        // The window stays, perhaps with another material.
        let _ = self.target.Close();
        let _ = self.compositor.Close();
    }
}

#[cfg(test)]
mod tests {
    use super::super::glass::whole;
    use super::super::{create_window, process_messages};
    use super::*;
    use crate::win::{initialize_com, with_private_clipboard};

    /// The panel would appear without what is behind it if it did not do that before.
    #[test]
    fn nothing_is_shown_until_the_messages_are_processed() {
        with_private_clipboard(|_| {
            initialize_com();
            let window = create_window(whole((200, 100))).unwrap();
            let mut blur = Blur::new(window).unwrap();
            let shape = Shape {
                size: (200, 100),
                radius: 20.0,
                blur: 10.0,
                saturation: 1.5,
                tint: 0.5,
                color: Color::hex(0x202020),
            };
            blur.set_shape(shape).unwrap();
            let commit = blur.compositor.RequestCommitAsync().unwrap();
            let is_done = || commit.Status().unwrap() == AsyncStatus::Completed;
            std::thread::sleep(Duration::from_millis(50));
            assert!(!is_done());
            let start = Instant::now();
            while !is_done() {
                assert!(start.elapsed() < Duration::from_secs(5));
                assert!(process_messages());
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(blur);
            end_queue();
        });
    }

    /// With one left, the process ends with an error, which nobody sees but Windows reports.
    #[test]
    fn no_queue_is_left_at_the_end() {
        with_private_clipboard(|_| {
            initialize_com();
            let window = create_window(whole((200, 100))).unwrap();
            for _ in 0..2 {
                let blur = Blur::new(window).unwrap();
                assert!(DispatcherQueue::GetForCurrentThread().is_ok());
                drop(blur);
                end_queue();
                assert!(DispatcherQueue::GetForCurrentThread().is_err());
            }
        });
    }
}
