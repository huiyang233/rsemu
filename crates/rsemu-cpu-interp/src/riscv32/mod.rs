//! Pure-Rust RISC-V RV32 (`RV32IMC` / `RV32IMAC` / `RV32IMAFC`) interpreter backend.

mod decode;
mod exec;
mod fpu;

use rsemu_core::{AddressSpace, CpuBackend, RunContext, StepOutcome};

use self::exec::{ExecEngine, MSTATUS_MIE};

/// Supported RISC-V 32-bit profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Riscv32Profile {
    Rv32Imc,
    Rv32Imac,
    Rv32Imafc,
}

impl Riscv32Profile {
    /// Returns the human-readable profile name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rv32Imc => "RV32IMC",
            Self::Rv32Imac => "RV32IMAC",
            Self::Rv32Imafc => "RV32IMAFC",
        }
    }

    /// Returns `true` if the `A` (atomic) extension is enabled.
    pub(crate) const fn has_a(self) -> bool {
        matches!(self, Self::Rv32Imac | Self::Rv32Imafc)
    }

    /// Returns `true` if the `F` (single-precision floating-point) extension is enabled.
    pub(crate) const fn has_f(self) -> bool {
        matches!(self, Self::Rv32Imafc)
    }
}

/// Pure-Rust RISC-V RV32 CPU backend implementing `CpuBackend`.
pub struct InterpRiscv32 {
    engine: ExecEngine,
}

impl InterpRiscv32 {
    /// Creates a new pure-Rust RISC-V 32-bit CPU backend.
    pub fn new(profile: Riscv32Profile) -> Result<Self, String> {
        Ok(Self {
            engine: ExecEngine::new(profile),
        })
    }

    /// Returns the configured RISC-V profile.
    pub fn profile(&self) -> Riscv32Profile {
        self.engine.profile
    }
}

impl CpuBackend for InterpRiscv32 {
    fn reset(&mut self, address_space: &AddressSpace, entry_addr: u64) -> Result<(), String> {
        self.engine.mem.reset_from(address_space);
        self.engine.reset(entry_addr as u32);
        Ok(())
    }

    fn run_budget(
        &mut self,
        max_insns: u64,
        ctx: &mut RunContext<'_>,
    ) -> Result<StepOutcome, String> {
        self.engine.run_budget(max_insns, ctx)
    }

    fn can_accept_exception(&self, _priority: u8) -> bool {
        self.engine.active_irqs.is_empty() && (self.engine.csrs.mstatus & MSTATUS_MIE) != 0
    }

    fn deliver_exception(
        &mut self,
        exc_num: u32,
        _ctx: &mut RunContext<'_>,
    ) -> Result<bool, String> {
        Ok(self.engine.deliver_interrupt(exc_num))
    }

    fn in_exception(&self) -> bool {
        !self.engine.active_irqs.is_empty()
    }

    fn pc(&self) -> u64 {
        u64::from(self.engine.pc)
    }

    fn sp(&self) -> u64 {
        u64::from(self.engine.regs[2])
    }

    fn read_reg(&self, index: u32) -> Result<u64, String> {
        if index == 0 {
            return Ok(0);
        }
        if index < 32 {
            Ok(u64::from(self.engine.regs[index as usize]))
        } else {
            Err(format!("invalid RISCV32 register index: {index}"))
        }
    }

    fn write_reg(&mut self, index: u32, value: u64) -> Result<(), String> {
        if index == 0 {
            return Ok(());
        }
        if index < 32 {
            self.engine.regs[index as usize] = value as u32;
            Ok(())
        } else {
            Err(format!("invalid RISCV32 register index: {index}"))
        }
    }

    fn read_mem(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        self.engine.mem.read_mem(addr as u32, buf)
    }

    fn write_mem(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        self.engine.mem.write_mem(addr as u32, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{
        ClockTree, InterruptController, MemorySegment, PendingException, SimMachine, StopReason,
    };

    const BASE: u64 = 0x4038_0000;
    const WFI: u32 = 0x1050_0073;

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
    fn rv_op_is_compact() {
        assert!(core::mem::size_of::<decode::RvOp>() <= 16);
    }

    #[test]
    fn rv32_csrs_interrupt_and_mret() {
        let mut iram = MemorySegment::new("iram", BASE, 0x2000, true, true);
        let prog: &[(usize, u32)] = &[
            (0x00, 0x1230_0293), // addi t0, x0, 0x123
            (0x04, 0x7A02_9073), // csrw 0x7a0, t0
            (0x08, 0x7A00_2573), // csrr a0, 0x7a0
            (0x0C, 0x3B02_9073), // csrw pmpaddr0, t0
            (0x10, 0x3B00_2673), // csrr a2, pmpaddr0
            (0x14, WFI),
            (0x100, 0x02A0_0593), // trap: addi a1, x0, 42
            (0x104, 0x3020_0073), // trap: mret
        ];
        for &(off, w) in prog {
            iram.data[off..off + 4].copy_from_slice(&w.to_le_bytes());
        }
        let mut space = AddressSpace::new();
        space.add_segment(iram);
        let mut cpu = InterpRiscv32::new(Riscv32Profile::Rv32Imc).unwrap();
        cpu.reset(&space, BASE).unwrap();
        cpu.engine.csrs.mtvec = BASE as u32 + 0x100;
        cpu.engine.csrs.mstatus = exec::MSTATUS_MPP_MACHINE | MSTATUS_MIE;
        let mut clocks = ClockTree::new();
        clocks.set_hz("cpu", 160_000_000);
        let mut m = SimMachine::new(
            Box::new(cpu),
            space,
            Box::new(OneShotIntc(Some(3))),
            clocks,
            "cpu",
            BASE,
        );
        let r = m.step_quantum(32).unwrap();
        assert_eq!(r.stop_reason, StopReason::Wfi);
        assert_eq!(m.read_reg(10).unwrap(), 0x123);
        assert_eq!(m.read_reg(12).unwrap(), 0x123);
        assert_eq!(m.read_reg(11).unwrap(), 42);
    }
}
