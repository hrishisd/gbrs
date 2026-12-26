use opcode::Operand8;
use register_file::{Flag, Registers, R16};
use serde::{Deserialize, Serialize};

use crate::mmu::Memory;

mod opcode;
mod register_file;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImeState {
    Enabled,
    Disabled,
    PendingEnable,
}

#[derive(Serialize, Deserialize)]
pub struct Cpu<Mem: Memory> {
    pub regs: Registers,
    pub mmu: Mem,
    /// AKA, the `IME` flag.
    ///
    /// `IME` is the main switch to enable/disable all interrupts. `IE` is more granular, and enables/disables interrupts individually depending on which bits are set.
    pub ime: ImeState,
    pub is_halted: bool,
    print_cpu_logs: bool,
}

impl<Mem: Memory> Cpu<Mem> {
    pub fn new(mmu: Mem, print_cpu_logs: bool) -> Self {
        let mut cpu = Cpu {
            regs: Registers::create(),
            mmu,
            ime: ImeState::Disabled,
            is_halted: false,
            print_cpu_logs,
        };
        cpu.log_state();
        cpu
    }

    fn log_state(&mut self) {
        if self.print_cpu_logs {
            println!(
                "IME: {:?} HALTED: {:?}, IE: {:?}, IF: {:?}\nA:{:02X} F:{:02X} B:{:02X} C:{:02X} D:{:02X} E:{:02X} H:{:02X} L:{:02X} SP:{:04X} PC:{:04X} PCMEM:{:02X},{:02X},{:02X},{:02X}",
                self.ime, self.is_halted, self.mmu.interrupts_enabled(), self.mmu.interrupts_requested(), self.regs.a, self.regs.f, self.regs.b, self.regs.c, self.regs.d, self.regs.e, self.regs.h, self.regs.l, self.regs.sp, self.regs.pc, self.mmu.read_byte(self.regs.pc), self.mmu.read_byte(self.regs.pc+1), self.mmu.read_byte(self.regs.pc+2), self.mmu.read_byte(self.regs.pc+3));
        }
    }

    /// Fetch, decode, and execute a single instruction.
    ///
    /// Returns the number of master clock cycles (at 4 MiHz) that the instruction takes.
    /// E.g. executing the `NOP` instruction will return 4
    pub fn step(&mut self) -> u8 {
        let mut interrupt_cycles = 0;
        let pending = self.mmu.interrupts_requested() & self.mmu.interrupts_enabled();
        // Interrupts are declared, and so iterated, from highest to lowest priority.
        if let Some(interrupt) = pending.iter().next() {
            self.is_halted = false;
            if self.ime == ImeState::Enabled {
                self.ime = ImeState::Disabled;
                self.mmu.clear_requested_interrupt(interrupt);
                self.push_u16(self.regs.pc);
                self.regs.pc = 0x40 + 8 * interrupt as u16;
                self.mmu.step(20);
                interrupt_cycles = 20;
            }
        }

        // update ime state
        if self.ime == ImeState::PendingEnable {
            self.ime = ImeState::Enabled;
        }

        if self.is_halted {
            self.mmu.step(4);
            4
        } else {
            // execute opcode
            let opcode = self.mmu.read_byte(self.regs.pc);
            self.regs.pc = self.regs.pc.wrapping_add(1);
            let t_cycles = self.execute(opcode);
            assert!(t_cycles.is_multiple_of(4) && t_cycles <= 24, "Unexpected number of t-cycles during execution of opcode {opcode:x} execution: {t_cycles}");
            self.log_state();
            self.mmu.step(t_cycles);

            t_cycles + interrupt_cycles
        }
    }

    /// Execute a single instruction and return the number of system clock cycles (T-cycles) the instruction takes.
    ///
    /// Precondition: PC points to the next byte after the opcode of the instruction being executed.
    ///
    /// While evaluating the opcode, `execute` will advance PC if the instruction consists of more bytes than just the opcode.
    /// ref: https://gbdev.io/gb-opcodes//optables/
    fn execute(&mut self, opcode: u8) -> u8 {
        // Most opcodes have their operands in fixed bit positions:
        // bits 0-2 and 3-5 select an 8-bit operand, and bits 4-5 a 16-bit register.
        let src = Operand8::from_bits(opcode);
        let dest = Operand8::from_bits(opcode >> 3);
        let r16 = [R16::BC, R16::DE, R16::HL, R16::SP][(opcode >> 4 & 0b11) as usize];
        let stack_r16 = [R16::BC, R16::DE, R16::HL, R16::AF][(opcode >> 4 & 0b11) as usize];
        // Extra cycles for each access to memory through [HL]
        let src_cycles = if src == Operand8::RefHl { 4 } else { 0 };
        let dest_cycles = if dest == Operand8::RefHl { 4 } else { 0 };

        match opcode {
            // --- Misc / control instructions ---
            0x00 => 4,
            0x10 => self.stop(),
            0x27 => self.daa(),
            0x37 => self.scf(),
            0x2F => self.cpl(),
            0x3F => self.ccf(),
            0x76 => self.halt(),
            0xF3 => self.di(),
            0xFB => self.ei(),
            0xCB => {
                let opcode = self.fetch_imm8();
                self.execute_cb(opcode)
            }

            // --- 8-bit load instructions ---
            // LD r8,n8
            0x06 | 0x0E | 0x16 | 0x1E | 0x26 | 0x2E | 0x36 | 0x3E => {
                let imm = self.fetch_imm8();
                self.write_operand(dest, imm);
                8 + dest_cycles
            }
            // LD r8,r8
            0x40..=0x7F => {
                let val = self.read_operand(src);
                self.write_operand(dest, val);
                4 + src_cycles + dest_cycles
            }
            0x02 | 0x12 => self.ld_ref_r16_a(r16),
            0x0A | 0x1A => self.ld_a_ref_r16(r16),
            0x22 => self.ld_ref_hli_a(),
            0x32 => self.ld_ref_hld_a(),
            0x2A => self.ld_a_ref_hli(),
            0x3A => self.ld_a_ref_hld(),
            0xE0 => self.ldh_ref_a8_a(),
            0xF0 => self.ldh_a_ref_a8(),
            0xE2 => self.ldh_ref_c_a(),
            0xF2 => self.ldh_a_ref_c(),
            0xEA => self.ld_ref_n16_a(),
            0xFA => self.ld_a_ref_n16(),

            // --- 8-bit arithmetic/logical instructions ---
            // INC r8
            0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x34 | 0x3C => {
                let val = self.read_operand(dest);
                let result = self.alu_inc(val);
                self.write_operand(dest, result);
                4 + 2 * dest_cycles
            }
            // DEC r8
            0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x35 | 0x3D => {
                let val = self.read_operand(dest);
                let result = self.alu_dec(val);
                self.write_operand(dest, result);
                4 + 2 * dest_cycles
            }
            // ADD, ADC, SUB, SBC, AND, XOR, OR, CP A,r8
            0x80..=0xBF => {
                let val = self.read_operand(src);
                self.alu(opcode >> 3, val);
                4 + src_cycles
            }
            // The same operations with an immediate operand
            0xC6 | 0xCE | 0xD6 | 0xDE | 0xE6 | 0xEE | 0xF6 | 0xFE => {
                let imm = self.fetch_imm8();
                self.alu(opcode >> 3, imm);
                8
            }
            // RLCA, RRCA, RLA, RRA. Unlike the CB versions, these always clear Z.
            0x07 | 0x0F | 0x17 | 0x1F => {
                self.regs.a = self.alu_shift(opcode >> 3, self.regs.a);
                self.regs.set_flag(Flag::Z, false);
                4
            }

            // --- 16-bit instructions ---
            0x01 | 0x11 | 0x21 | 0x31 => self.ld_r16_n16(r16),
            0x03 | 0x13 | 0x23 | 0x33 => self.inc_r16(r16),
            0x0B | 0x1B | 0x2B | 0x3B => self.dec_r16(r16),
            0x09 | 0x19 | 0x29 | 0x39 => self.add_hl_r16(r16),
            0xC1 | 0xD1 | 0xE1 | 0xF1 => self.pop_r16(stack_r16),
            0xC5 | 0xD5 | 0xE5 | 0xF5 => self.push_r16(stack_r16),
            0x08 => self.ld_n16_sp(),
            0xE8 => self.add_sp_e8(),
            0xF8 => self.ld_hl_sp_e8(),
            0xF9 => self.ld_sp_hl(),

            // --- Jumps/calls ---
            0x18 => self.jr_cc_e8(true),
            0xC9 => self.ret(),
            0xD9 => self.reti(),
            0xC3 => self.jp_cc_n16(true),
            0xE9 => self.jp_hl(),
            0xCD => self.call_cc_n16(true),
            0x20 | 0x28 | 0x30 | 0x38 => self.jr_cc_e8(self.condition(opcode)),
            0xC0 | 0xC8 | 0xD0 | 0xD8 => self.ret_cc(self.condition(opcode)),
            0xC2 | 0xCA | 0xD2 | 0xDA => self.jp_cc_n16(self.condition(opcode)),
            0xC4 | 0xCC | 0xD4 | 0xDC => self.call_cc_n16(self.condition(opcode)),
            // The call address is the opcode with bits 0-2, 6 and 7 cleared
            0xC7 | 0xCF | 0xD7 | 0xDF | 0xE7 | 0xEF | 0xF7 | 0xFF => self.rst_vec(opcode & 0x38),

            0xD3 | 0xDB | 0xDD | 0xE3 | 0xE4 | 0xEB | 0xEC | 0xED | 0xF4 | 0xFC | 0xFD => {
                panic!("Instruction {opcode:X} is not supported on the game boy")
            }
        }
    }

    /// Execute an opcode that follows the 0xCB prefix.
    ///
    /// Bits 6-7 select the operation, bits 3-5 the bit number or shift, and bits 0-2 the operand.
    fn execute_cb(&mut self, opcode: u8) -> u8 {
        let operand = Operand8::from_bits(opcode);
        let bit = opcode >> 3 & 0b111;
        let val = self.read_operand(operand);
        let result = match opcode >> 6 {
            0b00 => self.alu_shift(bit, val),
            0b01 => {
                self.test_bit_u3(bit, val);
                return if operand == Operand8::RefHl { 12 } else { 8 };
            }
            0b10 => val & !(1 << bit),
            _ => val | 1 << bit,
        };
        self.write_operand(operand, result);
        if operand == Operand8::RefHl {
            16
        } else {
            8
        }
    }
}

#[cfg(test)]
mod test {
    use crate::mmu::{Memory, Mmu};
    use serde_big_array::BigArray;

    use super::{Cpu, ImeState};
    use enumset::EnumSet;
    use serde::{Deserialize, Serialize};
    use std::{
        fs,
        path::{self},
    };

    /// The built-in boot ROM must hand over to the cartridge at $0100.
    #[test]
    fn run_boot_rom() {
        let rom = include_bytes!("../roms/dmg-acid2.gb");
        let mut cpu = Cpu::new(Mmu::new(rom).unwrap(), false);
        for _ in 0..10_000_000 {
            if cpu.regs.pc == 0x100 {
                return;
            }
            cpu.step();
        }
        panic!("boot ROM did not reach $0100");
    }

    /// Pending interrupts are handled one at a time, in order of priority.
    #[test]
    fn interrupt_priority() {
        use crate::mmu::InterruptKind::{self, *};
        let mut cpu = Cpu::new(Mmu::new(&[0; 0x8000]).unwrap(), false);
        cpu.mmu.in_boot_rom = false;
        cpu.regs.sp = 0xFFFE;
        cpu.mmu.interrupts_enabled = EnumSet::all();
        cpu.mmu.interrupts_requested = EnumSet::all();
        for (kind, vector) in [
            (Vblank, 0x40),
            (LcdStat, 0x48),
            (Timer, 0x50),
            (Serial, 0x58),
            (Joypad, 0x60),
        ] {
            cpu.ime = ImeState::Enabled;
            let mut left: EnumSet<InterruptKind> = cpu.mmu.interrupts_requested;
            left.remove(kind);
            cpu.step();
            // The step also runs the NOP at the start of the handler.
            assert_eq!(cpu.regs.pc, vector + 1, "{kind:?}");
            assert_eq!(cpu.mmu.interrupts_requested, left);
        }
    }

    #[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
    struct Sm83State {
        #[serde(flatten)]
        cpu_state: CpuState,
        #[serde(rename = "ram")]
        ram_state: Vec<(u16, u8)>,
    }

    #[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
    struct CpuState {
        a: u8,
        b: u8,
        c: u8,
        d: u8,
        e: u8,
        f: u8,
        h: u8,
        l: u8,
        pc: u16,
        sp: u16,
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct Sm83TestCase {
        name: String,
        initial: Sm83State,
        #[serde(rename = "final")]
        terminal: Sm83State,
    }

    #[derive(Serialize, Deserialize)]
    struct ByteArrayMmu {
        #[serde(with = "BigArray")]
        memory: [u8; 0x10000],
    }

    impl ByteArrayMmu {
        fn new() -> Self {
            ByteArrayMmu {
                memory: [0; 0x10000],
            }
        }
    }

    impl Memory for ByteArrayMmu {
        fn read_byte(&self, addr: u16) -> u8 {
            self.memory[addr as usize]
        }

        fn write_byte(&mut self, addr: u16, byte: u8) {
            self.memory[addr as usize] = byte
        }

        fn step(&mut self, _t_cycles: u8) {}

        fn interrupts_enabled(&self) -> enumset::EnumSet<crate::mmu::InterruptKind> {
            EnumSet::empty()
        }
        fn interrupts_requested(&self) -> enumset::EnumSet<crate::mmu::InterruptKind> {
            EnumSet::empty()
        }
        fn clear_requested_interrupt(&mut self, _interrupt: crate::mmu::InterruptKind) {
            unimplemented!()
        }
    }

    #[test]
    fn sm83_per_instruction_test() {
        let test_dir = path::Path::new("tests/sm83/v1");
        let ignored_tests = [
            // STOP test
            "tests/sm83/v1/10.json",
            // HALT test
            "tests/sm83/v1/76.json",
        ];
        for entry in fs::read_dir(test_dir).unwrap() {
            let path = entry.unwrap().path();
            assert_eq!(
                path.extension().unwrap(),
                "json",
                "Unexpected file in sm83 tests directory: {:?}",
                path
            );
            if ignored_tests.contains(&path.display().to_string().as_str()) {
                continue;
            }
            let json = fs::read_to_string(&path).unwrap();
            let test_cases: Vec<Sm83TestCase> = serde_json::from_str(&json).unwrap();
            for case in test_cases {
                eprintln!(
                    "\n{:X?}\ninitial:\n\t{:X?}\nterminal:\n\t{:X?}",
                    case.name, case.initial, case.terminal
                );
                let mut cpu = Cpu::from_state(&case.initial);
                cpu.step();
                if let Err(err) = cpu.verify_state(&case.terminal) {
                    panic!(
                        "Test case '{}' in file '{}' failed: {}",
                        case.name,
                        path.display(),
                        err
                    );
                }
            }
        }
    }

    impl Cpu<ByteArrayMmu> {
        fn from_state(state: &Sm83State) -> Self {
            let mut cpu = Cpu::new(ByteArrayMmu::new(), false);
            cpu.mmu = ByteArrayMmu {
                memory: [0; 0x10000],
            };

            cpu.regs.a = state.cpu_state.a;
            cpu.regs.f = state.cpu_state.f;
            cpu.regs.b = state.cpu_state.b;
            cpu.regs.c = state.cpu_state.c;
            cpu.regs.d = state.cpu_state.d;
            cpu.regs.e = state.cpu_state.e;
            cpu.regs.h = state.cpu_state.h;
            cpu.regs.l = state.cpu_state.l;
            cpu.regs.pc = state.cpu_state.pc;
            cpu.regs.sp = state.cpu_state.sp;

            for &(addr, val) in &state.ram_state {
                eprintln!("Writing {addr:4X} <- {val:2X}");
                cpu.mmu.write_byte(addr, val);
            }
            cpu
        }

        fn verify_state(&self, expected: &Sm83State) -> Result<(), String> {
            if self.regs.a != expected.cpu_state.a {
                return Err(format!(
                    "Register A mismatch - got: {:02X}, expected: {:02X}",
                    self.regs.a, expected.cpu_state.a
                ));
            }
            if self.regs.f != expected.cpu_state.f {
                return Err(format!(
                    "Register F mismatch - got: {:02X}, expected: {:02X}",
                    self.regs.f, expected.cpu_state.f
                ));
            }
            if self.regs.b != expected.cpu_state.b {
                return Err(format!(
                    "Register B mismatch - got: {:02X}, expected: {:02X}",
                    self.regs.b, expected.cpu_state.b
                ));
            }
            if self.regs.c != expected.cpu_state.c {
                return Err(format!(
                    "Register C mismatch - got: {:02X}, expected: {:02X}",
                    self.regs.c, expected.cpu_state.c
                ));
            }
            if self.regs.d != expected.cpu_state.d {
                return Err(format!(
                    "Register D mismatch - got: {:02X}, expected: {:02X}",
                    self.regs.d, expected.cpu_state.d
                ));
            }
            if self.regs.e != expected.cpu_state.e {
                return Err(format!(
                    "Register E mismatch - got: {:02X}, expected: {:02X}",
                    self.regs.e, expected.cpu_state.e
                ));
            }
            if self.regs.h != expected.cpu_state.h {
                return Err(format!(
                    "Register H mismatch - got: {:02X}, expected: {:02X}",
                    self.regs.h, expected.cpu_state.h
                ));
            }
            if self.regs.l != expected.cpu_state.l {
                return Err(format!(
                    "Register L mismatch - got: {:02X}, expected: {:02X}",
                    self.regs.l, expected.cpu_state.l
                ));
            }
            if self.regs.pc != expected.cpu_state.pc {
                return Err(format!(
                    "PC mismatch - got: {:04X}, expected: {:04X}",
                    self.regs.pc, expected.cpu_state.pc
                ));
            }
            if self.regs.sp != expected.cpu_state.sp {
                return Err(format!(
                    "SP mismatch - got: {:04X}, expected: {:04X}",
                    self.regs.sp, expected.cpu_state.sp
                ));
            }
            for &(addr, expected_val) in &expected.ram_state {
                let actual_val = self.mmu.read_byte(addr);
                if actual_val != expected_val {
                    return Err(format!(
                        "RAM mismatch at {:04X} - got: {:02X}, expected: {:02X}",
                        addr, actual_val, expected_val
                    ));
                }
            }

            Ok(())
        }
    }
}
