# Test-ROM regression suite

`tests/rom_suite.rs` runs public Game Boy test ROMs headlessly and compares each result with a
committed row in `expected.tsv`. Its job is to catch **any** change in emulator behaviour, not
only changes in pass/fail.

## Running it

```sh
scripts/fetch-test-roms.sh          # once: downloads and checks the pinned ROM set into target/test-roms
cargo test --release --test rom_suite                 # all 686 ROMs, about 30 s on 4 cores
cargo test --release --test rom_suite -- mooneye      # only ROMs whose path contains "mooneye"
```

The suite needs a release build. In a debug build it runs no tests and prints a message, because
overflow checks can make debug builds panic where release builds wrap. If the ROMs are not found,
it also runs no tests and prints a message. Set `GBRS_REQUIRE_ROMS=1` to make that an error (CI does).
Set `GBRS_TEST_ROMS=<dir>` to use a ROM directory somewhere else.

## What is compared

Each row of `expected.tsv` has these columns:

| Column | Meaning |
|---|---|
| `rom` | ROM path relative to the ROM root. This is also the test name. |
| `kind` | How the result is judged (see below). |
| `verdict` | `PASS`, `FAIL`, `PANIC`, `TIMEOUT`, `UNKNOWN` (gbmicrotest wrote no result) or `DONE` (screen test with no reference image). |
| `detail` | Extra facts: the panic message (file name and message, no line number), the failing registers, or `ref_diff_px=N`, the number of pixels that differ from the reference screenshot. |
| `frame_hash` | Hash of the final 160x144 frame. |
| `state_hash` | Hash of the CPU registers, VRAM, WRAM, OAM, HRAM, IF and the cycle count at exit. |
| `cycles` | T-cycles run after the boot ROM finished. |
| `serial` | Text the ROM printed through the serial port or (newer Blargg ROMs) cartridge RAM. |

A test fails if **any** column differs. The state hash and cycle count matter most. In a trial
mutation that moved 4 T-cycles from PPU mode 0 to mode 3, 93 rows changed but only a handful
of verdicts did. A test that starts passing also fails the run, so that each improvement is
recorded on purpose. The final frame of every ROM that did not panic is written to
`target/rom-suite/`, so you can look at a failing test's screen.

Runs cannot hang. If the boot ROM does not finish within 10 emulated seconds, or the emulator
stops advancing its cycle count, the row records `TIMEOUT` with the reason.

Panics are frozen results too. A refactor that turns a panic into a hang or a wrong value is
still a change in behaviour.

## Recording new expected results ("blessing")

When a change in results is intended:

```sh
GBRS_BLESS=1 cargo test --release --test rom_suite
git diff tests/rom_suite/expected.tsv
```

`GBRS_BLESS=1` rewrites `expected.tsv` with the results of the ROMs that ran (filtered-out ROMs
keep their old rows). Review the diff, and explain each changed row in the commit message, for
example "mooneye intr_2_0_timing FAIL to PASS; 12 gbmicrotest state hashes changed by the STAT
timing fix". A pure refactor must produce no diff.

## Test kinds (`manifest.txt`)

Each manifest line is `<kind> <rom path> <max emulated seconds> [reference png]`.

| Kind | Used by | Stop condition and verdict |
|---|---|---|
| `fib` | mooneye | Stops at the `LD B,B` opcode. Passes if B, C, D, E, H, L hold 3, 5, 8, 13, 21, 34. |
| `screen` | dmg-acid2, Mealybug, mooneye `sprite_priority` | Stops 2 frames after `LD B,B`. Passes if the frame equals the reference screenshot. |
| `blargg` | Blargg | Stops shortly after the ROM prints `Passed` or `Failed`, or writes a result to cartridge RAM. |
| `micro` | gbmicrotest | Runs for the full time budget, then reads HRAM `FF82` (`01` pass, `FF` fail). |

The DMG boot ROM always runs first. The time budget starts at the cartridge entry point.
gbrs ignores writes to the serial registers, so the suite reads serial output from the
instruction stream (`LDH (01),A` and similar).

## ROM source

`scripts/fetch-test-roms.sh` downloads release v7.0 of
[c-sp/game-boy-test-roms](https://github.com/c-sp/game-boy-test-roms) and checks its SHA-256.
The release bundles prebuilt Blargg, mooneye, dmg-acid2, Mealybug Tearoom, gbmicrotest and
SameSuite ROMs with reference screenshots. The ROMs are not committed.

## Initial baseline (main at d22004b)

686 ROMs: 146 PASS, 459 FAIL, 41 PANIC, 30 UNKNOWN, 8 DONE, 2 TIMEOUT. These results are
identical to a run of the same ROMs on the old nightly-2024-11-20 build, on every column.
