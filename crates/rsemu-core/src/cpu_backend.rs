//! Pluggable CPU execution backend trait decoupled from specific emulator engines.

use crate::address_space::AddressSpace;
use crate::intc::InterruptController;
use crate::scheduler::EventScheduler;
use crate::time::{ClockTree, SimTimePs};

/// Reason a CPU execution budget returned early or completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// Consumed the requested instruction budget cleanly.
    BudgetReached,
    /// Encountered a wait-for-interrupt instruction (`WFI`); safe to fast-forward virtual time.
    Wfi,
    /// An MMIO access modified clocks, interrupts, or DMA state and requested a reschedule.
    MmioStop,
    /// CPU hit an explicit halt/breakpoint condition.
    Halted,
    /// Unrecoverable execution or memory fault.
    Fault(String),
}

/// Summary returned by `CpuBackend::run_budget`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepOutcome {
    /// Exact number of executed instructions counted at basic-block granularity.
    pub insns_executed: u64,
    /// Why execution stopped.
    pub stop_reason: StopReason,
}

/// Runtime context supplied to `CpuBackend::run_budget`.
pub struct RunContext<'a> {
    pub now_ps: SimTimePs,
    pub cpu_hz: u64,
    pub address_space: &'a mut AddressSpace,
    pub clocks: &'a mut ClockTree,
    pub scheduler: &'a mut EventScheduler,
    pub intc: &'a mut dyn InterruptController,
}

/// Abstraction over any CPU emulation backend (ARM Cortex-M, RISC-V RV32, future AVR/Xtensa).
pub trait CpuBackend: Send {
    /// Initializes memory mappings and resets CPU registers from `address_space` and `entry_addr`.
    fn reset(&mut self, address_space: &AddressSpace, entry_addr: u64) -> Result<(), String>;

    /// Executes up to `max_insns` instructions against the shared `AddressSpace`.
    fn run_budget(
        &mut self,
        max_insns: u64,
        ctx: &mut RunContext<'_>,
    ) -> Result<StepOutcome, String>;

    /// Returns `true` if the CPU is currently able to take an external exception/interrupt.
    fn can_accept_exception(&self, priority: u8) -> bool;

    /// Delivers an exception/interrupt into the CPU, saving state and jumping to its vector.
    fn deliver_exception(&mut self, exc_num: u32, ctx: &mut RunContext<'_>)
    -> Result<bool, String>;

    /// Returns `true` if the CPU is currently executing inside an exception/interrupt handler.
    fn in_exception(&self) -> bool;

    /// Returns the current program counter.
    fn pc(&self) -> u64;

    /// Returns the current stack pointer.
    fn sp(&self) -> u64;

    /// Reads an architectural register by backend-defined index.
    fn read_reg(&self, index: u32) -> Result<u64, String>;

    /// Writes an architectural register by backend-defined index.
    fn write_reg(&mut self, index: u32, value: u64) -> Result<(), String>;

    /// Reads live bytes from the CPU backend's mapped RAM/ROM view (for DMA coherence).
    fn read_mem(&self, addr: u64, buf: &mut [u8]) -> Result<(), String>;

    /// Writes bytes directly into the CPU backend's mapped RAM/ROM view (for DMA coherence).
    fn write_mem(&mut self, addr: u64, data: &[u8]) -> Result<(), String>;
}
