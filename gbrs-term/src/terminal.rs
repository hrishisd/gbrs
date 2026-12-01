//! Terminal setup and teardown, and the thread that writes frames to the terminal.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};

use crossterm::event::{
    DisableFocusChange, EnableFocusChange, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::{cursor, execute, style, terminal};

/// Synchronized output: the terminal shows everything between these two at once.
pub const BEGIN_FRAME: &[u8] = b"\x1b[?2026h";
pub const END_FRAME: &[u8] = b"\x1b[?2026l";

/// True while the terminal is set up for the game and needs restoring.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// True while we have kitty keyboard flags pushed.
static KEYBOARD_FLAGS_PUSHED: AtomicBool = AtomicBool::new(false);

/// Restores the terminal when dropped, including when unwinding from a panic.
pub struct Terminal {
    /// Whether the terminal reports key releases (kitty keyboard protocol).
    pub has_release_events: bool,
}

impl Terminal {
    /// Raw mode, alternate screen, hidden cursor, no line wrapping, focus events, and the
    /// kitty keyboard protocol if the terminal supports it.
    pub fn setup() -> io::Result<Terminal> {
        install_panic_hook();
        terminal::enable_raw_mode()?;
        ACTIVE.store(true, Ordering::SeqCst);
        // From here on, returning early drops `term`, which restores the terminal.
        let mut term = Terminal {
            has_release_events: false,
        };
        execute!(
            io::stdout(),
            terminal::EnterAlternateScreen,
            cursor::Hide,
            terminal::DisableLineWrap,
            EnableFocusChange,
        )?;
        // Asks the terminal and waits for its answer, so it must come after raw mode.
        if terminal::supports_keyboard_enhancement().unwrap_or(false) {
            execute!(
                io::stdout(),
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                        | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
                )
            )?;
            KEYBOARD_FLAGS_PUSHED.store(true, Ordering::SeqCst);
            term.has_release_events = true;
        }
        Ok(term)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        restore();
    }
}

/// Undoes `Terminal::setup`. Safe to call more than once, and from the panic hook.
fn restore() {
    // Holding the stdout lock means the writer thread is not halfway through a frame.
    let mut out = io::stdout().lock();
    if !ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    // Nothing useful can be done if these fail, so errors are ignored.
    // End a synchronized update in case a panic interrupted one.
    let _ = out.write_all(END_FRAME);
    if KEYBOARD_FLAGS_PUSHED.swap(false, Ordering::SeqCst) {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    let _ = execute!(
        out,
        DisableFocusChange,
        style::ResetColor,
        terminal::EnableLineWrap,
        cursor::Show,
        terminal::LeaveAlternateScreen,
    );
    let _ = terminal::disable_raw_mode();
}

/// Restore the terminal before the panic message is printed, so the message is readable.
fn install_panic_hook() {
    let print_panic = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        print_panic(info);
    }));
}

/// Writes frames to stdout on its own thread, so a slow terminal never stalls emulation.
///
/// There is exactly one buffer. It is either here (the terminal has taken the last frame,
/// so we may draw another) or with the writer thread (still writing; skip this frame).
pub struct Writer {
    idle_buffer: Option<Vec<u8>>,
    to_thread: Option<Sender<Vec<u8>>>,
    from_thread: Receiver<io::Result<Vec<u8>>>,
    thread: Option<JoinHandle<()>>,
}

impl Writer {
    pub fn spawn() -> Writer {
        let (to_thread, frames) = mpsc::channel::<Vec<u8>>();
        let (give_back, from_thread) = mpsc::channel();
        let thread = thread::spawn(move || {
            for mut buffer in frames {
                let mut out = io::stdout().lock();
                // After a panic the terminal is already restored: drop the frame.
                if !ACTIVE.load(Ordering::SeqCst) {
                    return;
                }
                // One write per frame. stdout is line buffered, but frames contain no newlines.
                let result = out.write_all(&buffer).and_then(|_| out.flush());
                buffer.clear();
                if give_back.send(result.map(|_| buffer)).is_err() {
                    return;
                }
            }
        });
        Writer {
            idle_buffer: Some(Vec::with_capacity(64 * 1024)),
            to_thread: Some(to_thread),
            from_thread,
            thread: Some(thread),
        }
    }

    /// Returns an empty buffer if the terminal has taken the whole previous frame, or `None`
    /// if it is still busy. Return the buffer with `send`.
    pub fn idle_buffer(&mut self) -> io::Result<Option<Vec<u8>>> {
        if self.idle_buffer.is_none() {
            match self.from_thread.try_recv() {
                Ok(result) => self.idle_buffer = Some(result?),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    return Err(io::Error::other("terminal writer thread stopped"));
                }
            }
        }
        Ok(self.idle_buffer.take())
    }

    /// Hands `buffer` to the writer thread; an empty buffer is just kept for next time.
    pub fn send(&mut self, buffer: Vec<u8>) {
        if buffer.is_empty() {
            self.idle_buffer = Some(buffer);
        } else if let Some(to_thread) = &self.to_thread {
            // The thread only stops after we drop `to_thread`, or on a panic that the panic
            // hook already reported, so a failed send can be ignored.
            let _ = to_thread.send(buffer);
        }
    }
}

impl Drop for Writer {
    /// Waits for the last frame to be written, so it can't mix with the terminal restore.
    fn drop(&mut self) {
        self.to_thread = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
