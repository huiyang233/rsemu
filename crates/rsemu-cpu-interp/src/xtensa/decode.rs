//! Xtensa LX6 / LX7 instruction decoder (16-bit narrow and 24-bit core/window/FPU/bool).

use crate::fast_mem::FastMem;

/// Exact Xtensa `B4CONST` immediate lookup table for `BEQI`/`BNEI`/`BLTI`/`BGEI`.
pub(crate) const B4CONST: [i32; 16] = [-1, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 16, 32, 64, 128, 256];

/// Exact Xtensa `B4CONSTU` immediate lookup table for `BLTUI`/`BGEUI`.
pub(crate) const B4CONSTU: [u32; 16] = [
    32768, 65536, 2, 3, 4, 5, 6, 7, 8, 10, 12, 16, 32, 64, 128, 256,
];

/// Decoded Xtensa instruction fields.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RawInsn {
    pub raw: u32,
    pub len: u8,
    pub op0: u8,
    pub op1: u8,
    pub op2: u8,
    pub r: u8,
    pub s: u8,
    pub t: u8,
}

impl RawInsn {
    #[inline(always)]
    pub(crate) fn imm8(self) -> u32 {
        (self.raw >> 16) & 0xFF
    }

    #[inline(always)]
    pub(crate) fn imm8_s(self) -> i32 {
        ((self.raw >> 16) as u8 as i8) as i32
    }

    #[inline(always)]
    pub(crate) fn imm12(self) -> u16 {
        ((self.raw >> 12) & 0xFFF) as u16
    }

    #[inline(always)]
    pub(crate) fn imm12_s(self) -> i32 {
        (((self.raw >> 12) as i32) << 20) >> 20
    }

    #[inline(always)]
    pub(crate) fn imm12_movi(self) -> i32 {
        let v = ((u32::from(self.s) << 8) | self.imm8()) as i32;
        (v << 20) >> 20
    }

    #[inline(always)]
    pub(crate) fn imm16(self) -> u32 {
        (self.raw >> 8) & 0xFFFF
    }

    #[inline(always)]
    pub(crate) fn offset18_s(self) -> i32 {
        (((self.raw >> 6) as i32) << 14) >> 14
    }

    #[inline(always)]
    pub(crate) fn sr(self) -> u8 {
        ((self.raw >> 8) & 0xFF) as u8
    }

    #[inline(always)]
    pub(crate) fn ur_rur(self) -> u8 {
        ((self.s & 0xF) << 4) | (self.t & 0xF)
    }

    #[inline(always)]
    pub(crate) fn ur_wur(self) -> u8 {
        ((self.r & 0xF) << 4) | (self.s & 0xF)
    }
}

/// Fetches a 16-bit narrow or 24-bit wide Xtensa instruction at `pc`.
#[inline]
pub(crate) fn fetch_insn(mem: &FastMem, pc: u32) -> Option<RawInsn> {
    let b0 = mem.fast_load_u8(pc)?;
    let b1 = mem.fast_load_u8(pc.wrapping_add(1))?;
    let op0 = (b0 & 0xF) as u8;
    if (op0 & 0x8) != 0 {
        let raw = b0 | (b1 << 8);
        Some(RawInsn {
            raw,
            len: 2,
            op0,
            op1: 0,
            op2: 0,
            r: ((raw >> 12) & 0xF) as u8,
            s: ((raw >> 8) & 0xF) as u8,
            t: ((raw >> 4) & 0xF) as u8,
        })
    } else {
        let b2 = mem.fast_load_u8(pc.wrapping_add(2))?;
        let raw = b0 | (b1 << 8) | (b2 << 16);
        Some(RawInsn {
            raw,
            len: 3,
            op0,
            op1: ((raw >> 16) & 0xF) as u8,
            op2: ((raw >> 20) & 0xF) as u8,
            r: ((raw >> 12) & 0xF) as u8,
            s: ((raw >> 8) & 0xF) as u8,
            t: ((raw >> 4) & 0xF) as u8,
        })
    }
}

/// Computes `EXTUI` bit mask for `maskimm_minus_1` (`0..=15` -> width `1..=16`).
#[inline(always)]
pub(crate) const fn extui_mask(op2: u8) -> u32 {
    let width = (op2 as u32) + 1;
    if width >= 32 {
        u32::MAX
    } else {
        (1u32 << width) - 1
    }
}

/// Sign-extends `val` from bit `bit` (`7..=22`).
#[inline(always)]
pub(crate) const fn sext_from(val: u32, bit: u8) -> u32 {
    let shift = 31u32.saturating_sub(bit as u32);
    (((val as i32) << shift) >> shift) as u32
}

/// Clamps signed `val` to `[-(1 << bit), (1 << bit) - 1]` for `CLAMPS`.
#[inline(always)]
pub(crate) const fn clamps_at(val: u32, bit: u8) -> u32 {
    let sv = val as i32;
    let hi = (1i32 << (bit as u32)) - 1;
    let lo = -(1i32 << (bit as u32));
    if sv > hi {
        hi as u32
    } else if sv < lo {
        lo as u32
    } else {
        val
    }
}

/// Computes Xtensa `NSA` (normalization shift amount, signed).
#[inline(always)]
pub(crate) const fn xtensa_nsa(val: u32) -> u32 {
    let s = val as i32;
    let shifted = if s < 0 { !val } else { val };
    if shifted == 0 {
        31
    } else {
        shifted.leading_zeros().saturating_sub(1)
    }
}

/// Computes Xtensa `NSAU` (normalization shift amount, unsigned).
#[inline(always)]
pub(crate) const fn xtensa_nsau(val: u32) -> u32 {
    if val == 0 { 32 } else { val.leading_zeros() }
}
