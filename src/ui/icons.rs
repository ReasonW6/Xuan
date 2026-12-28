//! The icons of Xuan on a grid of 24 units, written like paths in SVG files.

use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::IDWriteFontFace;
use windows::core::Result;
use windows_numerics::{Matrix3x2, Vector2};

pub const GRID: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Search,
    Settings,
    Down,
    Up,
    Back,
    Next,
    Close,
    Preview,
    More,
    Star,
    Pin,
    Check,
    Image,
    File,
    Link,
    Delete,
    /// A pencil.
    Change,
    Undo,
    Redo,
    Paste,
    Copy,
    PlainText,
    /// Opens something outside of the panel.
    Open,
    Folder,
    /// A label with a hole for its string.
    Tag,
    Add,
    Pause,
    Crop,
    Turn,
    Pen,
    Arrow,
    Frame,
    Mosaic,
}

impl Icon {
    pub fn path(self) -> &'static str {
        match self {
            Self::Search => {
                "M10.8 4.2 a6.6 6.6 0 1 0 0 13.2 a6.6 6.6 0 1 0 0 -13.2 Z M15.6 15.6 L20.2 20.2"
            }
            // A wheel with eight teeth around a hole.
            Self::Settings => {
                "M10.55 5 L10.9 2.71 A9.35 9.35 0 0 1 13.1 2.71 L13.45 5 A7.15 7.15 0 0 1 15.93 6.02 L17.79 4.66 A9.35 9.35 0 0 1 19.34 6.21 L17.98 8.07 A7.15 7.15 0 0 1 19 10.55 L21.29 10.9 A9.35 9.35 0 0 1 21.29 13.1 L19 13.45 A7.15 7.15 0 0 1 17.98 15.93 L19.34 17.79 A9.35 9.35 0 0 1 17.79 19.34 L15.93 17.98 A7.15 7.15 0 0 1 13.45 19 L13.1 21.29 A9.35 9.35 0 0 1 10.9 21.29 L10.55 19 A7.15 7.15 0 0 1 8.07 17.98 L6.21 19.34 A9.35 9.35 0 0 1 4.66 17.79 L6.02 15.93 A7.15 7.15 0 0 1 5 13.45 L2.71 13.1 A9.35 9.35 0 0 1 2.71 10.9 L5 10.55 A7.15 7.15 0 0 1 6.02 8.07 L4.66 6.21 A9.35 9.35 0 0 1 6.21 4.66 L8.07 6.02 A7.15 7.15 0 0 1 10.55 5 Z M12 9.1 a2.9 2.9 0 1 0 0 5.8 a2.9 2.9 0 1 0 0 -5.8 Z"
            }
            Self::Tag => {
                "M4.2 6.2 A2 2 0 0 1 6.2 4.2 H11.4 A2 2 0 0 1 12.8 4.8 L19.6 11.6 A2 2 0 0 1 19.6 14.4 L14.4 19.6 A2 2 0 0 1 11.6 19.6 L4.8 12.8 A2 2 0 0 1 4.2 11.4 Z M8.6 7.3 a1.3 1.3 0 1 0 0 2.6 a1.3 1.3 0 1 0 0 -2.6 Z"
            }
            Self::Down => "M7 9.8 L12 14.8 L17 9.8",
            Self::Up => "M7 14.2 L12 9.2 L17 14.2",
            Self::Back => "M14.6 5.6 L8.2 12 L14.6 18.4",
            Self::Next => "M9.4 5.6 L15.8 12 L9.4 18.4",
            Self::Close => "M6.6 6.6 L17.4 17.4 M17.4 6.6 L6.6 17.4",
            Self::Preview => {
                "M2.6 12 C4.9 7.7 8.1 5.6 12 5.6 C15.9 5.6 19.1 7.7 21.4 12 C19.1 16.3 15.9 18.4 12 18.4 C8.1 18.4 4.9 16.3 2.6 12 Z M12 9.1 a2.9 2.9 0 1 0 0 5.8 a2.9 2.9 0 1 0 0 -5.8 Z"
            }
            Self::More => {
                "M5 9.8 a2.2 2.2 0 1 0 0 4.4 a2.2 2.2 0 1 0 0 -4.4 Z M12 9.8 a2.2 2.2 0 1 0 0 4.4 a2.2 2.2 0 1 0 0 -4.4 Z M19 9.8 a2.2 2.2 0 1 0 0 4.4 a2.2 2.2 0 1 0 0 -4.4 Z"
            }
            Self::Star => {
                "M12.00 3.60 L14.56 9.08 L20.56 9.82 L16.14 13.94 L17.29 19.88 L12.00 16.95 L6.71 19.88 L7.86 13.94 L3.44 9.82 L9.44 9.08 Z"
            }
            Self::Pin => {
                "M9.4 3.8 H14.6 V9.6 L17.8 13.2 V15.2 H6.2 V13.2 L9.4 9.6 Z M7.6 3.8 H16.4 M12 15.2 V20.6"
            }
            Self::Check => "M5.2 12.6 L10 17.4 L18.8 7.4",
            // Hills and a sun in a frame.
            Self::Image => {
                "M6 4.4 H18 A2.6 2.6 0 0 1 20.6 7 V17 A2.6 2.6 0 0 1 18 19.6 H6 A2.6 2.6 0 0 1 3.4 17 V7 A2.6 2.6 0 0 1 6 4.4 Z M3.8 16.6 L8.6 12 L12.6 15.8 L15.2 13.4 L20.2 17.8 M15.4 7.6 a1.3 1.3 0 1 0 0 2.6 a1.3 1.3 0 1 0 0 -2.6 Z"
            }
            // A page whose corner is folded over.
            Self::File => {
                "M13.4 3.2 H7.8 A2.4 2.4 0 0 0 5.4 5.6 V18.4 A2.4 2.4 0 0 0 7.8 20.8 H16.2 A2.4 2.4 0 0 0 18.6 18.4 V8.4 Z M13.4 3.2 V8.4 H18.6"
            }
            Self::Link => {
                "M10 14 A3.9 3.9 0 0 0 15.5 14 L18.7 10.8 A3.9 3.9 0 0 0 13.2 5.3 L12.2 6.3 M14 10 A3.9 3.9 0 0 0 8.5 10 L5.3 13.2 A3.9 3.9 0 0 0 10.8 18.7 L11.8 17.7"
            }
            Self::Delete => {
                "M4.4 6.6 H19.6 M9 6.6 V5.2 A1.7 1.7 0 0 1 10.7 3.5 H13.3 A1.7 1.7 0 0 1 15 5.2 V6.6 M6.2 6.6 L7 18.5 A2.1 2.1 0 0 0 9.1 20.5 H14.9 A2.1 2.1 0 0 0 17 18.5 L17.8 6.6"
            }
            Self::Change => {
                "M4.2 19.8 L5.2 15.6 L15.6 5.2 A2.3 2.3 0 0 1 18.8 8.4 L8.4 18.8 Z M13.6 7.2 L16.8 10.4"
            }
            Self::Undo => "M8.2 5 L4.2 9 L8.2 13 M4.2 9 H14.6 A5.1 5.1 0 0 1 14.6 19.2 H8.6",
            Self::Redo => "M15.8 5 L19.8 9 L15.8 13 M19.8 9 H9.4 A5.1 5.1 0 0 0 9.4 19.2 H15.4",
            Self::Paste => {
                "M8.6 4.8 H7.6 A2.2 2.2 0 0 0 5.4 7 V18.4 A2.2 2.2 0 0 0 7.6 20.6 H16.4 A2.2 2.2 0 0 0 18.6 18.4 V7 A2.2 2.2 0 0 0 16.4 4.8 H15.4 M9.9 3 H14.1 A1.3 1.3 0 0 1 15.4 4.3 V5.5 A1.3 1.3 0 0 1 14.1 6.8 H9.9 A1.3 1.3 0 0 1 8.6 5.5 V4.3 A1.3 1.3 0 0 1 9.9 3 Z"
            }
            Self::Copy => {
                "M10.4 8.2 H17.6 A2.2 2.2 0 0 1 19.8 10.4 V17.6 A2.2 2.2 0 0 1 17.6 19.8 H10.4 A2.2 2.2 0 0 1 8.2 17.6 V10.4 A2.2 2.2 0 0 1 10.4 8.2 Z M4.9 15.4 A2.2 2.2 0 0 1 4.2 13.8 V6.4 A2.2 2.2 0 0 1 6.4 4.2 H13.8 A2.2 2.2 0 0 1 15.4 4.9"
            }
            Self::PlainText => "M5.4 7.8 V5.2 H18.6 V7.8 M12 5.2 V18.8 M9.4 18.8 H14.6",
            Self::Open => {
                "M10.4 5.4 H7 A2.4 2.4 0 0 0 4.6 7.8 V17 A2.4 2.4 0 0 0 7 19.4 H16.2 A2.4 2.4 0 0 0 18.6 17 V13.6 M14 4.6 H19.4 V10 M19.2 4.8 L11.4 12.6"
            }
            Self::Folder => {
                "M3.4 7.2 A2.2 2.2 0 0 1 5.6 5 H9 L11.4 7.6 H18.4 A2.2 2.2 0 0 1 20.6 9.8 V16.8 A2.2 2.2 0 0 1 18.4 19 H5.6 A2.2 2.2 0 0 1 3.4 16.8 Z"
            }
            Self::Add => "M12 5 V19 M5 12 H19",
            Self::Pause => "M9 6 V18 M15 6 V18",
            Self::Crop => {
                "M7 2.8 V14.8 A2.2 2.2 0 0 0 9.2 17 H21.2 M2.8 7 H14.8 A2.2 2.2 0 0 1 17 9.2 V21.2"
            }
            Self::Turn => {
                "M4 10.6 H14 V20.6 H4 Z M8.6 4.6 H13.6 A5.6 5.6 0 0 1 19.2 10.2 V13.6 M16 10.8 L19.2 14 L22.4 10.8"
            }
            Self::Pen => "M3.6 17.2 C6.2 5.6 10.6 4.6 10.6 11 C10.6 18.6 15.4 19.4 20.4 7.6",
            Self::Arrow => "M5 19 L18.6 5.4 M9.6 5.2 H18.8 V14.4",
            Self::Frame => {
                "M5.8 5.2 H18.2 A2.2 2.2 0 0 1 20.4 7.4 V16.6 A2.2 2.2 0 0 1 18.2 18.8 H5.8 A2.2 2.2 0 0 1 3.6 16.6 V7.4 A2.2 2.2 0 0 1 5.8 5.2 Z"
            }
            Self::Mosaic => {
                "M4 4 H9.333 V9.333 H4 Z M14.667 4 H20 V9.333 H14.667 Z M9.333 9.333 H14.667 V14.667 H9.333 Z M4 14.667 H9.333 V20 H4 Z M14.667 14.667 H20 V20 H14.667 Z"
            }
        }
    }

    /// The same in the font with the icons of Windows, and when it is filled. The two do not differ
    /// for most of them.
    pub fn symbols(self) -> Option<(u32, u32)> {
        let symbol = match self {
            Self::Star => return Some((0xe734, 0xe735)),
            Self::Pin => return Some((0xe718, 0xe841)),
            Self::Search => 0xe721,
            Self::Settings => 0xe713,
            Self::Down => 0xe70d,
            Self::Up => 0xe70e,
            Self::Back => 0xe72b,
            Self::Next => 0xe76c,
            Self::Close => 0xe711,
            Self::Preview => 0xe890,
            Self::More => 0xe712,
            Self::Check => 0xe73e,
            Self::Image => 0xeb9f,
            Self::File => 0xe8a5,
            Self::Link => 0xe71b,
            Self::Delete => 0xe74d,
            Self::Change => 0xe70f,
            Self::Undo => 0xe7a7,
            Self::Redo => 0xe7a6,
            Self::Paste => 0xe77f,
            Self::Copy => 0xe8c8,
            Self::PlainText => 0xe8d2,
            Self::Open => 0xe8a7,
            Self::Folder => 0xe8b7,
            Self::Tag => 0xe8ec,
            Self::Add => 0xe710,
            Self::Pause => 0xe769,
            Self::Crop => 0xe7a8,
            Self::Turn => 0xe7ad,
            Self::Pen => 0xe76d,
            Self::Arrow => 0xe8ad,
            Self::Frame => 0xe739,
            // Windows has nothing like it.
            Self::Mosaic => return None,
        };
        Some((symbol, symbol))
    }

    /// How far it leans to the right while it is off, in degrees.
    pub fn tilt(self) -> f32 {
        if self == Self::Pin { 45.0 } else { 0.0 }
    }

    /// Whether it is a filled shape instead of a line.
    pub fn is_solid(self) -> bool {
        matches!(self, Self::More | Self::Mosaic)
    }
}

/// The size for an icon of Windows in the place of one of these, which leave more space around them.
pub fn symbol_size(size: f32) -> f32 {
    match size {
        ..15.0 => (size * 0.86).round(),
        ..17.5 => 14.0,
        ..22.0 => 16.0,
        _ => (size * 0.86).round(),
    }
}

/// The outline of a character, as large as the grid. `None` if the font does not have it.
pub fn glyph(
    factory: &ID2D1Factory,
    face: &IDWriteFontFace,
    symbol: u32,
) -> Result<Option<ID2D1PathGeometry>> {
    unsafe {
        let mut index = 0u16;
        face.GetGlyphIndices(&symbol, 1, &mut index)?;
        if index == 0 {
            return Ok(None);
        }
        let outline = factory.CreatePathGeometry()?;
        let sink = outline.Open()?;
        face.GetGlyphRunOutline(GRID, &index, None, None, 1, false, false, &sink)?;
        sink.Close()?;
        // Characters stand on a line, and in this font all of them reach from there to the top.
        let down = Matrix3x2 {
            m32: GRID,
            ..Matrix3x2::identity()
        };
        let geometry = factory.CreatePathGeometry()?;
        let sink = geometry.Open()?;
        outline.Simplify(
            D2D1_GEOMETRY_SIMPLIFICATION_OPTION_CUBICS_AND_LINES,
            Some(&down),
            D2D1_DEFAULT_FLATTENING_TOLERANCE,
            &sink,
        )?;
        sink.Close()?;
        Ok(Some(geometry))
    }
}

/// Reads the part of the SVG path syntax that the icons use.
pub fn geometry(factory: &ID2D1Factory, path: &str) -> Result<ID2D1PathGeometry> {
    unsafe {
        let geometry = factory.CreatePathGeometry()?;
        let sink = geometry.Open()?;
        let mut tokens = tokens(path).into_iter().peekable();
        let (mut x, mut y, mut open) = (0.0f32, 0.0f32, false);
        let mut command = 'M';
        while let Some(token) = tokens.peek() {
            if let Token::Command(letter) = token {
                command = *letter;
                tokens.next();
            }
            let mut number = || match tokens.next() {
                Some(Token::Number(number)) => number,
                _ => 0.0,
            };
            let relative = command.is_ascii_lowercase();
            let (from_x, from_y) = if relative { (x, y) } else { (0.0, 0.0) };
            let mut point = || Vector2 {
                x: from_x + number(),
                y: from_y + number(),
            };
            match command.to_ascii_uppercase() {
                'M' => {
                    let start = point();
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    }
                    sink.BeginFigure(start, D2D1_FIGURE_BEGIN_FILLED);
                    open = true;
                    (x, y) = (start.x, start.y);
                }
                'L' => {
                    let end = point();
                    sink.AddLine(end);
                    (x, y) = (end.x, end.y);
                }
                'H' => {
                    x = from_x + number();
                    sink.AddLine(Vector2 { x, y });
                }
                'V' => {
                    y = from_y + number();
                    sink.AddLine(Vector2 { x, y });
                }
                'C' => {
                    let curve = D2D1_BEZIER_SEGMENT {
                        point1: point(),
                        point2: point(),
                        point3: point(),
                    };
                    sink.AddBezier(&curve);
                    (x, y) = (curve.point3.x, curve.point3.y);
                }
                'A' => {
                    let (width, height, rotation) = (number(), number(), number());
                    let (large, clockwise) = (number() != 0.0, number() != 0.0);
                    let end = Vector2 {
                        x: from_x + number(),
                        y: from_y + number(),
                    };
                    sink.AddArc(&D2D1_ARC_SEGMENT {
                        point: end,
                        size: D2D_SIZE_F { width, height },
                        rotationAngle: rotation,
                        sweepDirection: if clockwise {
                            D2D1_SWEEP_DIRECTION_CLOCKWISE
                        } else {
                            D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
                        },
                        arcSize: if large {
                            D2D1_ARC_SIZE_LARGE
                        } else {
                            D2D1_ARC_SIZE_SMALL
                        },
                    });
                    (x, y) = (end.x, end.y);
                }
                // Z; every icon starts a new figure after it.
                _ => {
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    open = false;
                }
            }
        }
        if open {
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
        }
        sink.Close()?;
        Ok(geometry)
    }
}

#[derive(Debug, PartialEq)]
enum Token {
    Command(char),
    Number(f32),
}

fn tokens(path: &str) -> Vec<Token> {
    let mut result = Vec::new();
    for word in path.split_whitespace() {
        let mut rest = word;
        while let Some(first) = rest.chars().next() {
            if first.is_ascii_alphabetic() {
                result.push(Token::Command(first));
                rest = &rest[1..];
            } else {
                let end = rest
                    .find(|letter: char| letter.is_ascii_alphabetic())
                    .unwrap_or(rest.len());
                result.push(Token::Number(rest[..end].parse().unwrap_or(0.0)));
                rest = &rest[end..];
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_split_into_commands_and_numbers() {
        assert_eq!(
            tokens("M1.5 -2a3 4Z"),
            [
                Token::Command('M'),
                Token::Number(1.5),
                Token::Number(-2.0),
                Token::Command('a'),
                Token::Number(3.0),
                Token::Number(4.0),
                Token::Command('Z'),
            ]
        );
    }
}
