//! Unicorn RISC-V RV32 CPU backend (RV32IMC / RV32IMAC) for chips such as ESP32-C3 / C6.
//!
//! Uses basic-block instruction counting (`HOOK_BLOCK`), compressed RV32C decoding,
//! `WFI` (`0x1050_0073`) detection, and Machine-mode interrupt delivery via
//! `MSTATUS`, `MEPC`, `MCAUSE`, and `MTVEC`.

use rsemu_core::{AddressSpace, CpuBackend, RunContext, StepOutcome, StopReason};
use unicorn_engine::Unicorn;
use unicorn_engine::unicorn_const::{Arch, HookType, Mode, Prot, RegisterRISCV, uc_error};

use crate::hook_bridge::{
    BlockInfo, RunCtxGuard, UC_PAGE_SIZE, UcBridge, ensure_mmio_hooks, map_address_space_memory,
    uc_read_mem, uc_write_mem,
};

const RISCV_WFI: u32 = 0x1050_0073;
const MSTATUS_MIE: u64 = 1 << 3;
const MSTATUS_MPIE: u64 = 1 << 7;
const MSTATUS_MPP_MASK: u64 = 0b11 << 11;
const MSTATUS_MPP_MACHINE: u64 = 0b11 << 11;

/// Supported RISC-V 32-bit profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Riscv32Profile {
    Rv32Imc,
    Rv32Imac,
}

impl Riscv32Profile {
    /// Returns the human-readable profile name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rv32Imc => "RV32IMC",
            Self::Rv32Imac => "RV32IMAC",
        }
    }
}

/// Unicorn-backed RISC-V RV32 CPU implementing `CpuBackend`.
pub struct UnicornRiscv32 {
    profile: Riscv32Profile,
    uc: Unicorn<'static, UcBridge>,
    active_irqs: Vec<u32>,
    aux_csrs: std::collections::HashMap<u32, u32>,
}

// SAFETY: `UnicornRiscv32` exclusively owns its `Unicorn` engine handle and never clones the
// internal `Rc`, so moving the instance between threads is safe.
unsafe impl Send for UnicornRiscv32 {}

impl UnicornRiscv32 {
    /// Creates a new RISC-V 32-bit CPU backend.
    pub fn new(profile: Riscv32Profile) -> Result<Self, String> {
        let mut uc = Unicorn::new_with_data(Arch::RISCV, Mode::RISCV32, UcBridge::default())
            .map_err(|e| {
                format!(
                    "failed to create unicorn RISCV32 engine ({}): {e:?}",
                    profile.name()
                )
            })?;

        uc.add_block_hook(1, 0, |uc, addr, size| {
            if uc.get_data().stop_requested || uc.get_data().insns_executed >= uc.get_data().budget
            {
                let _ = uc.emu_stop();
                return;
            }
            let block_info = if let Some(&cached) = uc.get_data().block_cache.get(&addr) {
                cached
            } else {
                let info = decode_rv32_block(uc, addr, size);
                uc.get_data_mut().block_cache.insert(addr, info);
                info
            };
            if let Some(wfi_addr) = block_info.wfi_addr {
                if addr == wfi_addr {
                    let _ = uc.reg_write(RegisterRISCV::PC, wfi_addr + 4);
                    uc.get_data_mut().insns_executed =
                        uc.get_data().insns_executed.saturating_add(1);
                    uc.get_data_mut().hit_wfi = true;
                    let _ = uc.emu_stop();
                    return;
                }
                if uc.get_data_mut().wfi_hooks.insert(wfi_addr) {
                    let _ = uc.add_code_hook(wfi_addr, wfi_addr, |uc, pc, _sz| {
                        let _ = uc.reg_write(RegisterRISCV::PC, pc + 4);
                        uc.get_data_mut().hit_wfi = true;
                        let _ = uc.emu_stop();
                    });
                    let _ = uc.ctl_remove_cache(addr, addr + u64::from(size).max(4));
                    uc.get_data_mut().reenter_for_wfi = true;
                    let _ = uc.emu_stop();
                    return;
                }
            }
            let data = uc.get_data_mut();
            data.insns_executed = data.insns_executed.saturating_add(block_info.insns);
        })
        .map_err(|e| format!("add RISCV32 block hook failed: {e:?}"))?;

        uc.add_mem_hook(
            HookType::MEM_FETCH_UNMAPPED,
            1,
            0,
            |uc, _t, addr, _size, _value| {
                uc.get_data_mut().last_error =
                    Some(format!("RISCV32 unmapped instruction fetch @0x{addr:08x}"));
                let _ = uc.emu_stop();
                false
            },
        )
        .map_err(|e| format!("add RISCV32 fetch hook failed: {e:?}"))?;

        Ok(Self {
            profile,
            uc,
            active_irqs: Vec::new(),
            aux_csrs: std::collections::HashMap::new(),
        })
    }

    /// Returns the configured RISC-V profile.
    pub fn profile(&self) -> Riscv32Profile {
        self.profile
    }

    /// Emulates Zicsr accesses to optional debug trigger (`0x7A0..=0x7A8`) and
    /// vendor-specific M-mode CSRs (`0x7E0..=0x7FF`, `0xBC0..=0xBFF`, `0xFC0..=0xFFF`)
    /// that Unicorn's generic RV32 core does not implement.
    fn try_emulate_aux_csr(&mut self, start_pc: u64) -> bool {
        let cur_pc = self.pc();
        let (csr_pc, advance) = if self.is_aux_csr_at(cur_pc) {
            (cur_pc, true)
        } else if cur_pc >= start_pc.saturating_add(4) && self.is_aux_csr_at(cur_pc - 4) {
            // Unicorn 2.1.5 RV32 may advance PC past the faulting CSR instruction on exception.
            (cur_pc - 4, false)
        } else {
            return false;
        };
        let mut buf = [0u8; 4];
        if self.uc.mem_read(csr_pc, &mut buf).is_err() {
            return false;
        }
        let insn = u32::from_le_bytes(buf);
        let funct3 = (insn >> 12) & 0x7;
        let csr = (insn >> 20) & 0xFFF;
        let rd = (insn >> 7) & 0x1F;
        let rs1 = (insn >> 15) & 0x1F;
        let src = if (funct3 & 0x4) != 0 {
            rs1
        } else {
            self.read_reg(rs1).unwrap_or(0) as u32
        };
        let old = self.aux_csrs.get(&csr).copied().unwrap_or(0);
        let next = match funct3 & 0x3 {
            1 => src,
            2 => old | src,
            3 => old & !src,
            _ => return false,
        };
        if (funct3 & 0x3) == 1 || rs1 != 0 {
            self.aux_csrs.insert(csr, next);
        }
        if rd != 0 {
            let _ = self.write_reg(rd, u64::from(old));
        }
        if advance {
            let _ = self.uc.reg_write(RegisterRISCV::PC, csr_pc + 4);
        }
        true
    }

    fn is_aux_csr_at(&self, addr: u64) -> bool {
        let mut buf = [0u8; 4];
        if self.uc.mem_read(addr, &mut buf).is_err() {
            return false;
        }
        let insn = u32::from_le_bytes(buf);
        if (insn & 0x7F) != 0x73 {
            return false;
        }
        let funct3 = (insn >> 12) & 0x7;
        if funct3 == 0 || funct3 == 4 {
            return false;
        }
        let csr = (insn >> 20) & 0xFFF;
        matches!(
            csr,
            0x7A0..=0x7AF | 0x7E0..=0x7FF | 0x350..=0x35F | 0xBC0..=0xBFF | 0xFC0..=0xFFF
        )
    }

    /// Configures a locked catch-all NAPOT PMP entry (`pmpaddr0 = 0xFFFF_FFFF`, `pmpcfg0 = 0x9F`)
    /// matching typical ROM bootloader handoff so firmware calling `enable_pmp()` does not hit
    /// QEMU 5.0.1's sub-page TOR TLB fetch fault.
    fn init_catchall_pmp(&mut self) -> Result<(), String> {
        const SCRATCH_ADDR: u64 = 0xFFFF_0000;
        let code: [u32; 4] = [
            0xFFF0_0293, // addi t0, zero, -1
            0x3B02_9073, // csrw pmpaddr0, t0
            0x09F0_0293, // addi t0, zero, 0x9f (L=1, A=NAPOT, X=1, W=1, R=1)
            0x3A02_9073, // csrw pmpcfg0, t0
        ];
        let mut bytes = Vec::with_capacity(code.len() * 4);
        for w in code {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        self.uc
            .mem_map(SCRATCH_ADDR, UC_PAGE_SIZE, Prot::READ | Prot::EXEC)
            .map_err(|e| format!("RISCV32 map PMP scratch page: {e:?}"))?;
        let res = self.uc.mem_write(SCRATCH_ADDR, &bytes).and_then(|()| {
            let data = self.uc.get_data_mut();
            data.insns_executed = 0;
            data.base_insns = 0;
            data.budget = 16;
            data.stop_requested = false;
            data.hit_wfi = false;
            data.reenter_for_wfi = false;
            data.last_error = None;
            self.uc
                .emu_start(SCRATCH_ADDR, SCRATCH_ADDR + bytes.len() as u64, 0, 4)
        });
        let _ = self.uc.mem_unmap(SCRATCH_ADDR, UC_PAGE_SIZE);
        let data = self.uc.get_data_mut();
        data.block_cache.clear();
        data.insns_executed = 0;
        data.base_insns = 0;
        data.stop_requested = false;
        data.last_error = None;
        res.map_err(|e| format!("RISCV32 init catch-all PMP failed: {e:?}"))
    }

    /// Reads a RISC-V CSR such as `MTVEC`, `MEPC`, `MCAUSE`, or `MSTATUS`.
    pub fn read_csr(&self, reg: RegisterRISCV) -> Result<u64, String> {
        self.uc
            .reg_read(reg)
            .map_err(|e| format!("RISCV32 csr read {reg:?}: {e:?}"))
    }

    /// Writes a RISC-V CSR.
    pub fn write_csr(&mut self, reg: RegisterRISCV, val: u64) -> Result<(), String> {
        self.uc
            .reg_write(reg, val)
            .map_err(|e| format!("RISCV32 csr write {reg:?}: {e:?}"))
    }
}

impl CpuBackend for UnicornRiscv32 {
    fn reset(&mut self, address_space: &AddressSpace, entry_addr: u64) -> Result<(), String> {
        self.active_irqs.clear();
        self.aux_csrs.clear();
        map_address_space_memory(&mut self.uc, address_space)?;
        ensure_mmio_hooks(&mut self.uc, address_space)?;

        for idx in 1..32 {
            if let Some(reg) = rv32_reg_by_index(idx) {
                let _ = self.uc.reg_write(reg, 0);
            }
        }
        self.uc
            .reg_write(RegisterRISCV::PC, entry_addr)
            .map_err(|e| format!("RISCV32 reg_write PC: {e:?}"))?;
        self.uc
            .reg_write(RegisterRISCV::MSTATUS, MSTATUS_MPP_MACHINE)
            .map_err(|e| format!("RISCV32 reg_write MSTATUS: {e:?}"))?;
        self.init_catchall_pmp()?;
        let _ = self.uc.reg_write(RegisterRISCV::X5, 0);
        self.uc
            .reg_write(RegisterRISCV::PC, entry_addr)
            .map_err(|e| format!("RISCV32 reg_write PC: {e:?}"))?;
        self.uc
            .reg_write(RegisterRISCV::MTVEC, 0)
            .map_err(|e| format!("RISCV32 reg_write MTVEC: {e:?}"))?;
        self.uc
            .reg_write(RegisterRISCV::MEPC, 0)
            .map_err(|e| format!("RISCV32 reg_write MEPC: {e:?}"))?;
        self.uc
            .reg_write(RegisterRISCV::MCAUSE, 0)
            .map_err(|e| format!("RISCV32 reg_write MCAUSE: {e:?}"))?;
        self.uc
            .reg_write(RegisterRISCV::MIE, 0)
            .map_err(|e| format!("RISCV32 reg_write MIE: {e:?}"))?;
        self.uc
            .reg_write(RegisterRISCV::MIP, 0)
            .map_err(|e| format!("RISCV32 reg_write MIP: {e:?}"))?;
        Ok(())
    }

    fn run_budget(
        &mut self,
        max_insns: u64,
        ctx: &mut RunContext<'_>,
    ) -> Result<StepOutcome, String> {
        ensure_mmio_hooks(&mut self.uc, ctx.address_space)?;

        let mut total_executed = 0u64;
        let mut emu_res = Ok(());
        for _ in 0..64 {
            let start_pc = self.pc();
            let remaining = max_insns.saturating_sub(total_executed).max(1);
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
            if matches!(emu_res, Err(uc_error::EXCEPTION))
                && self.uc.get_data().last_error.is_none()
                && self.try_emulate_aux_csr(start_pc)
            {
                emu_res = Ok(());
                if total_executed < max_insns && !self.uc.get_data().stop_requested {
                    continue;
                }
            }
            break;
        }

        // Detect completion of Machine-mode interrupt handlers after `mret` restores MIE.
        if !self.active_irqs.is_empty() {
            let mstatus = self.uc.reg_read(RegisterRISCV::MSTATUS).unwrap_or(0);
            if (mstatus & MSTATUS_MIE) != 0
                && let Some(done_irq) = self.active_irqs.pop()
            {
                ctx.intc.complete(done_irq);
            }
        }

        let data = self.uc.get_data();
        let executed = total_executed;
        if let Some(err) = data.last_error.clone() {
            return Ok(StepOutcome {
                insns_executed: executed,
                stop_reason: StopReason::Fault(err),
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
            Err(err) => {
                let mcause = self.uc.reg_read(RegisterRISCV::MCAUSE).unwrap_or(0);
                let mepc = self.uc.reg_read(RegisterRISCV::MEPC).unwrap_or(0);
                Ok(StepOutcome {
                    insns_executed: executed,
                    stop_reason: StopReason::Fault(format!(
                        "unicorn RISCV32 error: {err:?} at pc=0x{:08x} mcause=0x{mcause:08x} mepc=0x{mepc:08x}",
                        self.pc()
                    )),
                })
            }
        }
    }

    fn can_accept_exception(&self, _priority: u8) -> bool {
        if !self.active_irqs.is_empty() {
            return false;
        }
        let mstatus = self.uc.reg_read(RegisterRISCV::MSTATUS).unwrap_or(0);
        (mstatus & MSTATUS_MIE) != 0
    }

    fn deliver_exception(
        &mut self,
        exc_num: u32,
        _ctx: &mut RunContext<'_>,
    ) -> Result<bool, String> {
        let mtvec = self.read_csr(RegisterRISCV::MTVEC)? as u32;
        if mtvec == 0 {
            return Ok(false);
        }
        let pc = self.pc() as u32;
        let mstatus = self.read_csr(RegisterRISCV::MSTATUS)?;
        let prev_mie = (mstatus & MSTATUS_MIE) != 0;
        let mut next_mstatus = mstatus & !(MSTATUS_MIE | MSTATUS_MPIE | MSTATUS_MPP_MASK);
        if prev_mie {
            next_mstatus |= MSTATUS_MPIE;
        }
        next_mstatus |= MSTATUS_MPP_MACHINE;

        let base = mtvec & !0x3;
        let mode = mtvec & 0x3;
        let target_pc = if mode == 1 {
            base.wrapping_add(exc_num.saturating_mul(4))
        } else {
            base
        };

        self.write_csr(RegisterRISCV::MEPC, u64::from(pc))?;
        self.write_csr(RegisterRISCV::MCAUSE, u64::from((1u32 << 31) | exc_num))?;
        self.write_csr(RegisterRISCV::MSTATUS, next_mstatus)?;
        self.uc
            .reg_write(RegisterRISCV::PC, u64::from(target_pc))
            .map_err(|e| format!("RISCV32 reg_write PC on irq: {e:?}"))?;

        self.active_irqs.push(exc_num);
        Ok(true)
    }

    fn in_exception(&self) -> bool {
        !self.active_irqs.is_empty()
    }

    fn pc(&self) -> u64 {
        self.uc.reg_read(RegisterRISCV::PC).unwrap_or(0)
    }

    fn sp(&self) -> u64 {
        self.uc.reg_read(RegisterRISCV::SP).unwrap_or(0)
    }

    fn read_reg(&self, index: u32) -> Result<u64, String> {
        if index == 0 {
            return Ok(0);
        }
        let reg = rv32_reg_by_index(index)
            .ok_or_else(|| format!("invalid RISCV32 register index: {index}"))?;
        self.uc
            .reg_read(reg)
            .map_err(|e| format!("RISCV32 reg_read {reg:?}: {e:?}"))
    }

    fn write_reg(&mut self, index: u32, value: u64) -> Result<(), String> {
        if index == 0 {
            return Ok(());
        }
        let reg = rv32_reg_by_index(index)
            .ok_or_else(|| format!("invalid RISCV32 register index: {index}"))?;
        self.uc
            .reg_write(reg, value)
            .map_err(|e| format!("RISCV32 reg_write {reg:?}: {e:?}"))
    }

    fn read_mem(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        uc_read_mem(&self.uc, addr, buf)
    }

    fn write_mem(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        uc_write_mem(&mut self.uc, addr, data)
    }
}

fn rv32_reg_by_index(index: u32) -> Option<RegisterRISCV> {
    match index {
        0 => Some(RegisterRISCV::X0),
        1 => Some(RegisterRISCV::X1),
        2 => Some(RegisterRISCV::X2),
        3 => Some(RegisterRISCV::X3),
        4 => Some(RegisterRISCV::X4),
        5 => Some(RegisterRISCV::X5),
        6 => Some(RegisterRISCV::X6),
        7 => Some(RegisterRISCV::X7),
        8 => Some(RegisterRISCV::X8),
        9 => Some(RegisterRISCV::X9),
        10 => Some(RegisterRISCV::X10),
        11 => Some(RegisterRISCV::X11),
        12 => Some(RegisterRISCV::X12),
        13 => Some(RegisterRISCV::X13),
        14 => Some(RegisterRISCV::X14),
        15 => Some(RegisterRISCV::X15),
        16 => Some(RegisterRISCV::X16),
        17 => Some(RegisterRISCV::X17),
        18 => Some(RegisterRISCV::X18),
        19 => Some(RegisterRISCV::X19),
        20 => Some(RegisterRISCV::X20),
        21 => Some(RegisterRISCV::X21),
        22 => Some(RegisterRISCV::X22),
        23 => Some(RegisterRISCV::X23),
        24 => Some(RegisterRISCV::X24),
        25 => Some(RegisterRISCV::X25),
        26 => Some(RegisterRISCV::X26),
        27 => Some(RegisterRISCV::X27),
        28 => Some(RegisterRISCV::X28),
        29 => Some(RegisterRISCV::X29),
        30 => Some(RegisterRISCV::X30),
        31 => Some(RegisterRISCV::X31),
        _ => None,
    }
}

/// Counts RV32I/RV32C instructions in a basic block and records any `WFI` (`0x1050_0073`) address.
fn decode_rv32_block(uc: &Unicorn<'_, UcBridge>, addr: u64, size: u32) -> BlockInfo {
    let byte_len = size as usize;
    if byte_len < 2 {
        return BlockInfo {
            insns: 1,
            wfi_addr: None,
        };
    }
    let mut buf = vec![0u8; byte_len];
    if uc.mem_read(addr, &mut buf).is_err() {
        return BlockInfo {
            insns: (byte_len / 4).max(1) as u64,
            wfi_addr: None,
        };
    }

    let mut offset = 0usize;
    let mut count = 0u64;
    let mut wfi_addr = None;
    while offset + 2 <= byte_len {
        let hw = u16::from_le_bytes([buf[offset], buf[offset + 1]]);
        let is_compressed = (hw & 0x3) != 0x3;
        if is_compressed {
            offset += 2;
        } else {
            if offset + 4 <= byte_len {
                let word = u32::from_le_bytes([
                    buf[offset],
                    buf[offset + 1],
                    buf[offset + 2],
                    buf[offset + 3],
                ]);
                if word == RISCV_WFI {
                    wfi_addr = Some(addr + offset as u64);
                    count += 1;
                    break;
                }
            }
            offset += 4;
        }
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
    use rsemu_core::{ClockTree, InterruptController, MemorySegment, PendingException, SimMachine};

    struct OneShotIntc(Option<u32>);
    impl InterruptController for OneShotIntc {
        fn raise_irq(&mut self, irq: u32) {
            self.0 = Some(irq);
        }
        fn lower_irq(&mut self, _irq: u32) {
            self.0 = None;
        }
        fn next_pending(&self) -> Option<PendingException> {
            self.0.map(|number| PendingException {
                number,
                priority: 1,
            })
        }
        fn acknowledge(&mut self, _exc_num: u32) {
            self.0 = None;
        }
        fn complete(&mut self, _exc_num: u32) {}
        fn has_wake_event(&self) -> bool {
            self.0.is_some()
        }
        fn reset(&mut self) {
            self.0 = None;
        }
    }

    #[test]
    fn rv32_executes_instructions_and_handles_mret_interrupt() {
        // Program @ 0x4038_0000:
        //   0x00: addi a0, x0, 5        (0x00500513)
        //   0x04: addi a0, a0, 7        (0x00750513)
        //   0x08: wfi                   (0x10500073)
        //   0x0C: jal x0, 0             (0x0000006f)
        // Trap handler @ 0x4038_0100:
        //   0x100: addi a1, x0, 42      (0x02a00593)
        //   0x104: mret                 (0x30200073)
        let base = 0x4038_0000u64;
        let mut iram = MemorySegment::new("iram", base, 0x1000, true, true);
        let prog: &[(usize, u32)] = &[
            (0x00, 0x0050_0513),
            (0x04, 0x0075_0513),
            (0x08, 0x1050_0073),
            (0x0C, 0x0000_006F),
            (0x100, 0x02A0_0593),
            (0x104, 0x3020_0073),
        ];
        for &(off, word) in prog {
            iram.data[off..off + 4].copy_from_slice(&word.to_le_bytes());
        }
        let mut space = AddressSpace::new();
        space.add_segment(iram);

        let cpu = UnicornRiscv32::new(Riscv32Profile::Rv32Imc).unwrap();
        let mut clocks = ClockTree::new();
        clocks.set_hz("cpu", 160_000_000);
        let mut machine = SimMachine::new(
            Box::new(cpu),
            space,
            Box::new(OneShotIntc(None)),
            clocks,
            "cpu",
            base,
        );
        machine.reset().unwrap();

        let report = machine.step_quantum(16).unwrap();
        assert_eq!(report.stop_reason, StopReason::Wfi);
        assert_eq!(machine.read_reg(10).unwrap(), 12); // a0 = 5 + 7
        assert_eq!(report.insns_executed, 3);

        // Verify interrupt delivery and mret return.
        let mut cpu2 = UnicornRiscv32::new(Riscv32Profile::Rv32Imc).unwrap();
        let mut space2 = AddressSpace::new();
        let mut iram2 = MemorySegment::new("iram", base, 0x1000, true, true);
        for &(off, word) in prog {
            iram2.data[off..off + 4].copy_from_slice(&word.to_le_bytes());
        }
        space2.add_segment(iram2);
        let mut clocks2 = ClockTree::new();
        clocks2.set_hz("cpu", 160_000_000);
        cpu2.reset(&space2, base).unwrap();
        cpu2.write_csr(RegisterRISCV::MTVEC, base + 0x100).unwrap();
        cpu2.write_csr(RegisterRISCV::MSTATUS, MSTATUS_MPP_MACHINE | MSTATUS_MIE)
            .unwrap();

        let mut machine2 = SimMachine::new(
            Box::new(cpu2),
            space2,
            Box::new(OneShotIntc(Some(3))),
            clocks2,
            "cpu",
            base,
        );
        // Directly raise IRQ without resetting CSRs.
        let _ = machine2.step_quantum(16).unwrap();
        assert_eq!(machine2.read_reg(11).unwrap(), 42); // a1 written by trap handler
        assert_eq!(machine2.read_reg(10).unwrap(), 12); // returned cleanly via mret
    }

    #[test]
    fn rv32_emulates_aux_debug_csrs_and_catches_pmp_handoff() {
        let base = 0x4038_0000u64;
        let mut iram = MemorySegment::new("iram", base, 0x1000, true, true);
        // addi t0, x0, 0x123; jal x0, +4; csrw 0x7a0, t0; jal x0, +4; csrr a0, 0x7a0; wfi
        let prog: &[u32] = &[
            0x1230_0293,
            0x0040_006F,
            0x7A02_9073,
            0x0040_006F,
            0x7A00_2573,
            0x1050_0073,
        ];
        for (i, &w) in prog.iter().enumerate() {
            iram.data[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        let mut space = AddressSpace::new();
        space.add_segment(iram);

        let cpu = UnicornRiscv32::new(Riscv32Profile::Rv32Imc).unwrap();
        let mut clocks = ClockTree::new();
        clocks.set_hz("cpu", 160_000_000);
        let mut machine = SimMachine::new(
            Box::new(cpu),
            space,
            Box::new(OneShotIntc(None)),
            clocks,
            "cpu",
            base,
        );
        machine.reset().unwrap();
        let report = machine.step_quantum(16).unwrap();
        assert_eq!(report.stop_reason, StopReason::Wfi);
        assert_eq!(
            machine.read_reg(10).unwrap(),
            0x123,
            "t0=0x{:x} pc=0x{:x} insns={}",
            machine.read_reg(5).unwrap(),
            machine.pc(),
            report.insns_executed
        );
    }
}
