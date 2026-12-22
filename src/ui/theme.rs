//! Colors of the panel, light or dark like Windows or as the user chose.
//!
//! Greys with a single soft blue, all of them flat.

use super::canvas::Color;
use crate::settings::{Settings, Theme as Choice};
use crate::win::read_registry_bytes;

const PERSONALIZE: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub text: Color,
    pub secondary: Color,
    pub tertiary: Color,
    /// The blue for text: links, what is chosen, the caret.
    pub accent: Color,
    /// The softer blue of icons.
    pub icon: Color,
    /// Buttons and switches in blue, and what is written on them.
    pub primary: Color,
    pub on_primary: Color,
    /// A pale blue area: the selected entry, tiles.
    pub tinted: Color,
    /// Tips and messages.
    pub ink: Color,
    pub on_ink: Color,
    /// Below the mouse.
    pub hover: Color,
    /// Fields and buttons, at rest and below the mouse.
    pub control: Color,
    pub control_hover: Color,
    /// Groups of settings and the page of the preview.
    pub sheet: Color,
    /// Blocks within an entry, such as code.
    pub well: Color,
    /// The chosen one of several choices, and keys.
    pub raised: Color,
    pub divider: Color,
    /// Faint outline that separates pictures and surfaces from what is behind them.
    pub outline: Color,
    /// Opaque surface of menus and dialogs.
    pub surface: Color,
    /// How dark the shadows are.
    pub shade: f32,
    pub danger: Color,
    pub danger_fill: Color,
    pub star: Color,
    /// Colors of `canvas::Ink`, in its order.
    pub inks: [Color; 5],
    /// Covers the material as strongly as the settings say.
    pub backdrop: Color,
}

impl Theme {
    pub fn new(settings: &Settings) -> Self {
        let dark = match settings.theme {
            Choice::Light => false,
            Choice::Dark => true,
            Choice::System => read_registry_bytes(PERSONALIZE, "AppsUseLightTheme")
                .is_some_and(|value| value.first() == Some(&0)),
        };
        let white = Color::hex(0xffffff);
        if dark {
            let text = Color::hex(0xe9edf2);
            let blue = Color::hex(0x9cc1ee);
            Self {
                dark,
                text,
                secondary: text.alpha(0.76),
                tertiary: text.alpha(0.56),
                accent: blue,
                icon: Color::hex(0x8db4e4),
                primary: blue,
                on_primary: Color::hex(0x14243a),
                tinted: blue.alpha(0.18),
                ink: Color::hex(0x3b434e),
                on_ink: Color::hex(0xf3f6fa),
                hover: white.alpha(0.045),
                control: white.alpha(0.065),
                control_hover: white.alpha(0.11),
                sheet: white.alpha(0.05),
                well: white.alpha(0.055),
                raised: white.alpha(0.13),
                divider: white.alpha(0.07),
                outline: white.alpha(0.09),
                surface: Color::hex(0x2a2e35),
                shade: 0.45,
                danger: Color::hex(0xf0938f),
                danger_fill: Color::hex(0xc4504e),
                star: Color::hex(0xf0c063),
                inks: [0x9cc1ee, 0x9cc1ee, 0xe0b98c, 0xe0b98c, 0x868e99].map(Color::hex),
                backdrop: Color::hex(0x1b1e22).alpha(settings.tint()),
            }
        } else {
            let text = Color::hex(0x20262e);
            let blue = Color::hex(0x3a6cab);
            Self {
                dark,
                text,
                secondary: text.alpha(0.76),
                tertiary: text.alpha(0.62),
                accent: blue,
                icon: Color::hex(0x5b8bc7),
                primary: Color::hex(0x4a7cbd),
                on_primary: white,
                tinted: Color::hex(0x6fa3e0).alpha(0.2),
                ink: Color::hex(0x2f3843),
                on_ink: white,
                hover: text.alpha(0.04),
                control: text.alpha(0.055),
                control_hover: text.alpha(0.09),
                sheet: white.alpha(0.72),
                well: text.alpha(0.045),
                raised: white,
                divider: text.alpha(0.08),
                outline: text.alpha(0.1),
                surface: Color::hex(0xfdfefe),
                shade: 0.16,
                danger: Color::hex(0xc03f3d),
                danger_fill: Color::hex(0xc94c4a),
                star: Color::hex(0xe8a93a),
                inks: [0x3a6cab, 0x3a6cab, 0x96612a, 0x96612a, 0x6d7682].map(Color::hex),
                backdrop: Color::hex(0xf6f8fa).alpha(settings.tint()),
            }
        }
    }
}
