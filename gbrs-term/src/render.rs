//! Turns emulator frames into terminal output, as half-block text or kitty graphics.

use crate::halfblock::{self, HalfBlock};
use crate::kitty::{self, Kitty};
use crate::screen::{self, Size};
use crate::terminal::{BEGIN_FRAME, END_FRAME};

/// One emulator frame: 144 rows of 160 pixels.
pub type Frame = [[gbrs::Color; 160]; 144];

pub type Rgb = (u8, u8, u8);

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum Palette {
    /// The original Game Boy's green screen
    Green,
    /// Plain shades of gray
    Gray,
}

impl Palette {
    /// RGB for each shade, lightest (`Color::White`) to darkest (`Color::Black`).
    pub fn colors(self) -> [Rgb; 4] {
        match self {
            // Same colours as the SDL frontend.
            Palette::Green => [(224, 248, 208), (136, 192, 112), (52, 104, 86), (8, 24, 32)],
            Palette::Gray => [(255, 255, 255), (170, 170, 170), (85, 85, 85), (0, 0, 0)],
        }
    }
}

/// Which renderer to use (`--renderer`).
#[derive(Clone, Copy, Debug, PartialEq, clap::ValueEnum)]
pub enum Choice {
    /// Kitty graphics if the terminal supports them, else text
    Auto,
    /// Kitty graphics
    Kitty,
    /// Half-block text
    Text,
}

enum Renderer {
    HalfBlock(HalfBlock),
    Kitty(Kitty),
}

/// The game's screen in the terminal: what it should show, and what it shows already.
pub struct Screen {
    renderer: Renderer,
    size: Size,
    /// The frame the terminal is up to date with (if the game doesn't fit, it shows a message
    /// instead), or `None` if the terminal must be cleared and redrawn.
    shown: Option<Box<Frame>>,
}

impl Screen {
    pub fn new(use_graphics: bool, palette: Palette, size: Size) -> Self {
        let colors = palette.colors();
        Screen {
            renderer: if use_graphics {
                Renderer::Kitty(Kitty::new(colors))
            } else {
                Renderer::HalfBlock(HalfBlock::new(colors, halfblock::truecolor_supported()))
            },
            size,
            shown: None,
        }
    }

    /// Any change of size means a full clear and redraw.
    pub fn resize(&mut self, size: Size) {
        if self.size != size {
            self.size = size;
            self.shown = None;
        }
    }

    /// Whether the whole game screen fits in the terminal.
    pub fn fits(&self) -> bool {
        match self.renderer {
            Renderer::HalfBlock(_) => halfblock::origin(self.size).is_some(),
            Renderer::Kitty(_) => kitty::placement(self.size).is_some(),
        }
    }

    /// Appends everything that brings the terminal up to date with `frame`, as one synchronized
    /// update, or a message if the game doesn't fit. Appends nothing if `frame` is already shown.
    /// Everything appended must reach the terminal.
    pub fn draw(&mut self, frame: &Frame, out: &mut Vec<u8>) {
        if self.shown.as_deref() == Some(frame) {
            return;
        }
        out.extend_from_slice(BEGIN_FRAME);
        if self.shown.is_none() {
            if let Renderer::Kitty(_) = self.renderer {
                out.extend_from_slice(kitty::DELETE);
            }
            // Reset colours first, so the clear uses the default background.
            out.extend_from_slice(b"\x1b[0m\x1b[2J");
        }
        let size = self.size;
        match &mut self.renderer {
            Renderer::HalfBlock(r) => match halfblock::origin(size) {
                Some(origin) => r.draw(self.shown.as_deref(), frame, origin, out),
                None => {
                    let (cols, rows) = (halfblock::COLS, halfblock::ROWS);
                    let need =
                        format!("Needs {cols}x{rows}, currently {}x{}", size.cols, size.rows);
                    let hint = "Enlarge the window or make the font smaller";
                    screen::too_small_message(size, [&need, hint], out);
                }
            },
            Renderer::Kitty(r) => match kitty::placement(size) {
                Some(place) => r.draw(self.shown.as_deref(), frame, place, out),
                None if size.width == 0 || size.height == 0 => {
                    let need = "This terminal doesn't report its size in pixels";
                    let hint = "Run gbrs-term with --renderer text";
                    screen::too_small_message(size, [need, hint], out);
                }
                None => {
                    let (w, h) = (size.width, size.height);
                    let need = format!("Needs 160x144 pixels, currently {w}x{h}");
                    screen::too_small_message(size, [&need, "Enlarge the window"], out);
                }
            },
        }
        out.extend_from_slice(END_FRAME);
        self.shown = Some(Box::new(*frame));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both renderers: only new frames are drawn, and a resize clears and redraws.
    #[test]
    fn draws_only_what_changed() {
        let size = |cols, rows| Size {
            cols,
            rows,
            width: cols * 10,
            height: rows * 20,
        };
        for use_graphics in [false, true] {
            let mut screen = Screen::new(use_graphics, Palette::Green, size(200, 80));
            let draw = |screen: &mut Screen, frame: &Frame| {
                let mut out = Vec::new();
                screen.draw(frame, &mut out);
                String::from_utf8(out).unwrap()
            };
            let mut frame = [[gbrs::Color::White; 160]; 144];
            let first = draw(&mut screen, &frame);
            assert!(first.starts_with("\x1b[?2026h") && first.contains("\x1b[0m\x1b[2J"));
            assert!(first.ends_with("\x1b[?2026l"));
            assert_eq!(draw(&mut screen, &frame), "");
            screen.resize(size(200, 80));
            assert_eq!(draw(&mut screen, &frame), "");

            frame[0][0] = gbrs::Color::Black;
            let changed = draw(&mut screen, &frame);
            assert!(!changed.is_empty() && !changed.contains("\x1b[2J"));

            screen.resize(size(4, 4));
            assert!(!screen.fits());
            assert!(draw(&mut screen, &frame).contains("\x1b[2J"));
            assert_eq!(draw(&mut screen, &frame), "");

            // The same bytes as the first draw on a new screen: no state is left over.
            screen.resize(size(200, 80));
            assert!(screen.fits());
            let mut fresh = Screen::new(use_graphics, Palette::Green, size(200, 80));
            let redrawn = draw(&mut screen, &frame);
            assert_eq!(redrawn, draw(&mut fresh, &frame));
            assert_eq!(redrawn.contains("\x1b_Ga=d,"), use_graphics);
        }
    }
}
