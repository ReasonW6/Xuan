//! What is on the screen around the panel when it is made of glass: a picture of what lies below
//! it, and the shadow it throws.

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use super::canvas::{Color, paint_shadow};
use super::glass::{is_empty, overlap};
use super::screens_in;
use crate::image::Pixels;
use crate::win::Result;

/// A picture of a screen, or of a part of it.
#[derive(Clone)]
pub struct Screen {
    /// Where it is on the desktop.
    area: RECT,
    pixels: Pixels,
}

/// Screens of different heights leave places in a picture of all of them that are on none. They are
/// black at first, and get the color of the nearest pixel that is on a screen.
fn fill_gaps(pixels: &mut Pixels, area: RECT, screens: &[RECT]) {
    let parts: Vec<RECT> = screens
        .iter()
        .map(|screen| overlap(*screen, area))
        .filter(|part| !is_empty(*part))
        .collect();
    if parts.is_empty() {
        return;
    }
    let nearest = |x: i32, y: i32| {
        let places = parts.iter().map(|part| {
            let place = (
                x.clamp(part.left, part.right - 1),
                y.clamp(part.top, part.bottom - 1),
            );
            ((place.0 - x).pow(2) + (place.1 - y).pow(2), place)
        });
        places.min().map_or((x, y), |(_, place)| place)
    };
    let columns = area.right - area.left;
    let at = |x: i32, y: i32| (((y - area.top) * columns + x - area.left) * 4) as usize;
    for y in area.top..area.bottom {
        let mut x = area.left;
        while x < area.right {
            let is_here = |part: &&RECT| y >= part.top && y < part.bottom && x < part.right;
            // On to the end of the screen that this is on, or through the gap before the next one.
            let on = parts.iter().filter(is_here).find(|part| x >= part.left);
            if let Some(part) = on {
                x = part.right;
                continue;
            }
            let next = parts.iter().filter(is_here).map(|part| part.left).min();
            for x in x..next.unwrap_or(area.right) {
                let from = nearest(x, y);
                let from = at(from.0, from.1);
                pixels.data.copy_within(from..from + 4, at(x, y));
            }
            x = next.unwrap_or(area.right);
        }
    }
}

impl Screen {
    pub fn new(area: RECT, pixels: Pixels) -> Self {
        Self { area, pixels }
    }

    /// Whether it shows this in this area.
    pub fn has(&self, area: RECT, data: &[u8]) -> bool {
        self.area == area && self.pixels.data == data
    }

    /// The pixels from the first one of an area on, and how many bytes each row has, if all of that is
    /// in the picture.
    pub fn from(&self, area: RECT) -> Option<(&[u8], usize)> {
        let stride = self.pixels.width as usize * 4;
        let is_inside = !is_empty(area) && overlap(area, self.area) == area;
        // A plain one consists of a single pixel.
        let is_picture = self.pixels.width as i32 == self.area.right - self.area.left;
        (is_inside && is_picture).then(|| {
            let (left, top) = (area.left - self.area.left, area.top - self.area.top);
            let start = top as usize * stride + left as usize * 4;
            (&self.pixels.data[start..], stride)
        })
    }

    pub fn into_data(self) -> Vec<u8> {
        self.pixels.data
    }

    /// Only what is needed for a panel at `panel`, which takes much less time than all of `screen`.
    pub fn capture_below(panel: RECT, screen: RECT, windows: &[HWND]) -> Result<Self> {
        Self::capture_without(overlap(panel, screen), windows)
    }

    /// The same without `windows`, which are on it but do not disappear from the screen.
    pub fn capture_without(area: RECT, windows: &[HWND]) -> Result<Self> {
        // A panel whose screen was turned off can be on none.
        if is_empty(area) {
            return Err("屏幕上没有面板的位置".into());
        }
        let show = |affinity| {
            for window in windows {
                let _ = unsafe { SetWindowDisplayAffinity(*window, affinity) };
            }
        };
        show(WDA_EXCLUDEFROMCAPTURE);
        if !windows.is_empty() {
            // It takes effect with the next picture that Windows puts together.
            let _ = unsafe { DwmFlush() };
        }
        let picture = Camera::new().take(area);
        show(WDA_NONE);
        let mut pixels = picture?;
        fill_gaps(&mut pixels, area, &screens_in(area));
        Ok(Self { area, pixels })
    }

    /// Nothing but a color, if there is no picture.
    pub fn plain(area: RECT, color: Color) -> Self {
        let channel = |value: f32| (value * 255.0) as u8;
        Self {
            area,
            pixels: Pixels {
                width: 1,
                height: 1,
                data: vec![channel(color.b), channel(color.g), channel(color.r), 255],
            },
        }
    }

    /// Whether this is enough for a panel at `panel`, which is on `screen`.
    pub fn is_enough(&self, panel: RECT, screen: RECT) -> bool {
        let seen = overlap(panel, screen);
        is_empty(seen) || overlap(seen, self.area) == seen
    }

    /// The part below a panel at `area`. Beyond the edges of the screen they continue.
    pub fn below(&self, area: RECT) -> Pixels {
        let (width, height) = (
            (area.right - area.left) as usize,
            (area.bottom - area.top) as usize,
        );
        let (columns, rows) = (self.pixels.width as i32, self.pixels.height as i32);
        let left = area.left - self.area.left;
        let top = area.top - self.area.top;
        let mut data = Vec::with_capacity(width * height * 4);
        // How many pixels are before the picture, in it and behind it.
        let before = (-left).clamp(0, width as i32) as usize;
        let start = left.clamp(0, columns - 1) as usize;
        let inside = ((left + width as i32).clamp(0, columns) as usize)
            .saturating_sub(start)
            .min(width - before);
        for row in 0..height as i32 {
            let row = (top + row).clamp(0, rows - 1) as usize * columns as usize * 4;
            let line = &self.pixels.data[row..row + columns as usize * 4];
            let end = data.len() + width * 4;
            for _ in 0..before {
                data.extend_from_slice(&line[..4]);
            }
            data.extend_from_slice(&line[start * 4..(start + inside) * 4]);
            while data.len() < end {
                data.extend_from_slice(&line[line.len() - 4..]);
            }
        }
        Pixels {
            width: width as u32,
            height: height as u32,
            data,
        }
    }
}

/// Takes pictures of the screen, one after the other.
pub struct Camera {
    memory: HDC,
    section: HBITMAP,
    bits: *mut u8,
    size: (i32, i32),
}

impl Camera {
    pub fn new() -> Self {
        Self {
            memory: unsafe { CreateCompatibleDC(None) },
            section: HBITMAP::default(),
            bits: std::ptr::null_mut(),
            size: (0, 0),
        }
    }

    /// Places that are on no screen are black.
    pub fn take(&mut self, area: RECT) -> Result<Pixels> {
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        unsafe {
            if self.size != (width, height) {
                let header = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: width,
                        // From top to bottom.
                        biHeight: -height,
                        biPlanes: 1,
                        biBitCount: 32,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                let section = CreateDIBSection(None, &header, DIB_RGB_COLORS, &mut bits, None, 0)?;
                SelectObject(self.memory, section.into());
                let _ = DeleteObject(self.section.into());
                (self.section, self.bits, self.size) = (section, bits.cast(), (width, height));
            }
            let screen = GetDC(None);
            let (left, top) = (area.left, area.top);
            let copied = BitBlt(
                self.memory,
                0,
                0,
                width,
                height,
                Some(screen),
                left,
                top,
                SRCCOPY,
            );
            let _ = GdiFlush();
            ReleaseDC(None, screen);
            copied?;
            let length = width as usize * height as usize * 4;
            Ok(Pixels {
                width: width as u32,
                height: height as u32,
                data: std::slice::from_raw_parts(self.bits, length).to_vec(),
            })
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.memory);
            let _ = DeleteObject(self.section.into());
        }
    }
}

/// Another place for a window, and another size if it gets one.
struct Move {
    window: HWND,
    place: (i32, i32),
    size: Option<(i32, i32)>,
}

impl Move {
    fn flags(&self) -> SET_WINDOW_POS_FLAGS {
        let flags = SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE;
        match self.size {
            Some(_) => flags,
            None => flags | SWP_NOSIZE,
        }
    }

    fn apply(&self) -> windows::core::Result<()> {
        let ((x, y), (width, height)) = (self.place, self.size.unwrap_or_default());
        unsafe { SetWindowPos(self.window, None, x, y, width, height, self.flags()) }
    }
}

/// Puts the panel in another place, and its shadow with it unless the panel gets another size: that
/// follows when it is drawn. With one after the other, the desktop would show between them now and then.
pub fn move_panel(panel: HWND, area: RECT, shadow: Option<&mut Shadow>) {
    let own = Move {
        window: panel,
        place: (area.left, area.top),
        size: Some((area.right - area.left, area.bottom - area.top)),
    };
    let shadow = shadow.and_then(|shadow| shadow.follow_to(area));
    let moves: Vec<Move> = [Some(own), shadow].into_iter().flatten().collect();
    let at_once = || unsafe {
        let mut all = BeginDeferWindowPos(moves.len() as i32)?;
        for it in &moves {
            let ((x, y), (width, height)) = (it.place, it.size.unwrap_or_default());
            all = DeferWindowPos(all, it.window, None, x, y, width, height, it.flags())?;
        }
        EndDeferWindowPos(all)
    };
    if at_once().is_err() {
        for it in &moves {
            let _ = it.apply();
        }
    }
}

/// What a shadow looks like; if one of these changes it is painted anew.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    size: (i32, i32),
    scale: f32,
    radius: f32,
    dark: bool,
}

/// How large the panel is when it begins to open, compared to its size.
pub const SMALLEST: f32 = 0.94;

/// How far the shadow reaches around the panel at a scale of 100 %.
const REACH: f32 = 72.0;

/// The shadow of the panel. Windows only draws one around windows with its own corners, and in the
/// window of the panel it would catch clicks, so it is in a window of its own.
pub struct Shadow {
    pub window: HWND,
    memory: HDC,
    section: HBITMAP,
    bits: *mut u8,
    /// What the bitmap shows, and for how large a part of its size the panel is left out of it.
    painted: Option<(Painting, f32)>,
    /// Where it is and how opaque, as Windows knows it.
    shown: Option<(RECT, u8)>,
}

impl Shadow {
    pub fn new() -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance.into(),
                lpszClassName: w!("XuanShadow"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let window = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                w!("XuanShadow"),
                None,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            Ok(Self {
                window,
                memory: CreateCompatibleDC(None),
                section: HBITMAP::default(),
                bits: std::ptr::null_mut(),
                painted: None,
                shown: None,
            })
        }
    }

    /// Puts it below `panel`, which covers `area` and has corners with this radius in pixels. While it
    /// opens and closes, it is shown smaller by a `factor`, and fainter.
    pub fn place(
        &mut self,
        panel: HWND,
        area: RECT,
        (radius, scale): (f32, f32),
        dark: bool,
        (factor, opacity): (f32, f32),
    ) -> Result<()> {
        let opacity = (opacity.clamp(0.0, 1.0) * 255.0) as u8;
        let look = Look {
            size: (area.right - area.left, area.bottom - area.top),
            scale,
            radius,
            dark,
        };
        let painted = self.painted.as_ref();
        let painted = painted.filter(|(painting, _)| painting.look == look);
        let is_same = painted.is_some_and(|(painting, before)| painting.fits(*before, factor));
        if let Some((before, shown)) = self.shown.filter(|_| is_same)
            && shown == opacity
        {
            if before != area
                && let Some(own) = self.follow_to(area)
            {
                own.apply()?;
            }
            return Ok(());
        }
        let is_painted = painted.is_some();
        let reach = look.reach();
        let size = SIZE {
            cx: look.size.0 + 2 * reach,
            cy: look.size.1 + 2 * reach,
        };
        unsafe {
            if !is_painted {
                self.paint(look, size, factor)?;
            } else if !is_same {
                self.fit(size, factor);
            }
            let position = POINT {
                x: area.left - reach,
                y: area.top - reach,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                SourceConstantAlpha: opacity,
                AlphaFormat: AC_SRC_ALPHA as u8,
                ..Default::default()
            };
            // Handing over only what has changed of it takes longer than all of it.
            UpdateLayeredWindow(
                self.window,
                None,
                Some(&position),
                Some(&size),
                Some(self.memory),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
            if self.shown.is_none() {
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
                SetWindowPos(self.window, Some(panel), 0, 0, 0, 0, flags)?;
            }
        }
        self.shown = Some((area, opacity));
        Ok(())
    }

    /// Where its window belongs when the panel is in another place and looks the same, if it is shown.
    /// Whoever asks has to move it there.
    fn follow_to(&mut self, area: RECT) -> Option<Move> {
        let size = (area.right - area.left, area.bottom - area.top);
        let look = self.painted.as_ref().map(|(painting, _)| painting.look);
        let look = look.filter(|look| look.size == size)?;
        self.shown.as_mut()?.0 = area;
        let reach = look.reach();
        Some(Move {
            window: self.window,
            place: (area.left - reach, area.top - reach),
            size: None,
        })
    }

    /// Puts it below the panel again when something has come between them.
    pub fn follow(&mut self) {
        self.shown = None;
    }

    unsafe fn paint(&mut self, look: Look, size: SIZE, factor: f32) -> Result<()> {
        unsafe {
            let header = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: size.cx,
                    biHeight: -size.cy,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let section = CreateDIBSection(None, &header, DIB_RGB_COLORS, &mut bits, None, 0)?;
            SelectObject(self.memory, section.into());
            let _ = DeleteObject(self.section.into());
            (self.section, self.bits) = (section, bits.cast());
            let painting = Painting::new(look);
            painting.paint(self.pixels(size), factor);
            self.painted = Some((painting, factor));
            Ok(())
        }
    }

    /// Leaves out the panel at another part of its size.
    unsafe fn fit(&mut self, size: SIZE, factor: f32) {
        if let Some((painting, before)) = self.painted.take() {
            painting.change(unsafe { self.pixels(size) }, before, factor);
            self.painted = Some((painting, factor));
        }
    }

    /// What the bitmap consists of, which has this `size`.
    unsafe fn pixels<'a>(&self, size: SIZE) -> &'a mut [u8] {
        let length = size.cx as usize * size.cy as usize * 4;
        unsafe { std::slice::from_raw_parts_mut(self.bits, length) }
    }
}

impl Drop for Shadow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.window);
            let _ = DeleteDC(self.memory);
            let _ = DeleteObject(self.section.into());
        }
    }
}

/// The corner of one of the shadows, painted with only as many pixels as its blur needs.
struct Layer {
    corner: Pixels,
    margin: f32,
    fineness: f32,
    down: f32,
    strength: f32,
    /// Where the columns of the bitmap are in it, from the first one on.
    columns: Vec<Option<Spot>>,
}

/// A row or a column of a corner, and how far it is on the way to the next one.
type Spot = (usize, f32);

impl Layer {
    fn new(radius: f32, scale: f32, (blur, down, strength): (f32, f32, f32)) -> Self {
        let fineness = scale.min(5.0 / blur);
        let (corner, margin, _) = paint_shadow(radius, blur, fineness);
        Self {
            corner,
            margin,
            fineness,
            down,
            strength,
            columns: Vec::new(),
        }
    }

    /// This far inside of an edge, at a scale of 100 %. Nothing of it is there further outside.
    fn find(&self, inside: f32) -> Option<Spot> {
        if inside < -self.margin {
            return None;
        }
        let last = self.corner.width as usize - 1;
        let at = (inside + self.margin) * self.fineness - 0.5;
        let at = at.clamp(0.0, last as f32);
        Some((at as usize, at.fract()))
    }

    fn darkness(&self, column: Option<Spot>, row: Option<Spot>) -> f32 {
        let (Some((column, right)), Some((row, below))) = (column, row) else {
            return 0.0;
        };
        let last = self.corner.width as usize - 1;
        let alpha = |column: usize, row: usize| {
            let at = row.min(last) * (last + 1) + column.min(last);
            f32::from(self.corner.data[at * 4 + 3])
        };
        let across = |row: usize| {
            let (left, next) = (alpha(column, row), alpha(column + 1, row));
            left + (next - left) * right
        };
        let (above, next) = (across(row), across(row + 1));
        (above + (next - above) * below) / 255.0 * self.strength
    }
}

impl Look {
    /// How far the bitmap goes on around the panel.
    fn reach(&self) -> i32 {
        (REACH * self.scale).ceil() as i32
    }
}

/// Two shadows, a wide one and one close to the edge, without what is below the panel: glass would show
/// it, darker along its edges. The panel is a little smaller while it opens and closes, and there must
/// be no gap around it then, so as much is left out as it covers at that moment.
struct Painting {
    look: Look,
    layers: [Layer; 2],
    /// Along an edge nothing changes any more this far away from its ends, and how much lower than the
    /// panel the shadows are.
    flat: i32,
    down: i32,
}

/// Where a panel of a certain size is in its window.
struct Stance {
    half: [f32; 2],
    /// How far its edges are away from those of its window.
    inset: [f32; 2],
    radius: f32,
}

impl Stance {
    /// How far a pixel is beyond the middle of the nearest round corner, to the side (0) or up or down (1).
    fn beyond(&self, at: i32, axis: usize) -> f32 {
        let half = self.half[axis];
        (at as f32 + 0.5 - half).abs() - half + self.inset[axis] + self.radius
    }

    /// How much of the shadow is left at a pixel, 0 to 1. Below pixels that the panel covers only partly
    /// there is all of it, or a light line would show there. Where next to nothing is missing it fades
    /// out, so that nothing jumps when the panel comes to rest and its edges are on whole pixels.
    fn beside(&self, across: f32, down: f32) -> f32 {
        const FADE: f32 = 8.0;
        let distance = if across > 0.0 && down > 0.0 {
            (across * across + down * down).sqrt()
        } else {
            across.max(down)
        };
        ((distance - self.radius + 0.5) * FADE).clamp(0.0, 1.0)
    }
}

impl Painting {
    fn new(look: Look) -> Self {
        let layers = if look.dark {
            [(46.0, 16.0, 0.5), (8.0, 2.0, 0.26)]
        } else {
            [(46.0, 16.0, 0.26), (9.0, 2.0, 0.12)]
        };
        let round = look.radius / look.scale;
        // Until the blur ends, and until the corners do while the panel is smaller.
        let under = look.size.0.max(look.size.1) as f32 * (1.0 - SMALLEST) / 2.0;
        let flat = ((46.0 * look.scale).max(under) + look.radius).ceil() as i32 + 2;
        let layers = layers.map(|layer| {
            let mut layer = Layer::new(round, look.scale, layer);
            let columns = -look.reach()..=flat;
            layer.columns = columns
                .map(|x| layer.find((x as f32 + 0.5) / look.scale))
                .collect();
            layer
        });
        Self {
            look,
            layers,
            flat,
            down: (16.0 * look.scale).ceil() as i32,
        }
    }

    fn stance(&self, factor: f32) -> Stance {
        let (width, height) = self.look.size;
        let half = [width, height].map(|length| length as f32 / 2.0);
        Stance {
            half,
            inset: half.map(|half| half * (1.0 - factor)),
            radius: self.look.radius * factor,
        }
    }

    /// Whether a shadow for a panel of the size `before` will do for another one, whose edges are in the
    /// same place for the eye. At rest it has to be the right one.
    fn fits(&self, before: f32, after: f32) -> bool {
        let length = self.look.size.0.max(self.look.size.1) as f32 / 2.0;
        before == after || after < 1.0 && (before - after).abs() * length < 1.0 / 16.0
    }

    /// Paints the pixels of a row from `start` on, as far as the middle, and the same on the right.
    fn paint_row(&self, pixels: &mut [u8], y: i32, (start, end): (i32, i32), stance: &Stance) {
        let Look { size, scale, .. } = self.look;
        let reach = self.look.reach();
        let row = (y + reach) * (size.0 + 2 * reach);
        let down = stance.beyond(y, 1);
        let rows = self.layers.each_ref().map(|layer| {
            let y = y as f32 - (layer.down * scale).round();
            // The lower corners are mirrored.
            layer.find((y + 0.5).min(size.1 as f32 - y - 0.5) / scale)
        });
        let mut alpha = 0;
        for x in start..end {
            if x <= self.flat || x == start {
                let shown = stance.beside(stance.beyond(x, 0), down);
                let column = (x.min(self.flat) + reach) as usize;
                let clear: f32 = if shown == 0.0 {
                    1.0
                } else {
                    let layers = self.layers.iter().zip(rows);
                    layers
                        .map(|(layer, row)| 1.0 - layer.darkness(layer.columns[column], row))
                        .product()
                };
                alpha = ((1.0 - clear) * shown * 255.0).round() as u8;
            }
            for x in [x, size.0 - 1 - x] {
                pixels[(row + reach + x) as usize * 4 + 3] = alpha;
            }
        }
    }

    /// Whether a row looks like the one above it.
    fn is_repeated(&self, y: i32) -> bool {
        y - 1 > self.flat + self.down && y < self.look.size.1 - self.flat
    }

    fn paint(&self, pixels: &mut [u8], factor: f32) {
        let (reach, (width, height)) = (self.look.reach(), self.look.size);
        let stance = self.stance(factor);
        let length = (width + 2 * reach) as usize * 4;
        for y in -reach..height + reach {
            if self.is_repeated(y) {
                let start = (y + reach) as usize * length;
                pixels.copy_within(start - length..start, start);
            } else {
                self.paint_row(pixels, y, (-reach, (width + 1) / 2), &stance);
            }
        }
    }

    /// In which columns of its left half a row passes from beside the panel to below it.
    fn edge(&self, y: i32, stance: &Stance) -> (i32, i32) {
        let middle = (self.look.size.0 + 1) / 2;
        let Stance { inset, radius, .. } = stance;
        // From the first pixel that the panel covers partly to the first one that it covers as a whole.
        let down = stance.beyond(y, 1);
        let [start, end] = [0.5, -0.5].map(|more| {
            let across = (radius + more).powi(2) - down.max(0.0).powi(2);
            (across >= 0.0).then(|| inset[0] + radius - across.sqrt())
        });
        let start = start.map_or(middle, |start| start as i32 - 1);
        let end = end.filter(|_| down <= radius - 0.5);
        (start, end.map_or(middle, |end| end as i32 + 2))
    }

    /// The same as [`paint`](Self::paint) for a bitmap that was painted for a panel of the size
    /// `before`. Only what is between the two is painted, as that happens for every frame.
    fn change(&self, pixels: &mut [u8], before: f32, after: f32) {
        let (reach, (width, height)) = (self.look.reach(), self.look.size);
        let (before, after) = (self.stance(before), self.stance(after));
        let length = (width + 2 * reach) as usize * 4;
        let mut between = (0, 0);
        for y in 0..height {
            if self.is_repeated(y) {
                let (start, end) = between;
                let row = (y + reach) as usize * length;
                for (start, end) in [(start, end), (width - end, width - start)] {
                    let [start, end] = [start, end].map(|x| row + (x + reach) as usize * 4);
                    if start < end {
                        pixels.copy_within(start - length..end - length, start);
                    }
                }
            } else {
                let (one, other) = (self.edge(y, &before), self.edge(y, &after));
                between = (
                    one.0.min(other.0).max(0),
                    one.1.max(other.1).min((width + 1) / 2),
                );
                self.paint_row(pixels, y, between, &after);
            }
        }
    }
}

extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::super::create_window;
    use super::*;
    use crate::win::with_private_clipboard;

    fn area(left: i32, top: i32, width: i32, height: i32) -> RECT {
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    #[test]
    fn the_desktop_below_the_panel_continues_beyond_the_screen() {
        let (width, height) = (400, 300);
        let data = (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| [(x / 2) as u8, (y / 2) as u8, 0, 255]))
            .collect();
        let pixels = Pixels {
            width: width as u32,
            height: height as u32,
            data,
        };
        let screen = Screen::new(area(1000, 0, width, height), pixels);
        for (left, top) in [(1100, 100), (1000, 0), (1350, 260), (900, -40), (3000, 900)] {
            let below = screen.below(area(left, top, 80, 60));
            assert_eq!((below.width, below.height), (80, 60));
            assert_eq!(below.data.len(), 80 * 60 * 4);
            for (x, y) in [(0, 0), (40, 30), (79, 59), (79, 10)] {
                let at = ((y * 80 + x) * 4) as usize;
                let expected = (
                    (left + x - 1000).clamp(0, width - 1) / 2,
                    (top + y).clamp(0, height - 1) / 2,
                );
                let found = (below.data[at] as i32, below.data[at + 1] as i32);
                assert_eq!(found, expected, "{left} {top} {x} {y}");
            }
        }
    }

    #[test]
    fn there_is_no_picture_of_nothing() {
        for nothing in [
            area(436, 0, 508, -276),
            area(0, 0, 0, 10),
            area(9, 9, -4, -4),
        ] {
            assert!(Screen::capture_without(nothing, &[]).is_err());
        }
        // The panel is above its screen, which is gone.
        let (panel, screen) = (area(500, -900, 380, 560), area(0, 0, 2560, 1440));
        assert!(Screen::capture_below(panel, screen, &[]).is_err());
    }

    #[test]
    fn places_on_no_screen_look_like_the_nearest_one() {
        // A high screen, a low one beside it, and one to the right of a gap.
        let screens = [area(0, 0, 4, 6), area(4, 1, 3, 2), area(8, 0, 2, 6)];
        let whole = area(0, 0, 10, 6);
        let is_on = |x: i32, y: i32| {
            screens
                .iter()
                .any(|s| x >= s.left && x < s.right && y >= s.top && y < s.bottom)
        };
        let places = || (0..6).flat_map(|y| (0..10).map(move |x| (x, y)));
        let color = |x: i32, y: i32| [x as u8 + 1, y as u8 + 1, 7, 255];
        let data = places().flat_map(|(x, y)| if is_on(x, y) { color(x, y) } else { [0; 4] });
        let mut pixels = Pixels {
            width: 10,
            height: 6,
            data: data.collect(),
        };
        fill_gaps(&mut pixels, whole, &screens);
        let at = |x: i32, y: i32| {
            let at = ((y * 10 + x) * 4) as usize;
            [0, 1, 2, 3].map(|channel| pixels.data[at + channel])
        };
        for (x, y) in places() {
            if is_on(x, y) {
                assert_eq!(at(x, y), color(x, y));
            }
        }
        assert_eq!(at(5, 0), color(5, 1));
        assert_eq!(at(5, 3), color(5, 2));
        assert_eq!(at(4, 5), color(3, 5));
        assert_eq!(at(7, 5), color(8, 5));
    }

    #[test]
    fn a_picture_is_enough_until_the_panel_moves_away_from_it() {
        let screen = area(0, 0, 1920, 1080);
        let panel = area(500, 300, 380, 560);
        let part = overlap(panel, screen);
        let pixels = Pixels {
            width: 1,
            height: 1,
            data: vec![0; 4],
        };
        let picture = Screen::new(part, pixels);
        assert!(picture.is_enough(panel, screen));
        assert!(!picture.is_enough(area(501, 300, 380, 560), screen));
        assert!(!picture.is_enough(area(500, 300, 380, 561), screen));
        // Beyond the edges of the screen is nothing to see.
        let corner = area(-20, -30, 380, 560);
        let picture = Screen {
            area: overlap(corner, screen),
            ..picture
        };
        assert!(picture.is_enough(corner, screen));
        // Another screen needs another picture.
        assert!(!picture.is_enough(corner, area(-1920, 0, 1920, 1080)));
    }

    #[test]
    fn a_panel_takes_its_shadow_along() {
        with_private_clipboard(|_| {
            let before = area(300, 200, 380, 560);
            let panel = create_window(before).unwrap();
            let mut shadow = Shadow::new().unwrap();
            shadow
                .place(panel, before, (26.0, 1.0), true, (1.0, 1.0))
                .unwrap();
            let place_of = |window: HWND| {
                let mut area = RECT::default();
                unsafe { GetWindowRect(window, &mut area).unwrap() };
                area
            };
            let reach = REACH as i32;
            let around = |RECT { left, top, .. }: RECT| {
                let (width, height) = (380 + 2 * reach, 560 + 2 * reach);
                area(left - reach, top - reach, width, height)
            };
            assert_eq!(place_of(shadow.window), around(before));
            let after = area(341, 187, 380, 560);
            move_panel(panel, after, Some(&mut shadow));
            assert_eq!(place_of(panel), after);
            assert_eq!(place_of(shadow.window), around(after));
            // One for another size is painted with the next frame.
            let wide = area(341, 187, 400, 560);
            move_panel(panel, wide, Some(&mut shadow));
            assert_eq!(place_of(panel), wide);
            assert_eq!(place_of(shadow.window), around(after));
        });
    }

    /// The opacity of the shadow of a panel at each pixel of its bitmap.
    struct Picture {
        painting: Painting,
        pixels: Vec<u8>,
    }

    impl Picture {
        fn new((width, height): (i32, i32), scale: f32, dark: bool, factor: f32) -> Self {
            let painting = Painting::new(Look {
                size: (width, height),
                scale,
                radius: 26.0 * scale,
                dark,
            });
            let reach = painting.look.reach();
            let mut pixels = vec![0; ((width + 2 * reach) * (height + 2 * reach) * 4) as usize];
            painting.paint(&mut pixels, factor);
            Self { painting, pixels }
        }

        /// From the upper left corner of the panel.
        fn alpha(&self, x: i32, y: i32) -> u8 {
            let (reach, width) = (self.painting.look.reach(), self.painting.look.size.0);
            let row = (y + reach) * (width + 2 * reach);
            self.pixels[(row + x + reach) as usize * 4 + 3]
        }

        /// How far the middle of a pixel is outside of a panel that is smaller by a `factor`.
        fn distance(&self, x: i32, y: i32, factor: f32) -> f32 {
            let Look { size, radius, .. } = self.painting.look;
            let radius = radius * factor;
            let [across, down] = [(x, size.0), (y, size.1)].map(|(at, length)| {
                let half = length as f32 / 2.0;
                (at as f32 + 0.5 - half).abs() - half * factor + radius
            });
            across.max(0.0).hypot(down.max(0.0)) + across.max(down).min(0.0) - radius
        }

        fn places(&self) -> impl Iterator<Item = (i32, i32)> {
            let (reach, (width, height)) = (self.painting.look.reach(), self.painting.look.size);
            (-reach..height + reach).flat_map(move |y| (-reach..width + reach).map(move |x| (x, y)))
        }
    }

    #[test]
    fn the_shadow_is_around_the_panel_and_ends_before_its_window_does() {
        for scale in [1.0, 1.5] {
            let shadow = Picture::new((300, 400), scale, true, 1.0);
            let reach = shadow.painting.look.reach();
            let alpha = |x: i32, y: i32| shadow.alpha(x, y);
            assert!(alpha(150, 402) > 60, "{}", alpha(150, 402));
            assert!(alpha(1, 398) > 30 && alpha(-1, 200) > 30 && alpha(150, -1) > 20);
            // Both sides are the same, and nothing changes along the edges.
            for y in [-10, 0, 200, 390, 410] {
                for x in -reach..150 {
                    assert_eq!(alpha(x, y), alpha(299 - x, y));
                }
            }
            for x in [-20, -3, 0, 5] {
                assert_eq!(alpha(x, 180), alpha(x, 220));
            }
            for x in -reach..300 + reach {
                assert!(alpha(x, 399 + reach) <= 4 && alpha(x, -reach) <= 1);
            }
        }
    }

    /// A panel of glass would show it, and be darker along its edges.
    #[test]
    fn nothing_of_the_shadow_is_below_the_panel() {
        for (size, scale) in [((380, 560), 1.0), ((381, 563), 1.25), ((760, 1120), 2.0)] {
            for (dark, factor) in [(true, 1.0), (false, 1.0), (true, 0.94), (true, 0.9871)] {
                let shadow = Picture::new(size, scale, dark, factor);
                for (x, y) in shadow.places() {
                    if shadow.distance(x, y, factor) < -0.501 {
                        assert_eq!(shadow.alpha(x, y), 0, "{size:?} {factor}: {x} {y}");
                    }
                }
                // Not even a trace below its straight edges when it is as large as its window.
                if factor == 1.0 {
                    let (x, y) = (size.0 / 2, size.1 / 2);
                    let edges = [(0, y), (size.0 - 1, y), (x, 0), (x, size.1 - 1)];
                    assert!(edges.iter().all(|(x, y)| shadow.alpha(*x, *y) == 0));
                }
            }
        }
    }

    #[test]
    fn there_is_no_gap_around_a_panel_that_is_still_smaller() {
        let size = (380, 560);
        // Behind such a small one all of the shadow can be seen that is around the others.
        let all = Picture::new(size, 1.0, true, 0.5);
        for factor in [SMALLEST, 0.97, 0.9871, 0.999, 1.0] {
            let shadow = Picture::new(size, 1.0, true, factor);
            for (x, y) in shadow.places() {
                // Also below the pixels that the panel covers partly.
                if shadow.distance(x, y, factor) > -0.37 {
                    assert_eq!(shadow.alpha(x, y), all.alpha(x, y), "{factor}: {x} {y}");
                }
            }
        }
        assert!(all.alpha(190, 542) > 90 && all.alpha(17, 280) > 60);
    }

    #[test]
    fn a_shadow_that_follows_the_size_of_the_panel_looks_like_a_new_one() {
        for (size, scale) in [((380, 560), 1.0), ((341, 403), 1.25), ((760, 1120), 2.0)] {
            let steps = [0.94, 0.9412, 0.96, 0.9993, 1.0, 0.9999, 0.97, 1.0, 0.94];
            let mut shadow = Picture::new(size, scale, false, steps[0]);
            for step in steps.windows(2) {
                let Picture { painting, pixels } = &mut shadow;
                painting.change(pixels, step[0], step[1]);
                let new = Picture::new(size, scale, false, step[1]);
                assert!(shadow.pixels == new.pixels, "{size:?} {step:?}");
            }
        }
    }
}
