//! Colors of the panel, following the Windows theme and accent color.

use super::canvas::Color;
use crate::settings::{Settings, Theme as Choice};
use crate::win::read_registry_bytes;

const PERSONALIZE: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";
const ACCENT: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent";

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub text: Color,
    pub secondary: Color,
    pub tertiary: Color,
    pub accent: Color,
    /// Text on top of the accent color.
    pub on_accent: Color,
    pub card: Color,
    pub card_hover: Color,
    pub card_edge: Color,
    /// Subtle fill of controls the mouse is over.
    pub hover: Color,
    pub control: Color,
    pub control_edge: Color,
    pub divider: Color,
    /// Opaque surface of menus and dialogs.
    pub surface: Color,
    pub danger: Color,
    pub star: Color,
    /// Covers the backdrop material as strongly as the settings say.
    pub background: Color,
}

impl Theme {
    pub fn new(settings: &Settings) -> Self {
        let dark = match settings.theme {
            Choice::Light => false,
            Choice::Dark => true,
            Choice::System => read_registry_bytes(PERSONALIZE, "AppsUseLightTheme")
                .is_some_and(|value| value.first() == Some(&0)),
        };
        // Eight shades from light to dark, four bytes each: red, green, blue, unused.
        let palette = read_registry_bytes(ACCENT, "AccentPalette").unwrap_or_default();
        let shade = |index: usize, fallback: u32| match palette.get(index * 4..index * 4 + 3) {
            Some(bytes) => Color::hex(u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]])),
            None => Color::hex(fallback),
        };
        let (white, black) = (Color::hex(0xffffff), Color::hex(0x000000));
        if dark {
            Self {
                dark,
                text: white.alpha(0.96),
                secondary: white.alpha(0.76),
                tertiary: white.alpha(0.54),
                accent: shade(1, 0x60cdff),
                on_accent: black.alpha(0.9),
                card: white.alpha(0.055),
                card_hover: white.alpha(0.095),
                card_edge: white.alpha(0.045),
                hover: white.alpha(0.07),
                control: white.alpha(0.075),
                control_edge: white.alpha(0.08),
                divider: white.alpha(0.08),
                surface: Color::hex(0x2b2b2e),
                danger: Color::hex(0xff99a4),
                star: Color::hex(0xffc83d),
                background: Color::hex(0x1f1f22).alpha(settings.tint()),
            }
        } else {
            Self {
                dark,
                text: black.alpha(0.89),
                secondary: black.alpha(0.62),
                tertiary: black.alpha(0.47),
                accent: shade(4, 0x005fb8),
                on_accent: white,
                card: white.alpha(0.62),
                card_hover: white.alpha(0.9),
                card_edge: black.alpha(0.055),
                hover: black.alpha(0.045),
                control: white.alpha(0.7),
                control_edge: black.alpha(0.09),
                divider: black.alpha(0.08),
                surface: Color::hex(0xfbfbfc),
                danger: Color::hex(0xc42b1c),
                star: Color::hex(0xe8a100),
                background: Color::hex(0xf3f3f5).alpha(settings.tint()),
            }
        }
    }
}
