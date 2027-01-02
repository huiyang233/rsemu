//! ALU, shift, multiply/divide, special register, call, loop, and branch helpers for `InterpXtensa`.

use rsemu_core::{RunContext, StopReason};

use super::decode::{B4CONST, B4CONSTU, RawInsn, clamps_at, sext_from, xtensa_nsa, xtensa_nsau};
use super::exec::ExecEngine;
use super::fpu::exec_bool_op;
use super::regs::{
    EXCCAUSE_DIV_BY_ZERO, EXCCAUSE_ILLEGAL, EXCCAUSE_SYSCALL, SR_INTENABLE, SR_INTERRUPT, SR_PS,
};
use super::window::{
    check_window_overflow_reg, exec_entry, exec_movsp, exec_retw, exec_rfwo, exec_rfwu, exec_rotw,
};

impl ExecEngine {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn exec_rst0(
        &mut self,
        op2: u8,
        r: u8,
        s: u8,
        t: u8,
        pc: u32,
        next_pc: u32,
        ctx: &mut RunContext<'_>,
        stop_requested: &mut bool,
    ) -> Result<Option<StopReason>, String> {
        let a_s = self.state.win.read_a(s);
        let a_t = self.state.win.read_a(t);
        match op2 {
            0 => match r {
                0 => match t {
                    0 => self.state.enter_user_exception(EXCCAUSE_ILLEGAL, pc, 0),
                    8 => self.state.pc = self.state.win.read_a(0),
                    9 => exec_retw(&mut self.state, pc),
                    10 => self.state.pc = a_s,
                    12..=15 => {
                        let n = t & 0x3;
                        if n == 0 {
                            self.state.win.write_a(0, next_pc);
                        } else {
                            self.state.set_ps_callinc(n);
                            self.state
                                .win
                                .write_a(n * 4, (u32::from(n) << 30) | (next_pc & 0x3FFF_FFFF));
                        }
                        self.state.pc = a_s;
                    }
                    _ => tracing::debug!(t, "unmodeled Xtensa SNM0 op"),
                },
                1 => {
                    let _ = exec_movsp(&mut self.state, pc, t, s);
                }
                2 => {} // ISYNC/RSYNC/ESYNC/DSYNC/EXCW/MEMW/EXTW/NOP
                3 => match t {
                    0 => match s {
                        0 => {
                            self.state.set_ps_excm(false);
                            self.state.pc = self.state.epc[0];
                            self.complete_irq_level(1, ctx);
                        }
                        4 => exec_rfwo(&mut self.state),
                        5 => exec_rfwu(&mut self.state),
                        _ => tracing::debug!(s, "unmodeled Xtensa RFET op"),
                    },
                    1 => {
                        let lvl = s.clamp(2, 7);
                        let idx = (lvl - 1) as usize;
                        self.state.ps = self.state.eps[idx - 1];
                        self.state.pc = self.state.epc[idx];
                        self.complete_irq_level(lvl, ctx);
                    }
                    _ => tracing::debug!(s, t, "unmodeled Xtensa RFEI op"),
                },
                4 => return Ok(Some(StopReason::Halted)),
                5 => self.state.enter_user_exception(EXCCAUSE_SYSCALL, pc, 0),
                6 => {
                    let old_ps = self.state.ps;
                    self.state.set_ps_intlevel(s);
                    self.state.win.write_a(t, old_ps);
                    if s < (old_ps & 0xF) as u8 {
                        *stop_requested = true;
                    }
                }
                7 => {
                    self.state.set_ps_intlevel(s);
                    self.state.waiting = true;
                    return Ok(Some(StopReason::Wfi));
                }
                _ => tracing::debug!(r, s, t, "unmodeled Xtensa ST0 op"),
            },
            1 => {
                let max_reg = r.max(s).max(t);
                if max_reg >= 4
                    && self.state.ps_woe()
                    && !self.state.ps_excm()
                    && check_window_overflow_reg(&mut self.state, pc, max_reg)
                {
                    return Ok(None);
                }
                self.state.win.write_a(r, a_s & a_t);
            }
            2 => self.state.win.write_a(r, a_s | a_t),
            3 => self.state.win.write_a(r, a_s ^ a_t),
            4 => match r {
                0 => self.state.sar = a_s & 31,
                1 => self.state.sar = 32u32.wrapping_sub(a_s & 31) & 0x3F,
                2 => self.state.sar = (a_s & 3) << 3,
                3 => self.state.sar = 32u32.wrapping_sub((a_s & 3) << 3) & 0x3F,
                4 => self.state.sar = u32::from(((t & 1) << 4) | s),
                8 => exec_rotw(&mut self.state, ((t as i8) << 4) >> 4),
                14 => self.state.win.write_a(t, xtensa_nsa(a_s)),
                15 => self.state.win.write_a(t, xtensa_nsau(a_s)),
                _ => tracing::debug!(r, "unmodeled Xtensa ST1 op"),
            },
            6 => match s {
                0 => self
                    .state
                    .win
                    .write_a(r, (a_t as i32).wrapping_neg() as u32),
                1 => self.state.win.write_a(r, (a_t as i32).unsigned_abs()),
                _ => tracing::debug!(s, "unmodeled Xtensa RT0 op"),
            },
            8 => self.state.win.write_a(r, a_s.wrapping_add(a_t)),
            9 => self.state.win.write_a(r, (a_s << 1).wrapping_add(a_t)),
            10 => self.state.win.write_a(r, (a_s << 2).wrapping_add(a_t)),
            11 => self.state.win.write_a(r, (a_s << 3).wrapping_add(a_t)),
            12 => self.state.win.write_a(r, a_s.wrapping_sub(a_t)),
            13 => self.state.win.write_a(r, (a_s << 1).wrapping_sub(a_t)),
            14 => self.state.win.write_a(r, (a_s << 2).wrapping_sub(a_t)),
            15 => self.state.win.write_a(r, (a_s << 3).wrapping_sub(a_t)),
            _ => tracing::debug!(op2, "unmodeled Xtensa RST0 op2"),
        }
        Ok(None)
    }

    pub(super) fn exec_rst1(
        &mut self,
        op2: u8,
        r: u8,
        s: u8,
        t: u8,
        sr: u8,
        stop_requested: &mut bool,
    ) {
        let a_s = self.state.win.read_a(s);
        let a_t = self.state.win.read_a(t);
        let sar = self.state.sar & 0x3F;
        match op2 {
            0 | 1 => {
                let sh_enc = u32::from(((op2 & 1) << 4) | t);
                let sa = 32u32.wrapping_sub(sh_enc);
                self.state
                    .win
                    .write_a(r, if sa >= 32 { 0 } else { a_s << sa });
            }
            2 | 3 => {
                let sa = u32::from(((op2 & 1) << 4) | s);
                self.state.win.write_a(r, ((a_t as i32) >> sa) as u32);
            }
            4 => self.state.win.write_a(r, a_t >> u32::from(s)),
            6 => {
                let old = self.state.read_sr(sr);
                self.state.write_sr(sr, a_t);
                self.state.win.write_a(t, old);
                if matches!(sr, SR_INTERRUPT | SR_INTENABLE | SR_PS) {
                    *stop_requested = true;
                }
            }
            8 => {
                let concat = (u64::from(a_s) << 32) | u64::from(a_t);
                self.state
                    .win
                    .write_a(r, if sar >= 64 { 0 } else { (concat >> sar) as u32 });
            }
            9 => self
                .state
                .win
                .write_a(r, if sar >= 32 { 0 } else { a_t >> sar }),
            10 => {
                let sh = 32u32.wrapping_sub(sar);
                self.state
                    .win
                    .write_a(r, if sh >= 32 { 0 } else { a_s << sh });
            }
            11 => self
                .state
                .win
                .write_a(r, ((a_t as i32) >> sar.min(31)) as u32),
            12 => self
                .state
                .win
                .write_a(r, (a_s & 0xFFFF).wrapping_mul(a_t & 0xFFFF)),
            13 => {
                let s1 = (a_s as u16) as i16 as i32;
                let s2 = (a_t as u16) as i16 as i32;
                self.state.win.write_a(r, s1.wrapping_mul(s2) as u32);
            }
            _ => tracing::debug!(op2, "unmodeled Xtensa RST1 op2"),
        }
    }

    pub(super) fn exec_rst2(&mut self, op2: u8, r: u8, s: u8, t: u8, pc: u32) {
        if op2 <= 4 {
            exec_bool_op(&mut self.state, op2, r, s, t);
            return;
        }
        let a_s = self.state.win.read_a(s);
        let a_t = self.state.win.read_a(t);
        match op2 {
            6 => self.state.win.write_a(r, u32::from(a_s < a_t)),
            7 => self
                .state
                .win
                .write_a(r, u32::from((a_s as i32) < (a_t as i32))),
            8 => self.state.win.write_a(r, a_s.wrapping_mul(a_t)),
            10 => self
                .state
                .win
                .write_a(r, ((u64::from(a_s) * u64::from(a_t)) >> 32) as u32),
            11 => {
                let prod = i64::from(a_s as i32) * i64::from(a_t as i32);
                self.state.win.write_a(r, (prod >> 32) as u32);
            }
            12 => match a_s.checked_div(a_t) {
                Some(q) => self.state.win.write_a(r, q),
                None => self.state.enter_user_exception(EXCCAUSE_DIV_BY_ZERO, pc, 0),
            },
            13 => {
                if a_t == 0 {
                    self.state.enter_user_exception(EXCCAUSE_DIV_BY_ZERO, pc, 0);
                } else {
                    self.state
                        .win
                        .write_a(r, (a_s as i32).wrapping_div(a_t as i32) as u32);
                }
            }
            14 => match a_s.checked_rem(a_t) {
                Some(rem) => self.state.win.write_a(r, rem),
                None => self.state.enter_user_exception(EXCCAUSE_DIV_BY_ZERO, pc, 0),
            },
            15 => {
                if a_t == 0 {
                    self.state.enter_user_exception(EXCCAUSE_DIV_BY_ZERO, pc, 0);
                } else {
                    self.state
                        .win
                        .write_a(r, (a_s as i32).wrapping_rem(a_t as i32) as u32);
                }
            }
            _ => tracing::debug!(op2, "unmodeled Xtensa RST2 op2"),
        }
    }

    pub(super) fn exec_rst3(
        &mut self,
        op2: u8,
        r: u8,
        s: u8,
        t: u8,
        insn: RawInsn,
        stop_requested: &mut bool,
    ) {
        let a_s = self.state.win.read_a(s);
        let a_t = self.state.win.read_a(t);
        match op2 {
            0 => self.state.win.write_a(t, self.state.read_sr(insn.sr())),
            1 => {
                let sr = insn.sr();
                self.state.write_sr(sr, a_t);
                if matches!(sr, SR_INTERRUPT | SR_INTENABLE | SR_PS) {
                    *stop_requested = true;
                }
            }
            2 => self.state.win.write_a(r, sext_from(a_s, t + 7)),
            3 => self.state.win.write_a(r, clamps_at(a_s, t + 7)),
            4 => self
                .state
                .win
                .write_a(r, (a_s as i32).min(a_t as i32) as u32),
            5 => self
                .state
                .win
                .write_a(r, (a_s as i32).max(a_t as i32) as u32),
            6 => self.state.win.write_a(r, a_s.min(a_t)),
            7 => self.state.win.write_a(r, a_s.max(a_t)),
            8 if a_t == 0 => self.state.win.write_a(r, a_s),
            9 if a_t != 0 => self.state.win.write_a(r, a_s),
            10 if (a_t as i32) < 0 => self.state.win.write_a(r, a_s),
            11 if (a_t as i32) >= 0 => self.state.win.write_a(r, a_s),
            12 if !self.state.read_br(t) => self.state.win.write_a(r, a_s),
            13 if self.state.read_br(t) => self.state.win.write_a(r, a_s),
            8..=13 => {}
            14 => self.state.win.write_a(r, self.state.read_ur(insn.ur_rur())),
            15 => self.state.write_ur(insn.ur_wur(), a_t),
            _ => tracing::debug!(op2, "unmodeled Xtensa RST3 op2"),
        }
    }

    pub(super) fn exec_calln(&mut self, insn: RawInsn, pc: u32, next_pc: u32) {
        let n = insn.t & 0x3;
        let target = (pc & !0x3)
            .wrapping_add(4)
            .wrapping_add((insn.offset18_s() << 2) as u32);
        if n == 0 {
            self.state.win.write_a(0, next_pc);
        } else {
            self.state.set_ps_callinc(n);
            self.state
                .win
                .write_a(n * 4, (u32::from(n) << 30) | (next_pc & 0x3FFF_FFFF));
        }
        self.state.pc = target;
    }

    pub(super) fn exec_si(
        &mut self,
        insn: RawInsn,
        pc: u32,
        next_pc: u32,
        acc: &mut super::exec::MemAccess<'_, '_>,
    ) {
        let n = insn.t & 0x3;
        let m = (insn.t >> 2) & 0x3;
        let a_s = self.state.win.read_a(insn.s);
        match n {
            0 => self.state.pc = pc.wrapping_add(4).wrapping_add(insn.offset18_s() as u32),
            1 => {
                let target = pc.wrapping_add(4).wrapping_add(insn.imm12_s() as u32);
                let take = match m {
                    0 => a_s == 0,
                    1 => a_s != 0,
                    2 => (a_s as i32) < 0,
                    _ => (a_s as i32) >= 0,
                };
                if take {
                    self.state.pc = target;
                }
            }
            2 => {
                let target = pc.wrapping_add(4).wrapping_add(insn.imm8_s() as u32);
                let imm = B4CONST[usize::from(insn.r)];
                let take = match m {
                    0 => (a_s as i32) == imm,
                    1 => (a_s as i32) != imm,
                    2 => (a_s as i32) < imm,
                    _ => (a_s as i32) >= imm,
                };
                if take {
                    self.state.pc = target;
                }
            }
            _ => match m {
                0 => {
                    let callinc = self.state.ps_callinc();
                    let sp_old = self.state.win.read_a(insn.s);
                    let _ = exec_entry(&mut self.state, pc, insn.s, insn.imm12());
                    if callinc == 0 && insn.s == 1 && sp_old != 0 {
                        let sp_new = self.state.win.read_a(insn.s);
                        let _ = acc.store_u32(sp_new.wrapping_sub(12), sp_old);
                    }
                }
                1 => match insn.r {
                    0 if !self.state.read_br(insn.s) => {
                        self.state.pc = pc.wrapping_add(4).wrapping_add(insn.imm8_s() as u32);
                    }
                    1 if self.state.read_br(insn.s) => {
                        self.state.pc = pc.wrapping_add(4).wrapping_add(insn.imm8_s() as u32);
                    }
                    0 | 1 => {}
                    8..=10 => {
                        let lend = pc.wrapping_add(insn.imm8()).wrapping_add(4);
                        let skip = (insn.r == 9 && a_s == 0) || (insn.r == 10 && (a_s as i32) <= 0);
                        if skip {
                            self.state.pc = lend;
                        } else {
                            self.state.lbeg = next_pc;
                            self.state.lend = lend;
                            self.state.lcount = a_s.wrapping_sub(1);
                        }
                    }
                    _ => tracing::debug!(r = insn.r, "unmodeled Xtensa B1 op"),
                },
                2 | 3 => {
                    let target = pc.wrapping_add(4).wrapping_add(insn.imm8_s() as u32);
                    let imm = B4CONSTU[usize::from(insn.r)];
                    let take = if m == 2 { a_s < imm } else { a_s >= imm };
                    if take {
                        self.state.pc = target;
                    }
                }
                _ => {}
            },
        }
    }

    pub(super) fn exec_branch(&mut self, insn: RawInsn, pc: u32) {
        let a_s = self.state.win.read_a(insn.s);
        let a_t = self.state.win.read_a(insn.t);
        let take = match insn.r {
            0 => (a_s & a_t) == 0,
            1 => a_s == a_t,
            2 => (a_s as i32) < (a_t as i32),
            3 => a_s < a_t,
            4 => (!a_s & a_t) == 0,
            5 => (a_s & (1u32 << (a_t & 31))) == 0,
            6 => (a_s & (1u32 << insn.t)) == 0,
            7 => (a_s & (1u32 << (insn.t | 16))) == 0,
            8 => (a_s & a_t) != 0,
            9 => a_s != a_t,
            10 => (a_s as i32) >= (a_t as i32),
            11 => a_s >= a_t,
            12 => (!a_s & a_t) != 0,
            13 => (a_s & (1u32 << (a_t & 31))) != 0,
            14 => (a_s & (1u32 << insn.t)) != 0,
            15 => (a_s & (1u32 << (insn.t | 16))) != 0,
            _ => false,
        };
        if take {
            self.state.pc = pc.wrapping_add(4).wrapping_add(insn.imm8_s() as u32);
        }
    }
}
