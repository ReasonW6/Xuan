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

struct Value {
    current: f32,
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
            frame: 0,
        });
        if value.frame == self.frame {
            return value.current;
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
        }
        value.current
    }

    /// Like [`approach`](Self::approach), for values that appear without moving.
    pub fn follow(&mut self, name: impl Hash, target: f32, speed: f32) -> f32 {
        self.approach(name, target, target, speed)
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
    fn disabled_animations_jump_to_the_target() {
        let mut motion = Motion::new();
        motion.enabled = false;
        motion.begin();
        assert_eq!(motion.approach("x", 0.0, 1.0, SMOOTH), 1.0);
        assert!(!motion.is_moving());
    }
}
