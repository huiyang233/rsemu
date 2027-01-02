//! Deterministic multi-machine simulation coordinator.
//!
//! Synchronizes multiple independent [`SimMachine`] instances and shared [`LinkMedium`]
//! channels over a unified virtual time axis using fixed synchronization windows and
//! global `WFI` fast-forwarding.

use crate::bus::traits::LinkMedium;
use crate::cpu_backend::StopReason;
use crate::sim::SimMachine;
use crate::time::{SimTimePs, us_to_ps};

/// Default synchronization window between machines (`100 us`).
pub const DEFAULT_SYNC_QUANTUM_PS: SimTimePs = us_to_ps(100);

/// One named MCU/board node managed by [`MultiMachine`].
pub struct SimNode {
    pub id: String,
    pub machine: SimMachine,
    pub last_stop: StopReason,
}

/// Summary produced by advancing a [`MultiMachine`] over one or more synchronization windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiStepReport {
    /// Synchronized global virtual time after execution.
    pub global_ps: SimTimePs,
    /// Total instructions executed across all nodes during this call.
    pub total_insns: u64,
    /// Total discrete scheduler events fired across all nodes during this call.
    pub events_fired: u64,
    /// Total interrupts delivered across all nodes during this call.
    pub interrupts_delivered: u64,
    /// Number of synchronization windows executed during this call.
    pub windows_executed: u64,
    /// First node fault encountered, as `(node_id, fault_message)`, if any.
    pub fault: Option<(String, String)>,
    /// True if all nodes are in `StopReason::Halted`.
    pub all_halted: bool,
    /// True if all non-halted nodes are sleeping in `WFI`.
    pub all_wfi: bool,
}

/// Deterministic multi-chip simulation runtime.
///
/// Advances each registered [`SimMachine`] in lockstep across `sync_quantum_ps` windows,
/// synchronizing all attached [`LinkMedium`] channels at every window boundary.
pub struct MultiMachine {
    nodes: Vec<SimNode>,
    media: Vec<Box<dyn LinkMedium>>,
    sync_quantum_ps: SimTimePs,
    global_ps: SimTimePs,
}

impl Default for MultiMachine {
    fn default() -> Self {
        Self::new(DEFAULT_SYNC_QUANTUM_PS)
    }
}

impl MultiMachine {
    /// Creates a new `MultiMachine` with the given synchronization window in picoseconds.
    pub fn new(sync_quantum_ps: SimTimePs) -> Self {
        Self {
            nodes: Vec::new(),
            media: Vec::new(),
            sync_quantum_ps: sync_quantum_ps.max(1),
            global_ps: 0,
        }
    }

    /// Registers a named `SimMachine` node. Returns an error if `id` is empty or duplicated.
    pub fn add_node(
        &mut self,
        id: impl Into<String>,
        machine: SimMachine,
    ) -> Result<usize, String> {
        let id = id.into();
        if id.is_empty() {
            return Err("MultiMachine node id must not be empty".to_string());
        }
        if self.nodes.iter().any(|n| n.id == id) {
            return Err(format!("duplicate MultiMachine node id '{id}'"));
        }
        let idx = self.nodes.len();
        self.nodes.push(SimNode {
            id,
            machine,
            last_stop: StopReason::BudgetReached,
        });
        Ok(idx)
    }

    /// Registers a shared [`LinkMedium`] so its virtual time stays synchronized with all nodes.
    pub fn add_medium(&mut self, medium: Box<dyn LinkMedium>) {
        self.media.push(medium);
    }

    /// Returns the configured synchronization window in picoseconds.
    #[inline]
    pub fn sync_quantum_ps(&self) -> SimTimePs {
        self.sync_quantum_ps
    }

    /// Updates the synchronization window in picoseconds (clamped to >= 1).
    pub fn set_sync_quantum_ps(&mut self, quantum_ps: SimTimePs) {
        self.sync_quantum_ps = quantum_ps.max(1);
    }

    /// Returns the current synchronized global virtual time in picoseconds.
    #[inline]
    pub fn global_ps(&self) -> SimTimePs {
        self.global_ps
    }

    /// Borrows all registered nodes.
    pub fn nodes(&self) -> &[SimNode] {
        &self.nodes
    }

    /// Borrows all registered nodes mutably.
    pub fn nodes_mut(&mut self) -> &mut [SimNode] {
        &mut self.nodes
    }

    /// Looks up a node's `SimMachine` by id.
    pub fn node(&self, id: &str) -> Option<&SimMachine> {
        self.nodes.iter().find(|n| n.id == id).map(|n| &n.machine)
    }

    /// Looks up a node's `SimMachine` mutably by id.
    pub fn node_mut(&mut self, id: &str) -> Option<&mut SimMachine> {
        self.nodes
            .iter_mut()
            .find(|n| n.id == id)
            .map(|n| &mut n.machine)
    }

    /// Resets all nodes and media and rewinds global virtual time to 0.
    pub fn reset(&mut self) -> Result<(), String> {
        self.global_ps = 0;
        for medium in &mut self.media {
            medium.reset();
            medium.sync_time(0);
        }
        for node in &mut self.nodes {
            node.machine.reset()?;
            node.last_stop = StopReason::BudgetReached;
        }
        Ok(())
    }

    /// Advances all nodes by one synchronization window (`sync_quantum_ps`), or up to `limit_ps`
    /// if smaller.
    pub fn step_window_capped(
        &mut self,
        limit_ps: Option<SimTimePs>,
    ) -> Result<MultiStepReport, String> {
        if self.nodes.is_empty() {
            return Ok(MultiStepReport {
                global_ps: self.global_ps,
                total_insns: 0,
                events_fired: 0,
                interrupts_delivered: 0,
                windows_executed: 0,
                fault: None,
                all_halted: true,
                all_wfi: false,
            });
        }

        let mut target_ps = self.global_ps.saturating_add(self.sync_quantum_ps);
        if let Some(lim) = limit_ps {
            target_ps = target_ps.min(lim);
        }

        for medium in &mut self.media {
            medium.sync_time(self.global_ps);
        }

        let mut total_insns = 0u64;
        let mut events_fired = 0u64;
        let mut interrupts_delivered = 0u64;
        let mut fault: Option<(String, String)> = None;
        let mut halted_count = 0usize;
        let mut wfi_count = 0usize;
        let mut active_count = 0usize;

        for node in &mut self.nodes {
            if matches!(node.last_stop, StopReason::Halted) {
                halted_count += 1;
                continue;
            }
            active_count += 1;
            let report = node.machine.run_until_ps(target_ps)?;
            total_insns = total_insns.saturating_add(report.insns_executed);
            events_fired = events_fired.saturating_add(report.events_fired);
            interrupts_delivered = interrupts_delivered.saturating_add(report.interrupts_delivered);
            node.last_stop = report.stop_reason.clone();
            match &report.stop_reason {
                StopReason::Fault(msg) => {
                    if fault.is_none() {
                        fault = Some((node.id.clone(), msg.clone()));
                    }
                }
                StopReason::Halted => halted_count += 1,
                _ => {}
            }
            if !matches!(node.last_stop, StopReason::Halted) && node.machine.all_cores_wfi() {
                wfi_count += 1;
            }
        }

        let all_halted = halted_count == self.nodes.len();
        let all_wfi = active_count > 0 && wfi_count == active_count && fault.is_none();

        self.global_ps = target_ps;

        // Deliver any medium events due up to target_ps BEFORE deciding to WFI fast-forward,
        // so packets arriving inside this window wake sleeping nodes on time.
        for medium in &mut self.media {
            medium.sync_time(self.global_ps);
        }

        // Global WFI fast-forward: if every active node is still sleeping after media sync,
        // leap directly to the earliest scheduled node timer or pending medium delivery.
        if all_wfi
            && self
                .nodes
                .iter()
                .all(|n| matches!(n.last_stop, StopReason::Halted) || n.machine.all_cores_wfi())
        {
            let mut next_wake: Option<SimTimePs> = None;
            for node in &mut self.nodes {
                if !matches!(node.last_stop, StopReason::Halted)
                    && let Some(ev) = node.machine.next_event_ps()
                    && ev > self.global_ps
                {
                    next_wake = Some(next_wake.map_or(ev, |cur| cur.min(ev)));
                }
            }
            for medium in &self.media {
                if let Some(ev) = medium.next_delivery_ps() {
                    if ev <= self.global_ps {
                        next_wake = None;
                        break;
                    }
                    next_wake = Some(next_wake.map_or(ev, |cur| cur.min(ev)));
                }
            }
            if let Some(mut jump_ps) = next_wake {
                if let Some(lim) = limit_ps {
                    jump_ps = jump_ps.min(lim);
                }
                if jump_ps > self.global_ps {
                    self.global_ps = jump_ps;
                    for node in &mut self.nodes {
                        if !matches!(node.last_stop, StopReason::Halted) {
                            node.machine.fast_forward_to(jump_ps);
                        }
                    }
                    for medium in &mut self.media {
                        medium.sync_time(self.global_ps);
                    }
                }
            }
        }

        Ok(MultiStepReport {
            global_ps: self.global_ps,
            total_insns,
            events_fired,
            interrupts_delivered,
            windows_executed: 1,
            fault,
            all_halted,
            all_wfi,
        })
    }

    /// Advances all nodes by one full synchronization window.
    pub fn step_window(&mut self) -> Result<MultiStepReport, String> {
        self.step_window_capped(None)
    }

    /// Runs all nodes until `global_ps` advances by `duration_ps`, or until all nodes halt
    /// or any node faults.
    pub fn run_for_ps(&mut self, duration_ps: SimTimePs) -> Result<MultiStepReport, String> {
        let end_ps = self.global_ps.saturating_add(duration_ps);
        self.run_until(end_ps, |_| false)
    }

    /// Runs all nodes until `global_ps >= max_ps`, `stop_pred(self)` returns `true`, all nodes
    /// halt, or any node faults.
    pub fn run_until<F>(
        &mut self,
        max_ps: SimTimePs,
        mut stop_pred: F,
    ) -> Result<MultiStepReport, String>
    where
        F: FnMut(&MultiMachine) -> bool,
    {
        let mut total_insns = 0u64;
        let mut total_events = 0u64;
        let mut total_irqs = 0u64;
        let mut total_windows = 0u64;
        let mut last = MultiStepReport {
            global_ps: self.global_ps,
            total_insns: 0,
            events_fired: 0,
            interrupts_delivered: 0,
            windows_executed: 0,
            fault: None,
            all_halted: self.nodes.is_empty(),
            all_wfi: false,
        };

        while self.global_ps < max_ps {
            if stop_pred(self) {
                break;
            }
            let step = self.step_window_capped(Some(max_ps))?;
            total_insns = total_insns.saturating_add(step.total_insns);
            total_events = total_events.saturating_add(step.events_fired);
            total_irqs = total_irqs.saturating_add(step.interrupts_delivered);
            total_windows = total_windows.saturating_add(step.windows_executed);
            last = step;
            if last.fault.is_some() || last.all_halted {
                break;
            }
        }

        last.total_insns = total_insns;
        last.events_fired = total_events;
        last.interrupts_delivered = total_irqs;
        last.windows_executed = total_windows;
        Ok(last)
    }
}
