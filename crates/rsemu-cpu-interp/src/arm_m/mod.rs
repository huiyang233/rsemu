//! Pure-Rust ARM Cortex-M (`M0`/`M0+`/`M3`/`M4`/`M7`/`M33`) interpreter backend.
//!
//! Uses a flat `Vec<ArmOp>` arena and a 4096-entry direct-mapped basic-block cache with
//! pre-baked `IT` block conditions and zero `unsafe` code for native and WASM builds.

mod decode16;
mod decode32;
mod exec;
mod vfp;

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
    Pkh,
    ShiftReg,
    Mul,
    Mla,
    Mls,
    DspMul,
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
    Vfp,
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
    pub next_off: u16,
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
    s: [u32; 32],
    fpscr: u32,
    n: bool,
    z: bool,
    c: bool,
    v: bool,
    q: bool,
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
            s: [0; 32],
            fpscr: 0,
            n: false,
            z: false,
            c: false,
            v: false,
            q: false,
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

            let (mut op, ends_block, next_it, size) = if (hw1 & 0xF800) >= 0xE800 {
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

            cur_pc = cur_pc.wrapping_add(size);
            op.next_off = cur_pc.wrapping_sub(start_pc & !1) as u16;
            self.arena.push(op);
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
        self.msp = self.regs[13];
        let exc_return = self.regs[15];
        let use_psp = (exc_return & 0x4) != 0;
        let is_extended = (exc_return & 0x10) == 0;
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

        let mut ext_s = [0u32; 16];
        let mut ext_fpscr = 0u32;
        if is_extended {
            for (i, slot) in ext_s.iter_mut().enumerate() {
                let Some(val) = read_w(32 + (i as u32) * 4) else {
                    return false;
                };
                *slot = val;
            }
            let Some(val) = read_w(96) else {
                return false;
            };
            ext_fpscr = val;
        }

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
        self.q = (xpsr & (1 << 27)) != 0;
        self.ipsr = xpsr & 0x1FF;

        let frame_size = if is_extended {
            self.s[..16].copy_from_slice(&ext_s);
            self.fpscr = ext_fpscr;
            self.control |= 0x4;
            104u32
        } else {
            self.control &= !0x4;
            32u32
        };

        let pad = if (xpsr & (1 << 9)) != 0 { 4 } else { 0 };
        let next_sp = sp.wrapping_add(frame_size + pad);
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
            | (u32::from(self.q) << 27)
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
        self.s = [0; 32];
        self.fpscr = 0;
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
                s: self.s,
                fpscr: self.fpscr,
                n: self.n,
                z: self.z,
                c: self.c,
                v: self.v,
                q: self.q,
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

            let exit = exec_block(&mut st, &self.arena[start..end], slot.pc, slot.end_pc)?;
            executed = executed.saturating_add(st.block_insns);
            budget = st.budget;
            let stop_req = st.stop_requested;
            self.regs = st.regs;
            self.s = st.s;
            self.fpscr = st.fpscr;
            self.n = st.n;
            self.z = st.z;
            self.c = st.c;
            self.v = st.v;
            self.q = st.q;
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
        if self.profile.has_basepri() && (self.faultmask & 1) != 0 {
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
        let fp_active = (self.control & 0x4) != 0;
        let cur_sp = if using_psp { self.psp } else { self.msp };
        let frame_size: u32 = if fp_active { 104 } else { 32 };
        let frame_sp = cur_sp.wrapping_sub(frame_size) & !0x7;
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
        if fp_active {
            for i in 0..16u32 {
                let addr = frame_sp.wrapping_add(32 + i * 4);
                if !self.mem.write_u32_ram(addr, self.s[i as usize]) {
                    return Err(format!("exception FP stack push failed @0x{addr:08x}"));
                }
            }
            if !self
                .mem
                .write_u32_ram(frame_sp.wrapping_add(96), self.fpscr)
                || !self.mem.write_u32_ram(frame_sp.wrapping_add(100), 0)
            {
                return Err(format!(
                    "exception FP footer push failed @0x{:08x}",
                    frame_sp.wrapping_add(96)
                ));
            }
        }

        let exc_return = match (using_psp, fp_active) {
            (true, true) => 0xFFFF_FFEDu32,
            (true, false) => 0xFFFF_FFFDu32,
            (false, true) => 0xFFFF_FFE9u32,
            (false, false) => 0xFFFF_FFF9u32,
        };
        if using_psp {
            self.psp = frame_sp;
            self.control &= !0x2;
        } else {
            self.msp = frame_sp;
        }
        self.control &= !0x4;
        self.regs[13] = self.msp;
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
        ClockTree, EventScheduler, MemorySegment, MmioPeripheral, NullInterruptController,
        SimContext,
    };

    struct StopOnWriteMmio {
        writes: Vec<(u64, u32)>,
    }

    impl MmioPeripheral for StopOnWriteMmio {
        fn name(&self) -> &str {
            "STOP_MMIO"
        }

        fn read(&mut self, _offset: u64, _width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
            0
        }

        fn write(
            &mut self,
            offset: u64,
            _width: AccessWidth,
            value: u32,
            ctx: &mut SimContext<'_>,
        ) {
            self.writes.push((offset, value));
            ctx.request_cpu_stop();
        }
    }

    fn setup_arm_m4(
        code: &[u16],
        extra_words: &[(u32, u32)],
        with_stop_mmio: bool,
    ) -> (InterpArmM, AddressSpace) {
        let mut space = AddressSpace::new();
        let mut flash = MemorySegment::new("flash", 0x0800_0000, 0x1000, false, true);
        // Vector table: initial SP = 0x2000_1000, reset PC = 0x0800_0101
        flash.data[0..4].copy_from_slice(&0x2000_1000u32.to_le_bytes());
        flash.data[4..8].copy_from_slice(&0x0800_0101u32.to_le_bytes());
        // Exception 16 (IRQ0) handler at 0x0800_0201
        flash.data[16 * 4..16 * 4 + 4].copy_from_slice(&0x0800_0201u32.to_le_bytes());
        for (i, hw) in code.iter().enumerate() {
            let off = 0x100 + i * 2;
            flash.data[off..off + 2].copy_from_slice(&hw.to_le_bytes());
        }
        for &(addr, word) in extra_words {
            if addr >= 0x0800_0000 && addr + 4 <= 0x0800_1000 {
                let off = (addr - 0x0800_0000) as usize;
                flash.data[off..off + 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        space.add_segment(flash);

        let ram = MemorySegment::new("sram", 0x2000_0000, 0x2000, true, false);
        space.add_segment(ram);

        if with_stop_mmio {
            space.register_peripheral(
                0x4000_0000,
                0x100,
                Box::new(StopOnWriteMmio { writes: Vec::new() }),
            );
        }

        let mut cpu = InterpArmM::new(ArmMProfile::CortexM4).unwrap();
        cpu.reset(&space, 0x0800_0000).unwrap();
        (cpu, space)
    }

    fn run_once(cpu: &mut InterpArmM, space: &mut AddressSpace, budget: u64) -> StepOutcome {
        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut ctx = RunContext {
            now_ps: 0,
            cpu_hz: 168_000_000,
            address_space: space,
            clocks: &mut clocks,
            scheduler: &mut sched,
            intc: &mut intc,
        };
        cpu.run_budget(budget, &mut ctx).unwrap()
    }

    #[test]
    fn cortex_m0_ignores_basepri_and_m4_honors_it_and_faultmask() {
        let mut m0 = InterpArmM::new(ArmMProfile::CortexM0).unwrap();
        m0.basepri = 0x40;
        assert!(m0.can_accept_exception(0x80));
        m0.faultmask = 1;
        assert!(m0.can_accept_exception(0x80));

        let mut m4 = InterpArmM::new(ArmMProfile::CortexM4).unwrap();
        m4.basepri = 0x40;
        assert!(!m4.can_accept_exception(0x40));
        assert!(!m4.can_accept_exception(0x80));
        assert!(m4.can_accept_exception(0x20));
        m4.basepri = 0;
        m4.faultmask = 1;
        assert!(!m4.can_accept_exception(0x00));
        m4.faultmask = 0;
        m4.primask = 1;
        assert!(!m4.can_accept_exception(0x00));
    }

    #[test]
    fn issue_23_pkhbt_and_pkhtb() {
        let code = [
            0xEAC3, 0x4005, // pkhbt r0, r3, r5, lsl #16
            0xEAC3, 0x0105, // pkhbt r1, r3, r5, lsl #0
            0xEAC3, 0x4225, // pkhtb r2, r3, r5, asr #16
            0xEAC3, 0x0425, // pkhtb r4, r3, r5, asr #32 (negative r5)
            0xEAC3, 0x0627, // pkhtb r6, r3, r7, asr #32 (positive r7)
            0xBE00, // bkpt #0
        ];
        let (mut cpu, mut space) = setup_arm_m4(&code, &[], false);
        cpu.regs[3] = 0x1122_3344;
        cpu.regs[5] = 0xAABB_CCDD;
        cpu.regs[7] = 0x1234_5678;

        let out = run_once(&mut cpu, &mut space, 64);
        assert_eq!(out.stop_reason, StopReason::Halted);
        assert_eq!(cpu.regs[0], 0xCCDD_3344);
        assert_eq!(cpu.regs[1], 0xAABB_3344);
        assert_eq!(cpu.regs[2], 0x1122_AABB);
        assert_eq!(cpu.regs[4], 0x1122_FFFF);
        assert_eq!(cpu.regs[6], 0x1122_0000);
    }

    #[test]
    fn issue_25_msr_and_cpsie_unmask_stops_block() {
        let code = [
            0xF380, 0x8811, // msr basepri, r0
            0xBF00, // nop
            0xF381, 0x8810, // msr primask, r1
            0xBF00, // nop
            0xB662, // cpsie i
            0xBF00, // nop
            0xBE00, // bkpt #0
        ];
        let (mut cpu, mut space) = setup_arm_m4(&code, &[], false);
        cpu.basepri = 0x40;
        cpu.regs[0] = 0x00; // unmask basepri -> MmioStop at 0x0800_0104

        let out1 = run_once(&mut cpu, &mut space, 64);
        assert_eq!(out1.stop_reason, StopReason::MmioStop);
        assert_eq!(cpu.regs[15], 0x0800_0104);
        assert_eq!(cpu.basepri, 0);

        // Next: test raising basepri numerically (e.g. 0x20 -> 0x60) also stops.
        let code_bp = [0xF380, 0x8811, 0xBF00];
        let (mut cpu_bp, mut space_bp) = setup_arm_m4(&code_bp, &[], false);
        cpu_bp.basepri = 0x20;
        cpu_bp.regs[0] = 0x60;
        let out_bp = run_once(&mut cpu_bp, &mut space_bp, 64);
        assert_eq!(out_bp.stop_reason, StopReason::MmioStop);
        assert_eq!(cpu_bp.regs[15], 0x0800_0104);
        assert_eq!(cpu_bp.basepri, 0x60);

        // Continue first CPU: unmask primask (1 -> 0) stops at 0x0800_010A.
        cpu.primask = 1;
        cpu.regs[1] = 0;
        let out2 = run_once(&mut cpu, &mut space, 64);
        assert_eq!(out2.stop_reason, StopReason::MmioStop);
        assert_eq!(cpu.regs[15], 0x0800_010A);
        assert_eq!(cpu.primask, 0);

        // Continue first CPU: cpsie i stops at 0x0800_010E.
        cpu.primask = 1;
        let out3 = run_once(&mut cpu, &mut space, 64);
        assert_eq!(out3.stop_reason, StopReason::MmioStop);
        assert_eq!(cpu.regs[15], 0x0800_010E);
        assert_eq!(cpu.primask, 0);
    }

    #[test]
    fn issue_26_mid_block_mmio_store_and_barriers() {
        // Test mid-block store inside an IT block exits right after the store (not after movs r3).
        let code = [
            0xBF08, // 0x100: it eq
            0x6001, // 0x102: streq r1, [r0, #0] (triggers stop_requested)
            0x2399, // 0x104: movs r3, #0x99 (must NOT run in same block)
            0xBE00, // 0x106: bkpt #0
        ];
        let (mut cpu, mut space) = setup_arm_m4(&code, &[], true);
        cpu.regs[0] = 0x4000_0000;
        cpu.regs[1] = 0xDEAD_BEEF;
        cpu.z = true;

        let out = run_once(&mut cpu, &mut space, 64);
        assert_eq!(out.stop_reason, StopReason::MmioStop);
        assert_eq!(cpu.regs[15], 0x0800_0104);
        assert_eq!(cpu.regs[3], 0);

        // Verify DSB and ISB end the block cleanly.
        let barrier_code = [
            0xF3BF, 0x8F4F, // 0x100: dsb sy
            0xF3BF, 0x8F6F, // 0x104: isb sy
            0x2242, // 0x108: movs r2, #0x42
        ];
        let (mut bcpu, bspace) = setup_arm_m4(&barrier_code, &[], false);
        let slot1 = bcpu.ensure_block(0x0800_0100).unwrap();
        assert_eq!(slot1.end_pc, 0x0800_0104);
        let slot2 = bcpu.ensure_block(0x0800_0104).unwrap();
        assert_eq!(slot2.end_pc, 0x0800_0108);
        let _ = bspace;
    }

    #[test]
    fn issue_22_vfp_instructions_and_control_fpca() {
        let code = [
            0xED9F, 0x0A0B, // 0x100: vldr s0, [pc, #44] -> 0x104 + 44 = 0x130 (2.5f32)
            0xEDD0, 0x0A00, // 0x104: vldr s1, [r0, #0]  (1.5f32)
            0xEE30, 0x1A20, // 0x108: vadd.f32 s2, s0, s1 (4.0f32)
            0xEE20, 0x2A20, // 0x10C: vmul.f32 s4, s0, s1 (3.75f32)
            0xED80, 0x1A01, // 0x110: vstr s2, [r0, #4]
            0xEEF7, 0x2A00, // 0x114: vmov.f32 s5, #1.0
            0xEEB0, 0x3A62, // 0x118: vmov.f32 s6, s5
            0xEE01, 0x1A90, // 0x11C: vmov s3, r1
            0xEE11, 0x2A90, // 0x120: vmov r2, s3
            0xEEB4, 0x0A60, // 0x124: vcmp.f32 s0, s1 (2.5 > 1.5 -> NZCV = 0010)
            0xEEF1, 0xFA10, // 0x128: vmrs APSR_nzcv, FPSCR
            0xBE00, // 0x12C: bkpt #0
            0x0000, // 0x12E: pad
        ];
        let extra = [(0x0800_0130, 2.5f32.to_bits())];
        let (mut cpu, mut space) = setup_arm_m4(&code, &extra, false);
        cpu.regs[0] = 0x2000_0200;
        cpu.regs[1] = 0xCAFE_BABE;
        cpu.write_mem(0x2000_0200, &1.5f32.to_le_bytes()).unwrap();

        let out = run_once(&mut cpu, &mut space, 64);
        assert_eq!(out.stop_reason, StopReason::Halted);
        assert_eq!(cpu.control & 0x4, 0x4);
        assert_eq!(f32::from_bits(cpu.s[0]), 2.5);
        assert_eq!(f32::from_bits(cpu.s[1]), 1.5);
        assert_eq!(f32::from_bits(cpu.s[2]), 4.0);
        assert_eq!(f32::from_bits(cpu.s[4]), 3.75);
        assert_eq!(f32::from_bits(cpu.s[5]), 1.0);
        assert_eq!(f32::from_bits(cpu.s[6]), 1.0);
        assert_eq!(cpu.s[3], 0xCAFE_BABE);
        assert_eq!(cpu.regs[2], 0xCAFE_BABE);
        let mut stored = [0u8; 4];
        cpu.read_mem(0x2000_0204, &mut stored).unwrap();
        assert_eq!(f32::from_le_bytes(stored), 4.0);
        // 2.5 > 1.5 -> N=0, Z=0, C=1, V=0
        assert!(!cpu.n && !cpu.z && cpu.c && !cpu.v);
        assert_eq!(cpu.fpscr >> 28, 0b0010);

        // Second sequence: VPUSH/VPOP {d8}, VMSR/VMRS FPSCR, VCVT f32<->s32 and f32<->f64, VCMP == / < / NaN.
        let code2 = [
            0xED2D, 0x8B02, // vpush {d8}
            0xECBD, 0x8B02, // vpop {d8}
            0xEEE1, 0x3A10, // vmsr FPSCR, r3
            0xEEF1, 0x4A10, // vmrs r4, FPSCR
            0xEEFD, 0x3AC0, // vcvt.s32.f32 s7, s0 (-3.7 -> -3)
            0xEEB8, 0x4AE3, // vcvt.f32.s32 s8, s7 (-3 -> -3.0)
            0xEEB7, 0x1AC0, // vcvt.f64.f32 d1, s0
            0xEEF7, 0x4BC1, // vcvt.f32.f64 s9, d1
            0xEEB4, 0x0A40, // vcmp.f32 s0, s0 (== -> 0110)
            0xBE00, // bkpt #0
        ];
        let (mut cpu2, mut space2) = setup_arm_m4(&code2, &[], false);
        cpu2.s[16] = 0x1122_3344;
        cpu2.s[17] = 0x5566_7788;
        cpu2.s[0] = (-3.7f32).to_bits();
        cpu2.regs[3] = 0x00C0_0000;
        let orig_sp = cpu2.regs[13];

        let out2 = run_once(&mut cpu2, &mut space2, 64);
        assert_eq!(out2.stop_reason, StopReason::Halted);
        assert_eq!(cpu2.regs[13], orig_sp);
        let mut pushed = [0u8; 8];
        cpu2.read_mem(u64::from(orig_sp - 8), &mut pushed).unwrap();
        assert_eq!(
            u32::from_le_bytes(pushed[0..4].try_into().unwrap()),
            0x1122_3344
        );
        assert_eq!(
            u32::from_le_bytes(pushed[4..8].try_into().unwrap()),
            0x5566_7788
        );
        assert_eq!(cpu2.s[16], 0x1122_3344);
        assert_eq!(cpu2.s[17], 0x5566_7788);
        assert_eq!(cpu2.regs[4], 0x00C0_0000);
        assert_eq!(cpu2.s[7] as i32, -3);
        assert_eq!(f32::from_bits(cpu2.s[8]), -3.0);
        assert_eq!(f32::from_bits(cpu2.s[9]), -3.7);
        assert_eq!(cpu2.fpscr >> 28, 0b0110);
    }

    #[test]
    fn issue_22_extended_exception_frame_push_and_pop() {
        let (mut cpu, mut space) = setup_arm_m4(&[0xBE00], &[], false);
        let orig_psp = 0x2000_1800u32;
        cpu.psp = orig_psp;
        cpu.regs[13] = orig_psp;
        cpu.control = 0x6; // SPSEL=1 (PSP), FPCA=1
        cpu.regs[0] = 0x1111_0000;
        cpu.regs[15] = 0x0800_0100;
        for i in 0..16 {
            cpu.s[i] = 0xA000_0000 + i as u32;
        }
        cpu.fpscr = 0x2000_0010;

        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut ctx = RunContext {
            now_ps: 0,
            cpu_hz: 168_000_000,
            address_space: &mut space,
            clocks: &mut clocks,
            scheduler: &mut sched,
            intc: &mut intc,
        };

        assert!(cpu.deliver_exception(16, &mut ctx).unwrap());
        assert_eq!(cpu.regs[14], 0xFFFF_FFED);
        assert_eq!(cpu.psp, orig_psp - 104);
        assert_eq!(cpu.control, 0);
        assert_eq!(cpu.regs[15], 0x0800_0200);
        assert_eq!(cpu.mem.read_u32_ram(cpu.psp + 32), Some(0xA000_0000));
        assert_eq!(cpu.mem.read_u32_ram(cpu.psp + 92), Some(0xA000_000F));
        assert_eq!(cpu.mem.read_u32_ram(cpu.psp + 96), Some(0x2000_0010));
        assert_eq!(cpu.mem.read_u32_ram(cpu.psp + 100), Some(0));

        // Corrupt FP state inside handler and return via EXC_RETURN 0xFFFF_FFED.
        cpu.s[..16].fill(0xDEAD_DEAD);
        cpu.fpscr = 0;
        cpu.regs[0] = 0;
        cpu.regs[15] = 0xFFFF_FFED;
        assert!(cpu.handle_exc_return(&mut ctx));
        assert_eq!(cpu.regs[0], 0x1111_0000);
        assert_eq!(cpu.regs[15], 0x0800_0100);
        assert_eq!(cpu.psp, orig_psp);
        assert_eq!(cpu.regs[13], orig_psp);
        assert_eq!(cpu.control, 0x6);
        assert_eq!(cpu.fpscr, 0x2000_0010);
        for i in 0..16 {
            assert_eq!(cpu.s[i], 0xA000_0000 + i as u32);
        }
    }

    #[test]
    fn exception_from_psp_uses_msp_in_handler_and_restores_both() {
        let (mut cpu, mut space) = setup_arm_m4(&[0xBE00], &[], false);
        let orig_msp = 0x2000_2000u32;
        let orig_psp = 0x2000_1800u32;
        cpu.msp = orig_msp;
        cpu.psp = orig_psp;
        cpu.regs[13] = orig_psp;
        cpu.control = 0x6; // SPSEL=1 (PSP), FPCA=1
        cpu.regs[15] = 0x0800_0100;

        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut ctx = RunContext {
            now_ps: 0,
            cpu_hz: 168_000_000,
            address_space: &mut space,
            clocks: &mut clocks,
            scheduler: &mut sched,
            intc: &mut intc,
        };

        assert!(cpu.deliver_exception(16, &mut ctx).unwrap());
        assert_eq!(cpu.regs[14], 0xFFFF_FFED);
        assert_eq!(cpu.psp, orig_psp - 104);
        assert_eq!(cpu.msp, orig_msp);
        assert_eq!(cpu.regs[13], orig_msp);
        assert_eq!(cpu.control & 0x4, 0);

        // Simulate handler pushing onto MSP without disturbing PSP frame.
        let psp_word_below = cpu.mem.read_u32_ram(cpu.psp - 4).unwrap_or(0);
        cpu.regs[13] = orig_msp - 16;
        assert!(cpu.mem.write_u32_ram(orig_msp - 16, 0xCAFE_BABE));
        assert_eq!(
            cpu.mem.read_u32_ram(cpu.psp - 4).unwrap_or(0),
            psp_word_below
        );
        // Simulate handler popping back before EXC_RETURN.
        cpu.regs[13] = orig_msp;
        cpu.regs[15] = 0xFFFF_FFED;
        assert!(cpu.handle_exc_return(&mut ctx));
        assert_eq!(cpu.psp, orig_psp);
        assert_eq!(cpu.msp, orig_msp);
        assert_eq!(cpu.regs[13], orig_psp);
        assert_eq!(cpu.control, 0x6);
    }
}
