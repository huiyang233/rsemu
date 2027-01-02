//! Execution engine for the pure-Rust ARM Cortex-M interpreter (`InterpArmM`).

use rsemu_core::{AccessWidth, RunContext};

use crate::fast_mem::{FastMem, FastStore};

use super::{
    ArmMProfile, ArmOp, FLAG_EXT_ADD, FLAG_HAS_IMM_CARRY, FLAG_IMM_CARRY, FLAG_IS_LIT,
    FLAG_PREINDEX, FLAG_SET_FLAGS, FLAG_WRITEBACK, OpKind, vfp,
};

pub(crate) const ARM_EXC_RETURN_BASE: u32 = 0xFFFF_FFE0;

/// Mutable execution state kept in local variables / borrowed tightly during `run_budget`.
pub(crate) struct ExecState<'a, 'b> {
    pub regs: [u32; 16],
    pub s: [u32; 32],
    pub fpscr: u32,
    pub n: bool,
    pub z: bool,
    pub c: bool,
    pub v: bool,
    pub q: bool,
    pub ipsr: u32,
    pub msp: u32,
    pub psp: u32,
    pub primask: u32,
    pub basepri: u32,
    pub faultmask: u32,
    pub control: u32,
    pub exclusive_addr: Option<u32>,
    pub in_exception: bool,
    pub profile: ArmMProfile,
    pub mem: &'a mut FastMem,
    pub ctx: &'a mut RunContext<'b>,
    pub budget: u64,
    pub stop_requested: bool,
    pub insns_base: u64,
    pub block_insns: u64,
}

impl<'a, 'b> ExecState<'a, 'b> {
    #[inline(always)]
    pub fn live_insns(&self) -> u64 {
        self.insns_base.saturating_add(self.block_insns)
    }

    #[inline(always)]
    pub fn xpsr(&self) -> u32 {
        (u32::from(self.n) << 31)
            | (u32::from(self.z) << 30)
            | (u32::from(self.c) << 29)
            | (u32::from(self.v) << 28)
            | (1 << 24)
            | (self.ipsr & 0x1FF)
    }

    #[inline(always)]
    pub fn set_apsr(&mut self, val: u32) {
        self.n = (val & (1 << 31)) != 0;
        self.z = (val & (1 << 30)) != 0;
        self.c = (val & (1 << 29)) != 0;
        self.v = (val & (1 << 28)) != 0;
    }

    #[inline(always)]
    pub fn load_mem(&mut self, addr: u32, width_code: u8) -> Result<u32, String> {
        let raw = match width_code {
            0 | 1 => match self.mem.fast_load_u8(addr) {
                Some(v) => v,
                None => self.mem.load_slow(
                    addr,
                    AccessWidth::Byte,
                    self.ctx,
                    self.live_insns(),
                    &mut self.stop_requested,
                    &mut self.budget,
                )?,
            },
            2 | 3 => match self.mem.fast_load_u16(addr) {
                Some(v) => v,
                None => self.mem.load_slow(
                    addr,
                    AccessWidth::HalfWord,
                    self.ctx,
                    self.live_insns(),
                    &mut self.stop_requested,
                    &mut self.budget,
                )?,
            },
            _ => match self.mem.fast_load_u32(addr) {
                Some(v) => v,
                None => self.mem.load_slow(
                    addr,
                    AccessWidth::Word,
                    self.ctx,
                    self.live_insns(),
                    &mut self.stop_requested,
                    &mut self.budget,
                )?,
            },
        };
        Ok(match width_code {
            1 => (raw as i8) as i32 as u32,
            3 => (raw as i16) as i32 as u32,
            _ => raw,
        })
    }

    #[inline(always)]
    pub fn store_mem(&mut self, addr: u32, width_code: u8, val: u32) -> Result<(), String> {
        let (width, fast) = match width_code {
            0 | 1 => (AccessWidth::Byte, self.mem.fast_store_u8(addr, val)),
            2 | 3 => (AccessWidth::HalfWord, self.mem.fast_store_u16(addr, val)),
            _ => (AccessWidth::Word, self.mem.fast_store_u32(addr, val)),
        };
        match fast {
            FastStore::Hit | FastStore::HitCode => Ok(()),
            FastStore::Slow => self.mem.store_slow(
                addr,
                width,
                val,
                self.ctx,
                self.live_insns(),
                &mut self.stop_requested,
                &mut self.budget,
            ),
        }
    }
}

/// Evaluates an ARM 4-bit condition code against `(n, z, c, v)`.
#[inline(always)]
pub(crate) fn cond_pass(cond: u8, n: bool, z: bool, c: bool, v: bool) -> bool {
    match cond {
        0 => z,               // EQ
        1 => !z,              // NE
        2 => c,               // CS / HS
        3 => !c,              // CC / LO
        4 => n,               // MI
        5 => !n,              // PL
        6 => v,               // VS
        7 => !v,              // VC
        8 => c && !z,         // HI
        9 => !c || z,         // LS
        10 => n == v,         // GE
        11 => n != v,         // LT
        12 => !z && (n == v), // GT
        13 => z || (n != v),  // LE
        _ => true,            // AL
    }
}

/// Barrel shift for immediate shift encoded as `(stype << 6) | amt`.
#[inline(always)]
fn shift_imm_c(val: u32, encoded: u8, carry_in: bool) -> (u32, bool) {
    let stype = encoded >> 6;
    let amt = u32::from(encoded & 0x3F);
    if amt == 0 {
        return match stype {
            3 => ((u32::from(carry_in) << 31) | (val >> 1), (val & 1) != 0), // RRX
            _ => (val, carry_in),
        };
    }
    match stype {
        0 => {
            if amt < 32 {
                (val << amt, ((val >> (32 - amt)) & 1) != 0)
            } else if amt == 32 {
                (0, (val & 1) != 0)
            } else {
                (0, false)
            }
        }
        1 => {
            if amt < 32 {
                (val >> amt, ((val >> (amt - 1)) & 1) != 0)
            } else if amt == 32 {
                (0, (val >> 31) != 0)
            } else {
                (0, false)
            }
        }
        2 => {
            if amt < 32 {
                (((val as i32) >> amt) as u32, ((val >> (amt - 1)) & 1) != 0)
            } else {
                let s = (val as i32) >> 31;
                (s as u32, s != 0)
            }
        }
        _ => {
            let m = amt & 31;
            let res = if m == 0 { val } else { val.rotate_right(m) };
            (res, (res >> 31) != 0)
        }
    }
}

/// Register-controlled shift (`LSL`, `LSR`, `ASR`, `ROR`) returning `(result, carry_out)`.
#[inline(always)]
fn shift_reg_c(val: u32, shift_reg: u32, stype: u8, carry_in: bool) -> (u32, bool) {
    let amt = shift_reg & 0xFF;
    if amt == 0 {
        return (val, carry_in);
    }
    match stype {
        0 => {
            if amt < 32 {
                (val << amt, ((val >> (32 - amt)) & 1) != 0)
            } else if amt == 32 {
                (0, (val & 1) != 0)
            } else {
                (0, false)
            }
        }
        1 => {
            if amt < 32 {
                (val >> amt, ((val >> (amt - 1)) & 1) != 0)
            } else if amt == 32 {
                (0, (val >> 31) != 0)
            } else {
                (0, false)
            }
        }
        2 => {
            if amt < 32 {
                (((val as i32) >> amt) as u32, ((val >> (amt - 1)) & 1) != 0)
            } else {
                let s = (val as i32) >> 31;
                (s as u32, s != 0)
            }
        }
        _ => {
            let m = amt & 31;
            if m == 0 {
                (val, (val >> 31) != 0)
            } else {
                let res = val.rotate_right(m);
                (res, (res >> 31) != 0)
            }
        }
    }
}

#[inline(always)]
fn add_with_carry(a: u32, b: u32, carry_in: bool) -> (u32, bool, bool) {
    let cin = u64::from(carry_in);
    let unsigned_sum = u64::from(a) + u64::from(b) + cin;
    let res = unsigned_sum as u32;
    let carry = (unsigned_sum >> 32) != 0;
    let signed_sum = i64::from(a as i32) + i64::from(b as i32) + i64::from(carry_in);
    let overflow = signed_sum != i64::from(res as i32);
    (res, carry, overflow)
}

#[inline(always)]
fn set_nz(st: &mut ExecState<'_, '_>, val: u32) {
    st.n = (val >> 31) != 0;
    st.z = val == 0;
}

#[inline(always)]
fn set_nzc(st: &mut ExecState<'_, '_>, val: u32, c: bool) {
    st.n = (val >> 31) != 0;
    st.z = val == 0;
    st.c = c;
}

#[inline(always)]
fn set_nzcv(st: &mut ExecState<'_, '_>, val: u32, c: bool, v: bool) {
    st.n = (val >> 31) != 0;
    st.z = val == 0;
    st.c = c;
    st.v = v;
}

/// Result of executing a single decoded basic block.
pub(crate) enum BlockExit {
    /// Continue executing at `regs[15]` (normal fallthrough or branch).
    Continue,
    /// `EXC_RETURN` target reached; caller should unstack and return `BudgetReached`.
    ExcReturn,
    /// Hit `WFI`/`WFE`.
    Wfi,
    /// Hit `SVC` with immediate number.
    Svc,
    /// Hit `BKPT` halt.
    Halted,
    /// Hit `UDF` or unrecoverable fault.
    Fault(String),
}

/// Executes a decoded slice of `ArmOp`s starting at `block_start_pc` and ending at `block_end_pc`.
pub(crate) fn exec_block(
    st: &mut ExecState<'_, '_>,
    ops: &[ArmOp],
    block_start_pc: u32,
    block_end_pc: u32,
) -> Result<BlockExit, String> {
    st.block_insns = 0;

    for op in ops {
        st.block_insns = st.block_insns.wrapping_add(1);
        if op.cond < 14 && !cond_pass(op.cond, st.n, st.z, st.c, st.v) {
            continue;
        }
        let sf = (op.flags & FLAG_SET_FLAGS) != 0;
        let imm_c = if (op.flags & FLAG_HAS_IMM_CARRY) != 0 {
            (op.flags & FLAG_IMM_CARRY) != 0
        } else {
            st.c
        };

        match op.kind {
            OpKind::Nop => {}
            OpKind::MovImm => {
                st.regs[usize::from(op.rd)] = op.imm;
                if sf {
                    set_nzc(st, op.imm, imm_c);
                }
            }
            OpKind::MvnImm => {
                let res = !op.imm;
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzc(st, res, imm_c);
                }
            }
            OpKind::Movt => {
                let r = &mut st.regs[usize::from(op.rd)];
                *r = (*r & 0xFFFF) | op.imm;
            }
            OpKind::AddImm => {
                let (res, c, v) = add_with_carry(st.regs[usize::from(op.rn)], op.imm, false);
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzcv(st, res, c, v);
                }
            }
            OpKind::AdcImm => {
                let (res, c, v) = add_with_carry(st.regs[usize::from(op.rn)], op.imm, st.c);
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzcv(st, res, c, v);
                }
            }
            OpKind::SubImm => {
                let (res, c, v) = add_with_carry(st.regs[usize::from(op.rn)], !op.imm, true);
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzcv(st, res, c, v);
                }
            }
            OpKind::SbcImm => {
                let (res, c, v) = add_with_carry(st.regs[usize::from(op.rn)], !op.imm, st.c);
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzcv(st, res, c, v);
                }
            }
            OpKind::RsbImm => {
                let (res, c, v) = add_with_carry(!st.regs[usize::from(op.rn)], op.imm, true);
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzcv(st, res, c, v);
                }
            }
            OpKind::AndImm => {
                let res = st.regs[usize::from(op.rn)] & op.imm;
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzc(st, res, imm_c);
                }
            }
            OpKind::OrrImm => {
                let res = st.regs[usize::from(op.rn)] | op.imm;
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzc(st, res, imm_c);
                }
            }
            OpKind::OrnImm => {
                let res = st.regs[usize::from(op.rn)] | !op.imm;
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzc(st, res, imm_c);
                }
            }
            OpKind::EorImm => {
                let res = st.regs[usize::from(op.rn)] ^ op.imm;
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzc(st, res, imm_c);
                }
            }
            OpKind::BicImm => {
                let res = st.regs[usize::from(op.rn)] & !op.imm;
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzc(st, res, imm_c);
                }
            }
            OpKind::CmpImm => {
                let (res, c, v) = add_with_carry(st.regs[usize::from(op.rn)], !op.imm, true);
                set_nzcv(st, res, c, v);
            }
            OpKind::CmpImmRev => {
                let (res, c, v) = add_with_carry(op.imm, !st.regs[usize::from(op.rm)], true);
                set_nzcv(st, res, c, v);
            }
            OpKind::CmnImm => {
                let (res, c, v) = add_with_carry(st.regs[usize::from(op.rn)], op.imm, false);
                set_nzcv(st, res, c, v);
            }
            OpKind::TstImm => set_nzc(st, st.regs[usize::from(op.rn)] & op.imm, imm_c),
            OpKind::TeqImm => set_nzc(st, st.regs[usize::from(op.rn)] ^ op.imm, imm_c),

            OpKind::MovReg => {
                let (shifted, sc) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                st.regs[usize::from(op.rd)] = shifted;
                if sf {
                    set_nzc(st, shifted, sc);
                }
            }
            OpKind::MvnReg => {
                let (shifted, sc) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                let res = !shifted;
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzc(st, res, sc);
                }
            }
            OpKind::AddReg => {
                let (shifted, _) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                let (res, c, v) = add_with_carry(st.regs[usize::from(op.rn)], shifted, false);
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzcv(st, res, c, v);
                }
            }
            OpKind::AdcReg => {
                let (shifted, _) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                let (res, c, v) = add_with_carry(st.regs[usize::from(op.rn)], shifted, st.c);
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzcv(st, res, c, v);
                }
            }
            OpKind::SubReg => {
                let (shifted, _) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                let (res, c, v) = add_with_carry(st.regs[usize::from(op.rn)], !shifted, true);
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzcv(st, res, c, v);
                }
            }
            OpKind::SbcReg => {
                let (shifted, _) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                let (res, c, v) = add_with_carry(st.regs[usize::from(op.rn)], !shifted, st.c);
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzcv(st, res, c, v);
                }
            }
            OpKind::RsbReg => {
                let (shifted, _) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                let (res, c, v) = add_with_carry(!st.regs[usize::from(op.rn)], shifted, true);
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzcv(st, res, c, v);
                }
            }
            OpKind::AndReg => {
                let (shifted, sc) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                let res = st.regs[usize::from(op.rn)] & shifted;
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzc(st, res, sc);
                }
            }
            OpKind::OrrReg => {
                let (shifted, sc) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                let res = st.regs[usize::from(op.rn)] | shifted;
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzc(st, res, sc);
                }
            }
            OpKind::OrnReg => {
                let (shifted, sc) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                let res = st.regs[usize::from(op.rn)] | !shifted;
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzc(st, res, sc);
                }
            }
            OpKind::EorReg => {
                let (shifted, sc) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                let res = st.regs[usize::from(op.rn)] ^ shifted;
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzc(st, res, sc);
                }
            }
            OpKind::BicReg => {
                let (shifted, sc) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                let res = st.regs[usize::from(op.rn)] & !shifted;
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzc(st, res, sc);
                }
            }
            OpKind::CmpReg => {
                let (shifted, _) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                let (res, c, v) = add_with_carry(st.regs[usize::from(op.rn)], !shifted, true);
                set_nzcv(st, res, c, v);
            }
            OpKind::CmnReg => {
                let (shifted, _) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                let (res, c, v) = add_with_carry(st.regs[usize::from(op.rn)], shifted, false);
                set_nzcv(st, res, c, v);
            }
            OpKind::TstReg => {
                let (shifted, sc) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                set_nzc(st, st.regs[usize::from(op.rn)] & shifted, sc);
            }
            OpKind::TeqReg => {
                let (shifted, sc) = shift_imm_c(st.regs[usize::from(op.rm)], op.shift, st.c);
                set_nzc(st, st.regs[usize::from(op.rn)] ^ shifted, sc);
            }
            OpKind::Pkh => {
                let rn = st.regs[usize::from(op.rn)];
                let rm = st.regs[usize::from(op.rm)];
                let imm5 = u32::from(op.shift);
                st.regs[usize::from(op.rd)] = if op.aux == 0 {
                    // PKHBT: bottom half from Rn, top half from LSL(Rm, imm5)
                    let shifted = rm.wrapping_shl(imm5);
                    (rn & 0x0000_FFFF) | (shifted & 0xFFFF_0000)
                } else {
                    // PKHTB: top half from Rn, bottom half from ASR(Rm, amt)
                    let shifted = if imm5 == 0 {
                        ((rm as i32) >> 31) as u32
                    } else {
                        ((rm as i32) >> imm5) as u32
                    };
                    (rn & 0xFFFF_0000) | (shifted & 0x0000_FFFF)
                };
            }
            OpKind::ShiftReg => {
                let (res, sc) = shift_reg_c(
                    st.regs[usize::from(op.rn)],
                    st.regs[usize::from(op.rm)],
                    op.aux,
                    st.c,
                );
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nzc(st, res, sc);
                }
            }
            OpKind::Mul => {
                let res = st.regs[usize::from(op.rn)].wrapping_mul(st.regs[usize::from(op.rm)]);
                st.regs[usize::from(op.rd)] = res;
                if sf {
                    set_nz(st, res);
                }
            }
            OpKind::Mla => {
                let prod = st.regs[usize::from(op.rn)].wrapping_mul(st.regs[usize::from(op.rm)]);
                st.regs[usize::from(op.rd)] = prod.wrapping_add(st.regs[usize::from(op.aux)]);
            }
            OpKind::Mls => {
                let prod = st.regs[usize::from(op.rn)].wrapping_mul(st.regs[usize::from(op.rm)]);
                st.regs[usize::from(op.rd)] = st.regs[usize::from(op.aux)].wrapping_sub(prod);
            }
            OpKind::DspMul => {
                let op1 = op.shift >> 4;
                let op2 = op.shift & 0xF;
                let rn = st.regs[usize::from(op.rn)];
                let rm = st.regs[usize::from(op.rm)];
                let ra_idx = usize::from(op.aux);
                let rd_idx = usize::from(op.rd);
                let half = |v: u32, top: bool| -> i32 {
                    let h = if top { (v >> 16) as u16 } else { v as u16 };
                    i32::from(h as i16)
                };
                let res = match op1 {
                    // SMLA<x><y> (ra != 15) / SMUL<x><y> (ra == 15)
                    1 => {
                        let op_n = half(rn, (op2 & 2) != 0);
                        let op_m = half(rm, (op2 & 1) != 0);
                        let prod = i64::from(op_n) * i64::from(op_m);
                        if ra_idx == 15 {
                            prod as i32 as u32
                        } else {
                            let sum = prod + i64::from(st.regs[ra_idx] as i32);
                            if sum < i64::from(i32::MIN) || sum > i64::from(i32::MAX) {
                                st.q = true;
                            }
                            sum as i32 as u32
                        }
                    }
                    // SMLAD{X} (ra != 15) / SMUAD{X} (ra == 15)
                    2 => {
                        let swap = (op2 & 1) != 0;
                        let m_lo = half(rm, swap);
                        let m_hi = half(rm, !swap);
                        let sum_p = i64::from(half(rn, false)) * i64::from(m_lo)
                            + i64::from(half(rn, true)) * i64::from(m_hi);
                        let total = if ra_idx == 15 {
                            sum_p
                        } else {
                            sum_p + i64::from(st.regs[ra_idx] as i32)
                        };
                        if total < i64::from(i32::MIN) || total > i64::from(i32::MAX) {
                            st.q = true;
                        }
                        total as i32 as u32
                    }
                    // SMLAW<y> (ra != 15) / SMULW<y> (ra == 15)
                    3 => {
                        let op_m = half(rm, (op2 & 1) != 0);
                        let prod = (i64::from(rn as i32) * i64::from(op_m)) >> 16;
                        if ra_idx == 15 {
                            prod as i32 as u32
                        } else {
                            let total = prod + i64::from(st.regs[ra_idx] as i32);
                            if total < i64::from(i32::MIN) || total > i64::from(i32::MAX) {
                                st.q = true;
                            }
                            total as i32 as u32
                        }
                    }
                    // SMLSD{X} (ra != 15) / SMUSD{X} (ra == 15)
                    4 => {
                        let swap = (op2 & 1) != 0;
                        let m_lo = half(rm, swap);
                        let m_hi = half(rm, !swap);
                        let diff_p = i64::from(half(rn, false)) * i64::from(m_lo)
                            - i64::from(half(rn, true)) * i64::from(m_hi);
                        if ra_idx == 15 {
                            diff_p as i32 as u32
                        } else {
                            let total = diff_p + i64::from(st.regs[ra_idx] as i32);
                            if total < i64::from(i32::MIN) || total > i64::from(i32::MAX) {
                                st.q = true;
                            }
                            total as i32 as u32
                        }
                    }
                    // SMMLA{R} (ra != 15) / SMMUL{R} (ra == 15)
                    5 => {
                        let mut acc = i64::from(rn as i32) * i64::from(rm as i32);
                        if ra_idx != 15 {
                            acc = acc.wrapping_add(i64::from(st.regs[ra_idx] as i32) << 32);
                        }
                        if (op2 & 1) != 0 {
                            acc = acc.wrapping_add(0x8000_0000);
                        }
                        (acc >> 32) as u32
                    }
                    // SMMLS{R}
                    6 => {
                        let prod = i64::from(rn as i32) * i64::from(rm as i32);
                        let mut acc = (i64::from(st.regs[ra_idx] as i32) << 32).wrapping_sub(prod);
                        if (op2 & 1) != 0 {
                            acc = acc.wrapping_add(0x8000_0000);
                        }
                        (acc >> 32) as u32
                    }
                    // USADA8 (ra != 15) / USAD8 (ra == 15)
                    7 => {
                        let mut sad = 0u32;
                        for shift in [0, 8, 16, 24] {
                            let a = ((rn >> shift) & 0xFF) as i32;
                            let b = ((rm >> shift) & 0xFF) as i32;
                            sad = sad.wrapping_add((a - b).unsigned_abs());
                        }
                        if ra_idx == 15 {
                            sad
                        } else {
                            sad.wrapping_add(st.regs[ra_idx])
                        }
                    }
                    _ => 0,
                };
                st.regs[rd_idx] = res;
            }
            OpKind::Umull => {
                let prod =
                    u64::from(st.regs[usize::from(op.rn)]) * u64::from(st.regs[usize::from(op.rm)]);
                st.regs[usize::from(op.rd)] = prod as u32;
                st.regs[usize::from(op.aux)] = (prod >> 32) as u32;
            }
            OpKind::Smull => {
                let prod = i64::from(st.regs[usize::from(op.rn)] as i32)
                    * i64::from(st.regs[usize::from(op.rm)] as i32);
                st.regs[usize::from(op.rd)] = prod as u32;
                st.regs[usize::from(op.aux)] = (prod as u64 >> 32) as u32;
            }
            OpKind::Umlal => {
                let acc = (u64::from(st.regs[usize::from(op.aux)]) << 32)
                    | u64::from(st.regs[usize::from(op.rd)]);
                let prod = acc.wrapping_add(
                    u64::from(st.regs[usize::from(op.rn)]) * u64::from(st.regs[usize::from(op.rm)]),
                );
                st.regs[usize::from(op.rd)] = prod as u32;
                st.regs[usize::from(op.aux)] = (prod >> 32) as u32;
            }
            OpKind::Smlal => {
                let acc = (u64::from(st.regs[usize::from(op.aux)]) << 32)
                    | u64::from(st.regs[usize::from(op.rd)]);
                let prod = (i64::from(st.regs[usize::from(op.rn)] as i32)
                    * i64::from(st.regs[usize::from(op.rm)] as i32))
                    as u64;
                let res = acc.wrapping_add(prod);
                st.regs[usize::from(op.rd)] = res as u32;
                st.regs[usize::from(op.aux)] = (res >> 32) as u32;
            }
            OpKind::Udiv => {
                let denom = st.regs[usize::from(op.rm)];
                st.regs[usize::from(op.rd)] =
                    st.regs[usize::from(op.rn)].checked_div(denom).unwrap_or(0);
            }
            OpKind::Sdiv => {
                let n = st.regs[usize::from(op.rn)] as i32;
                let d = st.regs[usize::from(op.rm)] as i32;
                st.regs[usize::from(op.rd)] = if d == 0 { 0 } else { n.wrapping_div(d) as u32 };
            }
            OpKind::Extend => {
                let rot = st.regs[usize::from(op.rm)].rotate_right(u32::from(op.shift));
                let ext = match op.aux {
                    0 => (rot as u8) as i8 as i32 as u32,
                    1 => u32::from(rot as u8),
                    2 => (rot as u16) as i16 as i32 as u32,
                    _ => u32::from(rot as u16),
                };
                st.regs[usize::from(op.rd)] = if (op.flags & FLAG_EXT_ADD) != 0 {
                    st.regs[usize::from(op.rn)].wrapping_add(ext)
                } else {
                    ext
                };
            }
            OpKind::BitOp => {
                let v = st.regs[usize::from(op.rm)];
                st.regs[usize::from(op.rd)] = match op.aux {
                    0 => v.swap_bytes(),
                    1 => {
                        ((v & 0xFFFF) as u16).swap_bytes() as u32
                            | (((v >> 16) as u16).swap_bytes() as u32) << 16
                    }
                    2 => (v as u16).swap_bytes() as i16 as i32 as u32,
                    3 => v.reverse_bits(),
                    _ => v.leading_zeros(),
                };
            }
            OpKind::Bfx => {
                let lsb = u32::from(op.aux);
                let width = op.imm.clamp(1, 32);
                let val = st.regs[usize::from(op.rn)];
                let res = if op.flags != 0 {
                    let sh = 32 - width;
                    (((val >> lsb) << sh) as i32 >> sh) as u32
                } else if width == 32 {
                    val >> lsb
                } else {
                    (val >> lsb) & ((1u32 << width) - 1)
                };
                st.regs[usize::from(op.rd)] = res;
            }
            OpKind::Bfi => {
                let lsb = u32::from(op.aux);
                let msb = op.imm;
                if msb >= lsb {
                    let width = msb - lsb + 1;
                    let mask = if width >= 32 {
                        u32::MAX
                    } else {
                        ((1u32 << width) - 1) << lsb
                    };
                    let src = if op.rn == 15 {
                        0
                    } else {
                        st.regs[usize::from(op.rn)] << lsb
                    };
                    let dst = st.regs[usize::from(op.rd)];
                    st.regs[usize::from(op.rd)] = (dst & !mask) | (src & mask);
                }
            }
            OpKind::Sat => {
                let amt = u32::from(op.shift & 0x3F);
                let is_asr = (op.shift & 0x40) != 0;
                let rn = st.regs[usize::from(op.rn)];
                let shifted = if is_asr {
                    if amt >= 32 {
                        (rn as i32) >> 31
                    } else {
                        (rn as i32) >> amt
                    }
                } else if amt >= 32 {
                    0
                } else {
                    (rn << amt) as i32
                };
                if op.flags != 0 {
                    let bits = u32::from(op.aux).clamp(1, 32);
                    let max_v = if bits == 32 {
                        i32::MAX
                    } else {
                        (1i32 << (bits - 1)) - 1
                    };
                    let min_v = if bits == 32 {
                        i32::MIN
                    } else {
                        -(1i32 << (bits - 1))
                    };
                    st.regs[usize::from(op.rd)] = shifted.clamp(min_v, max_v) as u32;
                } else {
                    let bits = u32::from(op.aux).min(31);
                    let max_v = (1i32 << bits) - 1;
                    st.regs[usize::from(op.rd)] = shifted.clamp(0, max_v) as u32;
                }
            }
            OpKind::LoadImm => {
                let is_lit = (op.flags & FLAG_IS_LIT) != 0;
                let wb = (op.flags & FLAG_WRITEBACK) != 0;
                let pre = (op.flags & FLAG_PREINDEX) != 0;
                let (addr, wb_val) = if is_lit {
                    (op.imm, 0)
                } else {
                    let base = st.regs[usize::from(op.rn)];
                    let next = base.wrapping_add(op.imm);
                    if !wb || pre {
                        (next, next)
                    } else {
                        (base, next)
                    }
                };
                let val = st.load_mem(addr, op.aux)?;
                if wb {
                    st.regs[usize::from(op.rn)] = wb_val;
                }
                if op.rd == 15 {
                    return Ok(finish_branch(st, val));
                }
                st.regs[usize::from(op.rd)] = val;
            }
            OpKind::StoreImm => {
                let wb = (op.flags & FLAG_WRITEBACK) != 0;
                let pre = (op.flags & FLAG_PREINDEX) != 0;
                let base = st.regs[usize::from(op.rn)];
                let next = base.wrapping_add(op.imm);
                let addr = if !wb || pre { next } else { base };
                let val = st.regs[usize::from(op.rd)];
                st.store_mem(addr, op.aux, val)?;
                if wb {
                    st.regs[usize::from(op.rn)] = next;
                }
                if st.stop_requested {
                    st.regs[15] = block_start_pc.wrapping_add(u32::from(op.next_off));
                    return Ok(BlockExit::Continue);
                }
            }
            OpKind::LoadReg => {
                let addr = st.regs[usize::from(op.rn)]
                    .wrapping_add(st.regs[usize::from(op.rm)] << u32::from(op.shift));
                let val = st.load_mem(addr, op.aux)?;
                if op.rd == 15 {
                    return Ok(finish_branch(st, val));
                }
                st.regs[usize::from(op.rd)] = val;
            }
            OpKind::StoreReg => {
                let addr = st.regs[usize::from(op.rn)]
                    .wrapping_add(st.regs[usize::from(op.rm)] << u32::from(op.shift));
                let val = st.regs[usize::from(op.rd)];
                st.store_mem(addr, op.aux, val)?;
                if st.stop_requested {
                    st.regs[15] = block_start_pc.wrapping_add(u32::from(op.next_off));
                    return Ok(BlockExit::Continue);
                }
            }
            OpKind::Ldrd => {
                let wb = (op.flags & FLAG_WRITEBACK) != 0;
                let pre = (op.flags & FLAG_PREINDEX) != 0;
                let base = st.regs[usize::from(op.rn)];
                let next = base.wrapping_add(op.imm);
                let addr = if !wb || pre { next } else { base };
                let v1 = st.load_mem(addr, 4)?;
                let v2 = st.load_mem(addr.wrapping_add(4), 4)?;
                st.regs[usize::from(op.rd)] = v1;
                st.regs[usize::from(op.aux)] = v2;
                if wb {
                    st.regs[usize::from(op.rn)] = next;
                }
            }
            OpKind::Strd => {
                let wb = (op.flags & FLAG_WRITEBACK) != 0;
                let pre = (op.flags & FLAG_PREINDEX) != 0;
                let base = st.regs[usize::from(op.rn)];
                let next = base.wrapping_add(op.imm);
                let addr = if !wb || pre { next } else { base };
                let v1 = st.regs[usize::from(op.rd)];
                let v2 = st.regs[usize::from(op.aux)];
                st.store_mem(addr, 4, v1)?;
                st.store_mem(addr.wrapping_add(4), 4, v2)?;
                if wb {
                    st.regs[usize::from(op.rn)] = next;
                }
                if st.stop_requested {
                    st.regs[15] = block_start_pc.wrapping_add(u32::from(op.next_off));
                    return Ok(BlockExit::Continue);
                }
            }
            OpKind::Ldm => {
                let rn = usize::from(op.rn);
                let base = st.regs[rn];
                let reglist = op.imm as u16;
                let count = reglist.count_ones() * 4;
                let is_db = op.aux != 0;
                let mut addr = if is_db {
                    base.wrapping_sub(count)
                } else {
                    base
                };
                let mut loaded_pc = None;
                for r in 0..16u32 {
                    if (reglist & (1 << r)) != 0 {
                        let val = st.load_mem(addr, 4)?;
                        if r == 15 {
                            loaded_pc = Some(val);
                        } else {
                            st.regs[r as usize] = val;
                        }
                        addr = addr.wrapping_add(4);
                    }
                }
                if (op.flags & FLAG_WRITEBACK) != 0 && (reglist & (1 << op.rn)) == 0 {
                    st.regs[rn] = if is_db {
                        base.wrapping_sub(count)
                    } else {
                        base.wrapping_add(count)
                    };
                }
                if let Some(new_pc) = loaded_pc {
                    return Ok(finish_branch(st, new_pc));
                }
            }
            OpKind::Stm => {
                let rn = usize::from(op.rn);
                let base = st.regs[rn];
                let reglist = op.imm as u16;
                let count = reglist.count_ones() * 4;
                let is_db = op.aux != 0;
                let new_base = if is_db {
                    base.wrapping_sub(count)
                } else {
                    base.wrapping_add(count)
                };
                let mut addr = if is_db { new_base } else { base };
                let lowest = reglist.trailing_zeros();
                for r in 0..16u32 {
                    if (reglist & (1 << r)) != 0 {
                        let val = if r == op.rn as u32 && r != lowest {
                            new_base
                        } else {
                            st.regs[r as usize]
                        };
                        st.store_mem(addr, 4, val)?;
                        addr = addr.wrapping_add(4);
                    }
                }
                if (op.flags & FLAG_WRITEBACK) != 0 {
                    st.regs[rn] = new_base;
                }
                if st.stop_requested {
                    st.regs[15] = block_start_pc.wrapping_add(u32::from(op.next_off));
                    return Ok(BlockExit::Continue);
                }
            }
            OpKind::Ldrex => {
                let addr = st.regs[usize::from(op.rn)].wrapping_add(op.imm);
                let val = st.load_mem(addr, op.aux)?;
                st.exclusive_addr = Some(addr);
                st.regs[usize::from(op.rd)] = val;
            }
            OpKind::Strex => {
                let addr = st.regs[usize::from(op.rn)].wrapping_add(op.imm);
                if st.exclusive_addr == Some(addr) {
                    let val = st.regs[usize::from(op.rm)];
                    st.store_mem(addr, op.aux, val)?;
                    st.exclusive_addr = None;
                    st.regs[usize::from(op.rd)] = 0;
                    if st.stop_requested {
                        st.regs[15] = block_start_pc.wrapping_add(u32::from(op.next_off));
                        return Ok(BlockExit::Continue);
                    }
                } else {
                    st.exclusive_addr = None;
                    st.regs[usize::from(op.rd)] = 1;
                }
            }
            OpKind::Clrex => {
                st.exclusive_addr = None;
            }
            OpKind::Branch => {
                st.regs[15] = op.imm;
                return Ok(BlockExit::Continue);
            }
            OpKind::Bl => {
                st.regs[14] = block_end_pc | 1;
                st.regs[15] = op.imm;
                return Ok(BlockExit::Continue);
            }
            OpKind::Bx => {
                let target = st.regs[usize::from(op.rm)];
                if op.aux != 0 {
                    st.regs[14] = block_end_pc | 1;
                }
                return Ok(finish_branch(st, target));
            }
            OpKind::AddPcReg => {
                let target = op.imm.wrapping_add(st.regs[usize::from(op.rm)]);
                return Ok(finish_branch(st, target));
            }
            OpKind::MovPcReg => {
                let target = st.regs[usize::from(op.rm)];
                return Ok(finish_branch(st, target));
            }
            OpKind::Cbz => {
                let is_zero = st.regs[usize::from(op.rn)] == 0;
                if is_zero == (op.aux == 0) {
                    st.regs[15] = op.imm;
                    return Ok(BlockExit::Continue);
                }
            }
            OpKind::Tb => {
                let base = if op.rn == 15 {
                    op.imm
                } else {
                    st.regs[usize::from(op.rn)]
                };
                let idx = st.regs[usize::from(op.rm)];
                let half = if op.aux == 0 {
                    st.load_mem(base.wrapping_add(idx), 0)?
                } else {
                    st.load_mem(base.wrapping_add(idx << 1), 2)?
                };
                st.regs[15] = op.imm.wrapping_add(half << 1) & !1;
                return Ok(BlockExit::Continue);
            }
            OpKind::Cps => {
                let disable = op.aux != 0;
                if (op.flags & 0x2) != 0 {
                    st.primask = u32::from(disable);
                }
                if (op.flags & 0x1) != 0 && st.profile.has_basepri() {
                    st.faultmask = u32::from(disable);
                }
                if !disable
                    && ((op.flags & 0x2) != 0
                        || ((op.flags & 0x1) != 0 && st.profile.has_basepri()))
                {
                    st.stop_requested = true;
                    st.regs[15] = block_start_pc.wrapping_add(u32::from(op.next_off));
                    return Ok(BlockExit::Continue);
                }
            }
            OpKind::Mrs => {
                st.regs[usize::from(op.rd)] = read_sysreg(st, op.aux);
            }
            OpKind::Msr => {
                write_sysreg(st, op.aux, op.flags, st.regs[usize::from(op.rn)]);
                if st.stop_requested {
                    st.regs[15] = block_start_pc.wrapping_add(u32::from(op.next_off));
                    return Ok(BlockExit::Continue);
                }
            }
            OpKind::Vfp => {
                let hw1 = (op.imm >> 16) as u16;
                let hw2 = op.imm as u16;
                let insn_pc = block_start_pc
                    .wrapping_add(u32::from(op.next_off))
                    .wrapping_sub(4);
                st.control |= 1 << 2; // CONTROL.FPCA
                vfp::exec_vfp(st, hw1, hw2, insn_pc)?;
                if st.stop_requested {
                    st.regs[15] = block_start_pc.wrapping_add(u32::from(op.next_off));
                    return Ok(BlockExit::Continue);
                }
            }
            OpKind::Wfi => {
                st.regs[15] = block_end_pc;
                return Ok(BlockExit::Wfi);
            }
            OpKind::Svc => {
                st.regs[15] = block_end_pc;
                return Ok(BlockExit::Svc);
            }
            OpKind::Bkpt => {
                st.regs[15] = block_end_pc;
                return Ok(BlockExit::Halted);
            }
            OpKind::Udf => {
                st.regs[15] = op.imm;
                return Ok(BlockExit::Fault(format!(
                    "undefined Thumb instruction at pc=0x{:08x}",
                    op.imm
                )));
            }
        }
    }

    st.regs[15] = block_end_pc;
    Ok(BlockExit::Continue)
}

#[inline(always)]
fn finish_branch(st: &mut ExecState<'_, '_>, target: u32) -> BlockExit {
    if target >= ARM_EXC_RETURN_BASE && st.in_exception {
        st.regs[15] = target;
        BlockExit::ExcReturn
    } else {
        st.regs[15] = target & !1;
        BlockExit::Continue
    }
}

fn read_sysreg(st: &ExecState<'_, '_>, sysm: u8) -> u32 {
    match sysm {
        0 => st.xpsr() & 0xF800_0000,
        1 => st.xpsr() & 0xF800_01FF,
        2 => st.xpsr() & 0xFF00_FC00,
        3 => st.xpsr(),
        5 => st.ipsr & 0x1FF,
        6 => 1 << 24,
        7 => (1 << 24) | (st.ipsr & 0x1FF),
        8 => {
            if (st.control & 2) == 0 && !st.in_exception {
                st.regs[13]
            } else {
                st.msp
            }
        }
        9 => {
            if (st.control & 2) != 0 && !st.in_exception {
                st.regs[13]
            } else {
                st.psp
            }
        }
        16 => st.primask & 1,
        17 | 18 => {
            if st.profile.has_basepri() {
                st.basepri & 0xFF
            } else {
                0
            }
        }
        19 => {
            if st.profile.has_basepri() {
                st.faultmask & 1
            } else {
                0
            }
        }
        20 => st.control & 0x7,
        _ => 0,
    }
}

fn write_sysreg(st: &mut ExecState<'_, '_>, sysm: u8, mask: u8, val: u32) {
    match sysm {
        0..=3 => {
            if (mask & 0x2) != 0 {
                st.set_apsr(val);
            }
        }
        8 => {
            st.msp = val & !3;
            if (st.control & 2) == 0 || st.in_exception {
                st.regs[13] = st.msp;
            }
        }
        9 => {
            st.psp = val & !3;
            if (st.control & 2) != 0 && !st.in_exception {
                st.regs[13] = st.psp;
            }
        }
        16 => {
            let old = st.primask & 1;
            let new = val & 1;
            st.primask = new;
            if old != 0 && new == 0 {
                st.stop_requested = true;
            }
        }
        17 => {
            if st.profile.has_basepri() {
                let old = st.basepri & 0xFF;
                let new = val & 0xFF;
                st.basepri = new;
                if new == 0 || (old != 0 && new > old) {
                    st.stop_requested = true;
                }
            }
        }
        18 => {
            if st.profile.has_basepri() {
                let new_bp = val & 0xFF;
                if new_bp != 0 && (st.basepri == 0 || new_bp < st.basepri) {
                    st.basepri = new_bp;
                }
            }
        }
        19 => {
            if st.profile.has_basepri() {
                let old = st.faultmask & 1;
                let new = val & 1;
                st.faultmask = new;
                if old != 0 && new == 0 {
                    st.stop_requested = true;
                }
            }
        }
        20 => {
            let new_ctrl = val & 0x7;
            let old_psp = (st.control & 2) != 0 && !st.in_exception;
            let new_psp = (new_ctrl & 2) != 0 && !st.in_exception;
            if old_psp != new_psp {
                if old_psp {
                    st.psp = st.regs[13];
                    st.regs[13] = st.msp;
                } else {
                    st.msp = st.regs[13];
                    st.regs[13] = st.psp;
                }
            }
            st.control = new_ctrl;
        }
        _ => {}
    }
}
