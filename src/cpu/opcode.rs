use crate::mmu::Memory;

use super::{
    register_file::{Flag, R16},
    Cpu, ImeState,
};

/// The 8-bit operand selected by a 3-bit field of an opcode.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Operand8 {
    B,
    C,
    D,
    E,
    H,
    L,
    /// The byte in memory that HL points to
    RefHl,
    A,
}

impl Operand8 {
    /// Decode the lowest 3 bits.
    pub fn from_bits(bits: u8) -> Self {
        use Operand8::*;
        [B, C, D, E, H, L, RefHl, A][(bits & 0b111) as usize]
    }
}

/// Implementation of the unique types of cpu instructions.
///
/// Each function simulates the execution of an instruction and returns the number of T-cycles it takes. e.g. [Cpu::nop] returns 4.
impl<M: Memory> Cpu<M> {
    // --- utility functions ---
    /// Fetch the 8-bit immediate that follows the opcode, and advance PC.
    pub fn fetch_imm8(&mut self) -> u8 {
        let res = self.mmu.read_byte(self.regs.pc);
        self.regs.pc = self.regs.pc.wrapping_add(1);
        res
    }

    /// Fetch the 16-bit immediate that follows the opcode, and advance PC.
    fn fetch_imm16(&mut self) -> u16 {
        let res = self.mmu.read_word(self.regs.pc);
        self.regs.pc = self.regs.pc.wrapping_add(2);
        res
    }

    /// Pushes the word on to the stack in little-endian order (the lower-order byte is at the lower address).
    pub fn push_u16(&mut self, word: u16) {
        let [lo, hi] = word.to_le_bytes();
        self.regs.sp = self.regs.sp.wrapping_sub(1);
        self.mmu.write_byte(self.regs.sp, hi);
        self.regs.sp = self.regs.sp.wrapping_sub(1);
        self.mmu.write_byte(self.regs.sp, lo);
    }

    fn pop_u16(&mut self) -> u16 {
        let lo = self.mmu.read_byte(self.regs.sp);
        self.regs.sp = self.regs.sp.wrapping_add(1);
        let hi = self.mmu.read_byte(self.regs.sp);
        self.regs.sp = self.regs.sp.wrapping_add(1);
        u16::from_le_bytes([lo, hi])
    }

    /// Evaluate the condition (NZ, Z, NC or C) in bits 3-4 of an opcode.
    pub fn condition(&self, opcode: u8) -> bool {
        match opcode >> 3 & 0b11 {
            0 => !self.regs.flag(Flag::Z),
            1 => self.regs.flag(Flag::Z),
            2 => !self.regs.flag(Flag::C),
            _ => self.regs.flag(Flag::C),
        }
    }

    pub fn read_operand(&self, operand: Operand8) -> u8 {
        match operand {
            Operand8::B => self.regs.b,
            Operand8::C => self.regs.c,
            Operand8::D => self.regs.d,
            Operand8::E => self.regs.e,
            Operand8::H => self.regs.h,
            Operand8::L => self.regs.l,
            Operand8::RefHl => self.mmu.read_byte(self.regs.hl()),
            Operand8::A => self.regs.a,
        }
    }

    pub fn write_operand(&mut self, operand: Operand8, val: u8) {
        match operand {
            Operand8::B => self.regs.b = val,
            Operand8::C => self.regs.c = val,
            Operand8::D => self.regs.d = val,
            Operand8::E => self.regs.e = val,
            Operand8::H => self.regs.h = val,
            Operand8::L => self.regs.l = val,
            Operand8::RefHl => self.mmu.write_byte(self.regs.hl(), val),
            Operand8::A => self.regs.a = val,
        }
    }

    /// Do the arithmetic operation selected by the lowest 3 bits of `op` on A and `x`.
    pub fn alu(&mut self, op: u8, x: u8) {
        let carry = self.regs.flag(Flag::C);
        match op & 0b111 {
            0 => self.alu_add(x, false),
            1 => self.alu_add(x, carry),
            2 => self.alu_sub(x, false),
            3 => self.alu_sub(x, carry),
            4 => self.alu_and(x),
            5 => self.alu_xor(x),
            6 => self.alu_or(x),
            _ => self.alu_cp(x),
        }
    }

    /// Do the shift or rotation selected by the lowest 3 bits of `op`.
    pub fn alu_shift(&mut self, op: u8, val: u8) -> u8 {
        match op & 0b111 {
            0 => self.alu_rlc(val),
            1 => self.alu_rrc(val),
            2 => self.alu_rl(val),
            3 => self.alu_rr(val),
            4 => self.alu_sla(val),
            5 => self.alu_sra(val),
            6 => self.swap_byte(val),
            _ => self.alu_srl(val),
        }
    }

    // --- 8-bit Arithmetic and Logic Instructions

    /// Add the value and carry bit to A, and set flags accordingly
    fn alu_add(&mut self, x: u8, carry: bool) {
        use Flag::*;
        let carry = carry as u8;
        let a = self.regs.a;
        let result = a.wrapping_add(x).wrapping_add(carry);

        self.regs.set_flag(Z, result == 0);
        self.regs.set_flag(N, false);
        self.regs
            .set_flag(C, (a as u16 + x as u16 + carry as u16) > (u8::MAX as u16));
        self.regs
            .set_flag(H, (a & 0x0F) + (x & 0x0F) + carry > 0x0F);
        self.regs.a = result;
    }

    /// AND the value with A, and set flags
    fn alu_and(&mut self, x: u8) {
        use Flag::*;
        self.regs.a &= x;
        self.regs.set_flag(Z, self.regs.a == 0);
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, true);
        self.regs.set_flag(C, false);
    }

    /// Subtract the carry flag and y from A, set flags accordingly, and return the result
    fn alu_sub(&mut self, x: u8, carry: bool) {
        use Flag::*;
        let a = self.regs.a;
        let result = a.wrapping_sub(x).wrapping_sub(carry as u8);
        self.regs.set_flag(Z, result == 0);
        self.regs.set_flag(N, true);
        self.regs
            .set_flag(H, (a & 0x0F) < ((x & 0x0F) + carry as u8));
        self.regs.set_flag(C, x as u16 + carry as u16 > a as u16);
        self.regs.a = result;
    }

    /// Subtract the value from A and set flags accordingly, but don't store the result. This is useful for ComParing values
    fn alu_cp(&mut self, x: u8) {
        let prev_val = self.regs.a;
        self.alu_sub(x, false);
        self.regs.a = prev_val;
    }

    /// Decrements the value by 1, sets flags, and returns the result
    pub fn alu_dec(&mut self, x: u8) -> u8 {
        use Flag::*;
        let result = x.wrapping_sub(1);
        self.regs.set_flag(Z, result == 0);
        self.regs.set_flag(N, true);
        self.regs.set_flag(H, (x & 0x0F) == 0);
        result
    }

    /// Increments the value, sets flags, and returns the result
    pub fn alu_inc(&mut self, val: u8) -> u8 {
        use Flag::*;
        let result = val.wrapping_add(1);
        self.regs.set_flag(Z, result == 0);
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, val & 0x0F == 0x0F);
        result
    }

    /// ORs register A with the 8-bit value, and sets flags
    fn alu_or(&mut self, x: u8) {
        use Flag::*;
        self.regs.a |= x;
        self.regs.set_flag(Z, self.regs.a == 0);
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, false);
        self.regs.set_flag(C, false);
    }

    /// XORs A with the value, and sets flags
    fn alu_xor(&mut self, x: u8) {
        use Flag::*;
        self.regs.a ^= x;
        self.regs.set_flag(Z, self.regs.a == 0);
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, false);
        self.regs.set_flag(C, false);
    }

    // --- 16-bit Arithmetic Instructions ---

    /// ADD HL,r16
    pub fn add_hl_r16(&mut self, reg: R16) -> u8 {
        use Flag::*;
        let hl = self.regs.hl();
        let val = self.regs.r16(reg);
        let result = hl.wrapping_add(val);

        self.regs.set_flag(N, false);
        self.regs.set_flag(C, hl > 0xFFFF - val);
        // set half-carry if overflow from bit 11
        let mask = 0x0FFF;
        self.regs.set_flag(H, (hl & mask) + (val & mask) > mask);

        self.regs.set_hl(result);
        8
    }

    /// DEC r16
    pub fn dec_r16(&mut self, reg: R16) -> u8 {
        self.regs.set_r16(reg, self.regs.r16(reg).wrapping_sub(1));
        8
    }

    /// INC r16
    pub fn inc_r16(&mut self, reg: R16) -> u8 {
        self.regs.set_r16(reg, self.regs.r16(reg).wrapping_add(1));
        8
    }

    // --- Bit Operations Instructions ---

    /// Test bit u3 in register r8, set the zero flag if bit not set.
    pub fn test_bit_u3(&mut self, u3: u8, val: u8) {
        use Flag::*;
        let bit = (val >> u3) & 1;
        self.regs.set_flag(Z, bit == 0);
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, true);
    }

    /// Swap the upper 4 bits of the byte and the lower 4 ones. Set flags accordingly.
    fn swap_byte(&mut self, val: u8) -> u8 {
        use Flag::*;
        let lower = val & 0xF;
        let upper = val & 0xF0;
        let res = (lower << 4) | (upper >> 4);
        self.regs.set_flag(Z, res == 0);
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, false);
        self.regs.set_flag(C, false);
        res
    }

    // --- Bit Shift Instructions ---

    /// Rotate bits left, through the carry flag, setting flags appropriately.
    ///
    /// ```text
    ///   ┏━ Flags ━┓ ┏━━━━━━━ u8 ━━━━━━┓
    /// ┌─╂─   C   ←╂─╂─ b7 ← ... ← b0 ←╂─┐
    /// │ ┗━━━━━━━━━┛ ┗━━━━━━━━━━━━━━━━━┛ │
    /// └─────────────────────────────────┘
    /// ```
    fn alu_rl(&mut self, val: u8) -> u8 {
        use Flag::*;
        let res = (val << 1) | (self.regs.flag(C) as u8);
        self.regs.set_flag(Z, res == 0);
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, false);
        self.regs.set_flag(C, val & 0x80 != 0);
        res
    }

    /// Rotate left, setting flags appropriately
    ///
    /// ```text
    /// ┏━ Flags ━┓   ┏━━━━━━━ u8 ━━━━━━┓
    /// ┃    C   ←╂─┬─╂─ b7 ← ... ← b0 ←╂─┐
    /// ┗━━━━━━━━━┛ │ ┗━━━━━━━━━━━━━━━━━┛ │
    ///             └─────────────────────┘
    /// ```
    pub fn alu_rlc(&mut self, val: u8) -> u8 {
        use Flag::*;
        let res = val.rotate_left(1);
        self.regs.set_flag(Z, res == 0);
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, false);
        self.regs.set_flag(C, val & 0x80 != 0);
        res
    }

    /// Rotate bits right, through the carry flag, setting flags appropriately.
    ///
    /// ```text
    ///   ┏━━━━━━━ u8 ━━━━━━┓ ┏━ Flags ━┓
    /// ┌─╂→ b7 → ... → b0 ─╂─╂→   C   ─╂─┐
    /// │ ┗━━━━━━━━━━━━━━━━━┛ ┗━━━━━━━━━┛ │
    /// └─────────────────────────────────┘
    /// ```
    pub fn alu_rr(&mut self, val: u8) -> u8 {
        use Flag::*;
        let res = (val >> 1) | ((self.regs.flag(C) as u8) << 7);
        self.regs.set_flag(Z, res == 0);
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, false);
        self.regs.set_flag(C, val & 0x01 == 1);
        res
    }

    /// Rotate right, setting flags appropriately
    ///
    /// ```text
    ///   ┏━━━━━━━ u8 ━━━━━━┓   ┏━ Flags ━┓
    /// ┌─╂→ b7 → ... → b0 ─╂─┬─╂→   C    ┃
    /// │ ┗━━━━━━━━━━━━━━━━━┛ │ ┗━━━━━━━━━┛
    /// └─────────────────────┘
    /// ```
    pub fn alu_rrc(&mut self, val: u8) -> u8 {
        use Flag::*;
        let res = val.rotate_right(1);
        self.regs.set_flag(Z, res == 0);
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, false);
        self.regs.set_flag(C, val & 0x01 == 1);
        res
    }

    /// Shift left arithmetically, setting flags appropriately
    ///
    ///```text
    /// ┏━ Flags ━┓ ┏━━━━━━━ u8 ━━━━━━┓
    /// ┃    C   ←╂─╂─ b7 ← ... ← b0 ←╂─ 0
    /// ┗━━━━━━━━━┛ ┗━━━━━━━━━━━━━━━━━┛
    /// ```
    fn alu_sla(&mut self, val: u8) -> u8 {
        use Flag::*;
        let res = val << 1;
        self.regs.set_flag(Z, res == 0);
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, false);
        self.regs.set_flag(C, val & 0x80 != 0);
        res
    }

    /// Shift right arithmetically, setting flags appropriately.
    ///
    /// `b7` remains unchanged.
    ///
    ///```text
    /// ┏━━━━━━ u8 ━━━━━━┓ ┏━ Flags ━┓
    /// ┃ b7 → ... → b0 ─╂─╂→   C    ┃
    /// ┗━━━━━━━━━━━━━━━━┛ ┗━━━━━━━━━┛
    /// ```
    fn alu_sra(&mut self, val: u8) -> u8 {
        use Flag::*;
        let res = val >> 1 | (val & 0x80);
        self.regs.set_flag(Z, res == 0);
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, false);
        self.regs.set_flag(C, val & 0x01 == 1);
        res
    }

    /// Shift right logically, setting flags appropriately.
    ///
    ///```text
    ///    ┏━━━━━━━ u8 ━━━━━━┓ ┏━ Flags ━┓
    /// 0 ─╂→ b7 → ... → b0 ─╂─╂→   C    ┃
    ///    ┗━━━━━━━━━━━━━━━━━┛ ┗━━━━━━━━━┛
    /// ```
    fn alu_srl(&mut self, val: u8) -> u8 {
        use Flag::*;
        let res = val >> 1;
        self.regs.set_flag(Z, res == 0);
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, false);
        self.regs.set_flag(C, val & 0x01 == 1);
        res
    }

    // --- Load Instructions ---

    /// LD r16,n16
    pub fn ld_r16_n16(&mut self, r: R16) -> u8 {
        let word = self.fetch_imm16();
        self.regs.set_r16(r, word);
        12
    }

    /// LD \[r16\],A
    pub fn ld_ref_r16_a(&mut self, reg: R16) -> u8 {
        self.mmu.write_byte(self.regs.r16(reg), self.regs.a);
        8
    }

    /// LD \[n16\],A
    pub fn ld_ref_n16_a(&mut self) -> u8 {
        let addr = self.fetch_imm16();
        self.mmu.write_byte(addr, self.regs.a);
        16
    }

    /// LDH \[n16\],A
    ///
    /// Also encoded as LD \[$FF00+n8\],A
    pub fn ldh_ref_a8_a(&mut self) -> u8 {
        let offset = self.fetch_imm8();
        let addr = 0xFF00 + offset as u16;
        self.mmu.write_byte(addr, self.regs.a);
        12
    }

    /// LDH \[C\],A
    ///
    /// Also encoded as LD \[$FF00+C\], A
    pub fn ldh_ref_c_a(&mut self) -> u8 {
        let addr = 0xFF00 + (self.regs.c as u16);
        self.mmu.write_byte(addr, self.regs.a);
        8
    }

    /// LD A,\[r16\]
    pub fn ld_a_ref_r16(&mut self, reg: R16) -> u8 {
        self.regs.a = self.mmu.read_byte(self.regs.r16(reg));
        8
    }

    /// LD A,\[n16\]
    pub fn ld_a_ref_n16(&mut self) -> u8 {
        let addr = self.fetch_imm16();
        self.regs.a = self.mmu.read_byte(addr);
        16
    }

    /// LDH A,\[n16\]
    ///
    /// Also expressed as LD A,[$FF00+n8]
    pub fn ldh_a_ref_a8(&mut self) -> u8 {
        let offset = self.fetch_imm8();
        let addr = 0xFF00 + offset as u16;
        self.regs.a = self.mmu.read_byte(addr);
        12
    }

    /// LDH A,\[C\]
    ///
    /// Also expressed as LD A,[$FF00+$C]
    pub fn ldh_a_ref_c(&mut self) -> u8 {
        let addr = 0xFF00 + self.regs.c as u16;
        self.regs.a = self.mmu.read_byte(addr);
        8
    }

    /// LD \[HLI\],A
    pub fn ld_ref_hli_a(&mut self) -> u8 {
        self.ld_ref_r16_a(R16::HL);
        self.regs.set_hl(self.regs.hl().wrapping_add(1));
        8
    }

    /// LD \[HLD\],A
    pub fn ld_ref_hld_a(&mut self) -> u8 {
        self.ld_ref_r16_a(R16::HL);
        self.regs.set_hl(self.regs.hl().wrapping_sub(1));
        8
    }

    /// LD A,\[HLI\]
    pub fn ld_a_ref_hli(&mut self) -> u8 {
        self.ld_a_ref_r16(R16::HL);
        self.regs.set_hl(self.regs.hl().wrapping_add(1));
        8
    }

    /// LD A,\[HLD\]
    pub fn ld_a_ref_hld(&mut self) -> u8 {
        self.ld_a_ref_r16(R16::HL);
        self.regs.set_hl(self.regs.hl().wrapping_sub(1));
        8
    }

    // --- Jumps and Subroutines ---

    /// CALL n16
    pub fn call_n16(&mut self) -> u8 {
        let jump_addr = self.fetch_imm16();
        self.push_u16(self.regs.pc);
        self.regs.pc = jump_addr;
        24
    }

    /// CALL cc,n16
    pub fn call_cc_n16(&mut self, cond: bool) -> u8 {
        let jump_addr = self.fetch_imm16();
        if cond {
            self.push_u16(self.regs.pc);
            self.regs.pc = jump_addr;
            24
        } else {
            12
        }
    }

    /// JP HL
    pub fn jp_hl(&mut self) -> u8 {
        self.regs.pc = self.regs.hl();
        4
    }

    /// JP n16
    pub fn jp_n16(&mut self) -> u8 {
        let addr = self.fetch_imm16();
        self.regs.pc = addr;
        16
    }

    /// JP cc,n16
    pub fn jp_cc_n16(&mut self, cond: bool) -> u8 {
        let addr = self.fetch_imm16();
        if cond {
            self.regs.pc = addr;
            16
        } else {
            12
        }
    }

    /// JR e8
    ///
    /// Relative Jump to address n16.
    /// The address is encoded as a signed 8-bit offset from the address immediately following the JR instruction, so the target address n16 must be between -128 and 127 bytes away.
    pub fn jr_e8(&mut self) -> u8 {
        let offset = self.fetch_imm8() as i8;
        self.regs.pc = (self.regs.pc as i16).wrapping_add(offset as i16) as u16;
        12
    }

    /// JR cc,n16
    pub fn jr_cc_e8(&mut self, cond: bool) -> u8 {
        let offset = self.fetch_imm8() as i8;
        if cond {
            self.regs.pc = (self.regs.pc as i16 + offset as i16) as u16;
            12
        } else {
            8
        }
    }

    /// RET
    pub fn ret(&mut self) -> u8 {
        self.regs.pc = self.pop_u16();
        16
    }

    /// RET cc
    pub fn ret_cc(&mut self, cond: bool) -> u8 {
        if cond {
            self.regs.pc = self.pop_u16();
            20
        } else {
            8
        }
    }

    /// RETI
    pub fn reti(&mut self) -> u8 {
        self.regs.pc = self.pop_u16();
        self.ime = ImeState::Enabled;
        16
    }

    /// RST vec
    pub fn rst_vec(&mut self, vec: u8) -> u8 {
        self.push_u16(self.regs.pc);
        self.regs.pc = vec as u16;
        16
    }

    // --- Stack Operations Instructions ---

    /// Add the signed value and SP, return the result, and set flags
    fn alu_add_sp_e8(&mut self, offset: i8) -> u16 {
        use Flag::*;
        let sp = self.regs.sp;
        let result = sp.wrapping_add(offset as i16 as u16);
        self.regs.set_flag(Z, false);
        self.regs.set_flag(N, false);

        let unsigned_offset = offset as u8;
        self.regs
            .set_flag(H, (sp & 0x0F) as u8 + (unsigned_offset & 0x0F) > 0x0F);
        self.regs
            .set_flag(C, (sp & 0xFF) + (unsigned_offset as u16 & 0xFF) > 0xFF);
        result
    }

    /// ADD SP,e8
    pub fn add_sp_e8(&mut self) -> u8 {
        let offset = self.fetch_imm8() as i8;
        self.regs.sp = self.alu_add_sp_e8(offset);
        16
    }

    /// LD [n16],SP
    pub fn ld_n16_sp(&mut self) -> u8 {
        let addr = self.fetch_imm16();
        let [lo, hi] = self.regs.sp.to_le_bytes();
        self.mmu.write_byte(addr, lo);
        self.mmu.write_byte(addr + 1, hi);
        20
    }

    /// LD HL,SP+e8
    pub fn ld_hl_sp_e8(&mut self) -> u8 {
        let offset = self.fetch_imm8() as i8;
        let word = self.alu_add_sp_e8(offset);
        self.regs.set_hl(word);
        12
    }

    /// LD SP,HL
    pub fn ld_sp_hl(&mut self) -> u8 {
        self.regs.sp = self.regs.hl();
        8
    }

    /// POP r16
    pub fn pop_r16(&mut self, reg: R16) -> u8 {
        let word = self.pop_u16();
        self.regs.set_r16(reg, word);
        if reg == R16::AF {
            self.regs.f &= 0xF0; // lower 4 bits of F are always 0
        }
        12
    }

    /// PUSH r16
    pub fn push_r16(&mut self, reg: R16) -> u8 {
        self.push_u16(self.regs.r16(reg));
        16
    }

    // --- Miscellaneous Instructions ---

    /// Complement carry flag
    pub fn ccf(&mut self) -> u8 {
        use Flag::{C, H, N};
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, false);
        self.regs.set_flag(C, !self.regs.flag(C));
        4
    }

    /// Complement accumulator
    pub fn cpl(&mut self) -> u8 {
        use Flag::{H, N};
        self.regs.a = !self.regs.a;
        self.regs.set_flag(N, true);
        self.regs.set_flag(H, true);
        4
    }

    /// Decimal adjust accumulator to get a correct BCD representation after an arithmetic instruction.
    pub fn daa(&mut self) -> u8 {
        // ref: https://ehaskins.com/2018-01-30%20Z80%20DAA/
        use Flag::*;
        let mut a = self.regs.a;
        let mut adjust = 0;
        let mut carry = self.regs.flag(C);

        if self.regs.flag(H) || (!self.regs.flag(N) && (a & 0x0F) > 9) {
            adjust |= 0x06;
        }
        if self.regs.flag(C) || (!self.regs.flag(N) && a > 0x99) {
            adjust |= 0x60;
            carry = true;
        }

        if self.regs.flag(N) {
            a = a.wrapping_sub(adjust);
        } else {
            a = a.wrapping_add(adjust);
        }

        self.regs.a = a;
        self.regs.set_flag(Z, self.regs.a == 0);
        self.regs.set_flag(H, false);
        self.regs.set_flag(C, carry);
        4
    }

    pub fn di(&mut self) -> u8 {
        self.ime = ImeState::Disabled;
        4
    }

    pub fn ei(&mut self) -> u8 {
        self.ime = ImeState::PendingEnable;
        4
    }

    pub fn halt(&mut self) -> u8 {
        // understand and implement the halt bug
        self.is_halted = true;
        4
    }

    /// Set carry flag.
    pub fn scf(&mut self) -> u8 {
        use Flag::{C, H, N};
        self.regs.set_flag(N, false);
        self.regs.set_flag(H, false);
        self.regs.set_flag(C, true);
        4
    }

    pub fn stop(&mut self) -> u8 {
        // Stop must be followed by an additional byte that is ignored by the CPU
        self.fetch_imm8();
        panic!("STOP");
        // 4
    }
}

#[cfg(test)]
mod tests {
    use proptest::{prop_assert_eq, proptest};
    static FAKE_ROM: [u8; 0x8000] = [0; 0x8000];

    use crate::{
        cpu::{register_file::Flag, Cpu, ImeState},
        mmu::Mmu,
    };

    #[test]
    /// EI sets the IME register, but the effect is only visible after the instruction following EI is executed
    ///
    /// EI followed by DI, should not set the IME
    fn test_ime_update() {
        use ImeState::*;
        // Program is
        let mut program = [0; 0x8000];
        program[0] = 0xFB;
        // let program = [0xFB,0..;0x8000];
        // EI
        // NOP
        // NOP
        // ...
        let mut cpu = Cpu::new(Mmu::new(&program), false);
        cpu.mmu.in_boot_rom = false;
        assert_eq!(cpu.ime, Disabled);
        cpu.step();
        // ime should still be false
        assert_eq!(cpu.ime, PendingEnable);
        cpu.step();
        // IME should be set now:
        assert_eq!(cpu.ime, Enabled);
        cpu.step();
        assert_eq!(cpu.ime, Enabled);
    }

    #[test]
    /// EI sets the IME register, but the effect is only visible after the instruction following EI is executed. If the following instruction is DI, IME will remain unset
    fn ei_di_unset_ime() {
        use ImeState::*;
        let mut program = [0x00; 0x8000];
        program[0] = 0xFB;
        program[1] = 0xF3;
        // Program is
        // EI
        // DI
        // NOP
        let mut cpu = Cpu::new(Mmu::new(&program), false);
        cpu.mmu.in_boot_rom = false;
        assert_eq!(cpu.ime, Disabled);
        cpu.step();
        // ime should be pending
        assert_eq!(cpu.ime, PendingEnable);
        cpu.step();
        assert_eq!(cpu.ime, Disabled);
        cpu.step();
        assert_eq!(cpu.ime, Disabled);
    }

    proptest! {
        #[test]
        fn sub_a_a(a: u8, init_flags: bool) {
            use Flag::*;
            let mut cpu= Cpu::new(Mmu::new(&FAKE_ROM), false);
            for flag in [Z, N, H, C] {
                cpu.regs.set_flag(flag, init_flags);
            }
            cpu.regs.a = a;
            cpu.execute(0x97);
            prop_assert_eq!(cpu.regs.a, 0);
            prop_assert_eq!(cpu.regs.flag(Z), true);
            prop_assert_eq!(cpu.regs.flag(N), true);
            prop_assert_eq!(cpu.regs.flag(H), false);
            prop_assert_eq!(cpu.regs.flag(C), false);
        }

        #[test]
        fn xor_a_a(a: u8, init_flags: bool) {
            use Flag::*;
            let mut cpu= Cpu::new(Mmu::new(&FAKE_ROM),false);
            for flag in [Z, N, H, C] {
                cpu.regs.set_flag(flag, init_flags);
            }
            cpu.regs.a = a;
            cpu.execute(0xAF);
            prop_assert_eq!(cpu.regs.a, 0);
            prop_assert_eq!(cpu.regs.flag(Z), true);
            prop_assert_eq!(cpu.regs.flag(N), false);
            prop_assert_eq!(cpu.regs.flag(H), false);
            prop_assert_eq!(cpu.regs.flag(C), false);
        }

        #[test]
        fn or_a_a(a: u8, init_flags: bool) {
            use Flag::*;
            let mut cpu= Cpu::new(Mmu::new(&FAKE_ROM), false);
            for flag in [Z, N, H, C] {
                cpu.regs.set_flag(flag, init_flags);
            }
            cpu.regs.a = a;
            cpu.execute(0xB7);
            prop_assert_eq!(cpu.regs.a, a);
            prop_assert_eq!(cpu.regs.flag(Z), a == 0);
            prop_assert_eq!(cpu.regs.flag(N), false);
            prop_assert_eq!(cpu.regs.flag(H), false);
            prop_assert_eq!(cpu.regs.flag(C), false);
        }

        #[test]
        fn and_a_a(a: u8, init_flags: bool) {
            use Flag::*;
            let mut cpu= Cpu::new(Mmu::new(&FAKE_ROM), false);
            for flag in [Z, N, H, C] {
                cpu.regs.set_flag(flag, init_flags);
            }
            cpu.regs.a = a;
            cpu.execute(0xA7);
            prop_assert_eq!(cpu.regs.a, a);
            prop_assert_eq!(cpu.regs.flag(Z), a==0);
            prop_assert_eq!(cpu.regs.flag(N), false);
            prop_assert_eq!(cpu.regs.flag(H), true);
            prop_assert_eq!(cpu.regs.flag(C), false);
        }

        #[test]
        fn cp_a_a(a: u8, init_flags: bool) {
            use Flag::*;
            let mut cpu= Cpu::new(Mmu::new(&FAKE_ROM),false);
            for flag in [Z, N, H, C] {
                cpu.regs.set_flag(flag, init_flags);
            }
            cpu.regs.a = a;
            cpu.execute(0xBF);
            prop_assert_eq!(cpu.regs.a, a);
            prop_assert_eq!(cpu.regs.flag(Z), true);
            prop_assert_eq!(cpu.regs.flag(N), true);
            prop_assert_eq!(cpu.regs.flag(H), false);
            prop_assert_eq!(cpu.regs.flag(C), false);
        }
    }
}
