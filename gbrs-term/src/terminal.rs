//! Terminal setup and teardown, and the thread that writes frames to the terminal.

use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossterm::event::{
    DisableFocusChange, EnableFocusChange, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::{cursor, execute, style, terminal};
use rustix::event::{poll, PollFd, PollFlags};

use crate::kitty;
use crate::render::Choice;
use crate::screen::Size;

/// Synchronized output: the terminal shows everything between these two at once.
pub const BEGIN_FRAME: &[u8] = b"\x1b[?2026h";
pub const END_FRAME: &[u8] = b"\x1b[?2026l";

/// True while the terminal is set up for the game and needs restoring.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// True while we have kitty keyboard flags pushed.
static KEYBOARD_FLAGS_PUSHED: AtomicBool = AtomicBool::new(false);
/// True if we may have shown a kitty graphics picture, which must be deleted on exit.
static GRAPHICS: AtomicBool = AtomicBool::new(false);
/// The real stderr, while stderr goes to the log file.
static SAVED_STDERR: Mutex<Option<OwnedFd>> = Mutex::new(None);
/// True once stderr went to the log file.
static LOGGED: AtomicBool = AtomicBool::new(false);

/// How long to wait for the terminal to answer `query`. Every terminal answers within
/// milliseconds; this only matters for one that never answers.
const QUERY_TIMEOUT: Duration = Duration::from_secs(1);
/// After a timeout, input that is this far apart counts as the end of a late answer.
const DRAIN_TIME: Duration = Duration::from_millis(50);

/// Restores the terminal when dropped, including when unwinding from a panic.
pub struct Terminal {
    /// Whether the terminal reports key releases (kitty keyboard protocol).
    pub has_release_events: bool,
    /// Whether to draw with kitty graphics, from `--renderer` and what the terminal supports.
    pub use_graphics: bool,
}

impl Terminal {
    /// Raw mode, alternate screen, hidden cursor, no line wrapping, focus events, and the
    /// kitty keyboard protocol if the terminal supports it. Also decides `use_graphics`.
    pub fn setup(renderer: Choice) -> io::Result<Terminal> {
        install_panic_hook();
        terminal::enable_raw_mode()?;
        ACTIVE.store(true, Ordering::SeqCst);
        // From here on, returning early drops `term`, which restores the terminal.
        let mut term = Terminal {
            has_release_events: false,
            use_graphics: false,
        };
        // The emulator core prints warnings to stderr, which would land in the picture. If the
        // log can't be created, they do.
        let _ = redirect_stderr();
        execute!(
            io::stdout(),
            terminal::EnterAlternateScreen,
            cursor::Hide,
            terminal::DisableLineWrap,
            EnableFocusChange,
        )?;
        // Graphics need the size in pixels, and don't survive tmux (it would need passthrough
        // and placeholders), so don't even ask then. iTerm2 answers the query but draws the
        // images too slowly for 60 fps (it lagged badly in testing), so it gets text too.
        let ask_graphics = renderer == Choice::Auto
            && std::env::var_os("TMUX").is_none()
            && std::env::var_os("TERM_PROGRAM").is_none_or(|p| p != "iTerm.app")
            && Size::current().is_ok_and(|s| s.width > 0 && s.height > 0);
        // Raw mode is needed to read the answers.
        let replies = query(ask_graphics).unwrap_or_default();
        term.use_graphics = match renderer {
            Choice::Auto => ask_graphics && kitty::supported(&replies),
            Choice::Kitty => true,
            Choice::Text => false,
        };
        GRAPHICS.store(term.use_graphics, Ordering::SeqCst);
        if has_keyboard_flags(&replies) {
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
    if GRAPHICS.swap(false, Ordering::SeqCst) {
        let _ = out.write_all(kitty::DELETE);
    }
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
    if let Some(stderr) = SAVED_STDERR.lock().ok().and_then(|mut s| s.take()) {
        let _ = rustix::stdio::dup2_stderr(stderr);
    }
}

/// Where stderr goes while the game runs. Per user, as the temp folder may be shared.
fn log_path() -> PathBuf {
    let uid = rustix::process::getuid().as_raw();
    std::env::temp_dir().join(format!("gbrs-term-{uid}.log"))
}

/// The log file, if stderr went there during this run and something was written to it.
pub fn messages_log() -> Option<PathBuf> {
    let path = log_path();
    let written = std::fs::metadata(&path).is_ok_and(|m| m.len() > 0);
    (LOGGED.load(Ordering::SeqCst) && written).then_some(path)
}

/// Points stderr at a new, empty `log_path()` file, until `restore`.
fn redirect_stderr() -> io::Result<()> {
    let log = File::create(log_path())?;
    let stderr = rustix::io::dup(io::stderr().as_fd())?;
    rustix::stdio::dup2_stderr(&log)?;
    *SAVED_STDERR.lock().unwrap() = Some(stderr);
    LOGGED.store(true, Ordering::SeqCst);
    Ok(())
}

/// Asks the terminal about kitty keyboard flags, and kitty graphics if `graphics`, and returns
/// the raw answers. The query ends with DA1 (primary device attributes), which every terminal
/// answers, and answers in order: once its answer is in, so are any others.
fn query(graphics: bool) -> io::Result<Vec<u8>> {
    // Read the answers from stdin, where crossterm reads keys later. Not from /dev/tty: on
    // macOS, poll() doesn't work on /dev/tty, so the timeout would never fire.
    let stdin = rustix::stdio::stdin();
    if !rustix::termios::isatty(stdin) {
        return Ok(Vec::new());
    }
    let mut query = Vec::new();
    if graphics {
        query.extend_from_slice(kitty::QUERY);
    }
    query.extend_from_slice(b"\x1b[?u\x1b[c");
    let mut out = io::stdout();
    out.write_all(&query)?;
    out.flush()?;
    let deadline = Instant::now() + QUERY_TIMEOUT;
    let mut replies = Vec::new();
    while !private_csi_finals(&replies).any(|end| end == b'c') {
        let left = deadline.saturating_duration_since(Instant::now());
        if !read_input(stdin, left, &mut replies)? {
            // No answer in time. Read whatever arrives until input pauses, so a late answer
            // isn't taken for key presses (its ESC alone would quit).
            while read_input(stdin, DRAIN_TIME, &mut replies)? {}
            break;
        }
    }
    Ok(replies)
}

/// Waits up to `timeout` for input on `fd` and appends it to `out`. Returns false if none came.
fn read_input(fd: BorrowedFd, timeout: Duration, out: &mut Vec<u8>) -> io::Result<bool> {
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    if poll(&mut fds, Some(&timeout.try_into().unwrap()))? == 0 {
        return Ok(false);
    }
    let mut buf = [0; 1024];
    let n = rustix::io::read(fd, &mut buf)?;
    out.extend_from_slice(&buf[..n]);
    Ok(n > 0)
}

/// Whether `replies` has an answer to the kitty keyboard flags query: `CSI ? flags u`.
fn has_keyboard_flags(replies: &[u8]) -> bool {
    private_csi_finals(replies).any(|end| end == b'u')
}

/// The final byte of each `CSI ? number;number... X` in `bytes`, e.g. `c` for DA1's answer.
fn private_csi_finals(bytes: &[u8]) -> impl Iterator<Item = u8> + '_ {
    (0..bytes.len()).filter_map(|i| {
        let params = bytes[i..].strip_prefix(b"\x1b[?")?;
        params
            .iter()
            .find(|b| !(b.is_ascii_digit() || **b == b';'))
            .copied()
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_keyboard_flags_and_da1_replies() {
        let kitty = b"\x1b[?0u\x1b_Gi=31;OK\x1b\\\x1b[?62;c";
        assert!(has_keyboard_flags(kitty));
        assert_eq!(private_csi_finals(kitty).collect::<Vec<_>>(), b"uc");
        // xterm: DA1 only.
        let xterm = b"\x1b[?64;1;2;6;9;15;16;17;18;21;22;28c";
        assert!(!has_keyboard_flags(xterm));
        assert_eq!(private_csi_finals(xterm).collect::<Vec<_>>(), b"c");
        // Incomplete: no final byte yet.
        assert_eq!(private_csi_finals(b"\x1b[?62;2").count(), 0);
    }
}
