//! The icons of Xuan on a grid of 24 units, written like paths in SVG files.

use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::core::Result;
use windows_numerics::Vector2;

pub const GRID: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Search,
    Settings,
    Down,
    Back,
    Close,
    Preview,
    More,
    Star,
    Check,
    Image,
    File,
}

impl Icon {
    pub fn path(self) -> &'static str {
        match self {
            Self::Search => {
                "M10.4 4.2a6.2 6.2 0 1 0 0 12.4a6.2 6.2 0 1 0 0 -12.4 Z M14.9 14.9 L20.2 20.2"
            }
            // A wheel with eight teeth around a hole.
            Self::Settings => {
                "M10.16 5.35 L10.43 2.83 L13.57 2.83 L13.84 5.35 L15.4 6 L17.37 4.41 L19.59 6.63 \
                 L18 8.6 L18.65 10.16 L21.17 10.43 L21.17 13.57 L18.65 13.84 L18 15.4 L19.59 17.37 \
                 L17.37 19.59 L15.4 18 L13.84 18.65 L13.57 21.17 L10.43 21.17 L10.16 18.65 L8.6 18 \
                 L6.63 19.59 L4.41 17.37 L6 15.4 L5.35 13.84 L2.83 13.57 L2.83 10.43 L5.35 10.16 \
                 L6 8.6 L4.41 6.63 L6.63 4.41 L8.6 6 Z \
                 M12 8.7 a3.3 3.3 0 1 0 0 6.6 a3.3 3.3 0 1 0 0 -6.6 Z"
            }
            Self::Down => "M6.5 9.5 L12 15 L17.5 9.5",
            Self::Back => "M14.8 4.8 L7.6 12 L14.8 19.2",
            Self::Close => "M6 6 L18 18 M18 6 L6 18",
            // An eye with a ring around the pupil.
            Self::Preview => {
                "M1.8 12 C4.4 7.4 7.8 5.1 12 5.1 C16.2 5.1 19.6 7.4 22.2 12 C19.6 16.6 16.2 18.9 12 18.9 \
                 C7.8 18.9 4.4 16.6 1.8 12 Z \
                 M12 7.7 a4.3 4.3 0 1 0 0 8.6 a4.3 4.3 0 1 0 0 -8.6 Z \
                 M12 9.7 a2.3 2.3 0 1 0 0 4.6 a2.3 2.3 0 1 0 0 -4.6 Z"
            }
            Self::More => {
                "M5 10.1 a1.9 1.9 0 1 0 0 3.8 a1.9 1.9 0 1 0 0 -3.8 Z \
                 M12 10.1 a1.9 1.9 0 1 0 0 3.8 a1.9 1.9 0 1 0 0 -3.8 Z \
                 M19 10.1 a1.9 1.9 0 1 0 0 3.8 a1.9 1.9 0 1 0 0 -3.8 Z"
            }
            Self::Star => {
                "M12 3.4 L14.6 8.95 L20.7 9.7 L16.2 13.9 L17.35 19.95 L12 16.95 L6.65 19.95 \
                 L7.8 13.9 L3.3 9.7 L9.4 8.95 Z"
            }
            Self::Check => "M4.8 12.4 L9.8 17.4 L19.4 7",
            // Hills and a sun cut out of a picture.
            Self::Image => {
                "M3 4.5 H21 V19.5 H3 Z M5 17.5 H19 L14.2 10.6 L10.8 15 L8.6 12.6 Z \
                 M8 7 a1.6 1.6 0 1 0 0 3.2 a1.6 1.6 0 1 0 0 -3.2 Z"
            }
            // A page whose corner is folded over.
            Self::File => "M5 2.5 H12.8 V9.2 H19 V21.5 H5 Z M14.4 2.7 L18.8 7.6 H14.4 Z",
        }
    }

    /// Whether it is a filled shape instead of a line.
    pub fn is_solid(self) -> bool {
        matches!(
            self,
            Self::Settings | Self::Preview | Self::More | Self::Image | Self::File
        )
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
