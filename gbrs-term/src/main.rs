//! Terminal frontend for gbrs: plays Game Boy games in a terminal using half-block text.

mod halfblock;
mod input;
mod render;
mod screen;
mod terminal;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context};
use clap::Parser;
use crossterm::event::{self, Event, KeyEventKind};

use halfblock::HalfBlock;
use input::{Action, HeldKeys};
use render::{Frame, Palette, Renderer};
use screen::Layout;
use terminal::{Terminal, Writer};

/// Real hardware runs one frame of `CYCLES_PER_FRAME` cycles at 4194304 Hz (about 59.73 fps).
const FRAME_DURATION: Duration =
    Duration::from_nanos(gbrs::CYCLES_PER_FRAME as u64 * 1_000_000_000 / 4_194_304);

/// Synchronized output: the terminal shows everything between these two at once.
const BEGIN_FRAME: &[u8] = b"\x1b[?2026h";
const END_FRAME: &[u8] = b"\x1b[?2026l";

const INPUT_HINT: &str = "This terminal doesn't report key releases, so input is approximate. \
                          Ghostty, kitty or iTerm2 work better.";

/// Play a Game Boy ROM in the terminal
#[derive(Parser, Debug)]
#[command(version = "0", about)]
struct Cli {
    /// Path to the ROM file
    rom_path: PathBuf,

    /// Optional path to a save state to load
    #[arg(long)]
    save: Option<PathBuf>,

    /// Screen colours
    #[arg(long, value_enum, default_value_t = Palette::Green)]
    palette: Palette,

    /// Print frame rate and bytes written when exiting
    #[arg(long)]
    stats: bool,
}

/// Counters for `--stats`.
#[derive(Default)]
struct Stats {
    /// Time from the first frame until quitting.
    seconds: f64,
    emulated_frames: u64,
    /// Frames skipped because the terminal was still busy with an earlier one.
    skipped_frames: u64,
    bytes_written: u64,
    /// Frames that changed the picture, so bytes were written.
    frames_written: u64,
}

fn main() -> anyhow::Result<()> {
    let args = Cli::parse();
    let rom = std::fs::read(&args.rom_path)
        .with_context(|| format!("Unable to read ROM: {:?}", args.rom_path))?;
    let emu = match &args.save {
        Some(sav_path) => {
            let sav = std::fs::read(sav_path)
                .with_context(|| format!("Unable to read save state: {sav_path:?}"))?;
            gbrs::Emulator::load_save_state(&rom, sav_path, &sav).map_err(|e| anyhow!("{e}"))?
        }
        None => gbrs::Emulator::for_rom(&rom, &args.rom_path),
    };
    let renderer = Renderer::HalfBlock(HalfBlock::new(args.palette.colors()));

    // `play` restores the terminal before returning, so we can print afterwards.
    let (stats, has_release_events) = play(emu, renderer)?;
    if !has_release_events {
        eprintln!("{INPUT_HINT}");
    }
    if args.stats {
        eprintln!(
            "Emulated {} frames in {:.1} s ({:.2} fps); {} not drawn because the terminal was \
             busy; {} written: {} bytes ({:.0} bytes per written frame)",
            stats.emulated_frames,
            stats.seconds,
            stats.emulated_frames as f64 / stats.seconds,
            stats.skipped_frames,
            stats.frames_written,
            stats.bytes_written,
            stats.bytes_written as f64 / stats.frames_written.max(1) as f64,
        );
    }
    Ok(())
}

/// Runs the game until the player quits. Returns the stats and whether key releases worked.
fn play(mut emu: gbrs::Emulator, mut renderer: Renderer) -> anyhow::Result<(Stats, bool)> {
    // Dropped in reverse order: the writer finishes its last frame, then the terminal is
    // restored.
    let terminal = Terminal::setup().context("Failed to set up the terminal")?;
    let mut writer = Writer::spawn();

    let mut keys = HeldKeys::new(terminal.has_release_events);
    let mut stats = Stats::default();
    let mut last_size = None;
    let mut repaint = true;
    let start = Instant::now();
    let mut next_frame = start;
    loop {
        // Handle input until it is time for the next frame.
        while let Some(timeout) = next_frame.checked_duration_since(Instant::now()) {
            if !event::poll(timeout)? {
                continue;
            }
            let now = Instant::now();
            match event::read()? {
                Event::Key(key) => match input::action_for(&key) {
                    Some(Action::Button(button)) => keys.key_event(button, key.kind, now),
                    Some(Action::Quit) if key.kind == KeyEventKind::Press => {
                        stats.seconds = start.elapsed().as_secs_f64();
                        return Ok((stats, terminal.has_release_events));
                    }
                    Some(Action::SaveState) if key.kind == KeyEventKind::Press => {
                        // The core prints to stderr, which lands on our screen: repaint it.
                        if let Err(e) = emu.dump_save_state() {
                            eprintln!("Failed to create save state: {e}");
                        }
                        repaint = true;
                    }
                    _ => {}
                },
                // A key released while another window has focus never reports its release.
                Event::FocusLost => keys.release_all(),
                Event::FocusGained => repaint = true,
                _ => {}
            }
        }

        // Any resize means a full clear and repaint. Checking every frame is one cheap
        // ioctl, and catches resizes however they happen.
        let size = crossterm::terminal::size()?;
        if last_size != Some(size) {
            last_size = Some(size);
            repaint = true;
        }

        // Emulation pauses while the game doesn't fit.
        if let Layout::Fits { .. } = screen::layout(size, renderer.size_needed()) {
            emu.set_pressed_buttons(keys.pressed(Instant::now()));
            emu.run_frame();
            stats.emulated_frames += 1;
        }

        // Draw, unless the terminal is still busy with the previous frame.
        match writer.idle_buffer()? {
            Some(mut buffer) => {
                let frame = emu.resolve_display();
                let input_hint = !terminal.has_release_events;
                draw(
                    &mut buffer,
                    &mut renderer,
                    &frame,
                    size,
                    repaint,
                    input_hint,
                );
                repaint = false;
                if !buffer.is_empty() {
                    stats.frames_written += 1;
                    stats.bytes_written += buffer.len() as u64;
                }
                writer.send(buffer);
            }
            None => stats.skipped_frames += 1,
        }

        // Keep a steady 59.73 Hz, but don't rush to catch up after falling behind.
        next_frame += FRAME_DURATION;
        next_frame = next_frame.max(Instant::now());
    }
}

/// Appends to `out` everything that brings the terminal up to date with `frame`, as one
/// synchronized update. Appends nothing if the screen is unchanged. `repaint` clears the screen
/// and draws everything; `input_hint` then adds the input hint below the game, if there's room.
fn draw(
    out: &mut Vec<u8>,
    renderer: &mut Renderer,
    frame: &Frame,
    size: (u16, u16),
    repaint: bool,
    input_hint: bool,
) {
    let begin = out.len();
    out.extend_from_slice(BEGIN_FRAME);
    let start = out.len();
    if repaint {
        // Reset colours first, so the clear uses the default background.
        out.extend_from_slice(b"\x1b[0m\x1b[2J");
        renderer.invalidate();
    }
    let need = renderer.size_needed();
    match screen::layout(size, need) {
        Layout::Fits { left, top } => {
            if repaint && input_hint {
                screen::status_line(INPUT_HINT, size, need, out);
            }
            renderer.draw(frame, left, top, out);
        }
        Layout::TooSmall if repaint => screen::too_small_message(size, need, out),
        Layout::TooSmall => {}
    }
    if out.len() == start {
        out.truncate(begin); // Nothing changed: write nothing at all.
    } else {
        out.extend_from_slice(END_FRAME);
    }
}
