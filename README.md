# gbrs

A Game Boy (DMG) emulator in Rust. There is no audio yet.

## Play

In a terminal (kitty, Ghostty, iTerm2, Terminal.app, xterm, tmux, ...):

```sh
cargo run --release -p gbrs-term -- roms/dmg-acid2.gb
```

In kitty and Ghostty (outside tmux) the game is drawn as a sharp picture scaled to fit the
window. Other terminals use text, which needs a window of at least 160 columns x 72 rows. See
[gbrs-term/README.md](gbrs-term/README.md) for options and tips.

In a desktop window (needs SDL2: `brew install sdl2` or `apt install libsdl2-dev`):

```sh
cargo run --release -p gbrs-sdl -- roms/dmg-acid2.gb
```

Keys: arrow keys = D-pad, X = A, Z = B, Enter = Start, Backspace = Select (Right Shift in the
SDL frontend), S = save state. In the terminal frontend, F turns fast forward on and off, and
Esc or Ctrl-C quits; close the window to quit the SDL one.

## Layout

| Path | What it is |
|---|---|
| `src/` | The emulator core (`gbrs` library): CPU, memory map, PPU, timer, cartridges. No frontend code. |
| `gbrs-term/` | Terminal frontend. |
| `gbrs-sdl/` | SDL2 desktop frontend, with debug views of the PPU. |
| `tests/rom_suite.rs` | Regression suite over 686 public test ROMs. |

## Tests

```sh
scripts/fetch-test-roms.sh             # once
cargo test --release --workspace       # unit tests and the test-ROM suite (~30 s; needs SDL2)
```

The ROM suite records each ROM's verdict, final frame, state hash and cycle count, and fails on
any change, so a change to emulator behaviour must be recorded on purpose. See
[tests/rom_suite/README.md](tests/rom_suite/README.md).
