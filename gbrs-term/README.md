# gbrs-term

Play Game Boy games in a terminal. In kitty and Ghostty (the terminals graphics are tested
in), the screen is a sharp picture filling the window, drawn with the
[kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/). Other terminals
that say they support the protocol get the picture too, and may work; if one looks wrong, use
`--renderer text`. All other terminals, iTerm2 (its image drawing is too slow for 60 fps;
`--renderer kitty` forces it), and anything inside tmux get text: each character cell shows two pixels with the half-block characters `▀ ▄ █`, so the full 160x144 screen needs
**160 columns x 72 rows**.

```sh
cargo run --release -p gbrs-term -- path/to/game.gb
cargo run --release -p gbrs-term -- --palette gray path/to/game.gb
cargo run --release -p gbrs-term -- --help
```

Options: `--palette green|gray` (default green), `--save <file>` to load a save state,
`--stats` to print the frame rate and bytes written on exit, `--renderer auto|kitty|text` to
choose graphics or text (default auto: graphics if the terminal supports them).

## Keys

| Key | Game Boy |
|---|---|
| Arrow keys | D-pad |
| X | A |
| Z | B |
| Enter | Start |
| Backspace | Select |
| S | Save state (next to the ROM, like the SDL frontend) |
| F | Fast forward (up to 10x) on/off: tap, don't hold |
| Esc or Ctrl-C | Quit |

While fast forward is on, even a short tap holds a button for many game frames, so turn it
off to move through menus.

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

With graphics, any window of at least 160x144 pixels works: the picture is scaled to the
largest size that fits.

With text, the window must be at least 160x72 cells. If it is smaller, the game pauses and
shows the size it needs; it carries on by itself once the window is big enough. Programs can't
change the terminal's font size, so you have to make it fit:

- Make the font smaller (Cmd- on macOS) or the window bigger.
- Ghostty on a laptop: 72 rows only fit with a font size of about 9 (MacBook Air/Pro 14") or
  10.5 (MacBook Pro 16"). Add a key to switch to it to your Ghostty config:
  `keybind = super+shift+g=set_font_size:9` (Cmd-0 resets it). Or open a dedicated window:
  `open -na Ghostty.app --args --font-size=9 --window-width=162 --window-height=74 -e gbrs-term game.gb`
- To check the size, run `stty size` (prints rows, then columns).
- iTerm2: turn off "Ambiguous characters are double-width" (Profiles > Text), or the picture
  comes out twice as wide.

## Colours

Text uses 24-bit colour if the `COLORTERM` environment variable says the terminal supports
it (`truecolor` or `24bit`, as Ghostty, kitty, iTerm2 and WezTerm set). Otherwise, as in
macOS Terminal.app, it uses the nearest of the 256 standard colours, which are a little off
(the green palette's dark shade is gray). To override, run with `COLORTERM=truecolor` or
`COLORTERM=`.

## How it works

- `main.rs`: command line, and the main loop. Emulation runs at the real 59.73 frames per
  second. After each frame it draws, unless the terminal is still busy with the previous
  frame; then the frame is skipped, so a slow terminal never slows the game down.
- `terminal.rs`: sets up the terminal (raw mode, alternate screen, no cursor, no line wrap,
  key release reporting) and restores it on exit, on errors and on panics. Meanwhile stderr,
  where the emulator prints warnings, goes to `gbrs-term-<uid>.log` in the temp folder, so they
  don't land in the picture; gbrs-term says on exit if there were any. At startup it asks
  the terminal, in one round trip, whether it reports key releases and supports kitty
  graphics. Frames are written by a separate thread, one `write` per frame, wrapped in
  synchronized output so the terminal never shows half a frame.
- `render.rs`: the renderers, which turn a frame into terminal output. Both send nothing when
  the screen is unchanged.
  - `kitty.rs`: scales the frame itself (nearest neighbour; terminals would blur it) to the
    exact pixel size it is shown at, and sends it as 9 horizontal bands (one in windows with
    few rows), each a 2-bit PNG. Only bands that changed are sent. A full screen takes about
    10-30 KB.
  - `halfblock.rs`: only cells that changed since the last drawn frame are sent, and colours
    are only sent when they change, as 24-bit or 256-colour codes. A scrolling scene costs a
    few KB per frame.
- `screen.rs`: the terminal size, centring the game, and the "too small" message.
- `input.rs`: key bindings and the held-key logic.
