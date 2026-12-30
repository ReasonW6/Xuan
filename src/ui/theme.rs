//! Colors of the panel, light or dark like Windows or as the user chose.
//!
//! Greys with a single soft blue, all of them flat. The blue is only for what is chosen, what the
//! mouse is on, links and the most important button, so that it always means something. Only tags
//! have colors of their own, all of them equally bright and pale, so that none is louder than another.

use super::canvas::{Color, INKS, Ink};
use super::fluent::Accent;
use crate::settings::{Material, Settings, Theme as Choice};
use crate::store::Hue;
use crate::win::read_registry_bytes;

const PERSONALIZE: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";

#[derive(Clone, Copy, PartialEq)]
pub struct Theme {
    pub dark: bool,
    pub text: Color,
    pub secondary: Color,
    pub tertiary: Color,
    /// The blue for text: links, what is chosen, the caret.
    pub accent: Color,
    /// Icons at rest.
    pub icon: Color,
    /// Buttons and switches in blue, and what is written on them.
    pub primary: Color,
    pub on_primary: Color,
    /// A pale blue area: tabs, tiles and what a menu highlights.
    pub tinted: Color,
    /// Behind words that were searched for.
    pub found: Color,
    /// The selected entry and the line around it.
    pub chosen: Color,
    pub ring: Color,
    /// Tips and messages.
    pub ink: Color,
    pub on_ink: Color,
    /// Behind tips. In the dark they have to stand out from the slips.
    pub tip: Color,
    /// Something to click on it.
    pub ink_accent: Color,
    pub ink_rim: Color,
    /// Below the mouse.
    pub hover: Color,
    /// Buttons that are only an icon, and items of menus, below the mouse, and such an icon.
    pub subtle: Color,
    pub lit: Color,
    /// Fields and buttons, at rest and below the mouse.
    pub control: Color,
    pub control_hover: Color,
    /// What lies on the panel: entries, groups of settings, the page of the preview.
    pub sheet: Color,
    /// The same below the mouse.
    pub sheet_hover: Color,
    /// The line around it.
    pub edge: Color,
    /// Blocks within an entry, such as code.
    pub well: Color,
    /// The chosen one of several choices, and keys.
    pub raised: Color,
    /// Where text is typed, on a sheet or a dialog.
    pub field: Color,
    /// A switch that is off.
    pub track: Color,
    pub divider: Color,
    /// Faint outline that separates pictures and surfaces from what is behind them.
    pub outline: Color,
    /// Opaque surface of menus and dialogs, and the line around it.
    pub surface: Color,
    pub rim: Color,
    /// Covers the page below a dialog.
    pub veil: Color,
    /// How dark the shadows are.
    pub shade: f32,
    pub danger: Color,
    pub danger_fill: Color,
    pub star: Color,
    /// Colors of `canvas::Ink`, in its order.
    pub inks: [Color; INKS],
    /// Covers the material as strongly as the settings say.
    pub backdrop: Color,
    /// The panel and its controls are made of glass.
    pub glass: bool,
    /// What tints that glass.
    pub pane: Color,
    /// How round the panel itself is if it draws its own corners, what lies on it, pictures within
    /// that, and controls.
    pub corner: f32,
    pub slip: f32,
    pub inner: f32,
    /// Icons of files and sites in the list, and larger ones that stand alone on a page.
    pub tile: f32,
    pub emblem: f32,
    /// Pictures of choices in the settings.
    pub card: f32,
    pub round: f32,
    /// Everything looks like it does in Windows itself, see [`fluent`](super::fluent).
    pub fluent: bool,
}

/// The colors of a tag.
#[derive(Clone, Copy, Debug)]
pub struct Paint {
    /// Stands for the tag where its name is not on its color.
    pub dot: Color,
    /// Opaque, because the color of the selection would change it.
    pub fill: Color,
    /// The name on that.
    pub ink: Color,
}

impl Theme {
    pub fn tag(&self, hue: Hue) -> Paint {
        // The dot, then the area and the name in the light and in the dark. In OKLCH, each of these
        // has the same brightness and chroma for all of them.
        let [dot, light, light_ink, dark, dark_ink] = match hue {
            Hue::Sage => [0x85bb86, 0xd8edd8, 0x3f6640, 0x3b513b, 0xc9e3c9],
            Hue::Apricot => [0xd89c6e, 0xfae1cf, 0x7a502e, 0x5d4432, 0xf2d4be],
            Hue::Lavender => [0xb29edf, 0xe9e2fc, 0x605180, 0x4d4560, 0xded5f5],
            Hue::Teal => [0x59beb8, 0xcceeeb, 0x156864, 0x2b5250, 0xbae5e1],
            Hue::Rose => [0xe0929b, 0xfddde0, 0x7f484f, 0x604044, 0xf7cfd3],
            Hue::Sky => [0x76b1e3, 0xd3e9fd, 0x345f82, 0x354d61, 0xc3dff7],
            Hue::Sand => [0xc0a962, 0xefe6cc, 0x6a5924, 0x534a2d, 0xe5daba],
            Hue::Mauve => [0xd194c3, 0xf6def0, 0x754a6c, 0x5a4154, 0xefd0e7],
        }
        .map(Color::hex);
        let (fill, ink) = if self.dark {
            (dark, dark_ink)
        } else {
            (light, light_ink)
        };
        Paint { dot, fill, ink }
    }

    pub fn new(settings: &Settings) -> Self {
        let theme = Self::plain(settings);
        match settings.material {
            Material::Glass => theme.into_glass(),
            Material::Fluent => theme.into_fluent(settings.tint(), &Accent::of_windows()),
            _ => theme,
        }
    }

    /// How this material looks in the light or in the dark, whatever is chosen in the settings.
    pub fn of(settings: &Settings, material: Material, dark: bool) -> Self {
        Self::new(&Settings {
            material,
            theme: if dark { Choice::Dark } else { Choice::Light },
            ..settings.clone()
        })
    }

    /// How round buttons that are only an icon are.
    pub fn round_icon(&self, is_small: bool) -> f32 {
        match (self.glass || self.fluent, is_small) {
            (true, _) => self.round,
            (_, true) => 5.0,
            _ => 6.0,
        }
    }

    /// Space between the button that leads back and the title. One of glass has an edge.
    pub fn beside_back(&self) -> f32 {
        if self.glass { 9.0 } else { 1.0 }
    }

    /// The colors of the original of the glass: clear greys and a bright blue.
    fn into_glass(self) -> Self {
        let (white, black) = (Color::hex(0xffffff), Color::hex(0));
        let shape = Self {
            glass: true,
            corner: 26.0,
            // As far inside of the corner of the panel as they are away from it.
            slip: 14.0,
            inner: 9.0,
            card: 9.0,
            // Controls end in half circles.
            round: 100.0,
            ..self
        };
        let mut theme = if self.dark {
            let (text, blue) = (Color::hex(0xf5f5f7), Color::hex(0x0091ff));
            let accent = Color::hex(0x6cb8ff);
            Self {
                text,
                secondary: text.alpha(0.8),
                tertiary: text.alpha(0.66),
                accent,
                icon: Color::hex(0xc4c6cc),
                primary: blue,
                on_primary: white,
                tinted: accent.alpha(0.24),
                subtle: white.alpha(0.13),
                lit: accent,
                found: blue.alpha(0.46),
                chosen: Color::hex(0x2c4a6b),
                ring: accent.alpha(0.5),
                control: white.alpha(0.08),
                control_hover: white.alpha(0.14),
                sheet: white.alpha(0.07),
                sheet_hover: white.alpha(0.12),
                edge: white.alpha(0.06),
                raised: white.alpha(0.16),
                track: Color::hex(0x7a7c85).alpha(0.5),
                surface: Color::hex(0x2a2c31),
                veil: black.alpha(0.3),
                shade: 0.34,
                danger: Color::hex(0xff7a74),
                danger_fill: Color::hex(0xff4245),
                pane: Color::hex(0x141519),
                ..shape
            }
        } else {
            let (text, blue) = (Color::hex(0x1d1d1f), Color::hex(0x0088ff));
            let accent = Color::hex(0x0060c0);
            Self {
                text,
                secondary: text.alpha(0.78),
                tertiary: text.alpha(0.7),
                accent,
                icon: Color::hex(0x55585f),
                primary: blue,
                on_primary: white,
                tinted: blue.alpha(0.12),
                subtle: black.alpha(0.07),
                lit: accent,
                found: blue.alpha(0.3),
                chosen: Color::hex(0xd6e9ff),
                ring: blue.alpha(0.5),
                control: black.alpha(0.05),
                control_hover: black.alpha(0.09),
                sheet: white.alpha(0.46),
                sheet_hover: white.alpha(0.72),
                edge: white.alpha(0.5),
                track: Color::hex(0xa9a9b0).alpha(0.66),
                veil: black.alpha(0.18),
                shade: 0.105,
                danger: Color::hex(0xd01f26),
                danger_fill: Color::hex(0xff383c),
                // Not quite white, so that sheets show on it without a desktop.
                pane: Color::hex(0xf2f3f6),
                ..shape
            }
        };
        theme.color_words();
        theme
    }

    /// Links and what was found within texts have the colors of this material as well.
    pub fn color_words(&mut self) {
        self.inks[Ink::Link as usize] = self.accent;
        self.inks[Ink::Found as usize] = self.text;
    }

    fn plain(settings: &Settings) -> Self {
        let dark = match settings.theme {
            Choice::Light => false,
            Choice::Dark => true,
            Choice::System => read_registry_bytes(PERSONALIZE, "AppsUseLightTheme")
                .is_some_and(|value| value.first() == Some(&0)),
        };
        let white = Color::hex(0xffffff);
        if dark {
            let text = Color::hex(0xe8ebef);
            let blue = Color::hex(0x9cc1ee);
            Self {
                dark,
                text,
                secondary: text.alpha(0.84),
                tertiary: text.alpha(0.7),
                accent: blue,
                icon: Color::hex(0xb6bec8),
                primary: blue,
                on_primary: Color::hex(0x14243a),
                tinted: blue.alpha(0.18),
                found: blue.alpha(0.28),
                chosen: Color::hex(0x35475c),
                ring: blue.alpha(0.66),
                ink: Color::hex(0x3f4650),
                tip: Color::hex(0x56606e),
                on_ink: text,
                ink_accent: blue,
                ink_rim: white.alpha(0.18),
                hover: white.alpha(0.06),
                subtle: blue.alpha(0.18),
                lit: blue,
                control: white.alpha(0.12),
                control_hover: white.alpha(0.18),
                sheet: white.alpha(0.085),
                sheet_hover: white.alpha(0.15),
                edge: white.alpha(0.05),
                well: white.alpha(0.06),
                raised: white.alpha(0.14),
                field: Color::hex(0x101216).alpha(0.22),
                track: white.alpha(0.36),
                divider: white.alpha(0.09),
                outline: white.alpha(0.1),
                surface: Color::hex(0x3b424c),
                rim: white.alpha(0.13),
                veil: Color::hex(0x0b0d10).alpha(0.36),
                shade: 0.5,
                danger: Color::hex(0xf0938f),
                danger_fill: Color::hex(0xbb4745),
                star: Color::hex(0xf0c063),
                inks: [0x9cc1ee, 0x9cc1ee, 0xe0b98c, 0xe0b98c, 0xa1a9b3, 0xe8ebef].map(Color::hex),
                backdrop: Color::hex(0x1b1e22).alpha(settings.tint()),
                glass: false,
                pane: Color::hex(0x1b1e22),
                corner: 0.0,
                slip: 8.0,
                inner: 4.0,
                tile: 7.0,
                emblem: 14.0,
                card: 6.0,
                round: 8.0,
                fluent: false,
            }
        } else {
            let text = Color::hex(0x1d232b);
            let blue = Color::hex(0x2a5da0);
            Self {
                dark,
                text,
                secondary: text.alpha(0.78),
                tertiary: text.alpha(0.72),
                accent: blue,
                icon: Color::hex(0x5f6a77),
                primary: Color::hex(0x3f72b8),
                on_primary: white,
                tinted: Color::hex(0x5b97e0).alpha(0.18),
                found: Color::hex(0x5b97e0).alpha(0.36),
                chosen: Color::hex(0xe6f0fc),
                ring: Color::hex(0x3f72b8).alpha(0.8),
                ink: Color::hex(0x2f3843),
                tip: Color::hex(0x2f3843),
                on_ink: white,
                ink_accent: Color::hex(0xa9cbf3),
                ink_rim: white.alpha(0.0),
                hover: text.alpha(0.05),
                subtle: Color::hex(0x5b97e0).alpha(0.18),
                lit: blue,
                control: text.alpha(0.085),
                control_hover: text.alpha(0.14),
                sheet: white.alpha(0.74),
                sheet_hover: white,
                edge: text.alpha(0.0),
                well: text.alpha(0.045),
                raised: white,
                field: Color::hex(0xffffff).alpha(0.8),
                track: Color::hex(0x2c3a50).alpha(0.5),
                divider: text.alpha(0.08),
                outline: text.alpha(0.1),
                surface: white,
                rim: text.alpha(0.08),
                veil: Color::hex(0x1e2d4a).alpha(0.2),
                shade: 0.18,
                danger: Color::hex(0xc03f3d),
                danger_fill: Color::hex(0xbf4442),
                star: Color::hex(0xc17c08),
                inks: [0x2a5da0, 0x2a5da0, 0x96612a, 0x96612a, 0x69727e, 0x1d232b].map(Color::hex),
                backdrop: Color::hex(0xf6f8fa).alpha(settings.tint()),
                glass: false,
                pane: Color::hex(0xf6f8fa),
                corner: 0.0,
                slip: 8.0,
                inner: 4.0,
                tile: 7.0,
                emblem: 14.0,
                card: 6.0,
                round: 8.0,
                fluent: false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_and_words_within_texts_have_the_colors_of_their_material() {
        let settings = Settings::default();
        for material in [
            Material::Mica,
            Material::MicaAlt,
            Material::Acrylic,
            Material::Glass,
            Material::Fluent,
        ] {
            for dark in [false, true] {
                let theme = Theme::of(&settings, material, dark);
                assert_eq!(theme.dark, dark);
                assert!(
                    theme.inks[Ink::Link as usize] == theme.accent,
                    "{material:?}"
                );
                assert!(
                    theme.inks[Ink::Found as usize] == theme.text,
                    "{material:?}"
                );
                // In the material of Windows it is the color that the user has chosen there.
                let Color { r, b, .. } = theme.tinted;
                assert!(theme.fluent || b > r + 0.2, "{material:?} marks in gray");
            }
        }
    }

    #[test]
    fn names_of_tags_can_be_read_on_all_of_their_colors() {
        let linear = |value: f32| match value {
            ..=0.04045 => value / 12.92,
            _ => ((value + 0.055) / 1.055).powf(2.4),
        };
        let light = |color: Color| {
            0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
        };
        for theme in [Choice::Light, Choice::Dark] {
            let theme = Theme::new(&Settings {
                theme,
                ..Default::default()
            });
            for hue in Hue::ALL {
                let paint = theme.tag(hue);
                let (a, b) = (light(paint.fill) + 0.05, light(paint.ink) + 0.05);
                let contrast = a.max(b) / a.min(b);
                // Enough to read it, but far from black on white.
                assert!((5.0..7.0).contains(&contrast), "{hue:?}: {contrast}");
            }
        }
    }
}
