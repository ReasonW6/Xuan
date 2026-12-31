//! Animated values. Each one glides towards its target and is looked up by name.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Instant;

use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::BOOL;

/// How quickly a value approaches its target; the larger, the faster.
pub const FAST: f32 = 26.0;
pub const SMOOTH: f32 = 17.0;
pub const GENTLE: f32 = 12.0;

/// Opacities change in steps that make half a shade of difference at most. The end of an animation takes
/// long and changes little, so that several frames in a row are the same and nothing is drawn. What moves
/// far is given in pixels.
const STEPS: f32 = 256.0;

/// A value on a damped spring: it starts and stops softly, and can swing past its target.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    /// How fast it is.
    omega: f32,
    /// How soon it comes to rest. From 1 on it does not swing.
    zeta: f32,
}

impl Spring {
    pub const fn new(omega: f32, zeta: f32) -> Self {
        Self { omega, zeta }
    }

    /// One that swings once within `period` seconds. `bounce` is 0 to 1.
    pub const fn lasting(period: f32, bounce: f32) -> Self {
        Self::new(std::f32::consts::TAU / period, 1.0 - bounce)
    }
}

/// Where something on a [`Spring`] is and how fast it moves.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Swing {
    pub value: f32,
    pub speed: f32,
}

impl Swing {
    pub const fn at(value: f32) -> Self {
        Self { value, speed: 0.0 }
    }

    /// Goes on by `time` seconds and tells whether it still moves. Exact for any time, so nothing
    /// depends on the number of frames.
    pub fn step(&mut self, target: f32, spring: Spring, time: f32) -> bool {
        let Spring { omega, zeta } = spring;
        let away = self.value - target;
        if zeta > 0.9995 {
            let rate = self.speed + omega * away;
            let rest = (-omega * time).exp();
            self.value = target + (away + rate * time) * rest;
            self.speed = (self.speed - omega * rate * time) * rest;
        } else {
            let swings = omega * (1.0 - zeta * zeta).sqrt();
            let rate = (self.speed + zeta * omega * away) / swings;
            let rest = (-zeta * omega * time).exp();
            let (sin, cos) = (swings * time).sin_cos();
            let left = (away * cos + rate * sin) * rest;
            self.value = target + left;
            self.speed = rest * swings * (rate * cos - away * sin) - zeta * omega * left;
        }
        // A tenth of a pixel at most, however far away a place in pixels is.
        let size = target.abs().clamp(1.0, 200.0);
        let moves = (self.value - target).abs() > 5e-4 * size || self.speed.abs() > 5e-3 * size;
        if !moves {
            *self = Self::at(target);
        }
        moves
    }
}

struct Value {
    current: f32,
    /// Only of values on springs.
    speed: f32,
    frame: u64,
}

pub struct Motion {
    values: HashMap<u64, Value>,
    enabled: bool,
    last: Instant,
    step: f32,
    frame: u64,
    moving: bool,
    /// Everything takes its place at once, for frames in which the panel changes its size.
    pub rigid: bool,
}

impl Motion {
    pub fn new() -> Self {
        let mut enabled = BOOL(1);
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some((&raw mut enabled).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
        Self {
            values: HashMap::new(),
            enabled: enabled.as_bool(),
            last: Instant::now(),
            step: 0.0,
            frame: 0,
            moving: false,
            rigid: false,
        }
    }

    /// Animations even if they are turned off in Windows.
    #[cfg(test)]
    pub fn always() -> Self {
        Self {
            enabled: true,
            ..Self::new()
        }
    }

    /// No animations, for tests of where things are.
    #[cfg(test)]
    pub fn never() -> Self {
        Self {
            enabled: false,
            ..Self::new()
        }
    }

    /// Advances time by one frame.
    pub fn begin(&mut self) {
        let now = Instant::now();
        // After a pause the first step is that of a normal frame, so nothing jumps.
        let elapsed = now.duration_since(self.last).as_secs_f32();
        self.step = if self.moving {
            elapsed.min(0.05)
        } else {
            1.0 / 120.0
        };
        self.last = now;
        self.moving = false;
        self.frame += 1;
        // Values of things that are gone start fresh when those return.
        let frame = self.frame;
        self.values.retain(|_, value| value.frame + 2 >= frame);
    }

    /// Whether another frame is needed.
    pub fn is_moving(&self) -> bool {
        self.moving
    }

    /// The current value of `name` on its way to `target`. New values start at `start`.
    pub fn approach(&mut self, name: impl Hash, start: f32, target: f32, speed: f32) -> f32 {
        let mut hasher = DefaultHasher::new();
        name.hash(&mut hasher);
        let value = self.values.entry(hasher.finish()).or_insert(Value {
            current: if self.enabled { start } else { target },
            speed: 0.0,
            frame: 0,
        });
        let shown = |current: f32| {
            if current.abs() > 2.0 {
                current
            } else {
                (current * STEPS).round() / STEPS
            }
        };
        if value.frame == self.frame {
            return shown(value.current);
        }
        value.frame = self.frame;
        let remaining = target - value.current;
        // A thousandth is invisible for opacities; positions are given in pixels and end earlier.
        let close = if target.abs() > 2.0 || value.current.abs() > 2.0 {
            0.1
        } else {
            0.002
        };
        if !self.enabled || self.rigid || remaining.abs() <= close {
            value.current = target;
        } else {
            value.current += remaining * (1.0 - (-speed * self.step).exp());
            self.moving = true;
            return shown(value.current);
        }
        value.current
    }

    /// Moves a value without a transition, together with its target.
    pub fn shift(&mut self, name: impl Hash, distance: f32) {
        let mut hasher = DefaultHasher::new();
        name.hash(&mut hasher);
        if let Some(value) = self.values.get_mut(&hasher.finish()) {
            value.current += distance;
        }
    }

    /// Like [`approach`](Self::approach), for values that appear without moving.
    pub fn follow(&mut self, name: impl Hash, target: f32, speed: f32) -> f32 {
        self.approach(name, target, target, speed)
    }

    /// Like [`approach`](Self::approach), on a spring.
    pub fn swing(&mut self, name: impl Hash, start: f32, target: f32, spring: Spring) -> f32 {
        self.swing_with_speed(name, start, target, spring).value
    }

    pub fn swing_with_speed(
        &mut self,
        name: impl Hash,
        start: f32,
        target: f32,
        spring: Spring,
    ) -> Swing {
        let mut hasher = DefaultHasher::new();
        name.hash(&mut hasher);
        let value = self.values.entry(hasher.finish()).or_insert(Value {
            current: if self.enabled { start } else { target },
            speed: 0.0,
            frame: 0,
        });
        let mut swing = Swing {
            value: value.current,
            speed: value.speed,
        };
        if value.frame == self.frame {
            return swing;
        }
        value.frame = self.frame;
        if !self.enabled || self.rigid {
            swing = Swing::at(target);
        } else if swing.step(target, spring, self.step) {
            self.moving = true;
        }
        (value.current, value.speed) = (swing.value, swing.speed);
        swing
    }

    /// Seconds since the last frame, for things that keep their own [`Swing`]s. Endless if nothing
    /// is animated, so that they are at their targets at once.
    pub fn time(&self) -> f32 {
        if self.enabled { self.step } else { 1e3 }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Asks for another frame.
    pub fn go_on(&mut self, moves: bool) {
        self.moving |= moves && self.enabled;
    }

    /// 0 to 1 depending on `on`.
    pub fn toggle(&mut self, name: impl Hash, on: bool, speed: f32) -> f32 {
        self.follow(name, f32::from(u8::from(on)), speed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_reach_their_target_and_then_rest() {
        let mut motion = Motion::new();
        motion.enabled = true;
        let mut previous = 0.0;
        for _ in 0..2000 {
            motion.begin();
            let value = motion.approach("x", 0.0, 1.0, SMOOTH);
            assert!(value >= previous && value <= 1.0);
            previous = value;
            if !motion.is_moving() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(previous, 1.0);
        assert!(!motion.is_moving());
    }

    #[test]
    fn only_opacities_change_in_steps() {
        let mut motion = Motion::new();
        motion.enabled = true;
        for _ in 0..20 {
            motion.begin();
            let opacity = motion.approach("opacity", 0.0, 1.0, SMOOTH);
            assert_eq!((opacity * STEPS).fract(), 0.0);
            // Both times that it is asked for in a frame.
            assert_eq!(motion.approach("opacity", 0.0, 1.0, SMOOTH), opacity);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        // Places are as exact as ever.
        let mut motion = Motion::new();
        motion.enabled = true;
        motion.begin();
        let place = motion.approach("place", 100.0, 101.0, SMOOTH);
        assert_ne!((place * STEPS).fract(), 0.0);
    }

    #[test]
    fn springs_swing_past_their_target_only_if_they_bounce() {
        let highest = |spring, step: f32| {
            let (mut swing, mut highest, mut time) = (Swing::default(), 0.0f32, 0.0);
            while swing.step(1.0, spring, step) {
                highest = highest.max(swing.value);
                time += step;
                assert!(time < 3.0);
            }
            assert_eq!(swing, Swing::at(1.0));
            highest
        };
        assert!(highest(Spring::lasting(0.4, 0.0), 0.01) <= 1.0);
        let bouncing = highest(Spring::new(16.0, 0.6), 0.001);
        assert!((1.05..1.15).contains(&bouncing), "{bouncing}");
        // Slow computers see the same motion.
        let (mut slow, mut fast) = (Swing::default(), Swing::default());
        let spring = Spring::new(16.0, 0.6);
        slow.step(1.0, spring, 0.1);
        (0..100).for_each(|_| {
            fast.step(1.0, spring, 0.001);
        });
        assert!((slow.value - fast.value).abs() < 1e-3);
    }

    #[test]
    fn springs_come_to_rest_without_a_jump_however_far_away_they_are() {
        for target in [1.0, 300.0, 5e3, 35e3] {
            let mut swing = Swing::at(target - 60.0);
            let (mut before, mut time) = (swing.value, 0.0);
            while swing.step(target, Spring::new(16.0, 0.6), 1.0 / 60.0) {
                before = swing.value;
                time += 1.0 / 60.0;
                assert!(time < 3.0, "{target}");
            }
            assert!((swing.value - before).abs() < 0.2, "{target}: {before}");
        }
    }

    #[test]
    fn disabled_animations_jump_to_the_target() {
        let mut motion = Motion::new();
        motion.enabled = false;
        motion.begin();
        assert_eq!(motion.approach("x", 0.0, 1.0, SMOOTH), 1.0);
        assert!(!motion.is_moving());
    }
}
