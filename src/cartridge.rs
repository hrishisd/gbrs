use std::time::{Duration, SystemTime};

use anyhow::{bail, ensure};
use serde::{Deserialize, Serialize};
use serde_big_array::BigArray;

#[typetag::serde(tag = "cartridge")]
pub trait Cartridge {
    fn read(&self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, byte: u8);
    /// When loading the cartridge state from a save file, use this to set the rom data in the cartridge
    fn set_rom(&mut self, rom: &[u8]) -> anyhow::Result<()>;
}

/// Small games of not more than 32 KiB ROM do not require a MBC chip for ROM banking.
/// The ROM is directly mapped to memory at $0000-7FFF.
/// Optionally up to 8 KiB of RAM could be connected at $A000-BFFF.
#[derive(Serialize, Deserialize)]
pub struct NoMbc {
    // The ROM is not part of a save state; `Emulator::load_save_state` restores it with `set_rom`.
    #[serde(skip)]
    rom: Vec<u8>,
    #[serde(with = "BigArray")]
    ext_ram: [u8; 0x2000],
}

impl NoMbc {
    pub fn from_game_rom(rom: &[u8]) -> anyhow::Result<Self> {
        ensure!(
            rom.len() == 0x8000,
            "A ROM without a bank controller must be 32 KiB, but this one is {} bytes",
            rom.len()
        );
        Ok(NoMbc {
            rom: rom.to_vec(),
            ext_ram: [0; 0x2000],
        })
    }
}

#[typetag::serde]
impl Cartridge for NoMbc {
    fn read(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x7FFF => self.rom[addr as usize],
            0xA000..=0xBFFF => self.ext_ram[addr as usize - 0xA000],
            _ => panic!("Invalid cartridge memory access: {:0X}", addr),
        }
    }

    fn write(&mut self, addr: u16, byte: u8) {
        match addr {
            0x0000..=0x7FFF => eprintln!("attempted to write to ROM, {addr:0X} <- {byte:0X}"),
            0xA000..=0xBFFF => self.ext_ram[addr as usize - 0xA000] = byte,
            _ => panic!("Invalid cartridge memory access: {:0X}", addr),
        }
    }

    fn set_rom(&mut self, rom: &[u8]) -> anyhow::Result<()> {
        self.rom = rom.to_vec();
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub struct Mbc1 {
    #[serde(skip)]
    rom_banks: Vec<RomBank>,
    rom_bank_idx: usize,
    ram_banks: Vec<RamBank>,
    ram_bank_idx: usize,
    ram_enable: bool,
}

type RomBank = [u8; 0x4000];

/// Check that the ROM is as long as its header says, and split it into banks.
fn rom_banks(rom: &[u8]) -> anyhow::Result<Vec<RomBank>> {
    let rom_size_byte = rom[0x0148];
    ensure!(
        rom_size_byte <= 0x08,
        "Unknown ROM size in the header: {rom_size_byte:#04X}"
    );
    let size = (2 << rom_size_byte) * size_of::<RomBank>();
    ensure!(
        rom.len() == size,
        "The ROM is {} bytes, but its header says {size}",
        rom.len()
    );
    Ok(rom.as_chunks().0.to_vec())
}

fn empty_ram_banks(rom: &[u8]) -> anyhow::Result<Vec<RamBank>> {
    let num_banks = match rom[0x0149] {
        0x00 | 0x01 => 0,
        0x02 => 1,
        0x03 => 4,
        ram_size_byte => bail!("Unsupported cartridge RAM size: {ram_size_byte:#04X}"),
    };
    Ok(vec![RamBank([0; 0x2000]); num_banks])
}

/// Read from a RAM bank at address 0xA000-0xBFFF. A bank number past the last bank wraps around,
/// because the cartridge ignores the extra bits.
fn read_ram(banks: &[RamBank], idx: usize, addr: u16) -> u8 {
    match banks.len() {
        0 => 0xFF,
        len => banks[idx % len].0[addr as usize - 0xA000],
    }
}

/// Write to the byte that `read_ram` reads.
fn write_ram(banks: &mut [RamBank], idx: usize, addr: u16, byte: u8) {
    let len = banks.len();
    if len > 0 {
        banks[idx % len].0[addr as usize - 0xA000] = byte;
    }
}

impl Mbc1 {
    pub fn from_game_rom(rom: &[u8]) -> anyhow::Result<Self> {
        let rom_banks = rom_banks(rom)?;
        ensure!(
            rom_banks.len() <= 32,
            "MBC1 games over 512 KiB are not supported"
        );
        Ok(Mbc1 {
            rom_banks,
            ram_banks: empty_ram_banks(rom)?,
            rom_bank_idx: 1,
            ram_bank_idx: 0,
            ram_enable: false,
        })
    }
}

#[typetag::serde]
impl Cartridge for Mbc1 {
    fn read(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x3FFF => self.rom_banks[0][addr as usize],
            0x4000..=0x7FFF => {
                self.rom_banks[self.rom_bank_idx % self.rom_banks.len()][addr as usize - 0x4000]
            }
            0xA000..=0xBFFF => {
                if self.ram_enable {
                    read_ram(&self.ram_banks, self.ram_bank_idx, addr)
                } else {
                    0xFF
                }
            }

            _ => panic!("invalid cartridge read: {}", addr),
        }
    }

    fn write(&mut self, addr: u16, byte: u8) {
        match addr {
            0x0000..=0x1FFF => {
                self.ram_enable = byte & 0xF == 0xA;
            }
            0x2000..=0x3FFF => {
                let idx = byte & 0b0001_1111;
                self.rom_bank_idx = match idx {
                    0 => 1,
                    _ => idx as usize,
                };
            }
            0x4000..=0x5FFF => {
                let idx = byte & 0b0011;
                self.ram_bank_idx = idx as usize;
            }
            0x6000..=0x7FFF => {
                // TODO: bank mode select. We act as if mode 1 is always selected. In mode 0, a
                // cartridge with 32 KiB of RAM should use only its first RAM bank.
            }
            0xA000..=0xBFFF => {
                if self.ram_enable {
                    write_ram(&mut self.ram_banks, self.ram_bank_idx, addr, byte);
                }
            }
            _ => panic!("Illegal write to cartridge: {} <- {}", addr, byte),
        }
    }

    fn set_rom(&mut self, rom: &[u8]) -> anyhow::Result<()> {
        self.rom_banks = rom_banks(rom)?;
        Ok(())
    }
}

/// Either RAM/clock is disabled, or we have mapped in a ram bank, or we have mapped a clock register.
#[derive(Serialize, Deserialize)]
enum RamBankOrRtcSelect {
    Ram { idx: u8 },
    Seconds,
    Minutes,
    Hours,
    DayCounterLoBits,
    DayCounterHiBits,
}

/// Controls when the clock data is latched to the clock registers
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum LatchState {
    Latched,
    Staged,
}

#[derive(Debug, Serialize, Deserialize)]
struct RealTimeClockRegisters {
    seconds: u8,  // 0-59
    minutes: u8,  // 0-59
    hours: u8,    // 0-23
    days_low: u8, // Lower 8 bits of day counter
    days_hi_bit: bool,
    day_counter_carry: bool,
    // We use system time instead of Instant because Instant is opaque and not serializable.
    last_update_time: SystemTime,
}
impl RealTimeClockRegisters {
    fn update(&mut self) {
        let now = SystemTime::now();
        let elapsed = now
            .duration_since(self.last_update_time)
            .unwrap_or(Duration::ZERO)
            .as_secs();
        if elapsed == 0 {
            return;
        }
        self.last_update_time = now;

        // Update seconds, minutes, hours, and days
        let total_seconds = self.seconds as u64 + elapsed;
        self.seconds = (total_seconds % 60) as u8;

        let total_minutes = self.minutes as u64 + (total_seconds / 60);
        self.minutes = (total_minutes % 60) as u8;

        let total_hours = self.hours as u64 + (total_minutes / 60);
        self.hours = (total_hours % 24) as u8;

        let total_days = (if self.days_hi_bit { 256 } else { 0 } + self.days_low as u16) as u64
            + (total_hours / 24);

        // Check for day counter overflow (> 511 days)
        if total_days > 511 {
            self.day_counter_carry = true;
        }

        self.days_low = (total_days % 256) as u8;
        self.days_hi_bit = (total_days % 512) >= 256;
    }
}

#[derive(Serialize, Deserialize)]
pub struct Mbc3 {
    #[serde(skip)]
    rom_banks: Vec<RomBank>,
    rom_bank_idx: usize,
    ram_banks: Vec<RamBank>,
    enable_ram_and_rtc: bool,
    ram_bank_or_rtc_select: RamBankOrRtcSelect,
    clock_registers: RealTimeClockRegisters,
    latch_state: LatchState,
}

impl Mbc3 {
    pub fn from_game_rom(rom: &[u8]) -> anyhow::Result<Self> {
        let rom_banks = rom_banks(rom)?;
        ensure!(rom_banks.len() <= 128, "MBC3 can have up to 2 MiB of ROM");
        Ok(Mbc3 {
            rom_banks,
            rom_bank_idx: 1,
            ram_banks: empty_ram_banks(rom)?,
            ram_bank_or_rtc_select: RamBankOrRtcSelect::Ram { idx: 0 },
            clock_registers: RealTimeClockRegisters {
                seconds: 0,
                minutes: 0,
                hours: 0,
                days_low: 0,
                days_hi_bit: false,
                day_counter_carry: false,
                last_update_time: SystemTime::now(),
            },
            enable_ram_and_rtc: false,
            latch_state: LatchState::Latched,
        })
    }
}

#[typetag::serde]
impl Cartridge for Mbc3 {
    fn read(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x3FFF => self.rom_banks[0][addr as usize],
            0x4000..=0x7FFF => {
                self.rom_banks[self.rom_bank_idx % self.rom_banks.len()][addr as usize - 0x4000]
            }
            0xA000..=0xBFFF => {
                if self.enable_ram_and_rtc {
                    match self.ram_bank_or_rtc_select {
                        RamBankOrRtcSelect::Ram { idx } => {
                            read_ram(&self.ram_banks, idx as usize, addr)
                        }
                        RamBankOrRtcSelect::Seconds => self.clock_registers.seconds,
                        RamBankOrRtcSelect::Minutes => self.clock_registers.minutes,
                        RamBankOrRtcSelect::Hours => self.clock_registers.hours,
                        RamBankOrRtcSelect::DayCounterLoBits => self.clock_registers.days_low,
                        RamBankOrRtcSelect::DayCounterHiBits => {
                            let mut value = 0;
                            if self.clock_registers.days_hi_bit {
                                value |= 0x01;
                            }
                            if self.clock_registers.day_counter_carry {
                                value |= 0x80;
                            }
                            value
                        }
                    }
                } else {
                    0xFF
                }
            }
            _ => {
                todo!("BUG: Invalid read from mbc3 cartridge")
            }
        }
    }

    fn write(&mut self, addr: u16, byte: u8) {
        match addr {
            0x0000..=0x1FFF => match byte & 0xF {
                0xA => self.enable_ram_and_rtc = true,
                0x0 => self.enable_ram_and_rtc = false,
                _ => {}
            },
            0x2000..=0x3FFF => {
                let rom_bank_number = byte & 0x07F;
                self.rom_bank_idx = if rom_bank_number == 0 {
                    1
                } else {
                    rom_bank_number as usize
                };
            }
            0x4000..=0x5FFF => {
                self.ram_bank_or_rtc_select = match byte {
                    0x0..=0x3 => RamBankOrRtcSelect::Ram { idx: byte },
                    0x8 => RamBankOrRtcSelect::Seconds,
                    0x9 => RamBankOrRtcSelect::Minutes,
                    0xA => RamBankOrRtcSelect::Hours,
                    0xB => RamBankOrRtcSelect::DayCounterLoBits,
                    0xC => RamBankOrRtcSelect::DayCounterHiBits,
                    _ => {
                        // ignore other writes
                        return;
                    }
                };
            }
            0x6000..=0x7FFF => match byte {
                0x0 => self.latch_state = LatchState::Staged,
                0x1 if self.latch_state == LatchState::Staged => {
                    self.clock_registers.update();
                    self.latch_state = LatchState::Latched
                }
                _ => {}
            },
            0xA000..=0xBFFF => {
                if self.enable_ram_and_rtc {
                    match self.ram_bank_or_rtc_select {
                        RamBankOrRtcSelect::Ram { idx } => {
                            write_ram(&mut self.ram_banks, idx as usize, addr, byte);
                        }
                        // TODO: implement writes to clock register
                        RamBankOrRtcSelect::Seconds => {
                            self.clock_registers.seconds = byte % 60;
                        }
                        RamBankOrRtcSelect::Minutes => {
                            self.clock_registers.minutes = byte % 60;
                        }
                        RamBankOrRtcSelect::Hours => {
                            self.clock_registers.hours = byte % 24;
                        }
                        RamBankOrRtcSelect::DayCounterLoBits => {
                            self.clock_registers.days_low = byte;
                        }
                        RamBankOrRtcSelect::DayCounterHiBits => {
                            self.clock_registers.days_hi_bit = (byte & 0x01) != 0;
                            self.clock_registers.day_counter_carry = (byte & 0x80) != 0;
                        }
                    }
                }
            }
            _ => panic!("Illegal write to cartridge: {} <- {}", addr, byte),
        }
    }

    fn set_rom(&mut self, rom: &[u8]) -> anyhow::Result<()> {
        self.rom_banks = rom_banks(rom)?;
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct RamBank(#[serde(with = "BigArray")] pub [u8; 0x2000]);

#[cfg(test)]
mod tests {
    use crate::mmu::{Memory, Mmu};

    const MBC1: u8 = 0x03;
    const MBC3: u8 = 0x13;

    /// A ROM with 4 banks, each filled with its own number.
    fn rom(cartridge_type: u8, ram_size: u8) -> Vec<u8> {
        let mut rom: Vec<u8> = (0..4).flat_map(|bank| [bank; 0x4000]).collect();
        rom[0x147] = cartridge_type;
        rom[0x148] = 1; // 4 ROM banks
        rom[0x149] = ram_size;
        rom
    }

    #[test]
    fn bank_numbers_wrap_around() {
        for cartridge_type in [MBC1, MBC3] {
            let mut mmu = Mmu::new(&rom(cartridge_type, 2)).unwrap();
            for (bank, wrapped) in [(1, 1), (3, 3), (6, 2), (31, 3)] {
                mmu.write_byte(0x2000, bank);
                assert_eq!(mmu.read_byte(0x4000), wrapped);
            }
            // One RAM bank, so every bank number selects it.
            mmu.write_byte(0x0000, 0x0A);
            mmu.write_byte(0xA000, 42);
            mmu.write_byte(0x4000, 3);
            assert_eq!(mmu.read_byte(0xA000), 42);
        }
    }

    #[test]
    fn missing_ram_reads_ff() {
        for cartridge_type in [MBC1, MBC3] {
            let mut mmu = Mmu::new(&rom(cartridge_type, 0)).unwrap();
            mmu.write_byte(0x0000, 0x0A);
            mmu.write_byte(0xA000, 42);
            assert_eq!(mmu.read_byte(0xA000), 0xFF);
        }
    }

    #[test]
    fn bad_roms_are_errors() {
        let error = |rom: &[u8]| Mmu::new(rom).err().expect("an error").to_string();
        assert!(error(&[]).contains("too short"));
        assert!(error(&rom(MBC1, 0)[..0x8000]).contains("its header says 65536"));
        assert!(error(&rom(MBC1, 9)).contains("RAM size: 0x09"));
        assert!(error(&rom(0, 0)).contains("must be 32 KiB"));
        assert!(error(&rom(0x19, 0)).contains("MBC5"));
        assert!(error(&rom(0xFC, 0)).contains("cartridge type: 0xFC"));
    }
}
