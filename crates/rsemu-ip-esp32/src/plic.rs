//! ESP32-C6 / ESP32-H2 Interrupt Matrix (`INTERRUPT_CORE0`) + `PLIC_MX`.
//!
//! References:
//! - ESP32-C6 TRM Chapter 9 (Interrupt Matrix) & PLIC_MX (`0x2000_1000`)
//! - `esp32c6-0.24.0` PAC (`interrupt_core0.rs`, `plic_mx.rs`)
//! - `esp-hal-1.2.3/src/interrupt/riscv/plic.rs`
//!
//! Note: `PLIC_MX` offsets:
//! - `0x00`: `MXINT_ENABLE` (bits 0..31)
//! - `0x04`: `MXINT_TYPE` (0=level, 1=edge)
//! - `0x08`: `MXINT_CLEAR` (W1C for edge interrupts)
//! - `0x0C`: `EMIP_STATUS` (RO pending bitmask)
//! - `0x10..0x90`: `MXINT_PRI[0..32]` (4-bit priority per CPU line)
//! - `0x90`: `MXINT_THRESH` (CPU interrupt threshold)
//! - `0x94`: `MXINT_CLAIM` (read returns highest pending line id)

use std::sync::{Arc, Mutex};

use rsemu_core::{AccessWidth, InterruptController, MmioPeripheral, PendingException, SimContext};

use crate::{extract_read, merge_write};

const NUM_SOURCES: usize = 96;
const NUM_CPU_LINES: usize = 32;
const DISABLED_MAP: u32 = 31;

/// Shared state connecting `INTERRUPT_CORE0` mapping matrix and `PLIC_MX`.
#[derive(Debug)]
pub struct Esp32PlicState {
    src_to_cpu: [u32; NUM_SOURCES],
    src_pending: [bool; NUM_SOURCES],
    cpu_enable: u32,
    cpu_type: u32,
    cpu_edge_pending: u32,
    cpu_prio: [u8; NUM_CPU_LINES],
    cpu_thresh: u8,
}

impl Default for Esp32PlicState {
    fn default() -> Self {
        Self::new()
    }
}

impl Esp32PlicState {
    /// Creates a new PLIC + Interrupt Matrix state with all sources disconnected.
    pub fn new() -> Self {
        Self {
            src_to_cpu: [DISABLED_MAP; NUM_SOURCES],
            src_pending: [false; NUM_SOURCES],
            cpu_enable: 0,
            cpu_type: 0,
            cpu_edge_pending: 0,
            cpu_prio: [1; NUM_CPU_LINES],
            cpu_thresh: 0,
        }
    }

    /// Wraps state in `Arc<Mutex<_>>` for sharing across MMIO views and controller.
    pub fn shared() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self::new()))
    }

    fn emip_status(&self) -> u32 {
        let mut mask = self.cpu_edge_pending;
        for (src, &pending) in self.src_pending.iter().enumerate() {
            if pending {
                let line = self.src_to_cpu[src] as usize;
                if line < NUM_CPU_LINES && line != DISABLED_MAP as usize {
                    mask |= 1u32 << line;
                }
            }
        }
        mask
    }

    fn next_pending_line(&self) -> Option<PendingException> {
        let mut ready = self.emip_status() & self.cpu_enable;
        let mut best: Option<PendingException> = None;
        while ready != 0 {
            let line = ready.trailing_zeros() as usize;
            ready &= ready - 1;
            let prio = self.cpu_prio[line];
            if prio < self.cpu_thresh {
                continue;
            }
            // Lower numeric priority value represents higher urgency in `PendingException`.
            let inv_prio = 255u8.saturating_sub(prio);
            let cand = PendingException {
                number: line as u32,
                priority: inv_prio,
            };
            if best.is_none_or(|b| {
                cand.priority < b.priority
                    || (cand.priority == b.priority && cand.number < b.number)
            }) {
                best = Some(cand);
            }
        }
        best
    }

    fn intr_status_word(&self, word_idx: usize) -> u32 {
        let base = word_idx * 32;
        let mut mask = 0u32;
        for bit in 0..32 {
            let src = base + bit;
            if src < NUM_SOURCES && self.src_pending[src] {
                mask |= 1u32 << bit;
            }
        }
        mask
    }

    fn reset(&mut self) {
        *self = Self::new();
    }
}

/// `InterruptController` adapter over `Esp32PlicState`.
#[derive(Debug, Clone)]
pub struct Esp32PlicController {
    state: Arc<Mutex<Esp32PlicState>>,
}

impl Esp32PlicController {
    pub fn new(state: Arc<Mutex<Esp32PlicState>>) -> Self {
        Self { state }
    }
}

impl InterruptController for Esp32PlicController {
    fn raise_irq(&mut self, irq: u32) {
        let idx = irq as usize;
        if idx >= NUM_SOURCES {
            return;
        }
        if let Ok(mut s) = self.state.lock() {
            s.src_pending[idx] = true;
            let line = s.src_to_cpu[idx] as usize;
            if line < NUM_CPU_LINES && (s.cpu_type & (1u32 << line)) != 0 {
                s.cpu_edge_pending |= 1u32 << line;
            }
        }
    }

    fn lower_irq(&mut self, irq: u32) {
        let idx = irq as usize;
        if idx >= NUM_SOURCES {
            return;
        }
        if let Ok(mut s) = self.state.lock() {
            s.src_pending[idx] = false;
        }
    }

    fn next_pending(&self) -> Option<PendingException> {
        self.state.lock().ok()?.next_pending_line()
    }

    fn acknowledge(&mut self, exc_num: u32) {
        if let Ok(mut s) = self.state.lock()
            && exc_num < NUM_CPU_LINES as u32
        {
            s.cpu_edge_pending &= !(1u32 << exc_num);
        }
    }

    fn complete(&mut self, _exc_num: u32) {}

    fn has_wake_event(&self) -> bool {
        self.next_pending().is_some()
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.reset();
        }
    }
}

/// Shared `INTERRUPT_CORE0` mapping matrix MMIO (`0x6001_0000` on C5/C6/C61/H2, `0x500D_6000` on P4).
pub struct Esp32IntMtxMmio {
    name: String,
    state: Arc<Mutex<Esp32PlicState>>,
    num_sources: usize,
}

impl Esp32IntMtxMmio {
    pub fn new(name: impl Into<String>, state: Arc<Mutex<Esp32PlicState>>) -> Self {
        Self::with_num_sources(name, state, 77)
    }

    /// Creates an `INTERRUPT_CORE0` mapping matrix view with an explicit source count
    /// so `CORE_0_INTR_STATUS` registers sit immediately after the map array
    /// (`0x134..0x140` on ESP32-C6 with `77` sources, `0x104..0x110` on ESP32-H2 with `65`).
    pub fn with_num_sources(
        name: impl Into<String>,
        state: Arc<Mutex<Esp32PlicState>>,
        num_sources: usize,
    ) -> Self {
        Self {
            name: name.into(),
            state,
            num_sources: num_sources.min(NUM_SOURCES),
        }
    }
}

impl MmioPeripheral for Esp32IntMtxMmio {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let Ok(s) = self.state.lock() else {
            return 0;
        };
        let reg = offset & !3;
        let idx = (reg / 4) as usize;
        let word = if idx < self.num_sources {
            s.src_to_cpu[idx]
        } else if idx < self.num_sources + 3 {
            s.intr_status_word(idx - self.num_sources)
        } else {
            0
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        let reg = offset & !3;
        let idx = (reg / 4) as usize;
        if idx < self.num_sources && idx < NUM_SOURCES {
            let next = merge_write(s.src_to_cpu[idx], offset, width, value) & 0x1F;
            s.src_to_cpu[idx] = next;
            if s.src_pending[idx] && s.next_pending_line().is_some() {
                ctx.request_cpu_stop();
            }
        }
    }
}

/// `PLIC_MX` MMIO view (`0x2000_1000`, size `0x1000`).
pub struct Esp32PlicMxMmio {
    name: String,
    state: Arc<Mutex<Esp32PlicState>>,
}

impl Esp32PlicMxMmio {
    pub fn new(name: impl Into<String>, state: Arc<Mutex<Esp32PlicState>>) -> Self {
        Self {
            name: name.into(),
            state,
        }
    }
}

impl MmioPeripheral for Esp32PlicMxMmio {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let Ok(s) = self.state.lock() else {
            return 0;
        };
        let reg = offset & !3;
        let word = match reg {
            0x00 => s.cpu_enable,
            0x04 => s.cpu_type,
            0x08 => 0,
            0x0C => s.emip_status(),
            0x10..=0x8C => u32::from(s.cpu_prio[((reg - 0x10) / 4) as usize]),
            0x90 => u32::from(s.cpu_thresh),
            0x94 => s.next_pending_line().map_or(0, |p| p.number),
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        let reg = offset & !3;
        let w = merge_write(0, offset, width, value);
        match reg {
            0x00 => {
                s.cpu_enable = merge_write(s.cpu_enable, offset, width, value);
                if s.next_pending_line().is_some() {
                    ctx.request_cpu_stop();
                }
            }
            0x04 => {
                s.cpu_type = merge_write(s.cpu_type, offset, width, value);
            }
            0x08 => {
                s.cpu_edge_pending &= !w;
            }
            0x10..=0x8C => {
                let idx = ((reg - 0x10) / 4) as usize;
                s.cpu_prio[idx] =
                    (merge_write(u32::from(s.cpu_prio[idx]), offset, width, value) & 0x0F) as u8;
                if s.next_pending_line().is_some() {
                    ctx.request_cpu_stop();
                }
            }
            0x90 => {
                s.cpu_thresh =
                    (merge_write(u32::from(s.cpu_thresh), offset, width, value) & 0x0F) as u8;
                if s.next_pending_line().is_some() {
                    ctx.request_cpu_stop();
                }
            }
            _ => {}
        }
    }
}

/// ESP32-C6 / ESP32-H2 `INTPRI` peripheral (`0x600C_5000`) for `CPU_INTR_FROM_CPU_0..3`
/// software interrupts (`0x90..=0x9C`) used by FreeRTOS `portYIELD()`.
pub struct Esp32IntPri {
    name: String,
    irqs: [u32; 4],
    from_cpu: [u32; 4],
}

impl Esp32IntPri {
    pub fn new(name: impl Into<String>, irqs: [u32; 4]) -> Self {
        Self {
            name: name.into(),
            irqs,
            from_cpu: [0; 4],
        }
    }
}

impl MmioPeripheral for Esp32IntPri {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x90..=0x9C => self.from_cpu[((reg - 0x90) / 4) as usize],
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        if (0x90..=0x9C).contains(&reg) {
            let idx = ((reg - 0x90) / 4) as usize;
            let next = merge_write(self.from_cpu[idx], offset, width, value) & 1;
            self.from_cpu[idx] = next;
            if next != 0 {
                ctx.raise_irq(self.irqs[idx]);
                ctx.request_cpu_stop();
            } else {
                ctx.lower_irq(self.irqs[idx]);
            }
        }
    }

    fn reset(&mut self) {
        self.from_cpu = [0; 4];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{ClockTree, EventScheduler, NullInterruptController, PeriphId};

    #[test]
    fn intr_status_registers_match_c6_and_h2_offsets() {
        let state = Esp32PlicState::shared();
        let mut intc = Esp32PlicController::new(state.clone());
        let mut mtx_c6 = Esp32IntMtxMmio::with_num_sources("INT_MATRIX_C6", state.clone(), 77);
        let mut mtx_h2 = Esp32IntMtxMmio::with_num_sources("INT_MATRIX_H2", state, 65);

        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut null_intc = NullInterruptController;
        let mut stop = false;
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut null_intc,
            PeriphId(0),
            &mut stop,
            None,
        );

        intc.raise_irq(51); // C6 TIMG0
        assert_eq!(
            mtx_c6.read(0x138, AccessWidth::Word, &mut ctx),
            1 << (51 - 32)
        );
        intc.lower_irq(51);

        intc.raise_irq(41); // H2 TIMG0
        assert_eq!(
            mtx_h2.read(0x108, AccessWidth::Word, &mut ctx),
            1 << (41 - 32)
        );
    }

    #[test]
    fn intpri_from_cpu_raises_and_clears_irq() {
        let state = Esp32PlicState::shared();
        let mut intc = Esp32PlicController::new(state.clone());
        let mut mtx = Esp32IntMtxMmio::with_num_sources("INT_MATRIX_C6", state, 77);
        let mut intpri = Esp32IntPri::new("INTPRI", [22, 23, 24, 25]);

        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut stop = false;
        {
            let mut ctx = SimContext::new(
                0,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            );
            intpri.write(0x90, AccessWidth::Word, 1, &mut ctx);
            assert_eq!(intpri.read(0x90, AccessWidth::Word, &mut ctx), 1);
            assert_eq!(mtx.read(0x134, AccessWidth::Word, &mut ctx), 1 << 22);
        }
        assert!(stop);

        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        intpri.write(0x90, AccessWidth::Word, 0, &mut ctx);
        assert_eq!(intpri.read(0x90, AccessWidth::Word, &mut ctx), 0);
        assert_eq!(mtx.read(0x134, AccessWidth::Word, &mut ctx), 0);
    }
}
