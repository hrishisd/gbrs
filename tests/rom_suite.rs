//! Test-ROM regression suite. See `tests/rom_suite/README.md`.
//!
//! Each line of `tests/rom_suite/manifest.txt` becomes one test. A test runs the ROM headlessly
//! and records a result row: verdict, panic message, final-frame hash, state hash, cycle count
//! and serial output. The test fails if the row differs in any column from the committed row in
//! `tests/rom_suite/expected.tsv`. A ROM that starts passing is a change too: re-bless on purpose.
//!
//! The suite uses only the lib's public API: `Emulator::for_rom`, `step`, `resolve_display`,
//! `cpu.regs` and `cpu.mmu` (through the `Memory` trait).

use gbrs::mmu::Memory;
use gbrs::{Color, Emulator};
use libtest_mimic::{Arguments, Failed, Trial};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const T_CYCLES_PER_SECOND: u64 = 4_194_304;
const T_CYCLES_PER_FRAME: u64 = gbrs::CYCLES_PER_FRAME as u64;
/// The DMG boot ROM takes about 23.6M T-cycles. Allow about twice that.
const BOOT_ROM_MAX_CYCLES: u64 = 10 * T_CYCLES_PER_SECOND;
const SUITE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rom_suite");
const DEFAULT_ROM_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/target/test-roms/v7.0");
const HEADER: &str = "rom\tkind\tverdict\tdetail\tframe_hash\tstate_hash\tcycles\tserial";

thread_local! {
    /// True while emulator code runs on this thread. Panics there are expected outcomes.
    static IN_EMULATOR: Cell<bool> = const { Cell::new(false) };
    static LAST_PANIC: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// One manifest line.
struct Case {
    kind: String,
    rom: String,
    max_seconds: f64,
    reference: Option<String>,
}

/// The result of running one ROM. All fields are deterministic.
#[derive(Clone, PartialEq, Eq)]
struct Row {
    rom: String,
    kind: String,
    verdict: String,
    detail: String,
    frame_hash: String,
    state_hash: String,
    cycles: u64,
    serial: String,
}

impl Row {
    fn to_tsv(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            self.rom,
            self.kind,
            self.verdict,
            self.detail,
            self.frame_hash,
            self.state_hash,
            self.cycles,
            self.serial
        )
    }

    fn from_tsv(line: &str) -> Row {
        let f: Vec<&str> = line.split('\t').collect();
        assert_eq!(f.len(), 8, "bad expected.tsv line: {line}");
        Row {
            rom: f[0].into(),
            kind: f[1].into(),
            verdict: f[2].into(),
            detail: f[3].into(),
            frame_hash: f[4].into(),
            state_hash: f[5].into(),
            cycles: f[6].parse().expect("cycles"),
            serial: f[7].into(),
        }
    }
}

/// Make free text safe for one TSV field.
fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Drop the `panicked at <file>:<line>:<col>:` prefix. Line numbers move during refactors,
/// and the path depends on where the crate was built. The message itself is kept.
fn panic_class(info: &panic::PanicHookInfo) -> String {
    let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_string()
    };
    let file = info
        .location()
        .map(|l| {
            Path::new(l.file())
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    clean(&format!("{file}: {msg}"))
}

/// FNV-1a over CPU registers, VRAM, WRAM, OAM, HRAM, IF and the exact T-cycle count.
/// Much more sensitive than the verdict or the final frame: it catches timing drift that
/// flips no verdict.
fn state_hash(emu: &Emulator, cycles: u64) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut eat = |b: u8| {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    };
    let r = &emu.cpu.regs;
    for b in [r.a, r.f, r.b, r.c, r.d, r.e, r.h, r.l] {
        eat(b);
    }
    r.sp.to_le_bytes()
        .into_iter()
        .chain(r.pc.to_le_bytes())
        .for_each(&mut eat);
    cycles.to_le_bytes().into_iter().for_each(&mut eat);
    let m = &emu.cpu.mmu;
    for range in [
        0x8000..=0x9FFFu16,
        0xC000..=0xDFFF,
        0xFE00..=0xFE9F,
        0xFF80..=0xFFFF,
        0xFF0F..=0xFF0F,
    ] {
        for a in range {
            eat(m.read_byte(a));
        }
    }
    h
}

/// FNV-1a over the 160x144 shade indices.
fn frame_hash(frame: &[[Color; 160]; 144]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for row in frame {
        for &c in row {
            h ^= c as u8 as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h
}

/// The palette of the c-sp/game-boy-test-roms reference screenshots.
fn shade(c: Color) -> u8 {
    match c {
        Color::White => 0xFF,
        Color::LightGray => 0xAA,
        Color::DarkGray => 0x55,
        Color::Black => 0x00,
    }
}

fn write_png(path: &Path, frame: &[[Color; 160]; 144]) {
    let Ok(file) = std::fs::File::create(path) else {
        return;
    };
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), 160, 144);
    enc.set_color(png::ColorType::Grayscale);
    enc.set_depth(png::BitDepth::Eight);
    let data: Vec<u8> = frame
        .iter()
        .flat_map(|r| r.iter().map(|&c| shade(c)))
        .collect();
    if let Ok(mut w) = enc.write_header() {
        let _ = w.write_image_data(&data);
    }
}

/// Load a reference png as one grey byte per pixel (first channel).
fn read_ref_png(path: &Path) -> Option<Vec<u8>> {
    let mut dec = png::Decoder::new(std::fs::File::open(path).ok()?);
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.width != 160 || info.height != 144 {
        return None;
    }
    let bpp = info.color_type.samples();
    Some((0..160 * 144).map(|i| buf[i * bpp]).collect())
}

/// gbrs's MMU drops writes to FF01/FF02, so serial output is read from the instruction stream:
/// `LDH (n),A`, `LD (C),A` and `LD (nn),A` that target SB/SC.
struct SerialSniffer {
    sb: u8,
    out: String,
}

impl SerialSniffer {
    /// Returns true if a character was added to `out`.
    fn observe(&mut self, emu: &Emulator) -> bool {
        let r = &emu.cpu.regs;
        let m = &emu.cpu.mmu;
        let pc = r.pc;
        let target = match m.read_byte(pc) {
            0xE0 => Some(0xFF00 | m.read_byte(pc.wrapping_add(1)) as u16),
            0xE2 => Some(0xFF00 | r.c as u16),
            0xEA => Some(m.read_word(pc.wrapping_add(1))),
            _ => None,
        };
        match target {
            Some(0xFF01) => self.sb = r.a,
            Some(0xFF02) if r.a & 0x80 != 0 => {
                self.out.push(self.sb as char);
                return true;
            }
            _ => {}
        }
        false
    }
}

/// Blargg's newer shells report through cartridge RAM: signature DE B0 61 at $A001,
/// status at $A000 (0x80 = running, 0x00 = passed, other = fail code), text from $A004.
fn blargg_mem_result(emu: &Emulator) -> Option<(u8, String)> {
    let m = &emu.cpu.mmu;
    if [
        m.read_byte(0xA001),
        m.read_byte(0xA002),
        m.read_byte(0xA003),
    ] != [0xDE, 0xB0, 0x61]
    {
        return None;
    }
    let mut text = String::new();
    for a in 0xA004..0xBFFFu16 {
        let b = m.read_byte(a);
        if b == 0 {
            break;
        }
        text.push(b as char);
    }
    Some((m.read_byte(0xA000), text))
}

fn run_case(case: &Case, root: &Path, png_dir: &Path) -> Row {
    let kind = case.kind.as_str();
    let rom_path = root.join(&case.rom);
    let mut row = Row {
        rom: case.rom.clone(),
        kind: case.kind.clone(),
        verdict: String::new(),
        detail: String::new(),
        frame_hash: "-".into(),
        state_hash: "-".into(),
        cycles: 0,
        serial: String::new(),
    };
    let rom = match std::fs::read(&rom_path) {
        Ok(r) => r,
        Err(e) => {
            row.verdict = "MISSING".into();
            row.detail = clean(&e.to_string());
            return row;
        }
    };
    let has_cart_ram = rom.get(0x149).copied().unwrap_or(0) != 0;
    let max_cycles = (case.max_seconds * T_CYCLES_PER_SECOND as f64) as u64;
    let mut cycles: u64 = 0;
    let mut serial = SerialSniffer {
        sb: 0,
        out: String::new(),
    };
    let mut emu_slot: Option<Emulator> = None;

    LAST_PANIC.with(|p| *p.borrow_mut() = None);
    IN_EMULATOR.with(|f| f.set(true));
    let res = panic::catch_unwind(AssertUnwindSafe(|| {
        let emu =
            emu_slot.insert(Emulator::for_rom(&rom, &rom_path).unwrap_or_else(|e| panic!("{e}")));
        // The DMG boot ROM always runs first. The time budget starts at the cartridge entry.
        // It takes about 23.6M T-cycles; a cap turns a regression that hangs it into a TIMEOUT.
        // Steps are counted too, in case a regression makes `step` return 0 cycles.
        let (mut boot_cycles, mut steps) = (0u64, 0u64);
        while emu.cpu.mmu.in_boot_rom {
            steps += 1;
            if boot_cycles > BOOT_ROM_MAX_CYCLES || steps > BOOT_ROM_MAX_CYCLES {
                return Err("boot ROM did not finish");
            }
            boot_cycles += emu.step() as u64;
        }
        // Run a little past the stop condition so the final frame is presented.
        let mut stop_after: Option<u64> = None;
        let mut hit_ldbb = false;
        let mut next_mem_check = T_CYCLES_PER_FRAME;
        let mut steps: u64 = 0;
        while cycles < max_cycles {
            // Every real instruction takes at least 4 T-cycles, so this only stops a run whose
            // `step` returns 0 cycles.
            steps += 1;
            if steps > max_cycles {
                return Err("emulator stopped advancing cycles");
            }
            if matches!(stop_after, Some(t) if cycles >= t) {
                break;
            }
            // mooneye / SameSuite / acid2 signal completion with `LD B,B` (0x40).
            let at_ldbb = emu.cpu.mmu.read_byte(emu.cpu.regs.pc) == 0x40;
            let serial_grew = kind == "blargg" && serial.observe(emu);
            cycles += emu.step() as u64;
            if at_ldbb && !hit_ldbb && (kind == "fib" || kind == "screen") {
                hit_ldbb = true;
                if kind == "fib" {
                    break;
                }
                stop_after = Some(cycles + 2 * T_CYCLES_PER_FRAME);
            }
            if kind == "blargg" && has_cart_ram && stop_after.is_none() && cycles >= next_mem_check
            {
                next_mem_check += T_CYCLES_PER_FRAME;
                if matches!(blargg_mem_result(emu), Some((st, _)) if st != 0x80) {
                    stop_after = Some(cycles + 10 * T_CYCLES_PER_FRAME);
                }
            }
            if serial_grew
                && stop_after.is_none()
                && (serial.out.contains("Passed") || serial.out.contains("Failed"))
            {
                stop_after = Some(cycles + 10 * T_CYCLES_PER_FRAME);
            }
        }
        Ok(hit_ldbb)
    }));
    IN_EMULATOR.with(|f| f.set(false));
    row.cycles = cycles;
    row.serial = clean(&serial.out);

    let hit_ldbb = match res {
        Err(_) => {
            row.verdict = "PANIC".into();
            row.detail = LAST_PANIC
                .with(|p| p.borrow_mut().take())
                .unwrap_or_default();
            return row;
        }
        Ok(Err(reason)) => {
            row.verdict = "TIMEOUT".into();
            row.detail = reason.into();
            return row;
        }
        Ok(Ok(hit)) => hit,
    };
    let emu = emu_slot.as_ref().expect("emulator was created");
    let frame = emu.resolve_display();
    row.frame_hash = format!("{:016x}", frame_hash(&frame));
    row.state_hash = format!("{:016x}", state_hash(emu, cycles));
    write_png(
        &png_dir.join(case.rom.replace('/', "__").replace(".gb", ".png")),
        &frame,
    );
    let r = &emu.cpu.regs;
    let mem_result = if kind == "blargg" && has_cart_ram {
        blargg_mem_result(emu)
    } else {
        None
    };
    match (kind, mem_result) {
        ("fib", _) => {
            let regs = [r.b, r.c, r.d, r.e, r.h, r.l];
            if !hit_ldbb {
                row.verdict = "TIMEOUT".into();
            } else if regs == [3, 5, 8, 13, 21, 34] {
                row.verdict = "PASS".into();
            } else {
                row.verdict = "FAIL".into();
                row.detail = format!("regs={regs:02X?}");
            }
        }
        ("micro", _) => {
            let m = &emu.cpu.mmu;
            let v = m.read_byte(0xFF82);
            row.verdict = match v {
                0x01 => "PASS",
                0xFF => "FAIL",
                _ => "UNKNOWN",
            }
            .into();
            row.detail = format!(
                "FF80={:02X} FF81={:02X} FF82={v:02X}",
                m.read_byte(0xFF80),
                m.read_byte(0xFF81)
            );
        }
        ("blargg", Some((st, text))) => {
            row.verdict = match st {
                0x00 => "PASS",
                0x80 => "TIMEOUT",
                _ => "FAIL",
            }
            .into();
            row.detail = format!("A000={st:02X}");
            if row.serial.is_empty() {
                row.serial = format!("[mem] {}", clean(&text));
            }
        }
        ("blargg", None) => {
            row.verdict = if serial.out.contains("Failed") {
                "FAIL"
            } else if serial.out.contains("Passed") {
                "PASS"
            } else {
                "TIMEOUT"
            }
            .into();
        }
        ("screen", _) => row.verdict = if hit_ldbb { "DONE" } else { "TIMEOUT" }.into(),
        (other, _) => panic!("unknown kind {other:?} in manifest"),
    }
    if let Some(reference) = &case.reference {
        let sep = if row.detail.is_empty() { "" } else { " " };
        match read_ref_png(&root.join(reference)) {
            Some(refpx) => {
                let diff = frame
                    .iter()
                    .flatten()
                    .zip(&refpx)
                    .filter(|(&c, &r)| shade(c) != r)
                    .count();
                if kind == "screen" {
                    row.verdict = if diff == 0 { "PASS" } else { "FAIL" }.into();
                }
                row.detail += &format!("{sep}ref_diff_px={diff}");
            }
            None => row.detail += &format!("{sep}ref_unreadable"),
        }
    }
    row
}

fn parse_manifest() -> Vec<Case> {
    let text = std::fs::read_to_string(format!("{SUITE_DIR}/manifest.txt")).expect("manifest");
    let mut cases = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap().trim();
        if line.is_empty() {
            continue;
        }
        // Blargg ROM names contain spaces: the ROM path runs until the token ending in ".gb".
        let f: Vec<&str> = line.split_whitespace().collect();
        let end = f
            .iter()
            .position(|t| t.ends_with(".gb"))
            .unwrap_or_else(|| panic!("manifest line without a .gb path: {line}"));
        cases.push(Case {
            kind: f[0].into(),
            rom: f[1..=end].join(" "),
            max_seconds: f[end + 1].parse().expect("max seconds"),
            reference: f.get(end + 2).map(|s| s.to_string()),
        });
    }
    cases
}

fn read_expected(path: &Path) -> BTreeMap<String, Row> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    text.lines()
        .skip(1)
        .filter(|l| !l.is_empty())
        .map(Row::from_tsv)
        .map(|r| (r.rom.clone(), r))
        .collect()
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.is_empty() && v != "0")
}

fn main() {
    let default_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if IN_EMULATOR.with(|f| f.get()) {
            let class = panic_class(info);
            LAST_PANIC.with(|p| *p.borrow_mut() = Some(class));
        } else {
            default_hook(info);
        }
    }));

    let args = Arguments::from_args();
    let bless = env_flag("GBRS_BLESS");
    let root = std::env::var_os("GBRS_TEST_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_ROM_ROOT));
    let expected_path = PathBuf::from(format!("{SUITE_DIR}/expected.tsv"));
    let expected = Arc::new(read_expected(&expected_path));
    let png_dir = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/target/rom-suite"));
    let _ = std::fs::create_dir_all(&png_dir);

    // Debug builds have overflow checks, so they can panic where the release build wraps.
    // The expected results are recorded from release builds only.
    let skip_reason = if cfg!(debug_assertions) {
        Some("the ROM suite needs a release build: run `cargo test --release`".to_string())
    } else if !root.is_dir() {
        if env_flag("GBRS_REQUIRE_ROMS") {
            panic!(
                "test ROMs not found at {} (GBRS_REQUIRE_ROMS is set). Run scripts/fetch-test-roms.sh",
                root.display()
            );
        }
        Some(format!(
            "test ROMs not found at {}: run scripts/fetch-test-roms.sh or set GBRS_TEST_ROMS",
            root.display()
        ))
    } else {
        None
    };
    if let Some(reason) = &skip_reason {
        eprintln!("\nrom_suite: SKIPPING ALL TESTS: {reason}\n");
    }

    let results: Arc<Mutex<BTreeMap<String, Row>>> = Arc::default();
    let cases = parse_manifest();
    let in_manifest: std::collections::BTreeSet<String> =
        cases.iter().map(|c| c.rom.clone()).collect();
    // When skipping, run no trials at all: marking them ignored would still let
    // `--include-ignored` run them in a debug build, against release-build results.
    let cases = if skip_reason.is_some() { vec![] } else { cases };
    let trials = cases
        .into_iter()
        .map(|case| {
            let (root, png_dir, expected, results) = (
                root.clone(),
                png_dir.clone(),
                expected.clone(),
                results.clone(),
            );
            let (name, kind) = (case.rom.clone(), case.kind.clone());
            Trial::test(name, move || {
                let actual = run_case(&case, &root, &png_dir);
                results
                    .lock()
                    .unwrap()
                    .insert(actual.rom.clone(), actual.clone());
                if bless {
                    return Ok(());
                }
                match expected.get(&case.rom) {
                    None => Err(Failed::from(format!(
                        "no expected row. Run with GBRS_BLESS=1 to record:\n  actual:   {}",
                        actual.to_tsv()
                    ))),
                    Some(exp) if *exp != actual => Err(Failed::from(format!(
                        "result changed (columns: {HEADER})\n  expected: {}\n  actual:   {}\n  \
                         final frame: target/rom-suite/{}",
                        exp.to_tsv(),
                        actual.to_tsv(),
                        case.rom.replace('/', "__").replace(".gb", ".png"),
                    ))),
                    Some(_) => Ok(()),
                }
            })
            .with_kind(kind)
        })
        .collect();

    let conclusion = libtest_mimic::run(&args, trials);

    if bless && skip_reason.is_none() {
        // Keep rows for tests that were filtered out of this run; drop rows for ROMs that are
        // no longer in the manifest.
        let mut merged: BTreeMap<String, Row> = (*expected).clone();
        merged.extend(results.lock().unwrap().clone());
        merged.retain(|rom, _| in_manifest.contains(rom));
        let mut out = String::from(HEADER);
        out.push('\n');
        for row in merged.values() {
            out.push_str(&row.to_tsv());
            out.push('\n');
        }
        std::fs::write(&expected_path, out).expect("write expected.tsv");
        eprintln!(
            "rom_suite: wrote {} rows to {}. Review the diff before committing.",
            merged.len(),
            expected_path.display()
        );
    }
    conclusion.exit();
}
