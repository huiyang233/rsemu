//! Parameterized Unicorn ARM Cortex-M CPU backend (`M0`/`M0+`/`M3`/`M4`/`M7`/`M33`).
//!
//! Uses basic-block granularity instruction counting (`HOOK_BLOCK`) with cached Thumb-2
//! block decoding and `WFI` (`0xBF30`) detection instead of per-instruction `HOOK_CODE`.

use rsemu_core::{
    AccessWidth, AddressSpace, CpuBackend, DispatchEnv, RunContext, StepOutcome, StopReason,
};
use unicorn_engine::Unicorn;
use unicorn_engine::unicorn_const::{Arch, HookType, Mode, RegisterARM, uc_error};

use crate::hook_bridge::{
    BlockInfo, RunCtxGuard, UcBridge, ensure_mmio_hooks, map_address_space_memory, uc_read_mem,
    uc_write_mem,
};

const ARM_EXC_RETURN_BASE: u32 = 0xFFFF_FFE0;
const THUMB_WFI: u16 = 0xBF30;
const THUMB_WFE: u16 = 0xBF20;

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

/// Unicorn-backed ARM Cortex-M CPU implementing `CpuBackend`.
pub struct UnicornArmM {
    profile: ArmMProfile,
    uc: Unicorn<'static, UcBridge>,
    vtor: u64,
    active_exceptions: Vec<u32>,
    msp: u32,
    psp: u32,
    control: u32,
}

// SAFETY: `UnicornArmM` exclusively owns its `Unicorn` engine handle and never clones the
// internal `Rc`, so moving the instance between threads is safe.
unsafe impl Send for UnicornArmM {}

impl UnicornArmM {
    /// Creates a new ARM Cortex-M CPU backend for the requested profile.
    pub fn new(profile: ArmMProfile) -> Result<Self, String> {
        let mut uc =
            Unicorn::new_with_data(Arch::ARM, Mode::THUMB | Mode::MCLASS, UcBridge::default())
                .map_err(|e| {
                    format!(
                        "failed to create unicorn ARM engine ({}): {e:?}",
                        profile.name()
                    )
                })?;

        // Basic-block hook counts exact Thumb/Thumb-2 instructions once per block and caches it.
        // Budget is checked BEFORE adding the entering block so `insns_executed` never over-counts.
        uc.add_block_hook(1, 0, |uc, addr, size| {
            if uc.get_data().stop_requested || uc.get_data().insns_executed >= uc.get_data().budget
            {
                let _ = uc.emu_stop();
                return;
            }
            let block_info = if let Some(&cached) = uc.get_data().block_cache.get(&addr) {
                cached
            } else {
                let info = decode_thumb_block(uc, addr, size);
                uc.get_data_mut().block_cache.insert(addr, info);
                info
            };

            if let Some(wfi_addr) = block_info.wfi_addr {
                if (addr & !1) == wfi_addr {
                    // Advance PC past the 16-bit WFI so waking resumes at the next instruction.
                    let _ = uc.reg_write(RegisterARM::PC, wfi_addr + 2);
                    uc.get_data_mut().insns_executed =
                        uc.get_data().insns_executed.saturating_add(1);
                    uc.get_data_mut().hit_wfi = true;
                    let _ = uc.emu_stop();
                    return;
                }
                if uc.get_data_mut().wfi_hooks.insert(wfi_addr) {
                    let _ = uc.add_code_hook(wfi_addr, wfi_addr, |uc, pc, _sz| {
                        let _ = uc.reg_write(RegisterARM::PC, (pc & !1) + 2);
                        uc.get_data_mut().hit_wfi = true;
                        let _ = uc.emu_stop();
                    });
                    // Stop before this block executes and drop its cached TB so the new
                    // targeted WFI hook is compiled into it on immediate re-entry.
                    let _ = uc.ctl_remove_cache(addr & !1, (addr & !1) + u64::from(size).max(2));
                    uc.get_data_mut().reenter_for_wfi = true;
                    let _ = uc.emu_stop();
                    return;
                }
            }

            let data = uc.get_data_mut();
            data.insns_executed = data.insns_executed.saturating_add(block_info.insns);
        })
        .map_err(|e| format!("add ARM block hook failed: {e:?}"))?;

        // Catch EXC_RETURN jumps to 0xFFFF_FFE0..=0xFFFF_FFFF.
        uc.add_mem_hook(
            HookType::MEM_FETCH_UNMAPPED,
            1,
            0,
            |uc, _t, addr, _size, _value| {
                let addr32 = addr as u32;
                if addr32 >= ARM_EXC_RETURN_BASE {
                    let _ = uc.reg_write(RegisterARM::PC, addr32 as u64);
                    let _ = uc.emu_stop();
                    return true;
                }
                uc.get_data_mut().last_error =
                    Some(format!("ARM unmapped instruction fetch @0x{addr:08x}"));
                let _ = uc.emu_stop();
                false
            },
        )
        .map_err(|e| format!("add ARM fetch hook failed: {e:?}"))?;

        Ok(Self {
            profile,
            uc,
            vtor: 0,
            active_exceptions: Vec::new(),
            msp: 0,
            psp: 0,
            control: 0,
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

    fn read_u32_reg(&self, reg: RegisterARM) -> Result<u32, String> {
        self.uc
            .reg_read(reg)
            .map(|v| v as u32)
            .map_err(|e| format!("ARM reg_read {reg:?}: {e:?}"))
    }

    fn write_u32_reg(&mut self, reg: RegisterARM, val: u32) -> Result<(), String> {
        self.uc
            .reg_write(reg, u64::from(val))
            .map_err(|e| format!("ARM reg_write {reg:?}: {e:?}"))
    }

    fn handle_exc_return(&mut self, ctx: &mut RunContext<'_>) -> Result<bool, String> {
        if self.active_exceptions.is_empty() {
            return Ok(false);
        }
        let pc = self.read_u32_reg(RegisterARM::PC)?;
        if pc < ARM_EXC_RETURN_BASE {
            return Ok(false);
        }
        let exc_return = pc;

        let use_psp = (exc_return & 0x4) != 0;
        let sp = if use_psp {
            self.psp
        } else {
            self.read_u32_reg(RegisterARM::SP)?
        };
        let mut frame = [0u8; 32];
        self.uc
            .mem_read(u64::from(sp), &mut frame)
            .map_err(|e| format!("EXC_RETURN unstack failed @0x{sp:08x}: {e:?}"))?;

        let read_w = |idx: usize| -> u32 {
            u32::from_le_bytes([frame[idx], frame[idx + 1], frame[idx + 2], frame[idx + 3]])
        };
        self.write_u32_reg(RegisterARM::R0, read_w(0))?;
        self.write_u32_reg(RegisterARM::R1, read_w(4))?;
        self.write_u32_reg(RegisterARM::R2, read_w(8))?;
        self.write_u32_reg(RegisterARM::R3, read_w(12))?;
        self.write_u32_reg(RegisterARM::R12, read_w(16))?;
        self.write_u32_reg(RegisterARM::LR, read_w(20))?;
        let ret_pc = read_w(24);
        let xpsr = read_w(28);

        let next_sp = sp.wrapping_add(32);
        if use_psp {
            self.psp = next_sp;
            self.write_u32_reg(RegisterARM::PSP, next_sp)?;
            self.control |= 0x2;
        } else {
            self.msp = next_sp;
            self.write_u32_reg(RegisterARM::MSP, next_sp)?;
            self.control &= !0x2;
        }
        self.write_u32_reg(RegisterARM::SP, next_sp)?;
        self.write_u32_reg(RegisterARM::CONTROL, self.control)?;
        self.write_u32_reg(RegisterARM::XPSR, xpsr | (1 << 24))?;
        self.write_u32_reg(RegisterARM::PC, ret_pc & !1)?;

        if let Some(done_exc) = self.active_exceptions.pop() {
            ctx.intc.complete(done_exc);
        }
        Ok(true)
    }

    fn read_vtor_from_scb(&mut self, ctx: &mut RunContext<'_>) -> u64 {
        let mut stop = false;
        let mut env = DispatchEnv {
            now_ps: ctx.now_ps,
            clocks: ctx.clocks,
            scheduler: ctx.scheduler,
            intc: ctx.intc,
            stop_requested: &mut stop,
            dma_override: None,
        };
        // Read VTOR only if the SoC registered an SCB peripheral at the standard address.
        if let Ok(val) = ctx
            .address_space
            .read(0xE000_ED08, AccessWidth::Word, &mut env)
            && val != 0
        {
            return u64::from(val);
        }
        self.vtor
    }
}

impl CpuBackend for UnicornArmM {
    fn reset(&mut self, address_space: &AddressSpace, entry_addr: u64) -> Result<(), String> {
        self.vtor = entry_addr;
        self.active_exceptions.clear();
        map_address_space_memory(&mut self.uc, address_space)?;
        ensure_mmio_hooks(&mut self.uc, address_space)?;

        let mut sp_bytes = [0u8; 4];
        let mut pc_bytes = [0u8; 4];
        address_space.read_mem_bytes(entry_addr, &mut sp_bytes)?;
        address_space.read_mem_bytes(entry_addr + 4, &mut pc_bytes)?;
        let sp = u32::from_le_bytes(sp_bytes);
        let reset_pc = u32::from_le_bytes(pc_bytes) & !1;

        self.msp = sp;
        self.psp = 0;
        self.control = 0;

        for reg in [
            RegisterARM::R0,
            RegisterARM::R1,
            RegisterARM::R2,
            RegisterARM::R3,
            RegisterARM::R4,
            RegisterARM::R5,
            RegisterARM::R6,
            RegisterARM::R7,
            RegisterARM::R8,
            RegisterARM::R9,
            RegisterARM::R10,
            RegisterARM::R11,
            RegisterARM::R12,
            RegisterARM::PRIMASK,
            RegisterARM::BASEPRI,
            RegisterARM::FAULTMASK,
            RegisterARM::CONTROL,
            RegisterARM::PSP,
        ] {
            self.write_u32_reg(reg, 0)?;
        }
        self.write_u32_reg(RegisterARM::MSP, sp)?;
        self.write_u32_reg(RegisterARM::SP, sp)?;
        self.write_u32_reg(RegisterARM::LR, 0xFFFF_FFFF)?;
        self.write_u32_reg(RegisterARM::PC, reset_pc)?;
        self.write_u32_reg(RegisterARM::XPSR, 1 << 24)?; // Thumb state
        Ok(())
    }

    fn run_budget(
        &mut self,
        max_insns: u64,
        ctx: &mut RunContext<'_>,
    ) -> Result<StepOutcome, String> {
        ensure_mmio_hooks(&mut self.uc, ctx.address_space)?;

        // Check if we stopped right at an EXC_RETURN pseudo-address.
        let _ = self.handle_exc_return(ctx)?;

        let mut total_executed = 0u64;
        let mut emu_res = Ok(());
        for _ in 0..8 {
            let pc = self.read_u32_reg(RegisterARM::PC)?;
            if pc == 0xFFFF_FFFE {
                return Ok(StepOutcome {
                    insns_executed: total_executed,
                    stop_reason: StopReason::Halted,
                });
            }
            let remaining = max_insns.saturating_sub(total_executed).max(1);
            let start_pc = u64::from(pc) | 1; // Ensure Thumb bit
            {
                let data = self.uc.get_data_mut();
                data.insns_executed = 0;
                data.base_insns = total_executed;
                data.budget = remaining;
                data.hit_wfi = false;
                data.reenter_for_wfi = false;
                data.stop_requested = false;
                data.last_error = None;
            }
            emu_res = {
                let mut guard = RunCtxGuard::enter(&mut self.uc, ctx);
                guard.uc().emu_start(start_pc, 0xFFFF_FFFE, 0, 0)
            };
            total_executed = total_executed.saturating_add(self.uc.get_data().insns_executed);
            if self.uc.get_data().reenter_for_wfi {
                continue;
            }
            break;
        }

        let exc_returned = self.handle_exc_return(ctx)?;

        let data = self.uc.get_data();
        let executed = total_executed;
        if let Some(err) = data.last_error.clone() {
            return Ok(StepOutcome {
                insns_executed: executed,
                stop_reason: StopReason::Fault(err),
            });
        }
        if exc_returned {
            return Ok(StepOutcome {
                insns_executed: executed,
                stop_reason: StopReason::BudgetReached,
            });
        }
        if data.hit_wfi {
            return Ok(StepOutcome {
                insns_executed: executed,
                stop_reason: StopReason::Wfi,
            });
        }
        if data.stop_requested {
            return Ok(StepOutcome {
                insns_executed: executed,
                stop_reason: StopReason::MmioStop,
            });
        }
        match emu_res {
            Ok(()) | Err(uc_error::OK) => Ok(StepOutcome {
                insns_executed: executed,
                stop_reason: StopReason::BudgetReached,
            }),
            Err(err) => Ok(StepOutcome {
                insns_executed: executed,
                stop_reason: StopReason::Fault(format!(
                    "unicorn ARM error: {err:?} at pc=0x{:08x}",
                    self.pc()
                )),
            }),
        }
    }

    fn can_accept_exception(&self, priority: u8) -> bool {
        if !self.active_exceptions.is_empty() {
            return false;
        }
        let primask = self.uc.reg_read(RegisterARM::PRIMASK).unwrap_or(0);
        if (primask & 1) != 0 {
            return false;
        }
        if self.profile.has_basepri() {
            let basepri = self.uc.reg_read(RegisterARM::BASEPRI).unwrap_or(0) as u8;
            if basepri != 0 && priority >= basepri {
                return false;
            }
        }
        true
    }

    fn deliver_exception(
        &mut self,
        exc_num: u32,
        ctx: &mut RunContext<'_>,
    ) -> Result<bool, String> {
        let vtor = self.read_vtor_from_scb(ctx);
        let vec_addr = vtor.saturating_add(u64::from(exc_num) * 4);
        let mut handler_bytes = [0u8; 4];
        if self.uc.mem_read(vec_addr, &mut handler_bytes).is_err() {
            return Ok(false);
        }
        let handler_pc = u32::from_le_bytes(handler_bytes) & !1;
        if handler_pc == 0 {
            return Ok(false);
        }

        let using_psp = (self.control & 0x2) != 0;
        let cur_sp = if using_psp {
            self.psp = self.read_u32_reg(RegisterARM::SP)?;
            self.psp
        } else {
            self.msp = self.read_u32_reg(RegisterARM::SP)?;
            self.msp
        };
        let frame_sp = cur_sp.wrapping_sub(32) & !0x7;

        let mut frame = [0u8; 32];
        let regs = [
            self.read_u32_reg(RegisterARM::R0)?,
            self.read_u32_reg(RegisterARM::R1)?,
            self.read_u32_reg(RegisterARM::R2)?,
            self.read_u32_reg(RegisterARM::R3)?,
            self.read_u32_reg(RegisterARM::R12)?,
            self.read_u32_reg(RegisterARM::LR)?,
            self.read_u32_reg(RegisterARM::PC)? & !1,
            self.read_u32_reg(RegisterARM::XPSR)?,
        ];
        for (i, val) in regs.iter().enumerate() {
            frame[i * 4..i * 4 + 4].copy_from_slice(&val.to_le_bytes());
        }
        self.uc
            .mem_write(u64::from(frame_sp), &frame)
            .map_err(|e| format!("exception stack push failed @0x{frame_sp:08x}: {e:?}"))?;

        let exc_return = if using_psp {
            0xFFFF_FFFDu32
        } else {
            0xFFFF_FFF9u32
        };
        if using_psp {
            self.psp = frame_sp;
            self.write_u32_reg(RegisterARM::PSP, frame_sp)?;
            self.control &= !0x2;
            self.write_u32_reg(RegisterARM::CONTROL, self.control)?;
        } else {
            self.msp = frame_sp;
            self.write_u32_reg(RegisterARM::MSP, frame_sp)?;
        }
        self.write_u32_reg(RegisterARM::SP, frame_sp)?;
        self.write_u32_reg(RegisterARM::LR, exc_return)?;
        self.write_u32_reg(RegisterARM::PC, handler_pc)?;
        let xpsr = (self.read_u32_reg(RegisterARM::XPSR)? & !0x1FF) | (exc_num & 0x1FF) | (1 << 24);
        self.write_u32_reg(RegisterARM::XPSR, xpsr)?;

        self.active_exceptions.push(exc_num);
        Ok(true)
    }

    fn in_exception(&self) -> bool {
        !self.active_exceptions.is_empty()
    }

    fn pc(&self) -> u64 {
        self.uc.reg_read(RegisterARM::PC).unwrap_or(0)
    }

    fn sp(&self) -> u64 {
        self.uc.reg_read(RegisterARM::SP).unwrap_or(0)
    }

    fn read_reg(&self, index: u32) -> Result<u64, String> {
        let reg = arm_reg_by_index(index)
            .ok_or_else(|| format!("invalid ARM register index: {index}"))?;
        self.uc
            .reg_read(reg)
            .map_err(|e| format!("ARM reg_read {reg:?}: {e:?}"))
    }

    fn write_reg(&mut self, index: u32, value: u64) -> Result<(), String> {
        let reg = arm_reg_by_index(index)
            .ok_or_else(|| format!("invalid ARM register index: {index}"))?;
        self.uc
            .reg_write(reg, value)
            .map_err(|e| format!("ARM reg_write {reg:?}: {e:?}"))
    }

    fn read_mem(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        uc_read_mem(&self.uc, addr, buf)
    }

    fn write_mem(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        uc_write_mem(&mut self.uc, addr, data)
    }
}

fn arm_reg_by_index(index: u32) -> Option<RegisterARM> {
    match index {
        0 => Some(RegisterARM::R0),
        1 => Some(RegisterARM::R1),
        2 => Some(RegisterARM::R2),
        3 => Some(RegisterARM::R3),
        4 => Some(RegisterARM::R4),
        5 => Some(RegisterARM::R5),
        6 => Some(RegisterARM::R6),
        7 => Some(RegisterARM::R7),
        8 => Some(RegisterARM::R8),
        9 => Some(RegisterARM::R9),
        10 => Some(RegisterARM::R10),
        11 => Some(RegisterARM::R11),
        12 => Some(RegisterARM::R12),
        13 => Some(RegisterARM::SP),
        14 => Some(RegisterARM::LR),
        15 => Some(RegisterARM::PC),
        _ => None,
    }
}

/// Counts Thumb/Thumb-2 instructions in a basic block and records any `WFI`/`WFE` address.
fn decode_thumb_block(uc: &Unicorn<'_, UcBridge>, addr: u64, size: u32) -> BlockInfo {
    let base = addr & !1;
    let byte_len = size as usize;
    if byte_len < 2 {
        return BlockInfo {
            insns: 1,
            wfi_addr: None,
        };
    }
    let mut buf = vec![0u8; byte_len];
    if uc.mem_read(base, &mut buf).is_err() {
        return BlockInfo {
            insns: (byte_len / 2).max(1) as u64,
            wfi_addr: None,
        };
    }

    let mut offset = 0usize;
    let mut count = 0u64;
    let mut wfi_addr = None;
    while offset + 2 <= byte_len {
        let hw = u16::from_le_bytes([buf[offset], buf[offset + 1]]);
        let is_32bit = (hw & 0xF800) >= 0xE800;
        if !is_32bit && (hw == THUMB_WFI || hw == THUMB_WFE) {
            wfi_addr = Some(base + offset as u64);
            count += 1;
            break;
        }
        offset += if is_32bit { 4 } else { 2 };
        count += 1;
    }

    BlockInfo {
        insns: count.max(1),
        wfi_addr,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{ClockTree, MemorySegment, NullInterruptController, SimMachine};

    #[test]
    fn arm_m_executes_thumb_loop_and_counts_blocks() {
        let mut space = AddressSpace::new();
        // Vector table: SP = 0x2000_1000, Reset = 0x0800_0009 (Thumb)
        let mut flash = vec![0u8; 0x1000];
        flash[0..4].copy_from_slice(&0x2000_1000u32.to_le_bytes());
        flash[4..8].copy_from_slice(&0x0800_0009u32.to_le_bytes());
        // movs r0, #1 (0x2001); adds r0, #2 (0x3002); wfi (0xBF30); b . (0xE7FE)
        flash[8..10].copy_from_slice(&0x2001u16.to_le_bytes());
        flash[10..12].copy_from_slice(&0x3002u16.to_le_bytes());
        flash[12..14].copy_from_slice(&0xBF30u16.to_le_bytes());
        flash[14..16].copy_from_slice(&0xE7FEu16.to_le_bytes());

        let mut seg = MemorySegment::new("flash", 0x0800_0000, 0x1000, false, true);
        seg.data.copy_from_slice(&flash);
        space.add_segment(seg);
        space.add_segment(MemorySegment::new("sram", 0x2000_0000, 0x2000, true, false));

        let cpu = UnicornArmM::new(ArmMProfile::CortexM4).unwrap();
        let mut clocks = ClockTree::new();
        clocks.set_hz("cpu", 16_000_000);
        let mut machine = SimMachine::new(
            Box::new(cpu),
            space,
            Box::new(NullInterruptController),
            clocks,
            "cpu",
            0x0800_0000,
        );
        machine.reset().unwrap();
        let report = machine.step_quantum(16).unwrap();
        assert_eq!(report.stop_reason, StopReason::Wfi);
        assert_eq!(machine.read_reg(0).unwrap(), 3);
        assert_eq!(report.insns_executed, 3);
    }

    #[test]
    fn arm_m_unmapped_mmio_write_and_read_execute_exactly_once() {
        use rsemu_core::{MmioPeripheral, SimContext};
        use std::sync::{Arc, Mutex};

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
        // ldr r1, =0x4000_1000; movs r0, #0x55; str r0, [r1]; ldr r2, [r1]; wfi; b .
        flash[8..10].copy_from_slice(&0x4902u16.to_le_bytes()); // ldr r1, [pc, #8] -> 0x08000014
        flash[10..12].copy_from_slice(&0x2055u16.to_le_bytes()); // movs r0, #0x55
        flash[12..14].copy_from_slice(&0x6008u16.to_le_bytes()); // str r0, [r1, #0]
        flash[14..16].copy_from_slice(&0x680Au16.to_le_bytes()); // ldr r2, [r1, #0]
        flash[16..18].copy_from_slice(&0xBF30u16.to_le_bytes()); // wfi
        flash[18..20].copy_from_slice(&0xE7FEu16.to_le_bytes()); // b .
        flash[20..24].copy_from_slice(&0x4000_1000u32.to_le_bytes());

        let mut seg = MemorySegment::new("flash", 0x0800_0000, 0x1000, false, true);
        seg.data.copy_from_slice(&flash);
        space.add_segment(seg);
        space.add_segment(MemorySegment::new("sram", 0x2000_0000, 0x2000, true, false));
        space.register_peripheral(0x4000_1000, 0x100, Box::new(CountingPeriph(counts.clone())));

        let cpu = UnicornArmM::new(ArmMProfile::CortexM4).unwrap();
        let mut clocks = ClockTree::new();
        clocks.set_hz("cpu", 16_000_000);
        let mut machine = SimMachine::new(
            Box::new(cpu),
            space,
            Box::new(NullInterruptController),
            clocks,
            "cpu",
            0x0800_0000,
        );
        machine.reset().unwrap();
        let report = machine.step_quantum(32).unwrap();
        assert_eq!(report.stop_reason, StopReason::Wfi);
        assert_eq!(machine.read_reg(2).unwrap(), 0x55);
        assert_eq!(*counts.lock().unwrap(), (1, 1, 0x55));
    }
}
