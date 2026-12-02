//! Terminal frontend for gbrs: plays Game Boy games in a terminal, drawn with kitty graphics
//! or half-block text.

mod halfblock;
mod input;
mod kitty;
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
use kitty::Kitty;
use render::{Choice, Frame, Palette, Renderer};
use screen::Size;
use terminal::{Terminal, Writer, BEGIN_FRAME, END_FRAME};

/// Real hardware runs one frame of `CYCLES_PER_FRAME` cycles at 4194304 Hz (about 59.73 fps).
const FRAME_DURATION: Duration =
    Duration::from_nanos(gbrs::CYCLES_PER_FRAME as u64 * 1_000_000_000 / 4_194_304);

/// Frames emulated per frame time in fast forward. Faster than 10x is hard to control.
const FAST_FORWARD_SPEED: u32 = 10;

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

    /// How to draw the screen
    #[arg(long, value_enum, default_value_t = Choice::Auto)]
    renderer: Choice,

    /// Print frame rate and bytes written when exiting
    #[arg(long)]
    stats: bool,
}

/// Counters for `--stats`.
#[derive(Default)]
struct Stats {
    /// Time from the first frame until quitting, including time paused.
    seconds: f64,
    emulated_frames: u64,
    /// Frame times spent paused because the game didn't fit, e.g. while resizing the window.
    paused_frames: u64,
    /// Turns of the main loop: one per frame time, each drawing at most one frame.
    ticks: u64,
    /// Ticks that drew nothing because the terminal was still busy with an earlier frame.
    skipped_frames: u64,
    /// Frames that changed the picture, and the bytes they took.
    frames_written: u64,
    bytes_written: u64,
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

    // `play` restores the terminal before returning, so we can print afterwards.
    let result = play(emu, args.renderer, args.palette);
    if let Some(log) = terminal::messages_log() {
        eprintln!("Emulator messages are in {}", log.display());
    }
    let (stats, has_release_events) = result?;
    if !has_release_events {
        eprintln!("{INPUT_HINT}");
    }
    if args.stats {
        // While paused the loop runs once per frame time, so this leaves the time running.
        let paused = stats.paused_frames as f64 * FRAME_DURATION.as_secs_f64();
        eprintln!(
            "{:.2} fps ({:.1} s paused not counted), {} of {} frames skipped, {:.0} bytes per \
             written frame",
            stats.emulated_frames as f64 / (stats.seconds - paused).max(0.001),
            paused,
            stats.skipped_frames,
            stats.ticks,
            stats.bytes_written as f64 / stats.frames_written.max(1) as f64,
        );
    }
    Ok(())
}

/// Runs the game until the player quits. Returns the stats and whether key releases worked.
fn play(
    mut emu: gbrs::Emulator,
    choice: Choice,
    palette: Palette,
) -> anyhow::Result<(Stats, bool)> {
    // Dropped in reverse order: the writer finishes its last frame, then the terminal is
    // restored.
    let terminal = Terminal::setup(choice).context("Failed to set up the terminal")?;
    let mut writer = Writer::spawn();
    let mut renderer = if terminal.use_graphics {
        Renderer::Kitty(Kitty::new(palette.colors()))
    } else {
        Renderer::HalfBlock(HalfBlock::new(
            palette.colors(),
            halfblock::truecolor_supported(),
        ))
    };

    let mut keys = HeldKeys::new(terminal.has_release_events);
    let mut stats = Stats::default();
    let mut last_size = None;
    let mut repaint = true;
    let mut fast_forward = false;
    let start = Instant::now();
    let mut next_frame = start;
    loop {
        // Handle input until it is time for the next frame.
        // When running behind the timeout is zero, but pending input is still read.
        while event::poll(next_frame.saturating_duration_since(Instant::now()))? {
            let now = Instant::now();
            match event::read()? {
                Event::Key(key) => match input::action_for(&key) {
                    Some(Action::Button(button)) => keys.key_event(button, key.kind, now),
                    Some(Action::Quit) if key.kind == KeyEventKind::Press => {
                        stats.seconds = start.elapsed().as_secs_f64();
                        return Ok((stats, terminal.has_release_events));
                    }
                    Some(Action::FastForward) if key.kind == KeyEventKind::Press => {
                        fast_forward = !fast_forward;
                    }
                    Some(Action::SaveState) if key.kind == KeyEventKind::Press => {
                        // Messages go to the log file, not the screen.
                        if let Err(e) = emu.dump_save_state() {
                            eprintln!("Failed to create save state: {e}");
                        }
                    }
                    _ => {}
                },
                // A key released while another window has focus never reports its release.
                Event::FocusLost => keys.release_all(),
                _ => {}
            }
        }

        stats.ticks += 1;

        // Any resize means a full clear and repaint. Checking every frame is one cheap
        // ioctl, and catches resizes however they happen.
        let size = Size::current()?;
        if last_size != Some(size) {
            last_size = Some(size);
            repaint = true;
        }

        // Emulation pauses while the game doesn't fit.
        let fits = renderer.fits(size);
        if fits {
            emu.set_pressed_buttons(keys.pressed(Instant::now()));
            // Fast forward: emulate several frames and draw the last. Stop early after half a
            // frame time, to leave the other half for input and drawing on a slow computer.
            let frames = if fast_forward { FAST_FORWARD_SPEED } else { 1 };
            let deadline = Instant::now() + FRAME_DURATION / 2;
            for _ in 0..frames {
                emu.run_frame();
                stats.emulated_frames += 1;
                if Instant::now() >= deadline {
                    break;
                }
            }
        } else {
            stats.paused_frames += 1;
        }

        // Draw, unless the terminal is still busy with the previous frame.
        match writer.idle_buffer()? {
            Some(mut buffer) => {
                let frame = emu.resolve_display();
                draw(&mut buffer, &mut renderer, &frame, fits, size, repaint);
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
/// and draws everything.
fn draw(
    out: &mut Vec<u8>,
    renderer: &mut Renderer,
    frame: &Frame,
    fits: bool,
    size: Size,
    repaint: bool,
) {
    let begin = out.len();
    out.extend_from_slice(BEGIN_FRAME);
    let start = out.len();
    if repaint {
        renderer.clear(out);
    }
    if fits {
        renderer.draw(frame, size, out);
    } else if repaint {
        renderer.too_small_message(size, out);
    }
    if out.len() == start {
        out.truncate(begin); // Nothing changed: write nothing at all.
    } else {
        out.extend_from_slice(END_FRAME);
    }
}
