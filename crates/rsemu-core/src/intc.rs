//! Vendor-agnostic interrupt controller abstraction.

/// Describes the highest-priority pending interrupt/exception ready for CPU delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingException {
    /// Architecture-specific exception or interrupt line number.
    pub number: u32,
    /// Priority value (lower numerical value indicates higher urgency by convention).
    pub priority: u8,
}

/// Abstract interrupt controller decoupled from CPU and peripheral implementations.
pub trait InterruptController: Send {
    /// Asserts an external or internal interrupt source line.
    fn raise_irq(&mut self, irq: u32);

    /// Deasserts an interrupt source line (for level-triggered sources).
    fn lower_irq(&mut self, irq: u32);

    /// Pulses an edge-triggered interrupt source line.
    fn pulse_irq(&mut self, irq: u32) {
        self.raise_irq(irq);
    }

    /// Returns the highest-priority enabled pending exception without consuming it.
    fn next_pending(&self) -> Option<PendingException>;

    /// Marks the given exception number as accepted/active by the CPU backend.
    fn acknowledge(&mut self, exc_num: u32);

    /// Marks the given exception number as completed/returned by the CPU backend.
    fn complete(&mut self, exc_num: u32);

    /// Returns `true` if any wake-capable interrupt is pending (used for WFI wake-up).
    fn has_wake_event(&self) -> bool;

    /// Resets all pending, enabled, and active interrupt state.
    fn reset(&mut self);
}

/// Trivial no-op interrupt controller useful for unit tests without an INTC.
#[derive(Debug, Default)]
pub struct NullInterruptController;

impl InterruptController for NullInterruptController {
    fn raise_irq(&mut self, _irq: u32) {}
    fn lower_irq(&mut self, _irq: u32) {}
    fn next_pending(&self) -> Option<PendingException> {
        None
    }
    fn acknowledge(&mut self, _exc_num: u32) {}
    fn complete(&mut self, _exc_num: u32) {}
    fn has_wake_event(&self) -> bool {
        false
    }
    fn reset(&mut self) {}
}
