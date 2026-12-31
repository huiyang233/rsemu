//! Discrete-event scheduler backed by a min-heap with lazy cancellation.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};

use crate::time::SimTimePs;

/// Opaque identifier of a registered MMIO peripheral slot in `AddressSpace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeriphId(pub usize);

/// Handle returned when scheduling an event, usable for cancellation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EventToken(pub u64);

/// A single scheduled peripheral callback event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduledEvent {
    /// Virtual timestamp (in picoseconds) when this event becomes due.
    pub fire_at_ps: SimTimePs,
    /// Monotonic tie-breaker ensuring deterministic FIFO ordering for identical timestamps.
    pub seq: u64,
    /// Destination peripheral instance.
    pub target: PeriphId,
    /// Peripheral-defined event discriminator tag.
    pub tag: u32,
    /// Unique cancellation token.
    pub token: EventToken,
}

impl Ord for ScheduledEvent {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.fire_at_ps
            .cmp(&other.fire_at_ps)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

impl PartialOrd for ScheduledEvent {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Deterministic discrete-event scheduler for hardware timers, interrupts, and DMA completions.
#[derive(Debug, Default)]
pub struct EventScheduler {
    heap: BinaryHeap<Reverse<ScheduledEvent>>,
    cancelled: HashSet<u64>,
    next_seq: u64,
}

impl EventScheduler {
    /// Creates an empty scheduler.
    pub fn new() -> Self {
        Self::default()
    }

    /// Schedules an event at an absolute virtual timestamp `fire_at_ps`.
    pub fn schedule_at(&mut self, fire_at_ps: SimTimePs, target: PeriphId, tag: u32) -> EventToken {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        let token = EventToken(seq);
        self.heap.push(Reverse(ScheduledEvent {
            fire_at_ps,
            seq,
            target,
            tag,
            token,
        }));
        token
    }

    /// Schedules an event relative to `now_ps` after `delay_ps`.
    pub fn schedule_after(
        &mut self,
        now_ps: SimTimePs,
        delay_ps: SimTimePs,
        target: PeriphId,
        tag: u32,
    ) -> EventToken {
        self.schedule_at(now_ps.saturating_add(delay_ps), target, tag)
    }

    /// Lazily cancels a previously scheduled event token.
    pub fn cancel(&mut self, token: EventToken) {
        self.cancelled.insert(token.0);
    }

    /// Returns the timestamp of the earliest active (non-cancelled) event, discarding cancelled heads.
    pub fn next_fire_time(&mut self) -> Option<SimTimePs> {
        self.prune_cancelled_head();
        self.heap.peek().map(|Reverse(ev)| ev.fire_at_ps)
    }

    /// Pops the earliest active event if `fire_at_ps <= now_ps`.
    pub fn pop_due(&mut self, now_ps: SimTimePs) -> Option<ScheduledEvent> {
        loop {
            let Reverse(ev) = *self.heap.peek()?;
            if self.cancelled.remove(&ev.token.0) {
                self.heap.pop();
                continue;
            }
            if ev.fire_at_ps <= now_ps {
                return self.heap.pop().map(|Reverse(e)| e);
            }
            return None;
        }
    }

    /// Drops all scheduled events and cancellation records.
    pub fn clear(&mut self) {
        self.heap.clear();
        self.cancelled.clear();
        self.next_seq = 0;
    }

    fn prune_cancelled_head(&mut self) {
        while let Some(Reverse(ev)) = self.heap.peek() {
            if self.cancelled.remove(&ev.token.0) {
                self.heap.pop();
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_events_deterministically_and_respects_cancel() {
        let mut sched = EventScheduler::new();
        let _a = sched.schedule_at(200, PeriphId(1), 1);
        let b = sched.schedule_at(100, PeriphId(2), 2);
        let c = sched.schedule_at(100, PeriphId(3), 3);
        sched.cancel(b);

        assert_eq!(sched.next_fire_time(), Some(100));
        let first = sched.pop_due(100);
        assert_eq!(
            first.map(|e| (e.target, e.tag, e.token)),
            Some((PeriphId(3), 3, c))
        );
        assert!(sched.pop_due(100).is_none());
        let second = sched.pop_due(250);
        assert_eq!(second.map(|e| (e.target, e.tag)), Some((PeriphId(1), 1)));
    }
}
