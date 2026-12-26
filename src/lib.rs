mod cartridge;
pub mod cpu;
pub mod joypad;
pub mod mmu;
pub mod ppu;
mod timer;
mod util;
use anyhow::Context;
use std::{
    error::Error,
    path::{Path, PathBuf},
};
use twox_hash::xxh3;

use enumset::EnumSet;
pub use ppu::Color;
pub use ppu::Mode;
use serde::{Deserialize, Serialize};

/// Number of master clock cycles (T-cycles at 4 MiHz) in one full LCD frame:
/// 154 scanlines of 456 cycles each. See https://gbdev.io/pandocs/Rendering.html
pub const CYCLES_PER_FRAME: u32 = 70224;

#[derive(Serialize, Deserialize)]
pub struct Emulator {
    // TODO: make this private and make a pub function that returns debug info instead
    pub cpu: cpu::Cpu<mmu::Mmu>,
    rom_name: String,
    #[serde(skip)]
    save_dir: PathBuf,
    rom_hash: u64,
}

impl Emulator {
    pub fn for_rom(rom: &[u8], rom_path: &Path) -> Self {
        let rom_name = rom_path
            .file_stem()
            .and_then(|path| path.to_str())
            .expect("Illegal ROM file name")
            .to_string();
        let save_dir = rom_path
            .parent()
            .unwrap_or(Path::new("."))
            .join(&rom_name)
            .to_path_buf();
        eprintln!("Will put save files in {:?}", save_dir);
        let cpu = cpu::Cpu::new(mmu::Mmu::new(rom), false);
        Self {
            cpu,
            rom_name,
            save_dir,
            rom_hash: xxh3::hash64(rom),
        }
    }

    pub fn load_save_state(
        rom: &[u8],
        save_state_path: &Path,
        save_state: &[u8],
    ) -> Result<Self, Box<dyn Error>> {
        let save_state = zstd::decode_all(save_state)?;
        let mut emu: Emulator =
            rmp_serde::from_slice(&save_state).context("Error while deserializing emulator sav")?;
        if xxh3::hash64(rom) != emu.rom_hash {
            return Err("The provided ROM does not match the hash in the save state. This is not the correct ROM for the save.".into());
        }
        let save_dir = save_state_path
            .parent()
            .unwrap_or(Path::new("."))
            .to_path_buf();
        emu.save_dir = save_dir;
        emu.cpu.mmu.set_cart_rom(rom);
        Ok(emu)
    }

    pub fn dump_save_state(&self) -> Result<(), Box<dyn std::error::Error>> {
        // create save dir if it doesn't exist
        std::fs::create_dir_all(&self.save_dir).context("Failed to create save dir")?;
        let file_name = format!(
            "{}.sav.zst",
            chrono::Local::now().format("%Y-%m-%d-%H:%M:%S")
        );
        let save_file_path = self.save_dir.join(&file_name);
        eprintln!("Saving to {file_name}");
        let bytes = rmp_serde::to_vec(self)
            .context("Failed to serialize emulator state with message pack protocol")?;
        let compressed_bytes = zstd::encode_all(std::io::Cursor::new(&bytes), 0)
            .context("Failed to compress with zstd")?;
        std::fs::write(save_file_path, compressed_bytes)?;
        Ok(())
    }

    /// Fetch, decode, and execute a single instruction.
    ///
    /// Returns the number of master clock cycles (at 4 MiHz) that the instruction takes. E.g. executing the NOP instruction will return 4
    pub fn step(&mut self) -> u8 {
        self.cpu.step()
    }

    /// Execute instructions until the PPU finishes a picture, i.e. until VBlank starts.
    ///
    /// Many games read the buttons at the start of VBlank. So a game sees buttons set before a call
    /// right away, and they can already affect the picture finished by that call.
    ///
    /// While the LCD is off there are no pictures, and this runs for about one frame's time.
    pub fn run_frame(&mut self) {
        // Only reached if the LCD is off or was just switched on. This is one line longer than a
        // frame because the last instruction can overshoot.
        const MAX_CYCLES: u32 = CYCLES_PER_FRAME + 456;
        let mut cycles = 0;
        let mut was_vblank = self.ppu_mode() == Mode::VerticalBlank;
        while cycles < MAX_CYCLES {
            cycles += self.step() as u32;
            let is_vblank = self.ppu_mode() == Mode::VerticalBlank;
            if is_vblank && !was_vblank {
                break;
            }
            was_vblank = is_vblank;
        }
    }

    pub fn set_pressed_buttons(&mut self, pressed: EnumSet<joypad::Button>) {
        self.cpu.mmu.pressed_buttons = pressed;
    }

    pub fn resolve_display(&self) -> [[Color; 160]; 144] {
        *self.cpu.mmu.ppu.last_full_frame
    }

    pub fn dbg_resolve_window(&self) -> [[Color; 256]; 256] {
        self.cpu.mmu.ppu.dbg_resolve_window()
    }

    pub fn dbg_resolve_background(&self) -> [[Color; 256]; 256] {
        self.cpu.mmu.ppu.dbg_resolve_background()
    }

    pub fn dbg_resolve_obj_layer(&self) -> [[Color; 176]; 176] {
        self.cpu.mmu.ppu.dbg_resolve_objects()
    }

    pub fn ppu_mode(&self) -> ppu::Mode {
        self.cpu.mmu.ppu.mode
    }
}

#[cfg(test)]
mod test {
    use super::*;

    /// Save a state to disk, load it, and check that the loaded copy stays identical to the
    /// original as both keep running.
    #[test]
    fn save_state_round_trip() {
        let rom = include_bytes!("../roms/dmg-acid2.gb");
        let dir = std::env::temp_dir().join(format!("gbrs-save-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut original = Emulator::for_rom(rom, &dir.join("game.gb"));
        for _ in 0..60 {
            original.run_frame();
        }
        original.dump_save_state().unwrap();
        let save_path = std::fs::read_dir(dir.join("game"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mut loaded =
            Emulator::load_save_state(rom, &save_path, &std::fs::read(&save_path).unwrap())
                .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        for _ in 0..60 {
            original.run_frame();
            loaded.run_frame();
        }
        assert!(original.resolve_display() == loaded.resolve_display());
        assert!(rmp_serde::to_vec(&original).unwrap() == rmp_serde::to_vec(&loaded).unwrap());
    }

    /// Save states hold the fields of the emulator's structs in order, without names. So adding,
    /// removing or reordering a saved field breaks old save states. This test catches most
    /// such changes, but not swapped fields with equal values, or changes in MBC1 or MBC3 state.
    /// If the break is intended, replace the file with a new state saved after 300 frames.
    #[test]
    fn old_save_state_still_loads() {
        let rom = include_bytes!("../roms/dmg-acid2.gb");
        let save = include_bytes!("../tests/fixtures/dmg-acid2-300-frames.sav.zst");
        let mut loaded = Emulator::load_save_state(rom, Path::new("old.sav.zst"), save).unwrap();
        let mut fresh = Emulator::for_rom(rom, Path::new("dmg-acid2.gb"));
        for _ in 0..300 {
            fresh.run_frame();
        }
        for _ in 0..2 {
            loaded.run_frame();
            fresh.run_frame();
        }
        assert!(loaded.resolve_display() == fresh.resolve_display());
    }

    /// A game that reads the buttons when VBlank starts shows a press in the very next picture.
    #[test]
    fn button_press_shows_in_the_next_picture() {
        let mut rom = include_bytes!("../roms/dmg-acid2.gb").to_vec();
        rom[0x100..0x104].copy_from_slice(&[0x00, 0xC3, 0x50, 0x01]); // NOP; JP $0150
        #[rustfmt::skip]
        let program = [
            0xF0, 0x44, 0xFE, 144, 0x20, 0xFA, // wait until LY == 144: VBlank starts
            0x3E, 0x10, 0xE0, 0x00,            // select the buttons (not the D-pad)
            0xF0, 0x00, 0xE6, 0x01,            // A = 0 if the A button is pressed, else 1
            0x3D,                              // DEC A: $FF if pressed, else 0
            0xE0, 0x47,                        // background palette: all black or all white
            0xF0, 0x44, 0xFE, 144, 0x28, 0xFA, // wait until LY != 144
            0x18, 0xE7,                        // JR $0150
        ];
        rom[0x150..0x150 + program.len()].copy_from_slice(&program);
        let mut emu = Emulator::for_rom(&rom, Path::new("buttons.gb"));
        for _ in 0..500 {
            emu.run_frame(); // the boot ROM
        }
        // Whatever point of the frame the emulator is at, the first call lines it up.
        for start in 0..20 {
            emu.set_pressed_buttons(EnumSet::empty());
            emu.run_frame();
            emu.run_frame();
            assert!(emu.resolve_display()[143][0] == Color::White);
            let mut cycles = 0;
            while cycles < start * CYCLES_PER_FRAME / 20 {
                cycles += emu.step() as u32;
            }
            emu.run_frame();
            emu.set_pressed_buttons(joypad::Button::A.into());
            emu.run_frame();
            assert!(emu.resolve_display()[143][0] == Color::Black);
        }
    }
}
