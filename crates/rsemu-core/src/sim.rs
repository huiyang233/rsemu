//! Top-level simulation runtime combining one or more `CpuBackend` cores, `AddressSpace`,
//! per-core `InterruptController`, `ClockTree`, `EventScheduler`, `VirtualClock`, and
//! `RealTimePacer`.

use crate::address_space::{AddressSpace, DispatchEnv};
use crate::bus::AccessWidth;
use crate::cpu_backend::{CpuBackend, RunContext, StopReason};
use crate::intc::InterruptController;
use crate::mmio::{CoreControlOp, DmaMemory};
use crate::pacer::{PacingMode, RealTimePacer};
use crate::scheduler::EventScheduler;
use crate::time::{ClockTree, SimTimePs, VirtualClock, cycles_to_ps, ps_to_cycles};

/// Default upper bound on a single CPU execution budget to keep latency predictable.
const DEFAULT_MAX_QUANTUM_INSNS: u64 = 65_536;
/// Per-core instruction slice used when interleaving multiple SMP cores.
const SMP_SLICE_INSNS: u64 = 512;

/// Thin `DmaMemory` adapter forwarding DMA accesses to the live `CpuBackend` memory map.
struct CpuDmaAdapter<'a> {
    cpu: &'a mut dyn CpuBackend,
}

impl DmaMemory for CpuDmaAdapter<'_> {
    fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        self.cpu.read_mem(addr, buf)
    }

    fn write_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        self.cpu.write_mem(addr, data)
    }
}

/// Result summary from advancing `SimMachine` by a quantum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuantumReport {
    pub insns_executed: u64,
    pub events_fired: u64,
    pub interrupts_delivered: u64,
    pub stop_reason: StopReason,
}

/// Aggregated deterministic execution counters across one or more simulation quanta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStats {
    pub insns_executed: u64,
    pub events_fired: u64,
    pub interrupts_delivered: u64,
    pub quantum_count: u64,
    pub stop_reason: StopReason,
}

/// Specification for one CPU core passed to `SimMachine::new_smp`.
pub struct CoreSpec {
    pub cpu: Box<dyn CpuBackend>,
    pub intc: Box<dyn InterruptController>,
    pub entry_addr: u64,
    pub started: bool,
}

struct CoreSlot {
    cpu: Box<dyn CpuBackend>,
    intc: Box<dyn InterruptController>,
    entry_addr: u64,
    initial_sp: Option<(u32, u64)>,
    initial_started: bool,
    started: bool,
    wfi_waiting: bool,
}

/// Vendor-agnostic simulation machine runtime (single-core or deterministic SMP multi-core).
pub struct SimMachine {
    cores: Vec<CoreSlot>,
    address_space: AddressSpace,
    clocks: ClockTree,
    scheduler: EventScheduler,
    clock: VirtualClock,
    pacer: RealTimePacer,
    cpu_clock_domain: String,
    total_insns: u64,
}

impl SimMachine {
    /// Creates a new single-core simulation machine from its assembled layers.
    pub fn new(
        cpu: Box<dyn CpuBackend>,
        address_space: AddressSpace,
        intc: Box<dyn InterruptController>,
        clocks: ClockTree,
        cpu_clock_domain: impl Into<String>,
        entry_addr: u64,
    ) -> Self {
        Self {
            cores: vec![CoreSlot {
                cpu,
                intc,
                entry_addr,
                initial_sp: None,
                initial_started: true,
                started: true,
                wfi_waiting: false,
            }],
            address_space,
            clocks,
            scheduler: EventScheduler::new(),
            clock: VirtualClock::new(),
            pacer: RealTimePacer::new(PacingMode::AsFastAsPossible),
            cpu_clock_domain: cpu_clock_domain.into(),
            total_insns: 0,
        }
    }

    /// Creates a new deterministic SMP multi-core simulation machine.
    pub fn new_smp(
        cores: Vec<CoreSpec>,
        address_space: AddressSpace,
        clocks: ClockTree,
        cpu_clock_domain: impl Into<String>,
    ) -> Result<Self, String> {
        if cores.is_empty() {
            return Err("SimMachine::new_smp requires at least one core".to_string());
        }
        let slots = cores
            .into_iter()
            .map(|spec| CoreSlot {
                cpu: spec.cpu,
                intc: spec.intc,
                entry_addr: spec.entry_addr,
                initial_sp: None,
                initial_started: spec.started,
                started: spec.started,
                wfi_waiting: false,
            })
            .collect();
        Ok(Self {
            cores: slots,
            address_space,
            clocks,
            scheduler: EventScheduler::new(),
            clock: VirtualClock::new(),
            pacer: RealTimePacer::new(PacingMode::AsFastAsPossible),
            cpu_clock_domain: cpu_clock_domain.into(),
            total_insns: 0,
        })
    }

    /// Returns the number of CPU cores in this machine.
    #[inline]
    pub fn core_count(&self) -> usize {
        self.cores.len()
    }

    /// Returns whether `core` is currently started and scheduled.
    pub fn is_core_started(&self, core: usize) -> bool {
        self.cores.get(core).is_some_and(|c| c.started)
    }

    /// Starts (and optionally resets to `entry_addr`) a secondary core.
    pub fn start_core(&mut self, core: usize, entry_addr: Option<u64>) -> Result<(), String> {
        let Some(slot) = self.cores.get_mut(core) else {
            return Err(format!("invalid core index {core}"));
        };
        if let Some(addr) = entry_addr {
            slot.entry_addr = addr;
        }
        slot.intc.reset();
        slot.cpu.reset(&self.address_space, slot.entry_addr)?;
        if let Some((reg, sp)) = slot.initial_sp {
            slot.cpu.write_reg(reg, sp)?;
        }
        slot.started = true;
        slot.wfi_waiting = false;
        Ok(())
    }

    /// Halts scheduling of `core`.
    pub fn halt_core(&mut self, core: usize) {
        if let Some(slot) = self.cores.get_mut(core) {
            slot.started = false;
            slot.wfi_waiting = false;
        }
    }

    /// Updates the reset entry address used by core 0 on the next `reset()`.
    pub fn set_entry_addr(&mut self, addr: u64) {
        self.cores[0].entry_addr = addr;
    }

    /// Configures an initial stack pointer written to core 0 register `sp_reg_index` on `reset()`.
    pub fn set_initial_sp(&mut self, sp_reg_index: u32, sp_addr: u64) {
        self.cores[0].initial_sp = Some((sp_reg_index, sp_addr));
    }

    /// Configures an initial stack pointer written to `core` register `sp_reg_index` on `reset()` / `start_core()`.
    pub fn set_core_initial_sp(&mut self, core: usize, sp_reg_index: u32, sp_addr: u64) {
        if let Some(slot) = self.cores.get_mut(core) {
            slot.initial_sp = Some((sp_reg_index, sp_addr));
        }
    }

    /// Performs a warm system reset triggered by software (e.g., ARM Cortex-M `AIRCR.SYSRESETREQ`).
    ///
    /// Resets all cores, peripherals, interrupt controllers, and pending scheduler events while
    /// preserving non-volatile Flash/ROM contents in `address_space`, monotonic virtual time,
    /// and cumulative instruction count.
    pub fn system_reset(&mut self) -> Result<(), String> {
        self.scheduler.clear();
        self.address_space.reset_peripherals();
        for slot in &mut self.cores {
            slot.intc.reset();
            slot.started = slot.initial_started;
            slot.wfi_waiting = false;
            slot.cpu.reset(&self.address_space, slot.entry_addr)?;
            if let Some((reg_idx, sp_val)) = slot.initial_sp {
                let _ = slot.cpu.write_reg(reg_idx, sp_val);
            }
        }
        Ok(())
    }

    /// Resets all cores, peripherals, interrupt controllers, scheduler, and virtual clock.
    pub fn reset(&mut self) -> Result<(), String> {
        self.scheduler.clear();
        self.clock.reset();
        self.address_space.reset_peripherals();
        self.total_insns = 0;
        self.pacer.reset_anchor(0);
        // Reset core 0 first so shared backing RAM/ROM is initialized before secondary cores reset.
        for slot in &mut self.cores {
            slot.intc.reset();
            slot.started = slot.initial_started;
            slot.wfi_waiting = false;
            slot.cpu.reset(&self.address_space, slot.entry_addr)?;
            if let Some((reg_idx, sp_val)) = slot.initial_sp {
                let _ = slot.cpu.write_reg(reg_idx, sp_val);
            }
        }
        Ok(())
    }

    /// Returns the current global virtual time in picoseconds.
    #[inline]
    pub fn now_ps(&self) -> SimTimePs {
        self.clock.now_ps()
    }

    /// Returns the earliest pending scheduled event timestamp, if any.
    #[inline]
    pub fn next_event_ps(&mut self) -> Option<SimTimePs> {
        self.scheduler.next_fire_time()
    }

    /// Advances the virtual clock directly to `target_ps` (monotonic; no-op if `target_ps <= now_ps`).
    #[inline]
    pub fn fast_forward_to(&mut self, target_ps: SimTimePs) {
        self.clock.fast_forward_to(target_ps);
    }

    /// Returns `true` if all started cores are currently sleeping in `WFI`.
    #[inline]
    pub fn all_cores_wfi(&self) -> bool {
        let mut any_started = false;
        for slot in &self.cores {
            if slot.started {
                any_started = true;
                if !slot.wfi_waiting {
                    return false;
                }
            }
        }
        any_started
    }

    /// Returns the total number of CPU instructions executed across all cores since reset.
    #[inline]
    pub fn total_insns(&self) -> u64 {
        self.total_insns
    }

    /// Sets the wall-clock pacing mode.
    pub fn set_pacing_mode(&mut self, mode: PacingMode) {
        self.pacer.set_mode(mode, self.clock.now_ps());
    }

    /// Returns the observed `virtual_time / wall_time` ratio.
    pub fn speed_ratio(&self) -> f64 {
        self.pacer.speed_ratio()
    }

    /// Returns core 0's current program counter.
    pub fn pc(&self) -> u64 {
        self.cores[0].cpu.pc()
    }

    /// Returns `core`'s current program counter, if the core exists.
    pub fn core_pc(&self, core: usize) -> Option<u64> {
        self.cores.get(core).map(|c| c.cpu.pc())
    }

    /// Returns core 0's current stack pointer.
    pub fn sp(&self) -> u64 {
        self.cores[0].cpu.sp()
    }

    /// Returns `core`'s current stack pointer, if the core exists.
    pub fn core_sp(&self, core: usize) -> Option<u64> {
        self.cores.get(core).map(|c| c.cpu.sp())
    }

    /// Reads an architectural register from core 0.
    pub fn read_reg(&self, index: u32) -> Result<u64, String> {
        self.cores[0].cpu.read_reg(index)
    }

    /// Reads an architectural register from `core`.
    pub fn core_read_reg(&self, core: usize, index: u32) -> Result<u64, String> {
        let Some(slot) = self.cores.get(core) else {
            return Err(format!("invalid core index {core}"));
        };
        slot.cpu.read_reg(index)
    }

    /// Writes an architectural register on core 0.
    pub fn write_reg(&mut self, index: u32, value: u64) -> Result<(), String> {
        self.cores[0].cpu.write_reg(index, value)
    }

    /// Writes an architectural register on `core`.
    pub fn core_write_reg(&mut self, core: usize, index: u32, value: u64) -> Result<(), String> {
        let Some(slot) = self.cores.get_mut(core) else {
            return Err(format!("invalid core index {core}"));
        };
        slot.cpu.write_reg(index, value)
    }

    /// Reads live bytes from CPU-mapped memory (core 0 view).
    pub fn read_mem(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        self.cores[0].cpu.read_mem(addr, buf)
    }

    /// Writes bytes directly into CPU-mapped memory and backing address space.
    pub fn write_mem(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        let _ = self.address_space.write_mem_bytes(addr, data);
        self.cores[0].cpu.write_mem(addr, data)
    }

    /// Borrows the clock tree.
    pub fn clocks(&self) -> &ClockTree {
        &self.clocks
    }

    /// Borrows core 0's interrupt controller mutably.
    pub fn intc_mut(&mut self) -> &mut dyn InterruptController {
        self.cores[0].intc.as_mut()
    }

    /// Borrows `core`'s interrupt controller mutably, if the core exists.
    pub fn core_intc_mut(&mut self, core: usize) -> Option<&mut dyn InterruptController> {
        Some(self.cores.get_mut(core)?.intc.as_mut())
    }

    /// Borrows the address space immutably (for memory map inspection and UI views).
    pub fn address_space(&self) -> &AddressSpace {
        &self.address_space
    }

    /// Borrows the address space mutably.
    pub fn address_space_mut(&mut self) -> &mut AddressSpace {
        &mut self.address_space
    }

    /// Reads an MMIO register directly for debugger/SVD inspection without polluting MMIO heatmaps.
    pub fn read_mmio(&mut self, addr: u64, width: AccessWidth) -> Result<u32, String> {
        let mut stop_requested = false;
        let core0 = &mut self.cores[0];
        let mut dma_adapter = CpuDmaAdapter {
            cpu: core0.cpu.as_mut(),
        };
        let mut env = DispatchEnv {
            now_ps: self.clock.now_ps(),
            clocks: &mut self.clocks,
            scheduler: &mut self.scheduler,
            intc: core0.intc.as_mut(),
            stop_requested: &mut stop_requested,
            dma_override: Some(&mut dma_adapter),
        };
        self.address_space
            .with_trace_suppressed(|space| space.read(addr, width, &mut env))
    }

    /// Writes an MMIO register directly for debugger/SVD bit editing.
    pub fn write_mmio(&mut self, addr: u64, width: AccessWidth, value: u32) -> Result<(), String> {
        let mut stop_requested = false;
        let core0 = &mut self.cores[0];
        let mut dma_adapter = CpuDmaAdapter {
            cpu: core0.cpu.as_mut(),
        };
        let mut env = DispatchEnv {
            now_ps: self.clock.now_ps(),
            clocks: &mut self.clocks,
            scheduler: &mut self.scheduler,
            intc: core0.intc.as_mut(),
            stop_requested: &mut stop_requested,
            dma_override: Some(&mut dma_adapter),
        };
        self.address_space.write(addr, width, value, &mut env)
    }

    /// Borrows the scheduler mutably.
    pub fn scheduler_mut(&mut self) -> &mut EventScheduler {
        &mut self.scheduler
    }

    /// Advances simulation by a single event + interrupt + CPU budget quantum.
    pub fn step_quantum(&mut self, max_insns: u64) -> Result<QuantumReport, String> {
        self.step_quantum_with_limit(max_insns, None)
    }

    /// Advances the machine until its virtual clock reaches `target_ps`, or until `WFI`, `Halted`,
    /// or `Fault` stops execution. Used by [`crate::MultiMachine`] so a sleeping node never
    /// fast-forwards past the multi-machine synchronization barrier.
    pub fn run_until_ps(&mut self, target_ps: SimTimePs) -> Result<QuantumReport, String> {
        let mut total_insns = 0u64;
        let mut total_events = 0u64;
        let mut total_irqs = 0u64;
        let mut last_reason = StopReason::BudgetReached;

        while self.clock.now_ps() < target_ps {
            let cpu_hz = self.clocks.hz(&self.cpu_clock_domain).max(1);
            let remaining_ps = target_ps - self.clock.now_ps();
            let max_insns = ps_to_cycles(remaining_ps, cpu_hz).clamp(1, DEFAULT_MAX_QUANTUM_INSNS);
            let report = self.step_quantum_with_limit(max_insns, Some(target_ps))?;
            total_insns = total_insns.saturating_add(report.insns_executed);
            total_events = total_events.saturating_add(report.events_fired);
            total_irqs = total_irqs.saturating_add(report.interrupts_delivered);
            last_reason = report.stop_reason;
            match last_reason {
                StopReason::Halted | StopReason::Fault(_) => break,
                StopReason::Wfi if self.clock.now_ps() >= target_ps => break,
                _ => {}
            }
        }

        Ok(QuantumReport {
            insns_executed: total_insns,
            events_fired: total_events,
            interrupts_delivered: total_irqs,
            stop_reason: last_reason,
        })
    }

    fn step_quantum_with_limit(
        &mut self,
        max_insns: u64,
        time_limit_ps: Option<SimTimePs>,
    ) -> Result<QuantumReport, String> {
        if self.cores.len() == 1 {
            return self.step_quantum_single(max_insns, time_limit_ps);
        }
        self.step_quantum_smp(max_insns, time_limit_ps)
    }

    fn apply_pending_core_ops(&mut self) -> Result<(), String> {
        for op in self.address_space.take_core_ops() {
            match op {
                CoreControlOp::Start { core, entry_addr } => {
                    self.start_core(core, entry_addr)?;
                }
                CoreControlOp::Halt { core } => {
                    self.halt_core(core);
                }
                CoreControlOp::SystemReset => {
                    self.system_reset()?;
                    break;
                }
            }
        }
        Ok(())
    }

    fn step_quantum_single(
        &mut self,
        max_insns: u64,
        time_limit_ps: Option<SimTimePs>,
    ) -> Result<QuantumReport, String> {
        let _ = self.poll_external_inputs();
        let events_fired = self.dispatch_due_events();
        self.apply_pending_core_ops()?;
        let interrupts_delivered = self.try_deliver_interrupt()?;
        if interrupts_delivered > 0 || self.cores[0].intc.has_wake_event() {
            self.cores[0].wfi_waiting = false;
        }

        let cpu_hz = self.clocks.hz(&self.cpu_clock_domain).max(1);
        let cap = max_insns.clamp(1, DEFAULT_MAX_QUANTUM_INSNS);
        // Remain asleep across no-op scheduled events until a real wake event or IRQ arrives.
        if self.cores[0].wfi_waiting {
            if let Some(next_ps) = self.scheduler.next_fire_time() {
                let target = time_limit_ps.map_or(next_ps, |lim| next_ps.min(lim));
                self.clock.fast_forward_to(target);
            } else if let Some(lim) = time_limit_ps {
                self.clock.fast_forward_to(lim);
            } else {
                self.clock.advance_ps(cycles_to_ps(cap, cpu_hz));
            }
            let extra_events = self.dispatch_due_events();
            self.apply_pending_core_ops()?;
            let extra_irqs = self.try_deliver_interrupt()?;
            if extra_irqs > 0 || self.cores[0].intc.has_wake_event() {
                self.cores[0].wfi_waiting = false;
            }
            self.pacer.pace(self.clock.now_ps());
            return Ok(QuantumReport {
                insns_executed: 0,
                events_fired: events_fired + extra_events,
                interrupts_delivered: interrupts_delivered + extra_irqs,
                stop_reason: StopReason::Wfi,
            });
        }
        let budget = match self.scheduler.next_fire_time() {
            Some(next_ps) if next_ps > self.clock.now_ps() => {
                let delta_ps = next_ps - self.clock.now_ps();
                ps_to_cycles(delta_ps, cpu_hz).max(1).min(cap)
            }
            Some(_) => {
                let more = self.dispatch_due_events();
                self.apply_pending_core_ops()?;
                let more_irqs = self.try_deliver_interrupt()?;
                return Ok(QuantumReport {
                    insns_executed: 0,
                    events_fired: events_fired + more,
                    interrupts_delivered: interrupts_delivered + more_irqs,
                    stop_reason: StopReason::MmioStop,
                });
            }
            None => cap,
        };

        let outcome = {
            let core0 = &mut self.cores[0];
            let mut run_ctx = RunContext {
                now_ps: self.clock.now_ps(),
                cpu_hz,
                address_space: &mut self.address_space,
                clocks: &mut self.clocks,
                scheduler: &mut self.scheduler,
                intc: core0.intc.as_mut(),
            };
            core0.cpu.run_budget(budget, &mut run_ctx)?
        };
        self.apply_pending_core_ops()?;

        self.total_insns = self.total_insns.saturating_add(outcome.insns_executed);
        self.clock.advance_cycles(outcome.insns_executed, cpu_hz);

        // WFI fast-forward: jump directly to the next scheduled event when no wake IRQ is pending.
        if outcome.stop_reason == StopReason::Wfi && !self.cores[0].intc.has_wake_event() {
            if let Some(next_ps) = self.scheduler.next_fire_time() {
                let target = time_limit_ps.map_or(next_ps, |lim| next_ps.min(lim));
                self.clock.fast_forward_to(target);
            } else if let Some(lim) = time_limit_ps {
                self.clock.fast_forward_to(lim);
            } else {
                self.clock.advance_ps(cycles_to_ps(budget, cpu_hz));
            }
        }

        let extra_events = self.dispatch_due_events();
        self.apply_pending_core_ops()?;
        let extra_irqs = self.try_deliver_interrupt()?;
        if outcome.stop_reason == StopReason::Wfi
            && extra_irqs == 0
            && !self.cores[0].intc.has_wake_event()
        {
            self.cores[0].wfi_waiting = true;
        }
        if extra_irqs > 0 || self.cores[0].intc.has_wake_event() {
            self.cores[0].wfi_waiting = false;
        }
        self.pacer.pace(self.clock.now_ps());

        Ok(QuantumReport {
            insns_executed: outcome.insns_executed,
            events_fired: events_fired + extra_events,
            interrupts_delivered: interrupts_delivered + extra_irqs,
            stop_reason: outcome.stop_reason,
        })
    }

    fn step_quantum_smp(
        &mut self,
        max_insns: u64,
        time_limit_ps: Option<SimTimePs>,
    ) -> Result<QuantumReport, String> {
        let _ = self.poll_external_inputs();
        let events_fired = self.dispatch_due_events();
        self.apply_pending_core_ops()?;
        let interrupts_delivered = self.try_deliver_all_interrupts()?;
        for slot in &mut self.cores {
            if slot.started && slot.intc.has_wake_event() {
                slot.wfi_waiting = false;
            }
        }

        let cpu_hz = self.clocks.hz(&self.cpu_clock_domain).max(1);
        let cap = max_insns.clamp(1, DEFAULT_MAX_QUANTUM_INSNS);
        let budget = match self.scheduler.next_fire_time() {
            Some(next_ps) if next_ps > self.clock.now_ps() => {
                let delta_ps = next_ps - self.clock.now_ps();
                ps_to_cycles(delta_ps, cpu_hz).max(1).min(cap)
            }
            Some(_) => {
                let more = self.dispatch_due_events();
                self.apply_pending_core_ops()?;
                let more_irqs = self.try_deliver_all_interrupts()?;
                return Ok(QuantumReport {
                    insns_executed: 0,
                    events_fired: events_fired + more,
                    interrupts_delivered: interrupts_delivered + more_irqs,
                    stop_reason: StopReason::MmioStop,
                });
            }
            None => cap,
        };

        let slice = budget.clamp(1, SMP_SLICE_INSNS);
        let now_ps = self.clock.now_ps();
        let mut active_cores = 0usize;
        let mut wfi_cores = 0usize;
        let mut halted_cores = 0usize;
        let mut any_wake = false;
        let mut max_insns_executed = 0u64;
        let mut total_slice_insns = 0u64;
        let mut aggregate_reason = StopReason::BudgetReached;

        for idx in 0..self.cores.len() {
            if !self.cores[idx].started {
                continue;
            }
            active_cores += 1;
            if self.cores[idx].wfi_waiting {
                wfi_cores += 1;
                continue;
            }
            let outcome = {
                let slot = &mut self.cores[idx];
                let mut run_ctx = RunContext {
                    now_ps,
                    cpu_hz,
                    address_space: &mut self.address_space,
                    clocks: &mut self.clocks,
                    scheduler: &mut self.scheduler,
                    intc: slot.intc.as_mut(),
                };
                slot.cpu.run_budget(slice, &mut run_ctx)?
            };
            self.apply_pending_core_ops()?;
            max_insns_executed = max_insns_executed.max(outcome.insns_executed);
            total_slice_insns = total_slice_insns.saturating_add(outcome.insns_executed);
            if self.cores[idx].intc.has_wake_event() {
                any_wake = true;
            }
            match outcome.stop_reason {
                StopReason::Fault(msg) => {
                    aggregate_reason = StopReason::Fault(msg);
                    break;
                }
                StopReason::Wfi => {
                    wfi_cores += 1;
                    self.cores[idx].wfi_waiting = true;
                }
                StopReason::Halted => halted_cores += 1,
                StopReason::MmioStop if !matches!(aggregate_reason, StopReason::Fault(_)) => {
                    aggregate_reason = StopReason::MmioStop;
                }
                _ => {}
            }
        }

        if active_cores == 0 {
            aggregate_reason = StopReason::Halted;
        } else if !matches!(aggregate_reason, StopReason::Fault(_)) {
            if halted_cores == active_cores {
                aggregate_reason = StopReason::Halted;
            } else if wfi_cores == active_cores {
                aggregate_reason = StopReason::Wfi;
            }
        }
        // Re-check wake events across all started cores after the slice completes,
        // because a later core may have raised an IPI/IRQ targeting an earlier sleeping core.
        if self
            .cores
            .iter()
            .any(|s| s.started && s.intc.has_wake_event())
        {
            any_wake = true;
        }

        self.total_insns = self.total_insns.saturating_add(total_slice_insns);
        self.clock.advance_cycles(max_insns_executed, cpu_hz);

        if aggregate_reason == StopReason::Wfi && !any_wake {
            if let Some(next_ps) = self.scheduler.next_fire_time() {
                let target = time_limit_ps.map_or(next_ps, |lim| next_ps.min(lim));
                self.clock.fast_forward_to(target);
            } else if let Some(lim) = time_limit_ps {
                self.clock.fast_forward_to(lim);
            } else {
                self.clock.advance_ps(cycles_to_ps(slice, cpu_hz));
            }
        }

        let extra_events = self.dispatch_due_events();
        self.apply_pending_core_ops()?;
        let extra_irqs = self.try_deliver_all_interrupts()?;
        for slot in &mut self.cores {
            if slot.started && slot.intc.has_wake_event() {
                slot.wfi_waiting = false;
            }
        }
        self.pacer.pace(self.clock.now_ps());

        Ok(QuantumReport {
            insns_executed: max_insns_executed,
            events_fired: events_fired + extra_events,
            interrupts_delivered: interrupts_delivered + extra_irqs,
            stop_reason: aggregate_reason,
        })
    }

    /// Runs until virtual time reaches `now_ps + duration_ps` or a fatal fault/halt occurs,
    /// returning aggregated deterministic execution counters.
    pub fn run_for_ps_stats(&mut self, duration_ps: SimTimePs) -> Result<RunStats, String> {
        let start_insns = self.total_insns;
        let target_ps = self.clock.now_ps().saturating_add(duration_ps);
        let mut events_fired = 0u64;
        let mut interrupts_delivered = 0u64;
        let mut quantum_count = 0u64;
        let mut last_reason = StopReason::BudgetReached;
        while self.clock.now_ps() < target_ps {
            let cpu_hz = self.clocks.hz(&self.cpu_clock_domain).max(1);
            let remaining_ps = target_ps - self.clock.now_ps();
            let max_insns = ps_to_cycles(remaining_ps, cpu_hz).clamp(1, DEFAULT_MAX_QUANTUM_INSNS);
            let report = self.step_quantum(max_insns)?;
            events_fired = events_fired.saturating_add(report.events_fired);
            interrupts_delivered = interrupts_delivered.saturating_add(report.interrupts_delivered);
            quantum_count = quantum_count.saturating_add(1);
            last_reason = report.stop_reason;
            if matches!(last_reason, StopReason::Halted | StopReason::Fault(_)) {
                break;
            }
        }
        Ok(RunStats {
            insns_executed: self.total_insns.saturating_sub(start_insns),
            events_fired,
            interrupts_delivered,
            quantum_count,
            stop_reason: last_reason,
        })
    }

    /// Runs until virtual time reaches `now_ps + duration_ps` or a fatal fault/halt occurs.
    pub fn run_for_ps(&mut self, duration_ps: SimTimePs) -> Result<StopReason, String> {
        self.run_for_ps_stats(duration_ps).map(|s| s.stop_reason)
    }

    /// Runs up to `max_insns` instructions total (or until halt/fault), returning aggregated
    /// deterministic execution counters.
    pub fn run_insns_stats(&mut self, max_insns: u64) -> Result<RunStats, String> {
        let start = self.total_insns;
        let target = start.saturating_add(max_insns);
        let mut events_fired = 0u64;
        let mut interrupts_delivered = 0u64;
        let mut quantum_count = 0u64;
        let mut last_reason = StopReason::BudgetReached;
        while self.total_insns < target {
            let remaining = target - self.total_insns;
            let report = self.step_quantum(remaining)?;
            events_fired = events_fired.saturating_add(report.events_fired);
            interrupts_delivered = interrupts_delivered.saturating_add(report.interrupts_delivered);
            quantum_count = quantum_count.saturating_add(1);
            last_reason = report.stop_reason.clone();
            if matches!(
                report.stop_reason,
                StopReason::Halted | StopReason::Fault(_)
            ) {
                break;
            }
            if report.insns_executed == 0
                && report.events_fired == 0
                && report.interrupts_delivered == 0
            {
                break;
            }
        }
        Ok(RunStats {
            insns_executed: self.total_insns.saturating_sub(start),
            events_fired,
            interrupts_delivered,
            quantum_count,
            stop_reason: last_reason,
        })
    }

    /// Runs up to `max_insns` instructions total (or until halt/fault), returning `(insns, stop_reason)`.
    pub fn run_insns_with_reason(&mut self, max_insns: u64) -> Result<(u64, StopReason), String> {
        self.run_insns_stats(max_insns)
            .map(|s| (s.insns_executed, s.stop_reason))
    }

    /// Runs up to `max_insns` instructions total (or until halt/fault).
    pub fn run_insns(&mut self, max_insns: u64) -> Result<u64, String> {
        self.run_insns_with_reason(max_insns).map(|(n, _)| n)
    }

    /// Polls all peripherals for asynchronous external inputs (UART RX arrival, GPIO edge changes)
    /// and returns `1` if any peripheral raised a wake/stop signal, else `0`.
    pub fn poll_external_inputs(&mut self) -> u64 {
        let had_wake = self
            .cores
            .iter()
            .any(|c| c.started && c.intc.has_wake_event());
        let now_ps = self.clock.now_ps();
        let mut stop_requested = false;
        let core0 = &mut self.cores[0];
        let mut dma_adapter = CpuDmaAdapter {
            cpu: core0.cpu.as_mut(),
        };
        let mut env = DispatchEnv {
            now_ps,
            clocks: &mut self.clocks,
            scheduler: &mut self.scheduler,
            intc: core0.intc.as_mut(),
            stop_requested: &mut stop_requested,
            dma_override: Some(&mut dma_adapter),
        };
        self.address_space.poll_external(&mut env);
        let has_wake = self
            .cores
            .iter()
            .any(|c| c.started && c.intc.has_wake_event());
        u64::from(stop_requested || (!had_wake && has_wake))
    }

    /// Dispatches all scheduler events due at or before the current virtual timestamp.
    pub fn dispatch_due_events(&mut self) -> u64 {
        let mut fired = 0u64;
        let now_ps = self.clock.now_ps();
        while let Some(ev) = self.scheduler.pop_due(now_ps) {
            let mut stop_requested = false;
            let core0 = &mut self.cores[0];
            let mut dma_adapter = CpuDmaAdapter {
                cpu: core0.cpu.as_mut(),
            };
            let mut env = DispatchEnv {
                now_ps,
                clocks: &mut self.clocks,
                scheduler: &mut self.scheduler,
                intc: core0.intc.as_mut(),
                stop_requested: &mut stop_requested,
                dma_override: Some(&mut dma_adapter),
            };
            self.address_space
                .dispatch_event(ev.target, ev.tag, &mut env);
            fired += 1;
        }
        fired
    }

    fn try_deliver_interrupt(&mut self) -> Result<u64, String> {
        self.try_deliver_core_interrupt(0)
    }

    fn try_deliver_all_interrupts(&mut self) -> Result<u64, String> {
        let mut delivered = 0u64;
        for idx in 0..self.cores.len() {
            if self.cores[idx].started {
                delivered += self.try_deliver_core_interrupt(idx)?;
            }
        }
        Ok(delivered)
    }

    fn try_deliver_core_interrupt(&mut self, core: usize) -> Result<u64, String> {
        let Some(pending) = self.cores[core].intc.next_pending() else {
            return Ok(0);
        };
        if !self.cores[core].cpu.can_accept_exception(pending.priority) {
            return Ok(0);
        }
        let cpu_hz = self.clocks.hz(&self.cpu_clock_domain).max(1);
        let entered = {
            let slot = &mut self.cores[core];
            let mut run_ctx = RunContext {
                now_ps: self.clock.now_ps(),
                cpu_hz,
                address_space: &mut self.address_space,
                clocks: &mut self.clocks,
                scheduler: &mut self.scheduler,
                intc: slot.intc.as_mut(),
            };
            slot.cpu.deliver_exception(pending.number, &mut run_ctx)?
        };
        if entered {
            self.cores[core].intc.acknowledge(pending.number);
            self.cores[core].wfi_waiting = false;
            Ok(1)
        } else {
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu_backend::StepOutcome;
    use crate::intc::NullInterruptController;
    use crate::mmio::{MmioPeripheral, SimContext};

    struct MockCpu {
        pc: u64,
        sp: u64,
        regs: [u64; 4],
        action: Option<(u64, u32)>,
        steps: u64,
    }

    impl MockCpu {
        fn new(action: Option<(u64, u32)>) -> Self {
            Self {
                pc: 0,
                sp: 0,
                regs: [0; 4],
                action,
                steps: 0,
            }
        }
    }

    impl CpuBackend for MockCpu {
        fn reset(&mut self, _as: &AddressSpace, entry_addr: u64) -> Result<(), String> {
            self.pc = entry_addr;
            self.sp = 0x1000;
            self.regs = [0; 4];
            Ok(())
        }

        fn run_budget(
            &mut self,
            _budget: u64,
            ctx: &mut RunContext<'_>,
        ) -> Result<StepOutcome, String> {
            self.steps += 1;
            if let Some((addr, val)) = self.action.take() {
                let mut stop = false;
                let mut env = DispatchEnv {
                    now_ps: ctx.now_ps,
                    clocks: ctx.clocks,
                    scheduler: ctx.scheduler,
                    intc: ctx.intc,
                    stop_requested: &mut stop,
                    dma_override: None,
                };
                ctx.address_space
                    .write(addr, AccessWidth::Word, val, &mut env)?;
                return Ok(StepOutcome {
                    insns_executed: 1,
                    stop_reason: if stop {
                        StopReason::MmioStop
                    } else {
                        StopReason::BudgetReached
                    },
                });
            }
            Ok(StepOutcome {
                insns_executed: 1,
                stop_reason: StopReason::BudgetReached,
            })
        }

        fn pc(&self) -> u64 {
            self.pc
        }
        fn sp(&self) -> u64 {
            self.sp
        }
        fn read_reg(&self, index: u32) -> Result<u64, String> {
            self.regs
                .get(index as usize)
                .copied()
                .ok_or_else(|| "bad reg".to_string())
        }
        fn write_reg(&mut self, index: u32, value: u64) -> Result<(), String> {
            let slot = self
                .regs
                .get_mut(index as usize)
                .ok_or_else(|| "bad reg".to_string())?;
            *slot = value;
            if index == 2 {
                self.sp = value;
            }
            Ok(())
        }
        fn read_mem(&self, _addr: u64, _buf: &mut [u8]) -> Result<(), String> {
            Err("unused".to_string())
        }
        fn write_mem(&mut self, _addr: u64, _data: &[u8]) -> Result<(), String> {
            Err("unused".to_string())
        }
        fn can_accept_exception(&self, _priority: u8) -> bool {
            false
        }
        fn in_exception(&self) -> bool {
            false
        }
        fn deliver_exception(
            &mut self,
            _exception_num: u32,
            _ctx: &mut RunContext<'_>,
        ) -> Result<bool, String> {
            Ok(false)
        }
    }

    struct CoreCtrlPeriph;
    impl MmioPeripheral for CoreCtrlPeriph {
        fn name(&self) -> &str {
            "CORE_CTRL"
        }
        fn read(&mut self, _offset: u64, _width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
            0
        }
        fn write(
            &mut self,
            _offset: u64,
            _width: AccessWidth,
            value: u32,
            ctx: &mut SimContext<'_>,
        ) {
            if value == 0 {
                ctx.request_core_halt(1);
            } else {
                ctx.request_core_start(1, Some(u64::from(value)));
            }
        }
    }

    #[test]
    fn smp_dynamic_core_start_and_halt_via_mmio() {
        let mut space = AddressSpace::new();
        space.register_peripheral(0x5000_0000, 0x100, Box::new(CoreCtrlPeriph));
        let mut clocks = ClockTree::new();
        clocks.set_hz("cpu", 10_000_000);

        let mut machine = SimMachine::new_smp(
            vec![
                CoreSpec {
                    cpu: Box::new(MockCpu::new(Some((0x5000_0000, 0x4200_1234)))),
                    intc: Box::new(NullInterruptController),
                    entry_addr: 0x4000_0000,
                    started: true,
                },
                CoreSpec {
                    cpu: Box::new(MockCpu::new(Some((0x5000_0000, 0)))),
                    intc: Box::new(NullInterruptController),
                    entry_addr: 0x4000_0004,
                    started: false,
                },
            ],
            space,
            clocks,
            "cpu",
        )
        .unwrap();

        machine.reset().unwrap();
        assert!(machine.is_core_started(0));
        assert!(!machine.is_core_started(1));

        // First quantum: core 0 writes 0x4200_1234 -> starts core 1 at 0x4200_1234,
        // and core 1 immediately runs in the same quantum and writes 0 -> halts itself.
        machine.step_quantum(16).unwrap();
        assert_eq!(machine.core_pc(1), Some(0x4200_1234));
        assert!(!machine.is_core_started(1));
    }

    #[test]
    fn set_initial_sp_applies_on_reset() {
        let mut clocks = ClockTree::new();
        clocks.set_hz("cpu", 10_000_000);
        let mut machine = SimMachine::new(
            Box::new(MockCpu::new(None)),
            AddressSpace::new(),
            Box::new(NullInterruptController),
            clocks,
            "cpu",
            0x4000_0000,
        );
        machine.set_initial_sp(2, 0x3FCE_FFF0);
        machine.reset().unwrap();
        assert_eq!(machine.read_reg(2).unwrap(), 0x3FCE_FFF0);
        assert_eq!(machine.sp(), 0x3FCE_FFF0);
    }

    #[test]
    fn wfi_stays_asleep_across_noop_event_until_wake_irq() {
        use crate::intc::PendingException;
        use crate::scheduler::PeriphId;

        struct WfiCpu {
            entered_wfi: bool,
            steps_after_wfi: u32,
        }
        impl CpuBackend for WfiCpu {
            fn reset(&mut self, _as: &AddressSpace, _entry_addr: u64) -> Result<(), String> {
                self.entered_wfi = false;
                self.steps_after_wfi = 0;
                Ok(())
            }
            fn run_budget(
                &mut self,
                _budget: u64,
                _ctx: &mut RunContext<'_>,
            ) -> Result<StepOutcome, String> {
                if !self.entered_wfi {
                    self.entered_wfi = true;
                    return Ok(StepOutcome {
                        insns_executed: 1,
                        stop_reason: StopReason::Wfi,
                    });
                }
                self.steps_after_wfi += 1;
                Ok(StepOutcome {
                    insns_executed: 1,
                    stop_reason: StopReason::BudgetReached,
                })
            }
            fn pc(&self) -> u64 {
                0
            }
            fn sp(&self) -> u64 {
                0
            }
            fn read_reg(&self, _index: u32) -> Result<u64, String> {
                Ok(0)
            }
            fn write_reg(&mut self, _index: u32, _value: u64) -> Result<(), String> {
                Ok(())
            }
            fn read_mem(&self, _addr: u64, _buf: &mut [u8]) -> Result<(), String> {
                Err("unused".to_string())
            }
            fn write_mem(&mut self, _addr: u64, _data: &[u8]) -> Result<(), String> {
                Err("unused".to_string())
            }
            fn can_accept_exception(&self, _priority: u8) -> bool {
                false
            }
            fn in_exception(&self) -> bool {
                false
            }
            fn deliver_exception(
                &mut self,
                _exception_num: u32,
                _ctx: &mut RunContext<'_>,
            ) -> Result<bool, String> {
                Ok(false)
            }
        }

        struct WakeIntc {
            pending: Option<u32>,
        }
        impl InterruptController for WakeIntc {
            fn raise_irq(&mut self, irq: u32) {
                self.pending = Some(irq);
            }
            fn lower_irq(&mut self, _irq: u32) {
                self.pending = None;
            }
            fn next_pending(&self) -> Option<PendingException> {
                self.pending.map(|number| PendingException {
                    number,
                    priority: 0,
                })
            }
            fn acknowledge(&mut self, _exc_num: u32) {
                self.pending = None;
            }
            fn complete(&mut self, _exc_num: u32) {}
            fn has_wake_event(&self) -> bool {
                self.pending.is_some()
            }
            fn reset(&mut self) {
                self.pending = None;
            }
        }

        struct EventPeriph;
        impl MmioPeripheral for EventPeriph {
            fn name(&self) -> &str {
                "EV"
            }
            fn read(
                &mut self,
                _offset: u64,
                _width: AccessWidth,
                _ctx: &mut SimContext<'_>,
            ) -> u32 {
                0
            }
            fn write(
                &mut self,
                _offset: u64,
                _width: AccessWidth,
                _value: u32,
                _ctx: &mut SimContext<'_>,
            ) {
            }
            fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
                if tag == 2 {
                    ctx.raise_irq(7);
                }
            }
        }

        let mut space = AddressSpace::new();
        space.register_peripheral(0x5000_0000, 0x100, Box::new(EventPeriph));
        let mut clocks = ClockTree::new();
        clocks.set_hz("cpu", 10_000_000);
        let mut machine = SimMachine::new(
            Box::new(WfiCpu {
                entered_wfi: false,
                steps_after_wfi: 0,
            }),
            space,
            Box::new(WakeIntc { pending: None }),
            clocks,
            "cpu",
            0,
        );
        machine
            .scheduler_mut()
            .schedule_after(0, 500_000, PeriphId(0), 1); // no-op at 5 cycles
        machine
            .scheduler_mut()
            .schedule_after(0, 2_000_000, PeriphId(0), 2); // raises IRQ 7 at 20 cycles

        // Step 1: enters WFI (100_000ps), fast-forwards to no-op event at 500_000ps, stays asleep.
        let r1 = machine.step_quantum(16).unwrap();
        assert_eq!(r1.stop_reason, StopReason::Wfi);
        assert_eq!(machine.now_ps(), 500_000);
        assert_eq!(r1.events_fired, 1);

        // Step 2: remains asleep across no-op, fast-forwards to wake event at 2_000_000ps, wakes!
        let r2 = machine.step_quantum(16).unwrap();
        assert_eq!(r2.insns_executed, 0);
        assert_eq!(r2.stop_reason, StopReason::Wfi);
        assert_eq!(machine.now_ps(), 2_000_000);
        assert!(machine.intc_mut().has_wake_event());

        // Step 3: now woken up, CPU executes instruction after WFI.
        let r3 = machine.step_quantum(16).unwrap();
        assert_eq!(r3.insns_executed, 1);
        assert_eq!(r3.stop_reason, StopReason::BudgetReached);
    }

    #[test]
    fn run_stats_aggregates_insns_events_and_quanta() {
        use crate::scheduler::PeriphId;

        struct NoopPeriph;
        impl MmioPeripheral for NoopPeriph {
            fn name(&self) -> &str {
                "NOOP"
            }
            fn read(
                &mut self,
                _offset: u64,
                _width: AccessWidth,
                _ctx: &mut SimContext<'_>,
            ) -> u32 {
                0
            }
            fn write(
                &mut self,
                _offset: u64,
                _width: AccessWidth,
                _value: u32,
                _ctx: &mut SimContext<'_>,
            ) {
            }
        }

        let mut space = AddressSpace::new();
        space.register_peripheral(0x5000_0000, 0x100, Box::new(NoopPeriph));
        let mut clocks = ClockTree::new();
        clocks.set_hz("cpu", 10_000_000);
        let mut machine = SimMachine::new(
            Box::new(MockCpu::new(None)),
            space,
            Box::new(NullInterruptController),
            clocks,
            "cpu",
            0,
        );
        machine
            .scheduler_mut()
            .schedule_after(0, 200_000, PeriphId(0), 1);
        machine
            .scheduler_mut()
            .schedule_after(0, 400_000, PeriphId(0), 2);

        let stats = machine.run_insns_stats(3).unwrap();
        assert_eq!(stats.insns_executed, 3);
        assert_eq!(stats.events_fired, 1);
        assert_eq!(stats.interrupts_delivered, 0);
        assert_eq!(stats.quantum_count, 3);
        assert_eq!(stats.stop_reason, StopReason::BudgetReached);

        let time_stats = machine.run_for_ps_stats(200_000).unwrap();
        assert_eq!(time_stats.insns_executed, 2);
        assert_eq!(time_stats.events_fired, 1);
        assert_eq!(time_stats.interrupts_delivered, 0);
        assert_eq!(time_stats.quantum_count, 2);
    }
}
