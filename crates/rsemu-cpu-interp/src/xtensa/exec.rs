//! Execution engine for `InterpXtensa` using a borrowed `FastMem` for fast/slow RAM & MMIO.

use rsemu_core::{AccessWidth, RunContext, StepOutcome, StopReason};

use crate::fast_mem::{FastMem, FastStore};

use super::XtensaProfile;
use super::decode::{RawInsn, extui_mask, fetch_insn};
use super::fpu::{exec_fp0, exec_fp1};
use super::regs::{EXCCAUSE_ILLEGAL, XtensaState};
use super::window::exec_retw;

/// Active interrupt record `(exc_num, level)`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ActiveIrq {
    pub exc_num: u32,
    pub level: u8,
}

/// Per-instruction memory/runtime access bundle locked once per `run_budget`.
pub(super) struct MemAccess<'a, 'b> {
    mem: &'a mut FastMem,
    ctx: &'a mut RunContext<'b>,
    live_insns: u64,
    stop: &'a mut bool,
    budget: &'a mut u64,
}

impl MemAccess<'_, '_> {
    #[inline(always)]
    fn load_u8(&mut self, addr: u32) -> Result<u32, String> {
        match self.mem.fast_load_u8(addr) {
            Some(v) => Ok(v),
            None => self.mem.load_slow(
                addr,
                AccessWidth::Byte,
                self.ctx,
                self.live_insns,
                self.stop,
                self.budget,
            ),
        }
    }

    #[inline(always)]
    fn load_u16(&mut self, addr: u32) -> Result<u32, String> {
        match self.mem.fast_load_u16(addr) {
            Some(v) => Ok(v),
            None => self.mem.load_slow(
                addr,
                AccessWidth::HalfWord,
                self.ctx,
                self.live_insns,
                self.stop,
                self.budget,
            ),
        }
    }

    #[inline(always)]
    fn load_u32(&mut self, addr: u32) -> Result<u32, String> {
        match self.mem.fast_load_u32(addr) {
            Some(v) => Ok(v),
            None => self.mem.load_slow(
                addr,
                AccessWidth::Word,
                self.ctx,
                self.live_insns,
                self.stop,
                self.budget,
            ),
        }
    }

    #[inline(always)]
    fn store_u8(&mut self, addr: u32, val: u32) -> Result<(), String> {
        match self.mem.fast_store_u8(addr, val) {
            FastStore::Hit | FastStore::HitCode => Ok(()),
            FastStore::Slow => self.mem.store_slow(
                addr,
                AccessWidth::Byte,
                val,
                self.ctx,
                self.live_insns,
                self.stop,
                self.budget,
            ),
        }
    }

    #[inline(always)]
    fn store_u16(&mut self, addr: u32, val: u32) -> Result<(), String> {
        match self.mem.fast_store_u16(addr, val) {
            FastStore::Hit | FastStore::HitCode => Ok(()),
            FastStore::Slow => self.mem.store_slow(
                addr,
                AccessWidth::HalfWord,
                val,
                self.ctx,
                self.live_insns,
                self.stop,
                self.budget,
            ),
        }
    }

    #[inline(always)]
    pub(super) fn store_u32(&mut self, addr: u32, val: u32) -> Result<(), String> {
        match self.mem.fast_store_u32(addr, val) {
            FastStore::Hit | FastStore::HitCode => Ok(()),
            FastStore::Slow => self.mem.store_slow(
                addr,
                AccessWidth::Word,
                val,
                self.ctx,
                self.live_insns,
                self.stop,
                self.budget,
            ),
        }
    }
}

/// Mutable execution engine owned by `InterpXtensa`.
pub(crate) struct ExecEngine {
    pub state: XtensaState,
    pub active_irqs: Vec<ActiveIrq>,
}

impl ExecEngine {
    pub(crate) fn new(profile: XtensaProfile, core_id: u32) -> Self {
        Self {
            state: XtensaState::new(profile, core_id),
            active_irqs: Vec::new(),
        }
    }

    pub(crate) fn reset(&mut self, entry_addr: u32) {
        self.state.reset(entry_addr);
        self.active_irqs.clear();
    }

    /// Delivers an interrupt if enabled in `INTENABLE` and allowed by current `PS`.
    pub(crate) fn deliver_interrupt(&mut self, exc_num: u32, ctx: &mut RunContext<'_>) -> bool {
        if exc_num >= 32 {
            return false;
        }
        let bit = 1u32 << exc_num;
        self.state.interrupt |= bit;
        if (self.state.intenable & bit) == 0 {
            return false;
        }

        // `SimMachine` calls `deliver_exception` before `acknowledge`, so `next_pending()`
        // carries the exact `PendingException.priority` for this `exc_num`.
        let level = match ctx.intc.next_pending() {
            Some(pending) if pending.number == exc_num => {
                XtensaState::priority_to_level(pending.priority)
            }
            _ => 1,
        };

        let acceptable = if level >= 7 {
            self.state.ps_intlevel() < 7
        } else {
            !self.state.ps_excm() && level > self.state.ps_intlevel()
        };
        if !acceptable {
            return false;
        }

        self.state.waiting = false;
        self.state.enter_interrupt_level(level, self.state.pc);
        self.active_irqs.push(ActiveIrq { exc_num, level });
        true
    }

    pub(super) fn complete_irq_level(&mut self, level: u8, ctx: &mut RunContext<'_>) {
        if let Some(pos) = self.active_irqs.iter().rposition(|a| a.level == level) {
            let irq = self.active_irqs.remove(pos);
            ctx.intc.complete(irq.exc_num);
        }
    }

    /// Executes up to `max_insns` instructions against `mem` and `ctx`.
    pub(crate) fn run_budget(
        &mut self,
        mem: &mut FastMem,
        max_insns: u64,
        ctx: &mut RunContext<'_>,
    ) -> Result<StepOutcome, String> {
        if self.state.waiting {
            return Ok(StepOutcome {
                insns_executed: 0,
                stop_reason: StopReason::Wfi,
            });
        }
        let mut budget = max_insns;
        let mut executed = 0u64;
        let mut stop_requested = false;

        while executed < budget {
            let pc = self.state.pc;
            let Some(insn) = fetch_insn(mem, pc) else {
                return Ok(StepOutcome {
                    insns_executed: executed,
                    stop_reason: StopReason::Fault(format!(
                        "Xtensa unmapped instruction fetch @0x{pc:08x}"
                    )),
                });
            };

            let next_pc = pc.wrapping_add(u32::from(insn.len));
            self.state.pc = next_pc;
            self.state.ccount = self.state.ccount.wrapping_add(1);
            executed += 1;

            let mut acc = MemAccess {
                mem,
                ctx,
                live_insns: executed,
                stop: &mut stop_requested,
                budget: &mut budget,
            };

            let early = match if (insn.op0 & 0x8) != 0 {
                self.exec_narrow(insn, pc, next_pc, &mut acc)
            } else {
                self.exec_wide(insn, pc, next_pc, &mut acc)
            } {
                Ok(v) => v,
                Err(msg) => {
                    self.state.pc = pc;
                    return Ok(StepOutcome {
                        insns_executed: executed,
                        stop_reason: StopReason::Fault(msg),
                    });
                }
            };

            // Zero-overhead hardware loop wrap check when advancing sequentially to `LEND`.
            if self.state.lcount > 0 && self.state.pc == self.state.lend {
                self.state.lcount -= 1;
                self.state.pc = self.state.lbeg;
            }

            if let Some(reason) = early {
                return Ok(StepOutcome {
                    insns_executed: executed,
                    stop_reason: reason,
                });
            }
            if stop_requested {
                return Ok(StepOutcome {
                    insns_executed: executed,
                    stop_reason: StopReason::MmioStop,
                });
            }
        }

        Ok(StepOutcome {
            insns_executed: executed,
            stop_reason: StopReason::BudgetReached,
        })
    }

    fn exec_narrow(
        &mut self,
        insn: RawInsn,
        pc: u32,
        next_pc: u32,
        acc: &mut MemAccess<'_, '_>,
    ) -> Result<Option<StopReason>, String> {
        let (s, t, r) = (insn.s, insn.t, insn.r);
        match insn.op0 {
            8 => {
                // L32I.N at, as, imm4
                let addr = self.state.win.read_a(s).wrapping_add(u32::from(r) << 2);
                let val = acc.load_u32(addr)?;
                self.state.win.write_a(t, val);
            }
            9 => {
                // S32I.N at, as, imm4
                let addr = self.state.win.read_a(s).wrapping_add(u32::from(r) << 2);
                let val = self.state.win.read_a(t);
                acc.store_u32(addr, val)?;
            }
            10 => {
                let res = self
                    .state
                    .win
                    .read_a(s)
                    .wrapping_add(self.state.win.read_a(t));
                self.state.win.write_a(r, res);
            }
            11 => {
                let imm = if t == 0 { -1i32 } else { i32::from(t) };
                let res = self.state.win.read_a(s).wrapping_add(imm as u32);
                self.state.win.write_a(r, res);
            }
            12 => {
                if (t & 0x8) == 0 {
                    let imm7 = (u32::from(t & 0x7) << 4) | u32::from(r);
                    let imm = if (imm7 & 0x60) == 0x60 {
                        (imm7 as i32) - 128
                    } else {
                        imm7 as i32
                    };
                    self.state.win.write_a(s, imm as u32);
                } else {
                    let imm6 = (u32::from(t & 0x3) << 4) | u32::from(r);
                    let target = pc.wrapping_add(imm6).wrapping_add(4);
                    let val = self.state.win.read_a(s);
                    let take = if (t & 0x4) == 0 { val == 0 } else { val != 0 };
                    if take {
                        self.state.pc = target;
                    }
                }
            }
            13 => {
                if r == 0 {
                    let val = self.state.win.read_a(s);
                    self.state.win.write_a(t, val);
                } else if r == 15 {
                    match t {
                        0 => self.state.pc = self.state.win.read_a(0),
                        1 => exec_retw(&mut self.state, pc),
                        2 => return Ok(Some(StopReason::Halted)),
                        3 => {}
                        6 => self.state.enter_user_exception(EXCCAUSE_ILLEGAL, pc, 0),
                        _ => {
                            let _ = next_pc;
                            tracing::debug!(t, "unmodeled Xtensa ST3 narrow op");
                        }
                    }
                } else {
                    tracing::debug!(r, t, "unmodeled Xtensa op0=13 narrow op");
                }
            }
            op => tracing::debug!(op, "unmodeled Xtensa narrow op"),
        }
        Ok(None)
    }

    fn exec_wide(
        &mut self,
        insn: RawInsn,
        pc: u32,
        next_pc: u32,
        acc: &mut MemAccess<'_, '_>,
    ) -> Result<Option<StopReason>, String> {
        match insn.op0 {
            0 => return self.exec_qrst(insn, pc, next_pc, acc),
            1 => {
                let base = if (self.state.litbase & 1) != 0 {
                    self.state.litbase & !0xFFF
                } else {
                    pc.wrapping_add(3) & !0x3
                };
                let off = ((insn.imm16() | 0xFFFF_0000) << 2) as i32;
                let addr = base.wrapping_add(off as u32);
                let val = acc.load_u32(addr)?;
                self.state.win.write_a(insn.t, val);
            }
            2 => self.exec_lsai(insn, acc)?,
            3 => self.exec_lsci(insn, acc)?,
            5 => self.exec_calln(insn, pc, next_pc),
            6 => self.exec_si(insn, pc, next_pc, acc),
            7 => self.exec_branch(insn, pc),
            op => tracing::debug!(op, "unmodeled Xtensa op0"),
        }
        Ok(None)
    }

    fn exec_qrst(
        &mut self,
        insn: RawInsn,
        pc: u32,
        next_pc: u32,
        acc: &mut MemAccess<'_, '_>,
    ) -> Result<Option<StopReason>, String> {
        let (op1, op2, r, s, t) = (insn.op1, insn.op2, insn.r, insn.s, insn.t);
        match op1 {
            0 => return self.exec_rst0(op2, r, s, t, pc, next_pc, acc.ctx, acc.stop),
            1 => self.exec_rst1(op2, r, s, t, insn.sr(), acc.stop),
            2 => self.exec_rst2(op2, r, s, t, pc),
            3 => self.exec_rst3(op2, r, s, t, insn, acc.stop),
            4 | 5 => {
                let sh = u32::from(((op1 & 1) << 4) | s);
                let val = (self.state.win.read_a(t) >> sh) & extui_mask(op2);
                self.state.win.write_a(r, val);
            }
            9 => {
                let off = (u32::from(r) << 2).wrapping_sub(64);
                let addr = self.state.win.read_a(s).wrapping_add(off);
                match op2 {
                    0 => {
                        let val = acc.load_u32(addr)?;
                        self.state.win.write_a(t, val);
                    }
                    4 => {
                        let val = self.state.win.read_a(t);
                        acc.store_u32(addr, val)?;
                    }
                    _ => tracing::debug!(op2, "unmodeled Xtensa op0=0 op1=9"),
                }
            }
            10 => exec_fp0(&mut self.state, op2, r, s, t),
            11 => exec_fp1(&mut self.state, op2, r, s, t),
            _ => tracing::debug!(op1, op2, "unmodeled Xtensa QRST op1"),
        }
        Ok(None)
    }

    fn exec_lsai(&mut self, insn: RawInsn, acc: &mut MemAccess<'_, '_>) -> Result<(), String> {
        let (r, s, t) = (insn.r, insn.s, insn.t);
        let base = self.state.win.read_a(s);
        let imm8 = insn.imm8();
        match r {
            0 => {
                let v = acc.load_u8(base.wrapping_add(imm8))?;
                self.state.win.write_a(t, v);
            }
            1 => {
                let v = acc.load_u16(base.wrapping_add(imm8 << 1))?;
                self.state.win.write_a(t, v);
            }
            2 | 11 => {
                let v = acc.load_u32(base.wrapping_add(imm8 << 2))?;
                self.state.win.write_a(t, v);
            }
            4 => acc.store_u8(base.wrapping_add(imm8), self.state.win.read_a(t))?,
            5 => acc.store_u16(base.wrapping_add(imm8 << 1), self.state.win.read_a(t))?,
            6 | 15 => acc.store_u32(base.wrapping_add(imm8 << 2), self.state.win.read_a(t))?,
            7 => {}
            9 => {
                let v = acc.load_u16(base.wrapping_add(imm8 << 1))?;
                self.state.win.write_a(t, (v as u16) as i16 as i32 as u32);
            }
            10 => self.state.win.write_a(t, insn.imm12_movi() as u32),
            12 => self
                .state
                .win
                .write_a(t, base.wrapping_add(insn.imm8_s() as u32)),
            13 => self
                .state
                .win
                .write_a(t, base.wrapping_add((insn.imm8_s() << 8) as u32)),
            14 => {
                let addr = base.wrapping_add(imm8 << 2);
                let old = acc.load_u32(addr)?;
                if old == self.state.scompare1 {
                    acc.store_u32(addr, self.state.win.read_a(t))?;
                }
                self.state.win.write_a(t, old);
            }
            _ => tracing::debug!(r, "unmodeled Xtensa LSAI op"),
        }
        Ok(())
    }

    fn exec_lsci(&mut self, insn: RawInsn, acc: &mut MemAccess<'_, '_>) -> Result<(), String> {
        let addr = self.state.win.read_a(insn.s).wrapping_add(insn.imm8() << 2);
        let ti = usize::from(insn.t & 0xF);
        match insn.r {
            0 => self.state.fpu.fr[ti] = f32::from_bits(acc.load_u32(addr)?),
            4 => acc.store_u32(addr, self.state.fpu.fr[ti].to_bits())?,
            8 => {
                self.state.fpu.fr[ti] = f32::from_bits(acc.load_u32(addr)?);
                self.state.win.write_a(insn.s, addr);
            }
            12 => {
                acc.store_u32(addr, self.state.fpu.fr[ti].to_bits())?;
                self.state.win.write_a(insn.s, addr);
            }
            _ => tracing::debug!(r = insn.r, "unmodeled Xtensa LSCI op"),
        }
        Ok(())
    }
}
