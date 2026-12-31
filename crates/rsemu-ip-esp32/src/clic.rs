//! ESP32-C5 / ESP32-C61 / ESP32-P4 / ESP32-S31 Core-Local Interrupt Controller (`CLIC`).
//!
//! References:
//! - RISC-V CLIC Specification + `esp32c5-0.3.0/src/clic.rs`
//! - `esp-hal-1.2.3/src/interrupt/riscv/clic.rs`
//!
//! Register layout (base `0x2080_0000`, size `0x2000`):
//! - `0x0000`: `INT_CONFIG` (`mnlbits` etc.)
//! - `0x0004`: `INT_INFO`
//! - `0x1000 + 4 * n`: byte 0=`INT_IP`, byte 1=`INT_IE`, byte 2=`INT_ATTR`, byte 3=`INT_CTL` (`n=0..48`).

use std::sync::{Arc, Mutex};

use rsemu_core::{AccessWidth, InterruptController, MmioPeripheral, PendingException, SimContext};

use crate::{extract_read, merge_write};

const NUM_SOURCES: usize = 128;
const NUM_CLIC_LINES: usize = 48;
const DISABLED_MAP: u32 = 0;

/// Shared state backing `CLIC` + `INTERRUPT_CORE0` mapping matrix.
#[derive(Debug)]
pub struct Esp32ClicState {
    src_to_line: [u32; NUM_SOURCES],
    src_pending: [bool; NUM_SOURCES],
    int_config: u32,
    int_ip: [u8; NUM_CLIC_LINES],
    int_ie: [u8; NUM_CLIC_LINES],
    int_attr: [u8; NUM_CLIC_LINES],
    int_ctl: [u8; NUM_CLIC_LINES],
}

impl Default for Esp32ClicState {
    fn default() -> Self {
        Self::new()
    }
}

impl Esp32ClicState {
    pub fn new() -> Self {
        Self {
            src_to_line: [DISABLED_MAP; NUM_SOURCES],
            src_pending: [false; NUM_SOURCES],
            int_config: 0x06,
            int_ip: [0; NUM_CLIC_LINES],
            int_ie: [0; NUM_CLIC_LINES],
            int_attr: [0; NUM_CLIC_LINES],
            int_ctl: [0; NUM_CLIC_LINES],
        }
    }

    pub fn shared() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self::new()))
    }

    fn effective_pending(&self, line: usize) -> bool {
        if (self.int_ip[line] & 1) != 0 {
            return true;
        }
        for (src, &pend) in self.src_pending.iter().enumerate() {
            if pend && self.src_to_line[src] as usize == line {
                return true;
            }
        }
        false
    }

    fn next_pending_line(&self) -> Option<PendingException> {
        let mut best: Option<PendingException> = None;
        for line in 16..NUM_CLIC_LINES {
            if (self.int_ie[line] & 1) == 0 || !self.effective_pending(line) {
                continue;
            }
            let inv_prio = 255u8.saturating_sub(self.int_ctl[line]);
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

    fn reset(&mut self) {
        *self = Self::new();
    }
}

/// `InterruptController` adapter over `Esp32ClicState`.
#[derive(Debug, Clone)]
pub struct Esp32ClicController {
    state: Arc<Mutex<Esp32ClicState>>,
}

impl Esp32ClicController {
    pub fn new(state: Arc<Mutex<Esp32ClicState>>) -> Self {
        Self { state }
    }
}

impl InterruptController for Esp32ClicController {
    fn raise_irq(&mut self, irq: u32) {
        let idx = irq as usize;
        if idx >= NUM_SOURCES {
            return;
        }
        if let Ok(mut s) = self.state.lock() {
            s.src_pending[idx] = true;
            let line = s.src_to_line[idx] as usize;
            if line < NUM_CLIC_LINES {
                s.int_ip[line] = 1;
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
            let line = s.src_to_line[idx] as usize;
            if line < NUM_CLIC_LINES && !s.effective_pending(line) {
                s.int_ip[line] = 0;
            }
        }
    }

    fn next_pending(&self) -> Option<PendingException> {
        self.state.lock().ok()?.next_pending_line()
    }

    fn acknowledge(&mut self, exc_num: u32) {
        let line = exc_num as usize;
        if let Ok(mut s) = self.state.lock()
            && line < NUM_CLIC_LINES
            && (s.int_attr[line] & 0x02) != 0
        {
            // Clear pending automatically for edge-triggered lines.
            s.int_ip[line] = 0;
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

/// `INTERRUPT_CORE0` mapping matrix MMIO view backed by `Esp32ClicState`.
pub struct Esp32ClicIntMtxMmio {
    name: String,
    state: Arc<Mutex<Esp32ClicState>>,
}

impl Esp32ClicIntMtxMmio {
    pub fn new(name: impl Into<String>, state: Arc<Mutex<Esp32ClicState>>) -> Self {
        Self {
            name: name.into(),
            state,
        }
    }
}

impl MmioPeripheral for Esp32ClicIntMtxMmio {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let Ok(s) = self.state.lock() else {
            return 0;
        };
        let idx = ((offset & !3) / 4) as usize;
        let word = s.src_to_line.get(idx).copied().unwrap_or(0);
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        let idx = ((offset & !3) / 4) as usize;
        if idx < NUM_SOURCES {
            let next = merge_write(s.src_to_line[idx], offset, width, value) & 0x3F;
            s.src_to_line[idx] = next;
            if s.src_pending[idx] && s.next_pending_line().is_some() {
                ctx.request_cpu_stop();
            }
        }
    }
}

/// `CLIC` register block MMIO (`0x2080_0000`, size `0x2000`).
pub struct Esp32ClicMmio {
    name: String,
    state: Arc<Mutex<Esp32ClicState>>,
}

impl Esp32ClicMmio {
    pub fn new(name: impl Into<String>, state: Arc<Mutex<Esp32ClicState>>) -> Self {
        Self {
            name: name.into(),
            state,
        }
    }
}

impl MmioPeripheral for Esp32ClicMmio {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let Ok(s) = self.state.lock() else {
            return 0;
        };
        let reg = offset & !3;
        let word = match reg {
            0x0000 => s.int_config,
            // INT_INFO: 48 interrupts, 4 ctl bits, version 0
            0x0004 => (4u32 << 21) | (NUM_CLIC_LINES as u32),
            0x1000..=0x10BC => {
                let line = ((reg - 0x1000) / 4) as usize;
                u32::from_le_bytes([
                    u8::from(s.effective_pending(line)),
                    s.int_ie[line],
                    s.int_attr[line],
                    s.int_ctl[line],
                ])
            }
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        let reg = offset & !3;
        match reg {
            0x0000 => s.int_config = merge_write(s.int_config, offset, width, value),
            0x1000..=0x10BC => {
                let line = ((reg - 0x1000) / 4) as usize;
                let cur = u32::from_le_bytes([
                    s.int_ip[line],
                    s.int_ie[line],
                    s.int_attr[line],
                    s.int_ctl[line],
                ]);
                let next = merge_write(cur, offset, width, value).to_le_bytes();
                s.int_ip[line] = next[0] & 1;
                s.int_ie[line] = next[1] & 1;
                s.int_attr[line] = next[2];
                s.int_ctl[line] = next[3];
                if s.next_pending_line().is_some() {
                    ctx.request_cpu_stop();
                }
            }
            _ => {}
        }
    }
}
