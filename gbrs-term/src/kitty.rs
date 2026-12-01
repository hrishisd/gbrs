//! Kitty graphics renderer: sends the screen as a picture, in terminals that support the
//! [kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/), such as
//! kitty and Ghostty.
//!
//! Terminals smooth pictures when they scale them, which blurs the pixels. So we scale the
//! frame ourselves (nearest neighbour) to the exact size the picture is shown at, and the
//! terminal draws it 1:1. Each changed frame is sent as a 2-bit PNG that replaces image 1.

use std::io::Write;

use base64::Engine;

use crate::render::{Frame, Rgb};
use crate::screen::Size;

/// Asks whether the terminal supports kitty graphics, by sending a 1x1 picture with `a=q`
/// (query only: nothing is stored or shown). Supporting terminals reply `ESC _Gi=31;OK ESC \`.
pub const QUERY: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";

/// Deletes our picture and frees its memory in the terminal.
pub const DELETE: &[u8] = b"\x1b_Ga=d,d=I,i=1,q=2\x1b\\";

/// The protocol's maximum payload per escape sequence, in base64 bytes.
const CHUNK: usize = 4096;

/// Whether the terminal's reply to `QUERY` says it supports kitty graphics.
pub fn supported(replies: &[u8]) -> bool {
    const REPLY: &[u8] = b"\x1b_Gi=31;";
    replies
        .windows(REPLY.len())
        .position(|w| w == REPLY)
        .is_some_and(|i| replies[i + REPLY.len()..].starts_with(b"OK\x1b\\"))
}

/// Where the picture goes, in the terminal's pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// 0-based cell of the picture's top-left corner...
    pub col: u16,
    pub row: u16,
    /// ...and the offset in pixels within that cell.
    pub x: u32,
    pub y: u32,
    /// Picture size in pixels.
    pub width: u32,
    pub height: u32,
}

/// The largest 10:9 picture that fits the terminal, centred. `None` if it would be smaller than
/// 160x144 pixels, or the terminal didn't report its size in pixels.
pub fn placement(size: Size) -> Option<Placement> {
    let cell_width = size.width as u32 / size.cols.max(1) as u32;
    let cell_height = size.height as u32 / size.rows.max(1) as u32;
    // The area covered by whole cells, which is where pictures can go.
    let (w, h) = (
        cell_width * size.cols as u32,
        cell_height * size.rows as u32,
    );
    let (width, height) = if w * 9 <= h * 10 {
        (w, w * 9 / 10)
    } else {
        (h * 10 / 9, h)
    };
    if width < 160 || height < 144 {
        return None;
    }
    let (x, y) = ((w - width) / 2, (h - height) / 2);
    Some(Placement {
        col: (x / cell_width) as u16,
        row: (y / cell_height) as u16,
        x: x % cell_width,
        y: y % cell_height,
        width,
        height,
    })
}

pub struct Kitty {
    /// The PNG palette: RGB for each shade.
    palette: Vec<u8>,
    /// The frame and placement the terminal shows, or `None` if the next draw must send it.
    drawn: Option<Box<(Frame, Placement)>>,
    /// Scaled pixels, 4 per byte, reused between frames.
    pixels: Vec<u8>,
}

impl Kitty {
    pub fn new(palette: [Rgb; 4]) -> Self {
        Kitty {
            palette: palette.iter().flat_map(|&(r, g, b)| [r, g, b]).collect(),
            drawn: None,
            pixels: Vec::new(),
        }
    }

    /// Forget what the terminal shows, so the next `draw` sends the picture.
    pub fn invalidate(&mut self) {
        self.drawn = None;
    }

    /// Appends the bytes that show `frame` at `place`, unless the terminal already shows it.
    /// The caller must send everything appended to the terminal.
    pub fn draw(&mut self, frame: &Frame, place: Placement, out: &mut Vec<u8>) {
        if self.drawn.as_deref() == Some(&(*frame, place)) {
            return;
        }
        scale(
            frame,
            place.width as usize,
            place.height as usize,
            &mut self.pixels,
        );
        let png = encode_png(&self.pixels, place.width, place.height, &self.palette);
        // Move the cursor to the top-left cell, then show the picture there, offset by X/Y
        // pixels. a=T: transmit and show, f=100: PNG, t=d: data in the escape sequence,
        // i=1,p=1: replace our one picture, q=2: no replies, C=1: don't move the cursor.
        write!(out, "\x1b[{};{}H", place.row + 1, place.col + 1).unwrap();
        let keys = format!("a=T,f=100,t=d,i=1,p=1,q=2,C=1,X={},Y={}", place.x, place.y);
        command(&keys, &png, out);
        self.drawn = Some(Box::new((*frame, place)));
    }
}

/// Scales `frame` to `width` x `height` (nearest neighbour), as 2-bit palette indices packed
/// 4 to a byte, first pixel in the high bits, each row starting on a new byte (PNG's layout).
fn scale(frame: &Frame, width: usize, height: usize, out: &mut Vec<u8>) {
    let stride = width.div_ceil(4);
    out.clear();
    out.resize(stride * height, 0);
    for y in 0..height {
        let source_row = y * 144 / height;
        let (done, rest) = out.split_at_mut(y * stride);
        let row = &mut rest[..stride];
        if y > 0 && (y - 1) * 144 / height == source_row {
            // Same source row as the row above: copy it.
            row.copy_from_slice(&done[(y - 1) * stride..]);
            continue;
        }
        let source = &frame[source_row];
        for x in 0..width {
            row[x / 4] |= (source[x * 160 / width] as u8) << (6 - 2 * (x % 4));
        }
    }
}

/// Encodes packed 2-bit pixels from `scale` as an indexed PNG.
fn encode_png(pixels: &[u8], width: u32, height: u32, palette: &[u8]) -> Vec<u8> {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, width, height);
    encoder.set_color(png::ColorType::Indexed);
    encoder.set_depth(png::BitDepth::Two);
    encoder.set_palette(palette);
    // Fast compression only shortens runs of zero bytes. With the Paeth filter, a row that
    // repeats the row above (most rows, after scaling up) becomes all zeros. That takes 2-8x
    // fewer bytes than the default filter (Sub), most for textured screens like Tetris's, and
    // encodes no slower.
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(png::FilterType::Paeth);
    // Writing to a Vec with the size and format set above can't fail.
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(pixels).unwrap();
    writer.finish().unwrap();
    png
}

/// Appends one graphics command with `keys` and `data` as base64. Long data is split into
/// chunks: the first carries the keys, and each but the last says `m=1` (more to come).
fn command(keys: &str, data: &[u8], out: &mut Vec<u8>) {
    let base64 = base64::engine::general_purpose::STANDARD.encode(data);
    let chunks = base64.as_bytes().chunks(CHUNK);
    let last = chunks.len() - 1;
    for (i, chunk) in chunks.enumerate() {
        let more = (i < last) as u8;
        if i == 0 {
            write!(out, "\x1b_G{keys},m={more};").unwrap();
        } else {
            write!(out, "\x1b_Gm={more},q=2;").unwrap();
        }
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gbrs::Color;

    fn size(cols: u16, rows: u16, width: u16, height: u16) -> Size {
        Size {
            cols,
            rows,
            width,
            height,
        }
    }

    #[test]
    fn detects_support_from_the_reply() {
        let da1 = b"\x1b[?62;22c";
        assert!(supported(
            &[b"\x1b_Gi=31;OK\x1b\\".as_slice(), da1].concat()
        ));
        // With a kitty keyboard reply around it.
        assert!(supported(b"\x1b[?0u\x1b_Gi=31;OK\x1b\\\x1b[?62;c"));
        let error = b"\x1b_Gi=31;ENOTSUPPORTED:no direct transmission\x1b\\";
        assert!(!supported(&[error.as_slice(), da1].concat()));
        assert!(!supported(da1));
        assert!(!supported(b""));
        // A truncated reply is not support.
        assert!(!supported(b"\x1b_Gi=31;OK"));
    }

    #[test]
    fn placement_fits_the_largest_10_by_9_box() {
        // kitty, 1200x900 window of 10x20 cells: height limits, 1000x900, 100 px margins.
        let p = placement(size(120, 45, 1200, 900)).unwrap();
        assert_eq!((p.width, p.height), (1000, 900));
        assert_eq!((p.col, p.row, p.x, p.y), (10, 0, 0, 0));
        // Width limits: 800x720 in an 800x1000 area, 140 px top margin = 7 rows of 20 px.
        let p = placement(size(80, 50, 800, 1000)).unwrap();
        assert_eq!((p.width, p.height), (800, 720));
        assert_eq!((p.col, p.row, p.x, p.y), (0, 7, 0, 0));
        // Odd cell sizes: 97x46 cells of 10x19 px = 970x874. 874 * 10 / 9 = 971 > 970.
        let p = placement(size(97, 46, 975, 880)).unwrap();
        assert_eq!((p.width, p.height), (970, 873));
        assert_eq!((p.col, p.row, p.x, p.y), (0, 0, 0, 0));
        // Retina-like: 2x cells of 16x34 px in a 120x50 window = 1920x1700.
        let p = placement(size(120, 50, 1920, 1700)).unwrap();
        assert_eq!((p.width, p.height), (1888, 1700));
        // 16 px margin: cell 1, no offset. Then a margin that is not whole cells:
        assert_eq!((p.col, p.row, p.x, p.y), (1, 0, 0, 0));
        let p = placement(size(100, 40, 1000, 800)).unwrap();
        assert_eq!((p.width, p.height), (888, 800));
        assert_eq!((p.col, p.row, p.x, p.y), (5, 0, 6, 0));
    }

    #[test]
    fn placement_needs_160x144_pixels_and_a_pixel_size() {
        assert!(placement(size(16, 8, 160, 144)).is_some());
        assert!(placement(size(16, 8, 159, 144)).is_none());
        assert!(placement(size(16, 8, 160, 143)).is_none());
        // The terminal didn't report its size in pixels.
        assert!(placement(size(200, 80, 0, 0)).is_none());
        assert!(placement(size(0, 0, 0, 0)).is_none());
    }

    /// Unpacks pixel (x, y) of `scale`'s output.
    fn pixel(packed: &[u8], width: usize, x: usize, y: usize) -> u8 {
        (packed[y * width.div_ceil(4) + x / 4] >> (6 - 2 * (x % 4))) & 3
    }

    fn test_frame() -> Frame {
        let shades = [
            Color::White,
            Color::LightGray,
            Color::DarkGray,
            Color::Black,
        ];
        let mut frame = [[Color::White; 160]; 144];
        for (y, row) in frame.iter_mut().enumerate() {
            for (x, pixel) in row.iter_mut().enumerate() {
                *pixel = shades[(x * 7 + y * 3 + x * y) % 4];
            }
        }
        frame
    }

    #[test]
    fn scale_maps_each_pixel_to_its_nearest_source_pixel() {
        let frame = test_frame();
        let mut out = Vec::new();
        for (width, height) in [(160, 144), (320, 288), (971, 874), (1730, 1557), (163, 147)] {
            scale(&frame, width, height, &mut out);
            assert_eq!(out.len(), width.div_ceil(4) * height);
            for y in 0..height {
                for x in 0..width {
                    let want = frame[y * 144 / height][x * 160 / width] as u8;
                    assert_eq!(
                        pixel(&out, width, x, y),
                        want,
                        "{width}x{height} at {x},{y}"
                    );
                }
            }
        }
        // At 2x, each source pixel becomes a 2x2 block.
        scale(&frame, 320, 288, &mut out);
        assert_eq!(pixel(&out, 320, 7, 9), frame[4][3] as u8);
    }

    #[test]
    fn png_decodes_to_the_scaled_frame() {
        let frame = test_frame();
        let palette = crate::render::Palette::Gray.colors();
        let mut kitty = Kitty::new(palette);
        let (width, height) = (333, 300);
        scale(&frame, width, height, &mut kitty.pixels);
        let png = encode_png(&kitty.pixels, width as u32, height as u32, &kitty.palette);
        let mut reader = png::Decoder::new(png.as_slice()).read_info().unwrap();
        assert_eq!(
            reader.info().palette.as_deref(),
            Some(kitty.palette.as_slice())
        );
        let mut decoded = vec![0; reader.output_buffer_size()];
        reader.next_frame(&mut decoded).unwrap();
        assert_eq!(decoded, kitty.pixels);
    }

    /// Splits `out` into the escape sequences `command` wrote: (keys, payload) of each.
    fn parse_commands(out: &[u8]) -> Vec<(String, String)> {
        let text = String::from_utf8(out.to_vec()).unwrap();
        let mut commands = Vec::new();
        for seq in text.split_terminator("\x1b\\") {
            let body = seq.strip_prefix("\x1b_G").expect("starts with ESC _G");
            let (keys, payload) = body.split_once(';').unwrap();
            commands.push((keys.to_string(), payload.to_string()));
        }
        commands
    }

    #[test]
    fn command_chunks_the_base64_payload() {
        let decode = |s: &str| base64::engine::general_purpose::STANDARD.decode(s).unwrap();
        // 3 bytes become 4 base64 bytes: one chunk.
        let mut out = Vec::new();
        command("a=T", b"abc", &mut out);
        assert_eq!(out, b"\x1b_Ga=T,m=0;YWJj\x1b\\");

        // 3072 bytes are exactly 4096 base64 bytes: still one chunk.
        let mut out = Vec::new();
        command("a=T", &[7; 3072], &mut out);
        assert_eq!(parse_commands(&out).len(), 1);

        // 10000 bytes = 13336 base64 bytes = 4096 + 4096 + 4096 + 1048.
        let data: Vec<u8> = (0..10000).map(|i| (i * 31 % 251) as u8).collect();
        let mut out = Vec::new();
        command("a=T,i=1", &data, &mut out);
        let commands = parse_commands(&out);
        let keys: Vec<&str> = commands.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["a=T,i=1,m=1", "m=1,q=2", "m=1,q=2", "m=0,q=2"]);
        let lengths: Vec<usize> = commands.iter().map(|(_, p)| p.len()).collect();
        assert_eq!(lengths, [4096, 4096, 4096, 1048]);
        let payload: String = commands.iter().map(|(_, p)| p.as_str()).collect();
        assert_eq!(decode(&payload), data);
    }

    #[test]
    fn draw_sends_only_changed_frames() {
        let mut kitty = Kitty::new(crate::render::Palette::Green.colors());
        let place = placement(size(120, 45, 1200, 900)).unwrap();
        let mut frame = test_frame();
        let mut out = Vec::new();
        kitty.draw(&frame, place, &mut out);
        assert!(out.starts_with(b"\x1b[1;11H\x1b_Ga=T,f=100,t=d,i=1,p=1,q=2,C=1,X=0,Y=0,m="));
        let commands = parse_commands(&out[b"\x1b[1;11H".len()..]);
        let payload: String = commands.iter().map(|(_, p)| p.as_str()).collect();
        let png = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap();
        let info = png::Decoder::new(png.as_slice()).read_info().unwrap();
        assert_eq!((info.info().width, info.info().height), (1000, 900));

        // Unchanged: nothing. Changed frame, new placement, or invalidated: sent again.
        out.clear();
        kitty.draw(&frame, place, &mut out);
        assert!(out.is_empty());
        frame[0][0] = Color::Black;
        kitty.draw(&frame, place, &mut out);
        assert!(!out.is_empty());
        out.clear();
        kitty.draw(
            &frame,
            placement(size(80, 50, 800, 1000)).unwrap(),
            &mut out,
        );
        assert!(!out.is_empty());
        out.clear();
        kitty.invalidate();
        kitty.draw(
            &frame,
            placement(size(80, 50, 800, 1000)).unwrap(),
            &mut out,
        );
        assert!(!out.is_empty());
    }
}
