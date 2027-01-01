//! Top-level simulation runtime combining `CpuBackend`, `AddressSpace`, `InterruptController`,
//! `ClockTree`, `EventScheduler`, `VirtualClock`, and `RealTimePacer`.

use crate::address_space::{AddressSpace, DispatchEnv};
use crate::bus::AccessWidth;
use crate::cpu_backend::{CpuBackend, RunContext, StopReason};
use crate::intc::InterruptController;
use crate::mmio::DmaMemory;
use crate::pacer::{PacingMode, RealTimePacer};
use crate::scheduler::EventScheduler;
use crate::time::{ClockTree, SimTimePs, VirtualClock, cycles_to_ps, ps_to_cycles};

/// Default upper bound on a single CPU execution budget to keep latency predictable.
const DEFAULT_MAX_QUANTUM_INSNS: u64 = 65_536;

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

/// Vendor-agnostic simulation machine runtime.
pub struct SimMachine {
    cpu: Box<dyn CpuBackend>,
    address_space: AddressSpace,
    intc: Box<dyn InterruptController>,
    clocks: ClockTree,
    scheduler: EventScheduler,
    clock: VirtualClock,
    pacer: RealTimePacer,
    cpu_clock_domain: String,
    entry_addr: u64,
    total_insns: u64,
}

impl SimMachine {
    /// Creates a new simulation machine from its assembled layers.
    pub fn new(
        cpu: Box<dyn CpuBackend>,
        address_space: AddressSpace,
        intc: Box<dyn InterruptController>,
        clocks: ClockTree,
        cpu_clock_domain: impl Into<String>,
        entry_addr: u64,
    ) -> Self {
        Self {
            cpu,
            address_space,
            intc,
            clocks,
            scheduler: EventScheduler::new(),
            clock: VirtualClock::new(),
            pacer: RealTimePacer::new(PacingMode::AsFastAsPossible),
            cpu_clock_domain: cpu_clock_domain.into(),
            entry_addr,
            total_insns: 0,
        }
    }

    /// Updates the reset entry address used by the next `reset()`.
    pub fn set_entry_addr(&mut self, addr: u64) {
        self.entry_addr = addr;
    }

    /// Resets CPU, peripherals, interrupt controller, scheduler, and virtual clock.
    pub fn reset(&mut self) -> Result<(), String> {
        self.scheduler.clear();
        self.clock.reset();
        self.intc.reset();
        self.address_space.reset_peripherals();
        self.total_insns = 0;
        self.pacer.reset_anchor(0);
        self.cpu.reset(&self.address_space, self.entry_addr)
    }

    /// Returns the current global virtual time in picoseconds.
    #[inline]
    pub fn now_ps(&self) -> SimTimePs {
        self.clock.now_ps()
    }

    /// Returns the total number of CPU instructions executed since reset.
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

    /// Returns the current program counter.
    pub fn pc(&self) -> u64 {
        self.cpu.pc()
    }

    /// Returns the current stack pointer.
    pub fn sp(&self) -> u64 {
        self.cpu.sp()
    }

    /// Reads an architectural register from the CPU backend.
    pub fn read_reg(&self, index: u32) -> Result<u64, String> {
        self.cpu.read_reg(index)
    }

    /// Writes an architectural register on the CPU backend.
    pub fn write_reg(&mut self, index: u32, value: u64) -> Result<(), String> {
        self.cpu.write_reg(index, value)
    }

    /// Reads live bytes from CPU-mapped memory.
    pub fn read_mem(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        self.cpu.read_mem(addr, buf)
    }

    /// Writes bytes directly into CPU-mapped memory and backing address space.
    pub fn write_mem(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        let _ = self.address_space.write_mem_bytes(addr, data);
        self.cpu.write_mem(addr, data)
    }

    /// Borrows the clock tree.
    pub fn clocks(&self) -> &ClockTree {
        &self.clocks
    }

    /// Borrows the interrupt controller mutably.
    pub fn intc_mut(&mut self) -> &mut dyn InterruptController {
        self.intc.as_mut()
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
        let mut dma_adapter = CpuDmaAdapter {
            cpu: self.cpu.as_mut(),
        };
        let mut env = DispatchEnv {
            now_ps: self.clock.now_ps(),
            clocks: &mut self.clocks,
            scheduler: &mut self.scheduler,
            intc: self.intc.as_mut(),
            stop_requested: &mut stop_requested,
            dma_override: Some(&mut dma_adapter),
        };
        self.address_space
            .with_trace_suppressed(|space| space.read(addr, width, &mut env))
    }

    /// Writes an MMIO register directly for debugger/SVD bit editing.
    pub fn write_mmio(&mut self, addr: u64, width: AccessWidth, value: u32) -> Result<(), String> {
        let mut stop_requested = false;
        let mut dma_adapter = CpuDmaAdapter {
            cpu: self.cpu.as_mut(),
        };
        let mut env = DispatchEnv {
            now_ps: self.clock.now_ps(),
            clocks: &mut self.clocks,
            scheduler: &mut self.scheduler,
            intc: self.intc.as_mut(),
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
        let _ = self.poll_external_inputs();
        let events_fired = self.dispatch_due_events();
        let interrupts_delivered = self.try_deliver_interrupt()?;

        let cpu_hz = self.clocks.hz(&self.cpu_clock_domain).max(1);
        let cap = max_insns.clamp(1, DEFAULT_MAX_QUANTUM_INSNS);
        let budget = match self.scheduler.next_fire_time() {
            Some(next_ps) if next_ps > self.clock.now_ps() => {
                let delta_ps = next_ps - self.clock.now_ps();
                ps_to_cycles(delta_ps, cpu_hz).max(1).min(cap)
            }
            Some(_) => {
                // An event is already due; fire it before running more instructions.
                let more = self.dispatch_due_events();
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
            let mut run_ctx = RunContext {
                now_ps: self.clock.now_ps(),
                cpu_hz,
                address_space: &mut self.address_space,
                clocks: &mut self.clocks,
                scheduler: &mut self.scheduler,
                intc: self.intc.as_mut(),
            };
            self.cpu.run_budget(budget, &mut run_ctx)?
        };

        self.total_insns = self.total_insns.saturating_add(outcome.insns_executed);
        self.clock.advance_cycles(outcome.insns_executed, cpu_hz);

        // WFI fast-forward: jump directly to the next scheduled event when no wake IRQ is pending.
        if outcome.stop_reason == StopReason::Wfi && !self.intc.has_wake_event() {
            if let Some(next_ps) = self.scheduler.next_fire_time() {
                self.clock.fast_forward_to(next_ps);
            } else {
                // No pending events at all; advance by one budget worth of virtual time.
                self.clock.advance_ps(cycles_to_ps(budget, cpu_hz));
            }
        }

        let extra_events = self.dispatch_due_events();
        let extra_irqs = self.try_deliver_interrupt()?;
        self.pacer.pace(self.clock.now_ps());

        Ok(QuantumReport {
            insns_executed: outcome.insns_executed,
            events_fired: events_fired + extra_events,
            interrupts_delivered: interrupts_delivered + extra_irqs,
            stop_reason: outcome.stop_reason,
        })
    }

    /// Runs until virtual time reaches `now_ps + duration_ps` or a fatal fault/halt occurs.
    pub fn run_for_ps(&mut self, duration_ps: SimTimePs) -> Result<StopReason, String> {
        let target_ps = self.clock.now_ps().saturating_add(duration_ps);
        let mut last_reason = StopReason::BudgetReached;
        while self.clock.now_ps() < target_ps {
            let cpu_hz = self.clocks.hz(&self.cpu_clock_domain).max(1);
            let remaining_ps = target_ps - self.clock.now_ps();
            let max_insns = ps_to_cycles(remaining_ps, cpu_hz).clamp(1, DEFAULT_MAX_QUANTUM_INSNS);
            let report = self.step_quantum(max_insns)?;
            last_reason = report.stop_reason.clone();
            match report.stop_reason {
                StopReason::Halted | StopReason::Fault(_) => return Ok(last_reason),
                _ => {}
            }
        }
        Ok(last_reason)
    }

    /// Runs up to `max_insns` instructions total (or until halt/fault), returning `(insns, stop_reason)`.
    pub fn run_insns_with_reason(&mut self, max_insns: u64) -> Result<(u64, StopReason), String> {
        let start = self.total_insns;
        let target = start.saturating_add(max_insns);
        let mut last_reason = StopReason::BudgetReached;
        while self.total_insns < target {
            let remaining = target - self.total_insns;
            let report = self.step_quantum(remaining)?;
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
        Ok((self.total_insns - start, last_reason))
    }

    /// Runs up to `max_insns` instructions total (or until halt/fault).
    pub fn run_insns(&mut self, max_insns: u64) -> Result<u64, String> {
        self.run_insns_with_reason(max_insns).map(|(n, _)| n)
    }

    /// Polls all peripherals for asynchronous external inputs (UART RX arrival, GPIO edge changes)
    /// and returns `1` if any peripheral raised a wake/stop signal, else `0`.
    pub fn poll_external_inputs(&mut self) -> u64 {
        let had_wake = self.intc.has_wake_event();
        let now_ps = self.clock.now_ps();
        let mut stop_requested = false;
        let mut dma_adapter = CpuDmaAdapter {
            cpu: self.cpu.as_mut(),
        };
        let mut env = DispatchEnv {
            now_ps,
            clocks: &mut self.clocks,
            scheduler: &mut self.scheduler,
            intc: self.intc.as_mut(),
            stop_requested: &mut stop_requested,
            dma_override: Some(&mut dma_adapter),
        };
        self.address_space.poll_external(&mut env);
        u64::from(stop_requested || (!had_wake && self.intc.has_wake_event()))
    }

    /// Dispatches all scheduler events due at or before the current virtual timestamp.
    pub fn dispatch_due_events(&mut self) -> u64 {
        let mut fired = 0u64;
        let now_ps = self.clock.now_ps();
        while let Some(ev) = self.scheduler.pop_due(now_ps) {
            let mut stop_requested = false;
            let mut dma_adapter = CpuDmaAdapter {
                cpu: self.cpu.as_mut(),
            };
            let mut env = DispatchEnv {
                now_ps,
                clocks: &mut self.clocks,
                scheduler: &mut self.scheduler,
                intc: self.intc.as_mut(),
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
        let Some(pending) = self.intc.next_pending() else {
            return Ok(0);
        };
        if !self.cpu.can_accept_exception(pending.priority) {
            return Ok(0);
        }
        let cpu_hz = self.clocks.hz(&self.cpu_clock_domain).max(1);
        let entered = {
            let mut run_ctx = RunContext {
                now_ps: self.clock.now_ps(),
                cpu_hz,
                address_space: &mut self.address_space,
                clocks: &mut self.clocks,
                scheduler: &mut self.scheduler,
                intc: self.intc.as_mut(),
            };
            self.cpu.deliver_exception(pending.number, &mut run_ctx)?
        };
        if entered {
            self.intc.acknowledge(pending.number);
            Ok(1)
        } else {
            Ok(0)
        }
    }
}
