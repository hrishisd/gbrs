# gbrs-term

Play Game Boy games in a terminal. Each character cell shows two pixels with the half-block
characters `▀ ▄ █`, so the full 160x144 screen needs **160 columns x 72 rows**.

```sh
cargo run --release -p gbrs-term -- path/to/game.gb
cargo run --release -p gbrs-term -- --palette gray path/to/game.gb
cargo run --release -p gbrs-term -- --help
```

Options: `--palette green|gray` (default green), `--save <file>` to load a save state,
`--stats` to print the frame rate and bytes written on exit.

## Keys

| Key | Game Boy |
|---|---|
| Arrow keys | D-pad |
| X | A |
| Z | B |
| Enter | Start |
| Backspace | Select |
| S | Save state (next to the ROM, like the SDL frontend) |
| Esc or Ctrl-C | Quit |

Holding keys works best in terminals that support the
[kitty keyboard protocol](https://sw.kovidgoyal.net/kitty/keyboard-protocol/), which reports
key releases: Ghostty, kitty, iTerm2, WezTerm (with `enable_kitty_keyboard = true`), foot,
Alacritty. Other terminals, such as macOS Terminal.app or tmux, only report key presses and
auto-repeats, so gbrs-term treats a key as held until its auto-repeat stops. That works, with
caveats:
- A tap holds the button for 0.7 s, to bridge the delay before auto-repeat starts (X11's
  default is 660 ms).
- Two quick taps of the same key within that time count as one long press.
- Holding two keys at once is unreliable, because terminals only repeat the last key pressed.

gbrs-term prints a hint about this on exit.

## Terminal size

The window must be at least 160x72 cells. If it is smaller, the game pauses and shows the size
it needs; it carries on by itself once the window is big enough. Programs can't change the
terminal's font size, so you have to make it fit:

- Make the font smaller (Cmd- on macOS) or the window bigger.
- Ghostty on a laptop: 72 rows only fit with a font size of about 9 (MacBook Air/Pro 14") or
  10.5 (MacBook Pro 16"). Add a key to switch to it to your Ghostty config:
  `keybind = super+shift+g=set_font_size:9` (Cmd-0 resets it). Or open a dedicated window:
  `open -na Ghostty.app --args --font-size=9 --window-width=162 --window-height=74 -e gbrs-term game.gb`
- To check the size, run `stty size` (prints rows, then columns).
- iTerm2: turn off "Ambiguous characters are double-width" (Profiles > Text), or the picture
  comes out twice as wide.

## How it works

- `main.rs`: command line, and the main loop. Emulation runs at the real 59.73 frames per
  second. After each frame it draws, unless the terminal is still busy with the previous
  frame; then the frame is skipped, so a slow terminal never slows the game down.
- `terminal.rs`: sets up the terminal (raw mode, alternate screen, no cursor, no line wrap,
  key release reporting) and restores it on exit, on errors and on panics. Frames are written
  by a separate thread, one `write` per frame, wrapped in synchronized output so the terminal
  never shows half a frame.
- `render.rs` and `halfblock.rs`: turn a frame into terminal output. Only cells that changed
  since the last drawn frame are sent, and colours are only sent when they change. A static
  screen costs 0 bytes; a scrolling scene a few KB per frame.
- `screen.rs`: centring the game, and the "too small" message.
- `input.rs`: key bindings and the held-key logic.
