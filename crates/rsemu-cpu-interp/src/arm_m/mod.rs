//! Pure-Rust ARM Cortex-M (`M0`/`M0+`/`M3`/`M4`/`M7`/`M33`) interpreter backend.
//!
//! Uses a flat `Vec<ArmOp>` arena and a 4096-entry direct-mapped basic-block cache with
//! pre-baked `IT` block conditions and zero `unsafe` code for native and WASM builds.

mod decode16;
mod decode32;
mod exec;

use rsemu_core::{
    AccessWidth, AddressSpace, CpuBackend, DispatchEnv, RunContext, StepOutcome, StopReason,
};

use crate::fast_mem::FastMem;

use self::decode16::decode_t16;
use self::decode32::decode_t32;
use self::exec::{ARM_EXC_RETURN_BASE, BlockExit, ExecState, exec_block};

const BLOCK_CACHE_LEN: usize = 4096;
const BLOCK_CACHE_MASK: usize = BLOCK_CACHE_LEN - 1;
const MAX_BLOCK_OPS: usize = 64;
const MAX_ARENA_OPS: usize = 262_144;

pub(crate) const FLAG_SET_FLAGS: u8 = 1 << 0;
pub(crate) const FLAG_IMM_CARRY: u8 = 1 << 1;
pub(crate) const FLAG_HAS_IMM_CARRY: u8 = 1 << 2;
pub(crate) const FLAG_WRITEBACK: u8 = 1 << 3;
pub(crate) const FLAG_PREINDEX: u8 = 1 << 4;
pub(crate) const FLAG_IS_LIT: u8 = 1 << 5;
pub(crate) const FLAG_EXT_ADD: u8 = 1 << 6;

/// Supported ARM Cortex-M microarchitecture profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmMProfile {
    CortexM0,
    CortexM0Plus,
    CortexM3,
    CortexM4,
    CortexM7,
    CortexM33,
}

impl ArmMProfile {
    /// Returns the human-readable profile name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::CortexM0 => "Cortex-M0",
            Self::CortexM0Plus => "Cortex-M0+",
            Self::CortexM3 => "Cortex-M3",
            Self::CortexM4 => "Cortex-M4",
            Self::CortexM7 => "Cortex-M7",
            Self::CortexM33 => "Cortex-M33",
        }
    }

    /// Returns whether this profile implements `BASEPRI` masking.
    pub const fn has_basepri(self) -> bool {
        !matches!(self, Self::CortexM0 | Self::CortexM0Plus)
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpKind {
    Nop,
    MovImm,
    MvnImm,
    Movt,
    AddImm,
    AdcImm,
    SubImm,
    SbcImm,
    RsbImm,
    AndImm,
    OrrImm,
    OrnImm,
    EorImm,
    BicImm,
    CmpImm,
    CmpImmRev,
    CmnImm,
    TstImm,
    TeqImm,
    MovReg,
    MvnReg,
    AddReg,
    AdcReg,
    SubReg,
    SbcReg,
    RsbReg,
    AndReg,
    OrrReg,
    OrnReg,
    EorReg,
    BicReg,
    CmpReg,
    CmnReg,
    TstReg,
    TeqReg,
    ShiftReg,
    Mul,
    Mla,
    Mls,
    Umull,
    Smull,
    Umlal,
    Smlal,
    Udiv,
    Sdiv,
    Extend,
    BitOp,
    Bfx,
    Bfi,
    Sat,
    LoadImm,
    StoreImm,
    LoadReg,
    StoreReg,
    Ldrd,
    Strd,
    Ldm,
    Stm,
    Ldrex,
    Strex,
    Clrex,
    Branch,
    Bl,
    Bx,
    AddPcReg,
    MovPcReg,
    Cbz,
    Tb,
    Cps,
    Mrs,
    Msr,
    Wfi,
    Svc,
    Bkpt,
    Udf,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct ArmOp {
    pub kind: OpKind,
    pub cond: u8,
    pub rd: u8,
    pub rn: u8,
    pub rm: u8,
    pub flags: u8,
    pub shift: u8,
    pub aux: u8,
    pub imm: u32,
}

#[derive(Debug, Clone, Copy, Default)]
struct BlockSlot {
    pc: u32,
    end_pc: u32,
    epoch: u64,
    start: u32,
    len: u16,
}

/// Pure-Rust ARM Cortex-M CPU backend implementing `CpuBackend`.
pub struct InterpArmM {
    profile: ArmMProfile,
    mem: FastMem,
    arena: Vec<ArmOp>,
    cache: Box<[BlockSlot; BLOCK_CACHE_LEN]>,
    cache_epoch: u64,
    regs: [u32; 16],
    n: bool,
    z: bool,
    c: bool,
    v: bool,
    ipsr: u32,
    msp: u32,
    psp: u32,
    primask: u32,
    basepri: u32,
    faultmask: u32,
    control: u32,
    exclusive_addr: Option<u32>,
    vtor: u64,
    active_exceptions: Vec<u32>,
}

impl InterpArmM {
    /// Creates a new pure-Rust ARM Cortex-M CPU backend.
    pub fn new(profile: ArmMProfile) -> Result<Self, String> {
        Ok(Self {
            profile,
            mem: FastMem::new(),
            arena: Vec::with_capacity(4096),
            cache: Box::new([BlockSlot::default(); BLOCK_CACHE_LEN]),
            cache_epoch: 0,
            regs: [0; 16],
            n: false,
            z: false,
            c: false,
            v: false,
            ipsr: 0,
            msp: 0,
            psp: 0,
            primask: 0,
            basepri: 0,
            faultmask: 0,
            control: 0,
            exclusive_addr: None,
            vtor: 0,
            active_exceptions: Vec::new(),
        })
    }

    /// Returns the configured Cortex-M profile.
    pub fn profile(&self) -> ArmMProfile {
        self.profile
    }

    /// Updates the vector table base address tracked for exception dispatch.
    pub fn set_vtor(&mut self, vtor: u64) {
        self.vtor = vtor;
    }

    #[inline(always)]
    fn sync_cache_epoch(&mut self) {
        let mem_ep = self.mem.code_write_epoch();
        if mem_ep != self.cache_epoch || self.arena.len() >= MAX_ARENA_OPS {
            self.arena.clear();
            self.cache.fill(BlockSlot::default());
            self.cache_epoch = mem_ep;
        }
    }

    #[inline(always)]
    fn ensure_block(&mut self, pc: u32) -> Result<BlockSlot, String> {
        let idx = ((pc >> 1) as usize) & BLOCK_CACHE_MASK;
        let slot = self.cache[idx];
        if slot.epoch == self.cache_epoch && slot.pc == pc && slot.len > 0 {
            return Ok(slot);
        }
        self.compile_block(pc, idx)
    }

    fn compile_block(&mut self, start_pc: u32, slot_idx: usize) -> Result<BlockSlot, String> {
        if self.arena.len() + MAX_BLOCK_OPS + 8 > MAX_ARENA_OPS {
            self.arena.clear();
            self.cache.fill(BlockSlot::default());
        }
        let start = self.arena.len() as u32;
        let mut cur_pc = start_pc & !1;
        let mut it_state: u8 = 0; // bits 7..4 = basecond, bits 3..0 = mask
        let mut count: u16 = 0;

        loop {
            let Some(hw1) = self.mem.fetch_u16(cur_pc) else {
                if count == 0 {
                    return Err(format!("ARM unmapped instruction fetch @0x{cur_pc:08x}"));
                }
                break;
            };
            let in_it = (it_state & 0x0F) != 0;
            let cond = if in_it { it_state >> 4 } else { 0x0E };

            let (op, ends_block, next_it, size) = if (hw1 & 0xF800) >= 0xE800 {
                let Some(hw2) = self.mem.fetch_u16(cur_pc.wrapping_add(2)) else {
                    if count == 0 {
                        return Err(format!("ARM truncated 32-bit fetch @0x{cur_pc:08x}"));
                    }
                    break;
                };
                let (op, ends) = decode_t32(hw1, hw2, cur_pc, cond);
                (op, ends, None, 4u32)
            } else {
                let (op, ends, nit) = decode_t16(hw1, cur_pc, cond, in_it);
                (op, ends, nit, 2u32)
            };

            self.arena.push(op);
            cur_pc = cur_pc.wrapping_add(size);
            count += 1;

            if let Some(new_it) = next_it {
                it_state = new_it;
            } else if in_it {
                it_state = advance_it(it_state);
            }

            if ends_block {
                break;
            }
            if usize::from(count) >= MAX_BLOCK_OPS && (it_state & 0x0F) == 0 {
                break;
            }
            if usize::from(count) >= MAX_BLOCK_OPS + 4 {
                break;
            }
        }

        let slot = BlockSlot {
            pc: start_pc & !1,
            end_pc: cur_pc,
            epoch: self.cache_epoch,
            start,
            len: count,
        };
        self.cache[slot_idx] = slot;
        Ok(slot)
    }

    fn read_vtor_from_scb(&mut self, ctx: &mut RunContext<'_>) -> u64 {
        let mut stop = false;
        let mut env = DispatchEnv {
            now_ps: ctx.now_ps,
            clocks: ctx.clocks,
            scheduler: ctx.scheduler,
            intc: ctx.intc,
            stop_requested: &mut stop,
            dma_override: Some(&mut self.mem),
        };
        if let Ok(val) = ctx
            .address_space
            .read(0xE000_ED08, AccessWidth::Word, &mut env)
            && val != 0
        {
            return u64::from(val);
        }
        self.vtor
    }

    fn handle_exc_return(&mut self, ctx: &mut RunContext<'_>) -> bool {
        if self.active_exceptions.is_empty() || self.regs[15] < ARM_EXC_RETURN_BASE {
            return false;
        }
        let exc_return = self.regs[15];
        let use_psp = (exc_return & 0x4) != 0;
        let sp = if use_psp { self.psp } else { self.msp };

        let read_w = |off: u32| -> Option<u32> { self.mem.read_u32_ram(sp.wrapping_add(off)) };
        let (Some(r0), Some(r1), Some(r2), Some(r3), Some(r12), Some(lr), Some(ret_pc), Some(xpsr)) = (
            read_w(0),
            read_w(4),
            read_w(8),
            read_w(12),
            read_w(16),
            read_w(20),
            read_w(24),
            read_w(28),
        ) else {
            return false;
        };

        self.regs[0] = r0;
        self.regs[1] = r1;
        self.regs[2] = r2;
        self.regs[3] = r3;
        self.regs[12] = r12;
        self.regs[14] = lr;
        self.regs[15] = ret_pc & !1;
        self.n = (xpsr & (1 << 31)) != 0;
        self.z = (xpsr & (1 << 30)) != 0;
        self.c = (xpsr & (1 << 29)) != 0;
        self.v = (xpsr & (1 << 28)) != 0;
        self.ipsr = xpsr & 0x1FF;

        let pad = if (xpsr & (1 << 9)) != 0 { 4 } else { 0 };
        let next_sp = sp.wrapping_add(32 + pad);
        if use_psp {
            self.psp = next_sp;
            self.control |= 0x2;
        } else {
            self.msp = next_sp;
            self.control &= !0x2;
        }
        self.regs[13] = next_sp;
        self.exclusive_addr = None;

        if let Some(done_exc) = self.active_exceptions.pop() {
            ctx.intc.complete(done_exc);
        }
        true
    }

    #[inline(always)]
    fn sync_active_sp_in(&mut self) {
        if (self.control & 2) != 0 && self.active_exceptions.is_empty() {
            self.psp = self.regs[13];
        } else {
            self.msp = self.regs[13];
        }
    }

    #[inline(always)]
    fn xpsr_val(&self) -> u32 {
        (u32::from(self.n) << 31)
            | (u32::from(self.z) << 30)
            | (u32::from(self.c) << 29)
            | (u32::from(self.v) << 28)
            | (1 << 24)
            | (self.ipsr & 0x1FF)
    }
}

#[inline(always)]
fn advance_it(it_state: u8) -> u8 {
    let mask = it_state & 0x0F;
    if (mask & 0x07) == 0 {
        0
    } else {
        let base_cond_3 = (it_state >> 5) & 0x07;
        let next_first = (it_state >> 4) & 0x01;
        let next_bit = (mask >> 3) & 0x01;
        let _ = next_first;
        (base_cond_3 << 5) | (next_bit << 4) | ((mask << 1) & 0x0F)
    }
}

impl CpuBackend for InterpArmM {
    fn reset(&mut self, address_space: &AddressSpace, entry_addr: u64) -> Result<(), String> {
        self.mem.reset_from(address_space);
        self.arena.clear();
        self.cache.fill(BlockSlot::default());
        self.cache_epoch = self.mem.code_write_epoch();
        self.vtor = entry_addr;
        self.active_exceptions.clear();

        let mut sp_bytes = [0u8; 4];
        let mut pc_bytes = [0u8; 4];
        address_space.read_mem_bytes(entry_addr, &mut sp_bytes)?;
        address_space.read_mem_bytes(entry_addr + 4, &mut pc_bytes)?;
        let sp = u32::from_le_bytes(sp_bytes);
        let reset_pc = u32::from_le_bytes(pc_bytes) & !1;

        self.regs = [0; 16];
        self.regs[13] = sp;
        self.regs[14] = 0xFFFF_FFFF;
        self.regs[15] = reset_pc;
        self.msp = sp;
        self.psp = 0;
        self.control = 0;
        self.primask = 0;
        self.basepri = 0;
        self.faultmask = 0;
        self.n = false;
        self.z = false;
        self.c = false;
        self.v = false;
        self.ipsr = 0;
        self.exclusive_addr = None;
        Ok(())
    }

    fn run_budget(
        &mut self,
        max_insns: u64,
        ctx: &mut RunContext<'_>,
    ) -> Result<StepOutcome, String> {
        if self.handle_exc_return(ctx) {
            return Ok(StepOutcome {
                insns_executed: 0,
                stop_reason: StopReason::BudgetReached,
            });
        }

        let mut executed = 0u64;
        let mut budget = max_insns.max(1);
        let mut stop_reason = StopReason::BudgetReached;

        while executed < budget {
            let pc = self.regs[15];
            if pc == 0xFFFF_FFFE {
                stop_reason = StopReason::Halted;
                break;
            }
            if pc >= ARM_EXC_RETURN_BASE && !self.active_exceptions.is_empty() {
                self.handle_exc_return(ctx);
                stop_reason = StopReason::BudgetReached;
                break;
            }

            self.sync_cache_epoch();
            let slot = match self.ensure_block(pc) {
                Ok(s) => s,
                Err(e) => {
                    stop_reason = StopReason::Fault(e);
                    break;
                }
            };
            let start = slot.start as usize;
            let end = start + usize::from(slot.len);

            let mut st = ExecState {
                regs: self.regs,
                n: self.n,
                z: self.z,
                c: self.c,
                v: self.v,
                ipsr: self.ipsr,
                msp: self.msp,
                psp: self.psp,
                primask: self.primask,
                basepri: self.basepri,
                faultmask: self.faultmask,
                control: self.control,
                exclusive_addr: self.exclusive_addr,
                in_exception: !self.active_exceptions.is_empty(),
                profile: self.profile,
                mem: &mut self.mem,
                ctx,
                budget,
                stop_requested: false,
                insns_base: executed,
                block_insns: 0,
            };

            let exit = exec_block(&mut st, &self.arena[start..end], slot.end_pc)?;
            executed = executed.saturating_add(st.block_insns);
            budget = st.budget;
            let stop_req = st.stop_requested;
            self.regs = st.regs;
            self.n = st.n;
            self.z = st.z;
            self.c = st.c;
            self.v = st.v;
            self.ipsr = st.ipsr;
            self.msp = st.msp;
            self.psp = st.psp;
            self.primask = st.primask;
            self.basepri = st.basepri;
            self.faultmask = st.faultmask;
            self.control = st.control;
            self.exclusive_addr = st.exclusive_addr;

            match exit {
                BlockExit::Continue => {
                    if stop_req {
                        stop_reason = StopReason::MmioStop;
                        break;
                    }
                }
                BlockExit::ExcReturn => {
                    self.handle_exc_return(ctx);
                    stop_reason = StopReason::BudgetReached;
                    break;
                }
                BlockExit::Wfi => {
                    stop_reason = StopReason::Wfi;
                    break;
                }
                BlockExit::Svc => {
                    if self.deliver_exception(11, ctx)? {
                        stop_reason = StopReason::BudgetReached;
                    } else {
                        stop_reason = StopReason::Fault("unhandled SVC".to_string());
                    }
                    break;
                }
                BlockExit::Halted => {
                    stop_reason = StopReason::Halted;
                    break;
                }
                BlockExit::Fault(msg) => {
                    stop_reason = StopReason::Fault(msg);
                    break;
                }
            }
        }

        Ok(StepOutcome {
            insns_executed: executed,
            stop_reason,
        })
    }

    fn can_accept_exception(&self, priority: u8) -> bool {
        if !self.active_exceptions.is_empty() {
            return false;
        }
        if (self.primask & 1) != 0 {
            return false;
        }
        if self.profile.has_basepri() && self.basepri != 0 && priority >= self.basepri as u8 {
            return false;
        }
        true
    }

    fn deliver_exception(
        &mut self,
        exc_num: u32,
        ctx: &mut RunContext<'_>,
    ) -> Result<bool, String> {
        let vtor = self.read_vtor_from_scb(ctx) as u32;
        let vec_addr = vtor.wrapping_add(exc_num.wrapping_mul(4));
        let Some(handler_raw) = self.mem.read_u32_ram(vec_addr) else {
            return Ok(false);
        };
        let handler_pc = handler_raw & !1;
        if handler_pc == 0 {
            return Ok(false);
        }

        self.sync_active_sp_in();
        let using_psp = (self.control & 0x2) != 0;
        let cur_sp = if using_psp { self.psp } else { self.msp };
        let frame_sp = cur_sp.wrapping_sub(32) & !0x7;
        let stacked_xpsr = self.xpsr_val() | if (cur_sp & 4) != 0 { 1 << 9 } else { 0 };

        let frame = [
            self.regs[0],
            self.regs[1],
            self.regs[2],
            self.regs[3],
            self.regs[12],
            self.regs[14],
            self.regs[15] & !1,
            stacked_xpsr,
        ];
        for (i, val) in frame.iter().enumerate() {
            if !self
                .mem
                .write_u32_ram(frame_sp.wrapping_add((i * 4) as u32), *val)
            {
                return Err(format!(
                    "exception stack push failed @0x{:08x}",
                    frame_sp.wrapping_add((i * 4) as u32)
                ));
            }
        }

        let exc_return = if using_psp {
            0xFFFF_FFFDu32
        } else {
            0xFFFF_FFF9u32
        };
        if using_psp {
            self.psp = frame_sp;
            self.control &= !0x2;
        } else {
            self.msp = frame_sp;
        }
        self.regs[13] = frame_sp;
        self.regs[14] = exc_return;
        self.regs[15] = handler_pc;
        self.ipsr = exc_num & 0x1FF;
        self.exclusive_addr = None;
        self.active_exceptions.push(exc_num);
        Ok(true)
    }

    fn in_exception(&self) -> bool {
        !self.active_exceptions.is_empty()
    }

    fn pc(&self) -> u64 {
        u64::from(self.regs[15])
    }

    fn sp(&self) -> u64 {
        u64::from(self.regs[13])
    }

    fn read_reg(&self, index: u32) -> Result<u64, String> {
        let val = self
            .regs
            .get(index as usize)
            .ok_or_else(|| format!("invalid ARM register index: {index}"))?;
        Ok(u64::from(*val))
    }

    fn write_reg(&mut self, index: u32, value: u64) -> Result<(), String> {
        let slot = self
            .regs
            .get_mut(index as usize)
            .ok_or_else(|| format!("invalid ARM register index: {index}"))?;
        *slot = value as u32;
        if index == 13 {
            self.sync_active_sp_in();
        }
        Ok(())
    }

    fn read_mem(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        let addr32 = u32::try_from(addr)
            .map_err(|_| format!("ARM read_mem out of 32-bit range: 0x{addr:x}"))?;
        self.mem.read_mem(addr32, buf)
    }

    fn write_mem(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        let addr32 = u32::try_from(addr)
            .map_err(|_| format!("ARM write_mem out of 32-bit range: 0x{addr:x}"))?;
        self.mem.write_mem(addr32, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{
        ClockTree, InterruptController, MemorySegment, MmioPeripheral, NullInterruptController,
        SimContext, SimMachine,
    };
    use std::sync::{Arc, Mutex};

    fn make_machine(profile: ArmMProfile, code: &[u16], init_sp: u32) -> SimMachine {
        let mut space = AddressSpace::new();
        let mut flash = vec![0u8; 0x2000];
        flash[0..4].copy_from_slice(&init_sp.to_le_bytes());
        flash[4..8].copy_from_slice(&0x0800_0009u32.to_le_bytes());
        for (i, hw) in code.iter().enumerate() {
            let off = 8 + i * 2;
            flash[off..off + 2].copy_from_slice(&hw.to_le_bytes());
        }
        let mut seg = MemorySegment::new("flash", 0x0800_0000, 0x2000, false, true);
        seg.data.copy_from_slice(&flash);
        space.add_segment(seg);
        space.add_segment(MemorySegment::new("sram", 0x2000_0000, 0x4000, true, false));
        let cpu = InterpArmM::new(profile).unwrap();
        let mut clocks = ClockTree::new();
        clocks.set_hz("cpu", 16_000_000);
        SimMachine::new(
            Box::new(cpu),
            space,
            Box::new(NullInterruptController),
            clocks,
            "cpu",
            0x0800_0000,
        )
    }

    #[test]
    fn thumb16_alu_shifts_and_wfi_counting() {
        // movs r0, #1; lsls r0, r0, #31 (0x8000_0000); asrs r1, r0, #0 (#32 -> 0xFFFF_FFFF);
        // lsrs r2, r0, #0 (#32 -> 0); wfi; b .
        let code = [
            0x2001, // movs r0, #1
            0x07C0, // lsls r0, r0, #31
            0x1001, // asrs r1, r0, #0 (imm5=0 => #32)
            0x0802, // lsrs r2, r0, #0 (imm5=0 => #32)
            0xBF30, // wfi
            0xE7FE, // b .
        ];
        let mut m = make_machine(ArmMProfile::CortexM4, &code, 0x2000_1000);
        m.reset().unwrap();
        let rep = m.step_quantum(32).unwrap();
        assert_eq!(rep.stop_reason, StopReason::Wfi);
        assert_eq!(rep.insns_executed, 5);
        assert_eq!(m.read_reg(0).unwrap(), 0x8000_0000);
        assert_eq!(m.read_reg(1).unwrap(), 0xFFFF_FFFF);
        assert_eq!(m.read_reg(2).unwrap(), 0);
    }

    #[test]
    fn it_block_prebake_and_flag_suppression() {
        // movs r0, #5; movs r1, #5; cmp r0, r1 (Z=1,C=1,N=0,V=0)
        // ittee eq (0xBF07):
        //   addeq r0, #0   (executes, MUST NOT clear Z!)
        //   addeq r2, #10  (executes because Z was preserved!)
        //   movne r3, #99  (skipped)
        //   movne r4, #88  (skipped)
        // wfi
        let code = [
            0x2005, // movs r0, #5
            0x2105, // movs r1, #5
            0x4288, // cmp r0, r1
            0xBF07, // ittee eq
            0x3000, // addeq r0, #0 (in IT: must NOT update Z!)
            0x320A, // addeq r2, #10
            0x2363, // movne r3, #99
            0x2458, // movne r4, #88
            0xBF30, // wfi
        ];
        let mut m = make_machine(ArmMProfile::CortexM4, &code, 0x2000_1000);
        m.reset().unwrap();
        let rep = m.step_quantum(32).unwrap();
        assert_eq!(rep.stop_reason, StopReason::Wfi);
        assert_eq!(rep.insns_executed, 9);
        assert_eq!(m.read_reg(0).unwrap(), 5);
        assert_eq!(m.read_reg(2).unwrap(), 10);
        assert_eq!(m.read_reg(3).unwrap(), 0);
        assert_eq!(m.read_reg(4).unwrap(), 0);
    }

    #[test]
    fn thumb2_movw_movt_mul_div_and_expanded_imm_carry() {
        // movw r0, #0xBEEF; movt r0, #0xDEAD
        // movs.w r1, #0x8000_0000 (rotates -> C=1)
        // movw r2, #10; movw r3, #0; udiv r4, r2, r3 (0); sdiv r5, r2, r3 (0)
        // movw r6, #1000; movw r7, #7; udiv r8, r6, r7 (142)
        // umull r9, r10, r0, r6
        // wfi
        let code = [
            0xF64B, 0x60EF, // movw r0, #0xBEEF
            0xF6CD, 0x60AD, // movt r0, #0xDEAD
            0xF05F, 0x4100, // movs.w r1, #0x8000_0000
            0xF240, 0x020A, // movw r2, #10
            0xF240, 0x0300, // movw r3, #0
            0xFBB2, 0xF4F3, // udiv r4, r2, r3
            0xFB92, 0xF5F3, // sdiv r5, r2, r3
            0xF240, 0x36E8, // movw r6, #1000
            0xF240, 0x0707, // movw r7, #7
            0xFBB6, 0xF8F7, // udiv r8, r6, r7
            0xFBA0, 0x9A06, // umull r9, r10, r0, r6
            0xBF30, // wfi
        ];
        let mut m = make_machine(ArmMProfile::CortexM4, &code, 0x2000_1000);
        m.reset().unwrap();
        let rep = m.step_quantum(64).unwrap();
        assert_eq!(rep.stop_reason, StopReason::Wfi);
        assert_eq!(m.read_reg(0).unwrap(), 0xDEAD_BEEF);
        assert_eq!(m.read_reg(1).unwrap(), 0x8000_0000);
        assert_eq!(m.read_reg(4).unwrap(), 0);
        assert_eq!(m.read_reg(5).unwrap(), 0);
        assert_eq!(m.read_reg(8).unwrap(), 142);
        let prod = 0xDEAD_BEEFu64 * 1000u64;
        assert_eq!(m.read_reg(9).unwrap(), u64::from(prod as u32));
        assert_eq!(m.read_reg(10).unwrap(), prod >> 32);
    }

    #[test]
    fn thumb2_ldrex_strex_and_clrex() {
        let code = [
            0xF240, 0x0000, // movw r0, #0x0000
            0xF2C2, 0x0000, // movt r0, #0x2000
            0x2142, // movs r1, #0x42
            0x2277, // movs r2, #0x77
            0xE850, 0x3F00, // ldrex r3, [r0]
            0xE840, 0x1400, // strex r4, r1, [r0] -> success (0)
            0xE840, 0x2500, // strex r5, r2, [r0] -> fail (1)
            0xE850, 0x6F00, // ldrex r6, [r0] -> reads 0x42
            0xF3BF, 0x8F2F, // clrex
            0xE840, 0x2700, // strex r7, r2, [r0] -> fail (1)
            0xBF30, // wfi
        ];
        let mut m = make_machine(ArmMProfile::CortexM4, &code, 0x2000_1000);
        m.reset().unwrap();
        let rep = m.step_quantum(64).unwrap();
        assert_eq!(rep.stop_reason, StopReason::Wfi);
        assert_eq!(m.read_reg(4).unwrap(), 0);
        assert_eq!(m.read_reg(5).unwrap(), 1);
        assert_eq!(m.read_reg(6).unwrap(), 0x42);
        assert_eq!(m.read_reg(7).unwrap(), 1);
    }

    #[test]
    fn ldm_stm_writeback_rules_and_tbb() {
        // Test STMIA r0!, {r0, r1} stores old r0 when lowest; LDMIA r0!, {r0, r1} skips WB.
        // Also test TBB [pc, r2] with r2=1 -> jumps over 1 halfword to target!
        let code = [
            0xF240, 0x0000, // movw r0, #0x0000
            0xF2C2, 0x0000, // movt r0, #0x2000
            0x2199, // movs r1, #0x99
            0xC003, // stmia r0!, {r0, r1} -> [0x2000_0000]=0x2000_0000, [0x2000_0004]=0x99, r0=0x2000_0008
            0x2201, // movs r2, #1
            0xE8DF, 0xF002, // tbb [pc, r2] -> table at +4: [0x01, 0x02] -> offset=2*2=4 bytes
            0x0201, // table bytes: idx0=1, idx1=2 (jumps to +4 from end of tbb)
            0x23FF, // skipped! (movs r3, #0xFF)
            0x2355, // target! (movs r3, #0x55)
            0xBF30, // wfi
        ];
        let mut m = make_machine(ArmMProfile::CortexM4, &code, 0x2000_1000);
        m.reset().unwrap();
        let rep = m.step_quantum(64).unwrap();
        assert_eq!(rep.stop_reason, StopReason::Wfi);
        assert_eq!(m.read_reg(0).unwrap(), 0x2000_0008);
        let mut buf = [0u8; 8];
        m.read_mem(0x2000_0000, &mut buf).unwrap();
        assert_eq!(
            u32::from_le_bytes(buf[0..4].try_into().unwrap()),
            0x2000_0000
        );
        assert_eq!(u32::from_le_bytes(buf[4..8].try_into().unwrap()), 0x99);
        assert_eq!(m.read_reg(3).unwrap(), 0x55);
    }

    #[test]
    fn exception_stack_align_bit9_and_exc_return() {
        use rsemu_core::PendingException;

        struct RecordingIntc {
            pending: Arc<Mutex<Option<PendingException>>>,
            completed: Arc<Mutex<Vec<u32>>>,
        }
        impl InterruptController for RecordingIntc {
            fn raise_irq(&mut self, _irq: u32) {}
            fn lower_irq(&mut self, _irq: u32) {}
            fn next_pending(&self) -> Option<PendingException> {
                *self.pending.lock().unwrap()
            }
            fn acknowledge(&mut self, _exc_num: u32) {
                *self.pending.lock().unwrap() = None;
            }
            fn complete(&mut self, exc: u32) {
                self.completed.lock().unwrap().push(exc);
            }
            fn has_wake_event(&self) -> bool {
                self.pending.lock().unwrap().is_some()
            }
            fn reset(&mut self) {
                *self.pending.lock().unwrap() = None;
                self.completed.lock().unwrap().clear();
            }
        }

        let pending = Arc::new(Mutex::new(None));
        let completed = Arc::new(Mutex::new(Vec::new()));
        let mut space = AddressSpace::new();
        let mut flash = vec![0u8; 0x2000];
        // Deliberately 4-byte (not 8-byte) aligned SP to verify bit 9 stacking pad!
        flash[0..4].copy_from_slice(&0x2000_1004u32.to_le_bytes());
        flash[4..8].copy_from_slice(&0x0800_0081u32.to_le_bytes()); // Reset at 0x0800_0080
        flash[16 * 4..16 * 4 + 4].copy_from_slice(&0x0800_00C1u32.to_le_bytes()); // IRQ0 (exc 16)
        // Main at 0x80: movs r0, #7; wfi; b .
        flash[0x80..0x82].copy_from_slice(&0x2007u16.to_le_bytes());
        flash[0x82..0x84].copy_from_slice(&0xBF30u16.to_le_bytes());
        flash[0x84..0x86].copy_from_slice(&0xE7FEu16.to_le_bytes());
        // Handler at 0xC0: movs r4, #0x44; bx lr
        flash[0xC0..0xC2].copy_from_slice(&0x2444u16.to_le_bytes());
        flash[0xC2..0xC4].copy_from_slice(&0x4770u16.to_le_bytes());

        let mut seg = MemorySegment::new("flash", 0x0800_0000, 0x2000, false, true);
        seg.data.copy_from_slice(&flash);
        space.add_segment(seg);
        space.add_segment(MemorySegment::new("sram", 0x2000_0000, 0x4000, true, false));

        let cpu = InterpArmM::new(ArmMProfile::CortexM4).unwrap();
        let mut clocks = ClockTree::new();
        clocks.set_hz("cpu", 16_000_000);
        let mut m = SimMachine::new(
            Box::new(cpu),
            space,
            Box::new(RecordingIntc {
                pending: pending.clone(),
                completed: completed.clone(),
            }),
            clocks,
            "cpu",
            0x0800_0000,
        );
        m.reset().unwrap();
        *pending.lock().unwrap() = Some(PendingException {
            number: 16,
            priority: 0x20,
        });
        // Run enough quanta to take IRQ 16, execute handler, and EXC_RETURN back to main.
        for _ in 0..4 {
            let _ = m.step_quantum(16).unwrap();
        }
        assert_eq!(m.read_reg(4).unwrap(), 0x44);
        assert_eq!(m.sp(), 0x2000_1004); // 8-byte alignment pad restored exact original SP!
        assert_eq!(*completed.lock().unwrap(), vec![16]);
    }

    #[test]
    fn mmio_write_and_read_execute_exactly_once() {
        struct CountingPeriph(Arc<Mutex<(u32, u32, u32)>>);
        impl MmioPeripheral for CountingPeriph {
            fn name(&self) -> &str {
                "CNT"
            }
            fn read(
                &mut self,
                _offset: u64,
                _width: AccessWidth,
                _ctx: &mut SimContext<'_>,
            ) -> u32 {
                let mut g = self.0.lock().unwrap();
                g.1 += 1;
                g.2
            }
            fn write(
                &mut self,
                _offset: u64,
                _width: AccessWidth,
                value: u32,
                _ctx: &mut SimContext<'_>,
            ) {
                let mut g = self.0.lock().unwrap();
                g.0 += 1;
                g.2 = value;
            }
        }

        let counts = Arc::new(Mutex::new((0u32, 0u32, 0u32)));
        let mut space = AddressSpace::new();
        let mut flash = vec![0u8; 0x1000];
        flash[0..4].copy_from_slice(&0x2000_1000u32.to_le_bytes());
        flash[4..8].copy_from_slice(&0x0800_0009u32.to_le_bytes());
        flash[8..10].copy_from_slice(&0x4902u16.to_le_bytes()); // ldr r1, [pc, #8]
        flash[10..12].copy_from_slice(&0x2055u16.to_le_bytes()); // movs r0, #0x55
        flash[12..14].copy_from_slice(&0x6008u16.to_le_bytes()); // str r0, [r1]
        flash[14..16].copy_from_slice(&0x680Au16.to_le_bytes()); // ldr r2, [r1]
        flash[16..18].copy_from_slice(&0xBF30u16.to_le_bytes()); // wfi
        flash[18..20].copy_from_slice(&0xE7FEu16.to_le_bytes()); // b .
        flash[20..24].copy_from_slice(&0x4000_1000u32.to_le_bytes());

        let mut seg = MemorySegment::new("flash", 0x0800_0000, 0x1000, false, true);
        seg.data.copy_from_slice(&flash);
        space.add_segment(seg);
        space.add_segment(MemorySegment::new("sram", 0x2000_0000, 0x2000, true, false));
        space.register_peripheral(0x4000_1000, 0x100, Box::new(CountingPeriph(counts.clone())));

        let cpu = InterpArmM::new(ArmMProfile::CortexM4).unwrap();
        let mut clocks = ClockTree::new();
        clocks.set_hz("cpu", 16_000_000);
        let mut m = SimMachine::new(
            Box::new(cpu),
            space,
            Box::new(NullInterruptController),
            clocks,
            "cpu",
            0x0800_0000,
        );
        m.reset().unwrap();
        let rep = m.step_quantum(32).unwrap();
        assert_eq!(rep.stop_reason, StopReason::Wfi);
        assert_eq!(m.read_reg(2).unwrap(), 0x55);
        assert_eq!(*counts.lock().unwrap(), (1, 1, 0x55));
    }

    #[test]
    fn cortex_m0_ignores_basepri_and_m4_honors_it() {
        let mut m0 = InterpArmM::new(ArmMProfile::CortexM0).unwrap();
        m0.basepri = 0x40;
        assert!(m0.can_accept_exception(0x80));

        let mut m4 = InterpArmM::new(ArmMProfile::CortexM4).unwrap();
        m4.basepri = 0x40;
        assert!(!m4.can_accept_exception(0x40));
        assert!(!m4.can_accept_exception(0x80));
        assert!(m4.can_accept_exception(0x20));
        m4.primask = 1;
        assert!(!m4.can_accept_exception(0x00));
    }
}
