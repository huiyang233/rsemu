//! Execution engine, basic-block cache, CSR bank, and trap logic for `InterpRiscv32`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};

use rsemu_core::{AccessWidth, RunContext, StepOutcome, StopReason};

use crate::fast_mem::{FastMem, FastStore};

use super::Riscv32Profile;
use super::decode::{OpKind, RvOp, fetch_and_decode};
use super::fpu;

pub(crate) const MSTATUS_MIE: u32 = 1 << 3;
pub(crate) const MSTATUS_MPIE: u32 = 1 << 7;
pub(crate) const MSTATUS_MPP_MASK: u32 = 0b11 << 11;
pub(crate) const MSTATUS_MPP_MACHINE: u32 = 0b11 << 11;
pub(crate) const MSTATUS_FS_MASK: u32 = 0b11 << 13;
pub(crate) const MSTATUS_FS_DIRTY: u32 = 0b11 << 13;
pub(crate) const MSTATUS_SD: u32 = 1 << 31;
const MSTATUS_WRITABLE: u32 = MSTATUS_MIE | MSTATUS_MPIE | MSTATUS_MPP_MASK;
const MISA_A: u32 = 1 << 0;
const MISA_F: u32 = 1 << 5;

const CACHE_SIZE: usize = 4096;
const CACHE_MASK: usize = CACHE_SIZE - 1;
const MAX_BLOCK_OPS: usize = 64;
const MAX_ARENA_OPS: usize = 262_144;

/// Cached basic-block descriptor stored in the direct-mapped block table.
#[derive(Clone, Copy, Default)]
struct BlockSlot {
    pc: u32,
    epoch: u64,
    start: u32,
    len: u16,
}

/// Standard and auxiliary Machine-mode CSRs.
pub(crate) struct CsrState {
    pub mstatus: u32,
    pub misa: u32,
    pub fcsr: u32,
    pub has_f: bool,
    pub mie: u32,
    pub mtvec: u32,
    pub mtvt: u32,
    pub mintstatus: u32,
    pub mscratch: u32,
    pub mepc: u32,
    pub mcause: u32,
    pub mtval: u32,
    pub mip: u32,
    pub mcounteren: u32,
    pub mcountinhibit: u32,
    pub menvcfg: u32,
    pub menvcfgh: u32,
    pub pmpcfg: [u32; 4],
    pub pmpaddr: [u32; 16],
    pub cycle_offset: i64,
    pub instret_offset: i64,
    pub aux: HashMap<u32, u32>,
}

impl CsrState {
    pub(crate) fn new(profile: Riscv32Profile) -> Self {
        Self {
            mstatus: MSTATUS_MPP_MACHINE,
            misa: misa_for(profile),
            fcsr: 0,
            has_f: profile.has_f(),
            mie: 0,
            mtvec: 0,
            mtvt: 0,
            mintstatus: 0,
            mscratch: 0,
            mepc: 0,
            mcause: 0,
            mtval: 0,
            mip: 0,
            mcounteren: 0,
            mcountinhibit: 0,
            menvcfg: 0,
            menvcfgh: 0,
            pmpcfg: [0; 4],
            pmpaddr: [0; 16],
            cycle_offset: 0,
            instret_offset: 0,
            aux: HashMap::new(),
        }
    }

    pub(crate) fn reset(&mut self, profile: Riscv32Profile) {
        *self = Self::new(profile);
    }

    #[inline(always)]
    pub(crate) fn fp_enabled(&self) -> bool {
        (self.mstatus & MSTATUS_FS_MASK) != 0
    }

    #[inline(always)]
    pub(crate) fn mark_fp_dirty(&mut self) {
        self.mstatus = (self.mstatus & !MSTATUS_FS_MASK) | MSTATUS_FS_DIRTY;
    }

    #[inline]
    pub(crate) fn read(&self, addr: u32, live_retired: u64) -> u32 {
        match addr {
            0x001 if self.has_f => self.fcsr & 0x1F,
            0x002 if self.has_f => (self.fcsr >> 5) & 0x7,
            0x003 if self.has_f => self.fcsr & 0xFF,
            0x300 => {
                if self.has_f && (self.mstatus & MSTATUS_FS_MASK) == MSTATUS_FS_DIRTY {
                    self.mstatus | MSTATUS_SD
                } else {
                    self.mstatus & !MSTATUS_SD
                }
            }
            0x301 => self.misa,
            0x304 => self.mie,
            0x305 => self.mtvec,
            0x306 => self.mcounteren,
            0x307 => self.mtvt,
            0x30A => self.menvcfg,
            0x31A => self.menvcfgh,
            0x320 => self.mcountinhibit,
            0x340 => self.mscratch,
            0x341 => self.mepc,
            0x342 => self.mcause,
            0x343 => self.mtval,
            0x344 => self.mip,
            0x3A0..=0x3A3 => self.pmpcfg[(addr - 0x3A0) as usize],
            0x3B0..=0x3BF => self.pmpaddr[(addr - 0x3B0) as usize],
            0x7E2 | 0x802 | 0xB00 | 0xC00 => {
                live_retired.wrapping_add_signed(self.cycle_offset) as u32
            }
            0xB80 | 0xC80 => (live_retired.wrapping_add_signed(self.cycle_offset) >> 32) as u32,
            0xB02 | 0xC02 => live_retired.wrapping_add_signed(self.instret_offset) as u32,
            0xB82 | 0xC82 => (live_retired.wrapping_add_signed(self.instret_offset) >> 32) as u32,
            0xF11..=0xF15 => 0, // mvendorid, marchid, mimpid, mhartid, mconfigptr
            0xFB1 => self.mintstatus, // CLIC mintstatus (mil in bits 31:24)
            _ if is_aux_csr(addr) => self.aux.get(&addr).copied().unwrap_or(0),
            _ => {
                tracing::debug!(
                    csr = format_args!("0x{addr:03x}"),
                    "unmodeled RV32 CSR read"
                );
                self.aux.get(&addr).copied().unwrap_or(0)
            }
        }
    }

    #[inline]
    pub(crate) fn write(&mut self, addr: u32, val: u32, live_retired: u64) {
        match addr {
            0x001 if self.has_f => {
                self.fcsr = (self.fcsr & !0x1F) | (val & 0x1F);
                self.mark_fp_dirty();
            }
            0x002 if self.has_f => {
                self.fcsr = (self.fcsr & !0xE0) | ((val & 0x7) << 5);
                self.mark_fp_dirty();
            }
            0x003 if self.has_f => {
                self.fcsr = val & 0xFF;
                self.mark_fp_dirty();
            }
            0x300 => {
                let writable = if self.has_f {
                    MSTATUS_WRITABLE | MSTATUS_FS_MASK
                } else {
                    MSTATUS_WRITABLE
                };
                self.mstatus = (val & writable) | MSTATUS_MPP_MACHINE;
            }
            0x301 | 0xF11..=0xF15 | 0xFB1 => {} // read-only
            0x304 => self.mie = val,
            // WARL: direct (0), vectored (1), and CLIC (3) modes are valid; reserved 2 maps to 0.
            0x305 => {
                self.mtvec = if (val & 0x3) == 0x2 { val & !0x2 } else { val };
            }
            0x306 => self.mcounteren = val,
            0x307 => self.mtvt = val & !0x3F,
            0x30A => self.menvcfg = val,
            0x31A => self.menvcfgh = val,
            0x320 => self.mcountinhibit = val,
            0x340 => self.mscratch = val,
            0x341 => self.mepc = val & !0x1,
            0x342 => self.mcause = val,
            0x343 => self.mtval = val,
            0x344 => self.mip = val,
            0x3A0..=0x3A3 => self.pmpcfg[(addr - 0x3A0) as usize] = val,
            0x3B0..=0x3BF => self.pmpaddr[(addr - 0x3B0) as usize] = val,
            0x7E2 | 0xB00 => set_counter_lo(&mut self.cycle_offset, live_retired, val),
            0xB80 => set_counter_hi(&mut self.cycle_offset, live_retired, val),
            0xB02 => set_counter_lo(&mut self.instret_offset, live_retired, val),
            0xB82 => set_counter_hi(&mut self.instret_offset, live_retired, val),
            _ if is_aux_csr(addr) => {
                self.aux.insert(addr, val);
            }
            _ => {
                tracing::debug!(
                    csr = format_args!("0x{addr:03x}"),
                    val = format_args!("0x{val:08x}"),
                    "unmodeled RV32 CSR write"
                );
                self.aux.insert(addr, val);
            }
        }
    }
}

#[inline(always)]
fn set_counter_lo(offset: &mut i64, live_retired: u64, val: u32) {
    let cur = live_retired.wrapping_add_signed(*offset);
    *offset = ((cur & !0xFFFF_FFFF) | u64::from(val)).wrapping_sub(live_retired) as i64;
}

#[inline(always)]
fn set_counter_hi(offset: &mut i64, live_retired: u64, val: u32) {
    let cur = live_retired.wrapping_add_signed(*offset);
    *offset = ((cur & 0xFFFF_FFFF) | (u64::from(val) << 32)).wrapping_sub(live_retired) as i64;
}

#[inline(always)]
const fn misa_for(profile: Riscv32Profile) -> u32 {
    let base = (1u32 << 30) | (1 << 8) | (1 << 12) | (1 << 2); // RV32IMC
    match profile {
        Riscv32Profile::Rv32Imc => base,
        Riscv32Profile::Rv32Imac => base | MISA_A,
        Riscv32Profile::Rv32Imafc => base | MISA_A | MISA_F,
    }
}

#[inline(always)]
const fn is_aux_csr(addr: u32) -> bool {
    matches!(
        addr,
        0x350..=0x35F | 0x7A0..=0x7AF | 0x7E0..=0x7FF | 0xBC0..=0xBFF | 0xFC0..=0xFFF
    )
}

/// Mutable execution state owned by `InterpRiscv32`.
pub(crate) struct ExecEngine {
    pub profile: Riscv32Profile,
    pub regs: [u32; 32],
    pub fregs: [u32; 32],
    pub pc: u32,
    pub csrs: CsrState,
    pub mem: FastMem,
    pub active_irqs: Vec<u32>,
    pub offered_clic_level: AtomicU8,
    pub reservation: Option<u32>,
    pub retired: u64,
    arena: Vec<RvOp>,
    cache: Box<[BlockSlot; CACHE_SIZE]>,
    last_block: BlockSlot,
    cache_epoch: u64,
    mem_epoch: u64,
}

impl ExecEngine {
    pub(crate) fn new(profile: Riscv32Profile) -> Self {
        let mem = FastMem::new();
        let mem_epoch = mem.code_write_epoch();
        Self {
            profile,
            regs: [0; 32],
            fregs: [0; 32],
            pc: 0,
            csrs: CsrState::new(profile),
            mem,
            active_irqs: Vec::new(),
            offered_clic_level: AtomicU8::new(0),
            reservation: None,
            retired: 0,
            arena: Vec::with_capacity(4096),
            cache: Box::new([BlockSlot::default(); CACHE_SIZE]),
            last_block: BlockSlot::default(),
            cache_epoch: 1,
            mem_epoch,
        }
    }

    pub(crate) fn reset(&mut self, entry_addr: u32) {
        self.regs = [0; 32];
        self.fregs = [0; 32];
        self.pc = entry_addr;
        self.csrs.reset(self.profile);
        self.active_irqs.clear();
        self.offered_clic_level.store(0, Ordering::Relaxed);
        self.reservation = None;
        self.retired = 0;
        self.invalidate_blocks();
        self.mem_epoch = self.mem.code_write_epoch();
    }

    #[inline]
    fn invalidate_blocks(&mut self) {
        self.arena.clear();
        self.cache_epoch = self.cache_epoch.wrapping_add(1);
        if self.cache_epoch == 0 {
            self.cache.fill(BlockSlot::default());
            self.cache_epoch = 1;
        }
        self.last_block = BlockSlot::default();
    }

    #[inline]
    fn sync_mem_epoch(&mut self) {
        let cur = self.mem.code_write_epoch();
        if cur != self.mem_epoch {
            self.mem_epoch = cur;
            self.invalidate_blocks();
        }
    }

    #[inline]
    fn get_or_decode_block(&mut self, pc: u32) -> Result<BlockSlot, String> {
        if self.last_block.epoch == self.cache_epoch && self.last_block.pc == pc {
            return Ok(self.last_block);
        }
        let idx = ((pc >> 1) as usize) & CACHE_MASK;
        let slot = self.cache[idx];
        if slot.epoch == self.cache_epoch && slot.pc == pc {
            self.last_block = slot;
            return Ok(slot);
        }
        self.translate_block(pc, idx)
    }

    #[cold]
    fn translate_block(&mut self, pc: u32, idx: usize) -> Result<BlockSlot, String> {
        if self.arena.len() + MAX_BLOCK_OPS > MAX_ARENA_OPS {
            self.invalidate_blocks();
        }
        let start = self.arena.len() as u32;
        let mut cur_pc = pc;
        let mut count = 0u16;
        while usize::from(count) < MAX_BLOCK_OPS {
            let Some(op) = fetch_and_decode(&self.mem, cur_pc, self.profile) else {
                if count == 0 {
                    return Err(format!(
                        "RISCV32 unmapped instruction fetch @0x{cur_pc:08x}"
                    ));
                }
                break;
            };
            cur_pc = cur_pc.wrapping_add(u32::from(op.len));
            self.arena.push(op);
            count += 1;
            if op.ends_block() {
                break;
            }
        }
        let new_slot = BlockSlot {
            pc,
            epoch: self.cache_epoch,
            start,
            len: count,
        };
        self.cache[idx] = new_slot;
        self.last_block = new_slot;
        Ok(new_slot)
    }

    #[inline]
    fn enter_trap(&mut self, cause: u32, epc: u32, tval: u32, target_pc: u32) {
        let prev_mie = (self.csrs.mstatus & MSTATUS_MIE) != 0;
        let mut next = self.csrs.mstatus & !(MSTATUS_MIE | MSTATUS_MPIE | MSTATUS_MPP_MASK);
        if prev_mie {
            next |= MSTATUS_MPIE;
        }
        self.csrs.mepc = epc;
        self.csrs.mcause = cause;
        self.csrs.mtval = tval;
        self.csrs.mstatus = next | MSTATUS_MPP_MACHINE;
        self.pc = target_pc;
        self.reservation = None;
    }

    #[inline]
    fn raise_sync_trap(&mut self, cause: u32, epc: u32, tval: u32) -> bool {
        if self.csrs.mtvec == 0 {
            return false;
        }
        let is_clic = (self.csrs.mtvec & 0x3) == 0x3;
        let base = if is_clic {
            self.csrs.mtvec & !0x3F
        } else {
            self.csrs.mtvec & !0x3
        };
        let encoded_cause = if is_clic {
            // RISC-V CLIC spec: save prev_mil (bits 23:16), prev_mpie (bit 27), mpp (bits 29:28)
            // in mcause so mret restores mintstatus.mil accurately after synchronous traps.
            let prev_mil = (self.csrs.mintstatus >> 24) & 0xFF;
            let prev_mpie = u32::from((self.csrs.mstatus & MSTATUS_MPIE) != 0);
            let mpp = (self.csrs.mstatus & MSTATUS_MPP_MASK) >> 11;
            (cause & 0x0FFF) | (prev_mil << 16) | (prev_mpie << 27) | (mpp << 28)
        } else {
            cause
        };
        self.enter_trap(encoded_cause, epc, tval, base);
        true
    }

    #[inline]
    pub(crate) fn deliver_interrupt(&mut self, exc_num: u32) -> bool {
        let mtvec = self.csrs.mtvec;
        if mtvec == 0 {
            return false;
        }
        let is_clic = (mtvec & 0x3) == 0x3;
        let target = match mtvec & 0x3 {
            0x1 => (mtvec & !0x3).wrapping_add(exc_num.saturating_mul(4)),
            0x3 if self.csrs.mtvt != 0 => {
                // RISC-V CLIC hardware-vectored table stores 32-bit handler pointers at mtvt + 4 * id.
                let slot_addr = self.csrs.mtvt.wrapping_add(exc_num.saturating_mul(4));
                let mut buf = [0u8; 4];
                if self.mem.read_mem(slot_addr, &mut buf).is_ok() {
                    let handler = u32::from_le_bytes(buf) & !0x1;
                    if handler != 0 { handler } else { mtvec & !0x3F }
                } else {
                    mtvec & !0x3F
                }
            }
            0x3 => mtvec & !0x3F,
            _ => mtvec & !0x3,
        };
        let mcause = if is_clic {
            // RISC-V CLIC spec: save prev mil/mpie/mpp in mcause and update mintstatus.mil.
            let prev_mil = (self.csrs.mintstatus >> 24) & 0xFF;
            let prev_mpie = u32::from((self.csrs.mstatus & MSTATUS_MIE) != 0);
            let new_mil = self.offered_clic_level.load(Ordering::Relaxed);
            self.csrs.mintstatus = u32::from(new_mil) << 24;
            (1u32 << 31) | (3u32 << 28) | (prev_mpie << 27) | (prev_mil << 16) | (exc_num & 0x0FFF)
        } else {
            (1u32 << 31) | exc_num
        };
        self.enter_trap(mcause, self.pc, self.csrs.mtval, target);
        self.active_irqs.push(exc_num);
        true
    }

    #[inline(always)]
    fn clear_reservation_if_hit(&mut self, addr: u32) {
        if let Some(res) = self.reservation
            && (res & !3) == (addr & !3)
        {
            self.reservation = None;
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn load_word_slow(
        &mut self,
        addr: u32,
        width: AccessWidth,
        ctx: &mut RunContext<'_>,
        live_insns: u64,
        stop_requested: &mut bool,
        budget: &mut u64,
    ) -> Result<u32, String> {
        self.mem
            .load_slow(addr, width, ctx, live_insns, stop_requested, budget)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn store_word_slow(
        &mut self,
        addr: u32,
        width: AccessWidth,
        val: u32,
        ctx: &mut RunContext<'_>,
        live_insns: u64,
        stop_requested: &mut bool,
        budget: &mut u64,
    ) -> Result<bool, String> {
        self.mem
            .store_slow(addr, width, val, ctx, live_insns, stop_requested, budget)?;
        Ok(self.mem.code_write_epoch() != self.mem_epoch)
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn do_load(
        &mut self,
        addr: u32,
        op: OpKind,
        ctx: &mut RunContext<'_>,
        live: u64,
        stop: &mut bool,
        budget: &mut u64,
    ) -> Result<u32, String> {
        let (fast, width) = match op {
            OpKind::Lb | OpKind::Lbu => (self.mem.fast_load_u8(addr), AccessWidth::Byte),
            OpKind::Lh | OpKind::Lhu => (self.mem.fast_load_u16(addr), AccessWidth::HalfWord),
            _ => (self.mem.fast_load_u32(addr), AccessWidth::Word),
        };
        let raw = match fast {
            Some(v) => v,
            None => self.load_word_slow(addr, width, ctx, live, stop, budget)?,
        };
        Ok(match op {
            OpKind::Lb => (raw as i8) as i32 as u32,
            OpKind::Lh => (raw as i16) as i32 as u32,
            _ => raw,
        })
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn do_store(
        &mut self,
        addr: u32,
        val: u32,
        width: AccessWidth,
        ctx: &mut RunContext<'_>,
        live: u64,
        stop: &mut bool,
        budget: &mut u64,
    ) -> Result<bool, String> {
        self.clear_reservation_if_hit(addr);
        let fast = match width {
            AccessWidth::Byte => self.mem.fast_store_u8(addr, val),
            AccessWidth::HalfWord => self.mem.fast_store_u16(addr, val),
            AccessWidth::Word => self.mem.fast_store_u32(addr, val),
        };
        match fast {
            FastStore::Hit => Ok(false),
            FastStore::HitCode => Ok(true),
            FastStore::Slow => self.store_word_slow(addr, width, val, ctx, live, stop, budget),
        }
    }

    #[inline]
    fn exec_fp_op(&mut self, op: RvOp, regs: &mut [u32; 32]) -> bool {
        let rd = op.rd as usize;
        let rs1 = op.rs1 as usize;
        let rs2 = op.rs2 as usize;
        let mut flags = 0u32;

        match op.op {
            OpKind::FmaddS | OpKind::FmsubS | OpKind::FnmsubS | OpKind::FnmaddS => {
                let Some(rm) = fpu::resolve_rm((op.imm & 0x7) as u32, self.csrs.fcsr) else {
                    return true;
                };
                let rs3 = ((op.imm >> 3) & 0x1F) as usize;
                let (a, b, c) = (self.fregs[rs1], self.fregs[rs2], self.fregs[rs3]);
                let res = match op.op {
                    OpKind::FmaddS => fpu::f32_fma(a, b, c, rm, &mut flags),
                    OpKind::FmsubS => fpu::f32_fma(a, b, c ^ 0x8000_0000, rm, &mut flags),
                    OpKind::FnmsubS => fpu::f32_fma(a ^ 0x8000_0000, b, c, rm, &mut flags),
                    _ => fpu::f32_fma(a ^ 0x8000_0000, b, c ^ 0x8000_0000, rm, &mut flags),
                };
                self.fregs[rd] = res;
                self.csrs.mark_fp_dirty();
            }
            OpKind::FaddS | OpKind::FsubS | OpKind::FmulS | OpKind::FdivS | OpKind::FsqrtS => {
                let Some(rm) = fpu::resolve_rm((op.imm & 0x7) as u32, self.csrs.fcsr) else {
                    return true;
                };
                let (a, b) = (self.fregs[rs1], self.fregs[rs2]);
                let res = match op.op {
                    OpKind::FaddS => fpu::f32_add(a, b, rm, &mut flags),
                    OpKind::FsubS => fpu::f32_sub(a, b, rm, &mut flags),
                    OpKind::FmulS => fpu::f32_mul(a, b, rm, &mut flags),
                    OpKind::FdivS => fpu::f32_div(a, b, rm, &mut flags),
                    _ => fpu::f32_sqrt(a, rm, &mut flags),
                };
                self.fregs[rd] = res;
                self.csrs.mark_fp_dirty();
            }
            OpKind::FsgnjS => {
                self.fregs[rd] = (self.fregs[rs1] & 0x7FFF_FFFF) | (self.fregs[rs2] & 0x8000_0000);
                self.csrs.mark_fp_dirty();
            }
            OpKind::FsgnjnS => {
                self.fregs[rd] = (self.fregs[rs1] & 0x7FFF_FFFF)
                    | ((self.fregs[rs2] ^ 0x8000_0000) & 0x8000_0000);
                self.csrs.mark_fp_dirty();
            }
            OpKind::FsgnjxS => {
                self.fregs[rd] = self.fregs[rs1] ^ (self.fregs[rs2] & 0x8000_0000);
                self.csrs.mark_fp_dirty();
            }
            OpKind::FminS => {
                self.fregs[rd] =
                    fpu::f32_minmax(self.fregs[rs1], self.fregs[rs2], false, &mut flags);
                self.csrs.mark_fp_dirty();
            }
            OpKind::FmaxS => {
                self.fregs[rd] =
                    fpu::f32_minmax(self.fregs[rs1], self.fregs[rs2], true, &mut flags);
                self.csrs.mark_fp_dirty();
            }
            OpKind::FcvtWS => {
                let Some(rm) = fpu::resolve_rm((op.imm & 0x7) as u32, self.csrs.fcsr) else {
                    return true;
                };
                regs[rd] = fpu::f32_to_i32(self.fregs[rs1], rm, &mut flags);
            }
            OpKind::FcvtWuS => {
                let Some(rm) = fpu::resolve_rm((op.imm & 0x7) as u32, self.csrs.fcsr) else {
                    return true;
                };
                regs[rd] = fpu::f32_to_u32(self.fregs[rs1], rm, &mut flags);
            }
            OpKind::FcvtSW => {
                let Some(rm) = fpu::resolve_rm((op.imm & 0x7) as u32, self.csrs.fcsr) else {
                    return true;
                };
                self.fregs[rd] = fpu::i32_to_f32(regs[rs1], rm, &mut flags);
                self.csrs.mark_fp_dirty();
            }
            OpKind::FcvtSWu => {
                let Some(rm) = fpu::resolve_rm((op.imm & 0x7) as u32, self.csrs.fcsr) else {
                    return true;
                };
                self.fregs[rd] = fpu::u32_to_f32(regs[rs1], rm, &mut flags);
                self.csrs.mark_fp_dirty();
            }
            OpKind::FmvXW => regs[rd] = self.fregs[rs1],
            OpKind::FmvWX => {
                self.fregs[rd] = regs[rs1];
                self.csrs.mark_fp_dirty();
            }
            OpKind::FeqS => regs[rd] = fpu::f32_eq(self.fregs[rs1], self.fregs[rs2], &mut flags),
            OpKind::FltS => regs[rd] = fpu::f32_lt(self.fregs[rs1], self.fregs[rs2], &mut flags),
            OpKind::FleS => regs[rd] = fpu::f32_le(self.fregs[rs1], self.fregs[rs2], &mut flags),
            OpKind::FclassS => regs[rd] = fpu::f32_classify(self.fregs[rs1]),
            _ => {}
        }

        if flags != 0 {
            self.csrs.fcsr |= flags & 0x1F;
            self.csrs.mark_fp_dirty();
        }
        false
    }

    pub(crate) fn run_budget(
        &mut self,
        max_insns: u64,
        ctx: &mut RunContext<'_>,
    ) -> Result<StepOutcome, String> {
        let (mut budget, mut executed, mut stop_requested) = (max_insns, 0u64, false);
        let mut stop_reason = StopReason::BudgetReached;
        let (mut regs, mut pc, base_retired) = (self.regs, self.pc, self.retired);

        while executed < budget && !stop_requested {
            self.sync_mem_epoch();
            let slot = match self.get_or_decode_block(pc) {
                Ok(s) => s,
                Err(msg) => {
                    stop_reason = StopReason::Fault(msg);
                    break;
                }
            };
            let start = slot.start as usize;
            let len = budget.saturating_sub(executed).min(u64::from(slot.len)) as usize;
            let mut break_reason: Option<StopReason> = None;

            for i in 0..len {
                let op = self.arena[start + i];
                let insn_pc = pc;
                let next_pc = insn_pc.wrapping_add(u32::from(op.len));
                regs[0] = 0;
                let (r1, r2) = (regs[op.rs1 as usize], regs[op.rs2 as usize]);
                let rd = op.rd as usize;

                match op.op {
                    OpKind::Nop | OpKind::Fence => pc = next_pc,
                    OpKind::FenceI => {
                        self.invalidate_blocks();
                        pc = next_pc;
                        executed += 1;
                        break;
                    }
                    OpKind::Add => {
                        regs[rd] = r1.wrapping_add(r2);
                        pc = next_pc;
                    }
                    OpKind::Sub => {
                        regs[rd] = r1.wrapping_sub(r2);
                        pc = next_pc;
                    }
                    OpKind::Sll => {
                        regs[rd] = r1.wrapping_shl(r2 & 0x1F);
                        pc = next_pc;
                    }
                    OpKind::Slt => {
                        regs[rd] = u32::from((r1 as i32) < (r2 as i32));
                        pc = next_pc;
                    }
                    OpKind::Sltu => {
                        regs[rd] = u32::from(r1 < r2);
                        pc = next_pc;
                    }
                    OpKind::Xor => {
                        regs[rd] = r1 ^ r2;
                        pc = next_pc;
                    }
                    OpKind::Srl => {
                        regs[rd] = r1.wrapping_shr(r2 & 0x1F);
                        pc = next_pc;
                    }
                    OpKind::Sra => {
                        regs[rd] = (r1 as i32).wrapping_shr(r2 & 0x1F) as u32;
                        pc = next_pc;
                    }
                    OpKind::Or => {
                        regs[rd] = r1 | r2;
                        pc = next_pc;
                    }
                    OpKind::And => {
                        regs[rd] = r1 & r2;
                        pc = next_pc;
                    }
                    OpKind::Addi => {
                        regs[rd] = r1.wrapping_add_signed(op.imm);
                        pc = next_pc;
                    }
                    OpKind::Slli => {
                        regs[rd] = r1.wrapping_shl(op.imm as u32);
                        pc = next_pc;
                    }
                    OpKind::Slti => {
                        regs[rd] = u32::from((r1 as i32) < op.imm);
                        pc = next_pc;
                    }
                    OpKind::Sltiu => {
                        regs[rd] = u32::from(r1 < (op.imm as u32));
                        pc = next_pc;
                    }
                    OpKind::Xori => {
                        regs[rd] = r1 ^ (op.imm as u32);
                        pc = next_pc;
                    }
                    OpKind::Srli => {
                        regs[rd] = r1.wrapping_shr(op.imm as u32);
                        pc = next_pc;
                    }
                    OpKind::Srai => {
                        regs[rd] = (r1 as i32).wrapping_shr(op.imm as u32) as u32;
                        pc = next_pc;
                    }
                    OpKind::Ori => {
                        regs[rd] = r1 | (op.imm as u32);
                        pc = next_pc;
                    }
                    OpKind::Andi => {
                        regs[rd] = r1 & (op.imm as u32);
                        pc = next_pc;
                    }
                    OpKind::Lui => {
                        regs[rd] = op.imm as u32;
                        pc = next_pc;
                    }
                    OpKind::Auipc => {
                        regs[rd] = insn_pc.wrapping_add(op.imm as u32);
                        pc = next_pc;
                    }
                    OpKind::Jal => {
                        regs[rd] = next_pc;
                        pc = insn_pc.wrapping_add_signed(op.imm);
                    }
                    OpKind::Jalr => {
                        regs[rd] = next_pc;
                        pc = r1.wrapping_add_signed(op.imm) & !1;
                    }
                    OpKind::Beq => {
                        pc = if r1 == r2 {
                            insn_pc.wrapping_add_signed(op.imm)
                        } else {
                            next_pc
                        }
                    }
                    OpKind::Bne => {
                        pc = if r1 != r2 {
                            insn_pc.wrapping_add_signed(op.imm)
                        } else {
                            next_pc
                        }
                    }
                    OpKind::Blt => {
                        pc = if (r1 as i32) < (r2 as i32) {
                            insn_pc.wrapping_add_signed(op.imm)
                        } else {
                            next_pc
                        }
                    }
                    OpKind::Bge => {
                        pc = if (r1 as i32) >= (r2 as i32) {
                            insn_pc.wrapping_add_signed(op.imm)
                        } else {
                            next_pc
                        }
                    }
                    OpKind::Bltu => {
                        pc = if r1 < r2 {
                            insn_pc.wrapping_add_signed(op.imm)
                        } else {
                            next_pc
                        }
                    }
                    OpKind::Bgeu => {
                        pc = if r1 >= r2 {
                            insn_pc.wrapping_add_signed(op.imm)
                        } else {
                            next_pc
                        }
                    }
                    OpKind::Mul => {
                        regs[rd] = r1.wrapping_mul(r2);
                        pc = next_pc;
                    }
                    OpKind::Mulh => {
                        regs[rd] = ((r1 as i32 as i64).wrapping_mul(r2 as i32 as i64) >> 32) as u32;
                        pc = next_pc;
                    }
                    OpKind::Mulhsu => {
                        regs[rd] = ((r1 as i32 as i64).wrapping_mul(i64::from(r2)) >> 32) as u32;
                        pc = next_pc;
                    }
                    OpKind::Mulhu => {
                        regs[rd] = (u64::from(r1).wrapping_mul(u64::from(r2)) >> 32) as u32;
                        pc = next_pc;
                    }
                    OpKind::Div => {
                        let (a, b) = (r1 as i32, r2 as i32);
                        regs[rd] = if b == 0 {
                            u32::MAX
                        } else if a == i32::MIN && b == -1 {
                            i32::MIN as u32
                        } else {
                            (a / b) as u32
                        };
                        pc = next_pc;
                    }
                    OpKind::Divu => {
                        regs[rd] = r1.checked_div(r2).unwrap_or(u32::MAX);
                        pc = next_pc;
                    }
                    OpKind::Rem => {
                        let (a, b) = (r1 as i32, r2 as i32);
                        regs[rd] = if b == 0 {
                            r1
                        } else if a == i32::MIN && b == -1 {
                            0
                        } else {
                            (a % b) as u32
                        };
                        pc = next_pc;
                    }
                    OpKind::Remu => {
                        regs[rd] = if r2 == 0 { r1 } else { r1 % r2 };
                        pc = next_pc;
                    }
                    OpKind::Lw => {
                        let addr = r1.wrapping_add_signed(op.imm);
                        let raw = match self.mem.fast_load_u32(addr) {
                            Some(v) => v,
                            None => match self.load_word_slow(
                                addr,
                                AccessWidth::Word,
                                ctx,
                                executed,
                                &mut stop_requested,
                                &mut budget,
                            ) {
                                Ok(v) => v,
                                Err(e) => {
                                    break_reason = Some(StopReason::Fault(e));
                                    break;
                                }
                            },
                        };
                        regs[rd] = raw;
                        pc = next_pc;
                        executed += 1;
                        if stop_requested {
                            break_reason = Some(StopReason::MmioStop);
                            break;
                        }
                        continue;
                    }
                    OpKind::Sw => {
                        let addr = r1.wrapping_add_signed(op.imm);
                        self.clear_reservation_if_hit(addr);
                        let code_hit = match self.mem.fast_store_u32(addr, r2) {
                            FastStore::Hit => false,
                            FastStore::HitCode => true,
                            FastStore::Slow => match self.store_word_slow(
                                addr,
                                AccessWidth::Word,
                                r2,
                                ctx,
                                executed,
                                &mut stop_requested,
                                &mut budget,
                            ) {
                                Ok(c) => c,
                                Err(e) => {
                                    break_reason = Some(StopReason::Fault(e));
                                    break;
                                }
                            },
                        };
                        pc = next_pc;
                        executed += 1;
                        if stop_requested {
                            break_reason = Some(StopReason::MmioStop);
                            break;
                        }
                        if code_hit {
                            break;
                        }
                        continue;
                    }
                    OpKind::Lb | OpKind::Lh | OpKind::Lbu | OpKind::Lhu => {
                        let addr = r1.wrapping_add_signed(op.imm);
                        match self.do_load(
                            addr,
                            op.op,
                            ctx,
                            executed,
                            &mut stop_requested,
                            &mut budget,
                        ) {
                            Ok(v) => regs[rd] = v,
                            Err(e) => {
                                break_reason = Some(StopReason::Fault(e));
                                break;
                            }
                        }
                        pc = next_pc;
                        executed += 1;
                        if stop_requested {
                            break_reason = Some(StopReason::MmioStop);
                            break;
                        }
                        continue;
                    }
                    OpKind::Sb | OpKind::Sh => {
                        let addr = r1.wrapping_add_signed(op.imm);
                        let w = match op.op {
                            OpKind::Sb => AccessWidth::Byte,
                            OpKind::Sh => AccessWidth::HalfWord,
                            _ => AccessWidth::Word,
                        };
                        let code_hit = match self.do_store(
                            addr,
                            r2,
                            w,
                            ctx,
                            executed,
                            &mut stop_requested,
                            &mut budget,
                        ) {
                            Ok(c) => c,
                            Err(e) => {
                                break_reason = Some(StopReason::Fault(e));
                                break;
                            }
                        };
                        pc = next_pc;
                        executed += 1;
                        if stop_requested {
                            break_reason = Some(StopReason::MmioStop);
                            break;
                        }
                        if code_hit {
                            break;
                        }
                        continue;
                    }
                    OpKind::LrW => {
                        match self.do_load(
                            r1,
                            OpKind::Lw,
                            ctx,
                            executed,
                            &mut stop_requested,
                            &mut budget,
                        ) {
                            Ok(v) => {
                                self.reservation = Some(r1);
                                regs[rd] = v;
                            }
                            Err(e) => {
                                break_reason = Some(StopReason::Fault(e));
                                break;
                            }
                        }
                        pc = next_pc;
                        executed += 1;
                        if stop_requested {
                            break_reason = Some(StopReason::MmioStop);
                            break;
                        }
                        continue;
                    }
                    OpKind::ScW => {
                        let ok = self.reservation == Some(r1);
                        self.reservation = None;
                        let mut code_hit = false;
                        if ok {
                            code_hit = match self.do_store(
                                r1,
                                r2,
                                AccessWidth::Word,
                                ctx,
                                executed,
                                &mut stop_requested,
                                &mut budget,
                            ) {
                                Ok(c) => c,
                                Err(e) => {
                                    break_reason = Some(StopReason::Fault(e));
                                    break;
                                }
                            };
                            regs[rd] = 0;
                        } else {
                            regs[rd] = 1;
                        }
                        pc = next_pc;
                        executed += 1;
                        if stop_requested {
                            break_reason = Some(StopReason::MmioStop);
                            break;
                        }
                        if code_hit {
                            break;
                        }
                        continue;
                    }
                    OpKind::AmoSwapW
                    | OpKind::AmoAddW
                    | OpKind::AmoXorW
                    | OpKind::AmoAndW
                    | OpKind::AmoOrW
                    | OpKind::AmoMinW
                    | OpKind::AmoMaxW
                    | OpKind::AmoMinuW
                    | OpKind::AmoMaxuW => {
                        self.reservation = None;
                        let old = match self.do_load(
                            r1,
                            OpKind::Lw,
                            ctx,
                            executed,
                            &mut stop_requested,
                            &mut budget,
                        ) {
                            Ok(v) => v,
                            Err(e) => {
                                break_reason = Some(StopReason::Fault(e));
                                break;
                            }
                        };
                        let next_val = match op.op {
                            OpKind::AmoSwapW => r2,
                            OpKind::AmoAddW => old.wrapping_add(r2),
                            OpKind::AmoXorW => old ^ r2,
                            OpKind::AmoAndW => old & r2,
                            OpKind::AmoOrW => old | r2,
                            OpKind::AmoMinW => (old as i32).min(r2 as i32) as u32,
                            OpKind::AmoMaxW => (old as i32).max(r2 as i32) as u32,
                            OpKind::AmoMinuW => old.min(r2),
                            _ => old.max(r2),
                        };
                        let code_hit = match self.do_store(
                            r1,
                            next_val,
                            AccessWidth::Word,
                            ctx,
                            executed,
                            &mut stop_requested,
                            &mut budget,
                        ) {
                            Ok(c) => c,
                            Err(e) => {
                                break_reason = Some(StopReason::Fault(e));
                                break;
                            }
                        };
                        regs[rd] = old;
                        pc = next_pc;
                        executed += 1;
                        if stop_requested {
                            break_reason = Some(StopReason::MmioStop);
                            break;
                        }
                        if code_hit {
                            break;
                        }
                        continue;
                    }
                    OpKind::Flw => {
                        if !self.csrs.fp_enabled() {
                            executed += 1;
                            if self.raise_sync_trap(2, insn_pc, 0) {
                                pc = self.pc;
                                break;
                            }
                            pc = insn_pc;
                            break_reason = Some(StopReason::Fault(format!(
                                "RISCV32 FP instruction with mstatus.FS=Off at pc=0x{insn_pc:08x}"
                            )));
                            break;
                        }
                        let addr = r1.wrapping_add_signed(op.imm);
                        let raw = match self.mem.fast_load_u32(addr) {
                            Some(v) => v,
                            None => match self.load_word_slow(
                                addr,
                                AccessWidth::Word,
                                ctx,
                                executed,
                                &mut stop_requested,
                                &mut budget,
                            ) {
                                Ok(v) => v,
                                Err(e) => {
                                    break_reason = Some(StopReason::Fault(e));
                                    break;
                                }
                            },
                        };
                        self.fregs[rd] = raw;
                        self.csrs.mark_fp_dirty();
                        pc = next_pc;
                        executed += 1;
                        if stop_requested {
                            break_reason = Some(StopReason::MmioStop);
                            break;
                        }
                        continue;
                    }
                    OpKind::Fsw => {
                        if !self.csrs.fp_enabled() {
                            executed += 1;
                            if self.raise_sync_trap(2, insn_pc, 0) {
                                pc = self.pc;
                                break;
                            }
                            pc = insn_pc;
                            break_reason = Some(StopReason::Fault(format!(
                                "RISCV32 FP instruction with mstatus.FS=Off at pc=0x{insn_pc:08x}"
                            )));
                            break;
                        }
                        let addr = r1.wrapping_add_signed(op.imm);
                        let val = self.fregs[op.rs2 as usize];
                        self.clear_reservation_if_hit(addr);
                        let code_hit = match self.mem.fast_store_u32(addr, val) {
                            FastStore::Hit => false,
                            FastStore::HitCode => true,
                            FastStore::Slow => match self.store_word_slow(
                                addr,
                                AccessWidth::Word,
                                val,
                                ctx,
                                executed,
                                &mut stop_requested,
                                &mut budget,
                            ) {
                                Ok(c) => c,
                                Err(e) => {
                                    break_reason = Some(StopReason::Fault(e));
                                    break;
                                }
                            },
                        };
                        pc = next_pc;
                        executed += 1;
                        if stop_requested {
                            break_reason = Some(StopReason::MmioStop);
                            break;
                        }
                        if code_hit {
                            break;
                        }
                        continue;
                    }
                    OpKind::FmaddS
                    | OpKind::FmsubS
                    | OpKind::FnmsubS
                    | OpKind::FnmaddS
                    | OpKind::FaddS
                    | OpKind::FsubS
                    | OpKind::FmulS
                    | OpKind::FdivS
                    | OpKind::FsqrtS
                    | OpKind::FsgnjS
                    | OpKind::FsgnjnS
                    | OpKind::FsgnjxS
                    | OpKind::FminS
                    | OpKind::FmaxS
                    | OpKind::FcvtWS
                    | OpKind::FcvtWuS
                    | OpKind::FcvtSW
                    | OpKind::FcvtSWu
                    | OpKind::FmvXW
                    | OpKind::FmvWX
                    | OpKind::FeqS
                    | OpKind::FltS
                    | OpKind::FleS
                    | OpKind::FclassS => {
                        if !self.csrs.fp_enabled() {
                            executed += 1;
                            if self.raise_sync_trap(2, insn_pc, 0) {
                                pc = self.pc;
                                break;
                            }
                            pc = insn_pc;
                            break_reason = Some(StopReason::Fault(format!(
                                "RISCV32 FP instruction with mstatus.FS=Off at pc=0x{insn_pc:08x}"
                            )));
                            break;
                        }
                        let trap = self.exec_fp_op(op, &mut regs);
                        if trap {
                            executed += 1;
                            if self.raise_sync_trap(2, insn_pc, 0) {
                                pc = self.pc;
                                break;
                            }
                            pc = insn_pc;
                            break_reason = Some(StopReason::Fault(format!(
                                "RISCV32 illegal FP rounding mode at pc=0x{insn_pc:08x}"
                            )));
                            break;
                        }
                        pc = next_pc;
                    }
                    OpKind::Csrrw
                    | OpKind::Csrrs
                    | OpKind::Csrrc
                    | OpKind::Csrrwi
                    | OpKind::Csrrsi
                    | OpKind::Csrrci => {
                        let csr = op.imm as u32;
                        if self.csrs.has_f
                            && matches!(csr, 0x001..=0x003)
                            && !self.csrs.fp_enabled()
                        {
                            executed += 1;
                            if self.raise_sync_trap(2, insn_pc, 0) {
                                pc = self.pc;
                                break;
                            }
                            pc = insn_pc;
                            break_reason = Some(StopReason::Fault(format!(
                                "RISCV32 FP CSR access with mstatus.FS=Off at pc=0x{insn_pc:08x}"
                            )));
                            break;
                        }
                        let live = base_retired.wrapping_add(executed);
                        let old = self.csrs.read(csr, live);
                        let is_imm =
                            matches!(op.op, OpKind::Csrrwi | OpKind::Csrrsi | OpKind::Csrrci);
                        let src = if is_imm { u32::from(op.rs1) } else { r1 };
                        let is_write = matches!(op.op, OpKind::Csrrw | OpKind::Csrrwi);
                        if is_write || op.rs1 != 0 {
                            let val = match op.op {
                                OpKind::Csrrw | OpKind::Csrrwi => src,
                                OpKind::Csrrs | OpKind::Csrrsi => old | src,
                                _ => old & !src,
                            };
                            self.csrs.write(csr, val, live);
                        }
                        regs[rd] = old;
                        pc = next_pc;
                    }
                    OpKind::Wfi => {
                        pc = next_pc;
                        executed += 1;
                        break_reason = Some(StopReason::Wfi);
                        break;
                    }
                    OpKind::Mret => {
                        let prev_mpie = (self.csrs.mstatus & MSTATUS_MPIE) != 0;
                        let mut next =
                            self.csrs.mstatus & !(MSTATUS_MIE | MSTATUS_MPIE | MSTATUS_MPP_MASK);
                        if prev_mpie {
                            next |= MSTATUS_MIE;
                        }
                        self.csrs.mstatus = next | MSTATUS_MPIE | MSTATUS_MPP_MACHINE;
                        if (self.csrs.mtvec & 0x3) == 0x3 {
                            // RISC-V CLIC spec: restore mintstatus.mil from mcause.mpil (bits 23:16).
                            self.csrs.mintstatus = ((self.csrs.mcause >> 16) & 0xFF) << 24;
                        }
                        pc = self.csrs.mepc;
                        self.reservation = None;
                        if !self.active_irqs.is_empty()
                            && (next & MSTATUS_MIE) != 0
                            && let Some(done_irq) = self.active_irqs.pop()
                        {
                            ctx.intc.complete(done_irq);
                        }
                        executed += 1;
                        break;
                    }
                    OpKind::Ecall | OpKind::Ebreak | OpKind::Illegal => {
                        let (cause, tval, label) = match op.op {
                            OpKind::Ecall => (11, 0, "ECALL"),
                            OpKind::Ebreak => (3, 0, "EBREAK"),
                            _ => (2, op.imm as u32, "illegal instruction"),
                        };
                        executed += 1;
                        if self.raise_sync_trap(cause, insn_pc, tval) {
                            pc = self.pc;
                            break;
                        }
                        pc = insn_pc;
                        break_reason = Some(StopReason::Fault(format!(
                            "RISCV32 unhandled {label} (0x{tval:08x}) at pc=0x{insn_pc:08x}"
                        )));
                        break;
                    }
                }
                executed += 1;
            }
            if let Some(reason) = break_reason {
                stop_reason = reason;
                break;
            }
        }

        regs[0] = 0;
        self.regs = regs;
        self.pc = pc;
        self.retired = base_retired.wrapping_add(executed);
        Ok(StepOutcome {
            insns_executed: executed,
            stop_reason,
        })
    }
}
