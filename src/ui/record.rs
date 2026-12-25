//! What a frame consists of, and which parts of it differ from the frame before. Only those are
//! drawn, because software rendering takes as long as it has pixels to fill.

use std::hash::{DefaultHasher, Hasher};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::{ID2D1Bitmap1, ID2D1PathGeometry};
use windows::core::Interface;
use windows_numerics::Matrix3x2;

use super::canvas::{Color, Layout, Rect};
use super::glass::{Lean, Lens, Mapping, is_empty, overlap};

/// More areas than this are drawn as one.
const MOST_AREAS: usize = 6;

/// No clip at all.
pub const EVERYWHERE: RECT = RECT {
    left: i32::MIN / 2,
    top: i32::MIN / 2,
    right: i32::MAX / 2,
    bottom: i32::MAX / 2,
};

/// What is drawn. Pictures and texts are kept as long as the frame, so another one cannot be at the
/// same address when they are compared.
pub enum Shape {
    Fill(Rect, f32, Color),
    /// With the width of the line.
    Stroke(Rect, f32, Color, f32),
    Line(Vec<(f32, f32)>, Color, f32),
    Text(Layout, (f32, f32), Color),
    /// Filled, or as lines with this width.
    Icon(ID2D1PathGeometry, Color, Option<f32>),
    /// The area it covers, the part that is seen and how round that is.
    /// It covers the first area, of which the second one is shown. Some only stand in for a moment.
    Picture(ID2D1Bitmap1, [Rect; 2], f32, bool),
    /// Which one of the shadows, and how strong it is.
    Shadow([u32; 3], Rect, f32),
    /// Takes away what was drawn before.
    Erase(ID2D1Bitmap1, (f32, f32)),
    /// Below everything that was drawn before.
    Under(ID2D1Bitmap1),
    /// Drawn out of focus, or within round corners.
    Apart(Vec<Step>, f32, Option<(Rect, f32)>),
    Glass(Lens, Mapping),
    /// The same on nothing but the panel, with its name.
    Still(u64, Lens, Mapping),
    Lean(Lean),
}

pub struct Step {
    pub shape: Shape,
    pub transform: Matrix3x2,
    pub opacity: f32,
    /// In device pixels, like the next ones.
    pub clip: RECT,
    /// Everything that it can change.
    pub area: RECT,
    /// What has to be right before it is drawn, because glass bends it. All of that is drawn anew
    /// together with the step.
    pub needs: Option<RECT>,
    /// The same for the same step in another frame.
    key: u64,
}

impl PartialEq for Step {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

struct Digest(DefaultHasher);

impl Digest {
    fn number(&mut self, value: f32) {
        self.0.write_u32(value.to_bits());
    }

    fn numbers(&mut self, values: &[f32]) {
        for value in values {
            self.number(*value);
        }
    }

    fn rect(&mut self, area: &Rect) {
        self.numbers(&[area.x, area.y, area.width, area.height]);
    }

    fn color(&mut self, color: &Color) {
        self.numbers(&[color.r, color.g, color.b, color.a]);
    }

    fn object(&mut self, object: &impl Interface) {
        self.0.write_usize(object.as_raw() as usize);
    }

    fn area(&mut self, area: &RECT) {
        for value in [area.left, area.top, area.right, area.bottom] {
            self.0.write_i32(value);
        }
    }

    fn lens(&mut self, lens: &Lens, place: &Mapping) {
        for value in lens.numbers(place) {
            self.number(value);
        }
        self.area(&place.clip);
        self.number(place.opacity);
    }
}

impl Shape {
    fn digest(&self, digest: &mut Digest) {
        let kind = match self {
            Self::Fill(..) => 0,
            Self::Stroke(..) => 1,
            Self::Line(..) => 2,
            Self::Text(..) => 3,
            Self::Icon(..) => 4,
            Self::Picture(..) => 5,
            Self::Shadow(..) => 6,
            Self::Erase(..) => 7,
            Self::Under(..) => 8,
            Self::Apart(..) => 9,
            Self::Glass(..) => 10,
            Self::Still(..) => 11,
            Self::Lean(..) => 12,
        };
        digest.0.write_u8(kind);
        match self {
            Self::Fill(area, radius, color) => {
                digest.rect(area);
                digest.number(*radius);
                digest.color(color);
            }
            Self::Stroke(area, radius, color, width) => {
                digest.rect(area);
                digest.numbers(&[*radius, *width]);
                digest.color(color);
            }
            Self::Line(points, color, width) => {
                for (x, y) in points {
                    digest.numbers(&[*x, *y]);
                }
                digest.number(*width);
                digest.color(color);
            }
            Self::Text(layout, (x, y), color) => {
                digest.object(&layout.inner);
                // It can be wrapped anew.
                let most = unsafe { layout.inner.GetMaxWidth() };
                digest.numbers(&[layout.width, layout.height, most, *x, *y]);
                digest.color(color);
            }
            Self::Icon(geometry, color, width) => {
                digest.object(geometry);
                digest.color(color);
                digest.number(width.unwrap_or(-1.0));
            }
            Self::Picture(bitmap, [area, visible], radius, stands_in) => {
                digest.0.write_u8(u8::from(*stands_in));
                digest.object(bitmap);
                digest.rect(area);
                digest.rect(visible);
                digest.number(*radius);
            }
            Self::Shadow(key, area, strength) => {
                for part in key {
                    digest.0.write_u32(*part);
                }
                digest.rect(area);
                digest.number(*strength);
            }
            Self::Erase(bitmap, (x, y)) => {
                digest.object(bitmap);
                digest.numbers(&[*x, *y]);
            }
            Self::Under(bitmap) => digest.object(bitmap),
            Self::Apart(steps, blur, mask) => {
                for step in steps {
                    digest.0.write_u64(step.key);
                }
                digest.number(*blur);
                if let Some((area, radius)) = mask {
                    digest.rect(area);
                    digest.number(*radius);
                }
            }
            Self::Glass(lens, place) => digest.lens(lens, place),
            Self::Still(name, lens, place) => {
                digest.0.write_u64(*name);
                digest.lens(lens, place);
            }
            Self::Lean(lean) => digest.numbers(&lean.numbers()),
        }
    }
}

impl Step {
    pub fn new(
        shape: Shape,
        transform: Matrix3x2,
        opacity: f32,
        clip: RECT,
        area: RECT,
        needs: Option<RECT>,
    ) -> Self {
        let mut digest = Digest(DefaultHasher::new());
        shape.digest(&mut digest);
        let Matrix3x2 {
            m11,
            m12,
            m21,
            m22,
            m31,
            m32,
        } = transform;
        digest.numbers(&[m11, m12, m21, m22, m31, m32, opacity]);
        digest.area(&clip);
        Self {
            shape,
            transform,
            opacity,
            clip,
            area: overlap(area, clip),
            needs,
            key: digest.0.finish(),
        }
    }
}

/// The smallest area with both in it.
pub fn around(one: RECT, other: RECT) -> RECT {
    RECT {
        left: one.left.min(other.left),
        top: one.top.min(other.top),
        right: one.right.max(other.right),
        bottom: one.bottom.max(other.bottom),
    }
}

/// Adds an area, together with those that it overlaps, so that none of them do.
fn add(areas: &mut Vec<RECT>, mut area: RECT) {
    if is_empty(area) {
        return;
    }
    while let Some(index) = areas
        .iter()
        .position(|other| !is_empty(overlap(*other, area)))
    {
        area = around(area, areas.swap_remove(index));
    }
    areas.push(area);
}

/// All of these areas, without any that overlap.
pub fn joined<'a>(areas: impl Iterator<Item = &'a RECT>) -> Vec<RECT> {
    let mut joined = Vec::new();
    for area in areas {
        add(&mut joined, *area);
    }
    joined
}

/// The parts of a frame that have to be drawn anew if the one before consisted of `old` and this one
/// consists of `new`. They do not overlap, and everything outside of them stays as it is.
pub fn changed(old: &[Step], new: &[Step], whole: RECT) -> Vec<RECT> {
    let mut areas = Vec::new();
    // What is in both in the same order looks the same, except where something else is.
    let mut rest = old;
    for step in new {
        match rest.iter().position(|other| other.key == step.key) {
            Some(gone) => {
                for step in &rest[..gone] {
                    add(&mut areas, overlap(step.area, whole));
                }
                rest = &rest[gone + 1..];
            }
            None => add(&mut areas, overlap(step.area, whole)),
        }
    }
    for step in rest {
        add(&mut areas, overlap(step.area, whole));
    }
    complete(&mut areas, new, whole);
    if areas.len() > MOST_AREAS {
        let all = areas.drain(..).reduce(around);
        areas.extend(all);
        complete(&mut areas, new, whole);
    }
    areas
}

/// Glass is drawn as a whole, above everything that can be seen in it.
fn complete(areas: &mut Vec<RECT>, steps: &[Step], whole: RECT) {
    let glass: Vec<RECT> = steps
        .iter()
        .filter_map(|step| Some(overlap(around(step.area, step.needs?), whole)))
        .collect();
    loop {
        let is_cut = |glass: &&RECT| {
            areas.iter().any(|area| {
                let common = overlap(*area, **glass);
                !is_empty(common) && common != **glass
            })
        };
        let Some(glass) = glass.iter().find(is_cut) else {
            return;
        };
        add(areas, *glass);
    }
}

#[cfg(test)]
mod tests {
    use super::super::canvas::rect;
    use super::*;

    const WHOLE: RECT = area(0, 0, 400, 600);

    const fn area(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    fn fill(place: RECT, shade: u32) -> Step {
        let shape = Shape::Fill(rect(0.0, 0.0, 1.0, 1.0), 0.0, Color::hex(shade));
        // Where it is belongs to the transform for a real one.
        let transform = Matrix3x2 {
            m31: place.left as f32,
            m32: place.top as f32,
            ..Matrix3x2::identity()
        };
        Step::new(shape, transform, 1.0, WHOLE, place, None)
    }

    fn glass(place: RECT, needs: RECT) -> Step {
        Step {
            needs: Some(needs),
            ..fill(place, 7)
        }
    }

    const A: RECT = area(10, 10, 50, 30);
    const B: RECT = area(10, 40, 50, 60);
    const C: RECT = area(200, 300, 260, 340);

    #[test]
    fn a_frame_like_the_one_before_needs_nothing() {
        let frame = || [fill(A, 1), fill(B, 2), fill(C, 3)];
        assert!(changed(&frame(), &frame(), WHOLE).is_empty());
    }

    #[test]
    fn only_what_came_went_or_looks_different_is_drawn() {
        let old = [fill(A, 1), fill(B, 2), fill(C, 3)];
        assert_eq!(changed(&old, &[fill(A, 1), fill(C, 3)], WHOLE), [B]);
        assert_eq!(changed(&old[..2], &old, WHOLE), [C]);
        let new = [fill(A, 1), fill(B, 5), fill(C, 3)];
        assert_eq!(changed(&old, &new, WHOLE), [B]);
        // Both places of something that has moved.
        let new = [fill(A, 1), fill(area(12, 45, 52, 65), 2), fill(C, 3)];
        assert_eq!(changed(&old, &new, WHOLE), [area(10, 40, 52, 65)]);
        // Something else is above now.
        let new = [fill(B, 2), fill(A, 1), fill(C, 3)];
        assert!(!changed(&old, &new, WHOLE).is_empty());
    }

    #[test]
    fn a_clip_or_an_opacity_makes_another_step() {
        let step = |opacity, clip| {
            let shape = Shape::Fill(rect(0.0, 0.0, 1.0, 1.0), 0.0, Color::hex(1));
            Step::new(shape, Matrix3x2::identity(), opacity, clip, A, None)
        };
        let old = [step(1.0, WHOLE)];
        assert_eq!(changed(&old, &[step(0.5, WHOLE)], WHOLE), [A]);
        let half = area(0, 0, 30, 600);
        assert_eq!(changed(&old, &[step(1.0, half)], WHOLE), [A]);
    }

    #[test]
    fn glass_is_drawn_as_a_whole_with_all_that_is_seen_in_it() {
        let needs = area(190, 280, 280, 360);
        let old = [
            fill(A, 1),
            fill(area(195, 285, 199, 290), 2),
            glass(C, needs),
        ];
        // Something beside it that is mirrored in its rim.
        let new = [
            fill(A, 1),
            fill(area(195, 285, 199, 290), 3),
            glass(C, needs),
        ];
        assert_eq!(changed(&old, &new, WHOLE), [needs]);
        // Something that has nothing to do with it.
        let new = [
            fill(A, 9),
            fill(area(195, 285, 199, 290), 2),
            glass(C, needs),
        ];
        assert_eq!(changed(&old, &new, WHOLE), [A]);
        // Glass above other glass.
        let above = glass(area(270, 350, 300, 380), area(265, 345, 305, 385));
        let new = [
            fill(A, 1),
            fill(area(195, 285, 199, 290), 3),
            glass(C, needs),
            above,
        ];
        assert_eq!(changed(&old, &new, WHOLE), [area(190, 280, 305, 385)]);
    }

    #[test]
    fn areas_never_overlap() {
        let places = |count: i32, shade: u32| -> Vec<Step> {
            (0..count)
                .map(|at| {
                    let (x, y) = (at * 97 % 340, at * 61 % 560);
                    fill(area(x, y, x + 20 + at, y + 20), shade)
                })
                .collect()
        };
        for count in 1..20 {
            let areas = changed(&places(count, 1), &places(count, 2), WHOLE);
            assert!(!areas.is_empty() && areas.len() <= MOST_AREAS);
            for (index, one) in areas.iter().enumerate() {
                let mut others = areas[index + 1..].iter();
                assert!(others.all(|other| is_empty(overlap(*one, *other))));
            }
        }
    }
}
