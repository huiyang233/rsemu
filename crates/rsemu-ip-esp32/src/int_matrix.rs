//! ESP32-C3 Interrupt Matrix (`0x600C_2000`, size `0x1000`).
//!
//! Reference: ESP32-C3 TRM Chapter 8 (Interrupt Matrix).
//! Maps 62 peripheral interrupt sources (`0x000..0x0F4`) to CPU interrupt lines `1..=31`.
//! Registers:
//! - `0x000..0x0F4` `*_INTR_MAP_REG` (low 5 bits select CPU interrupt number)
//! - `0x0F8` `INTR_STATUS_REG_0` (sources 0..31)
//! - `0x0FC` `INTR_STATUS_REG_1` (sources 32..61)
//! - `0x104` `CPU_INT_ENABLE_REG`
//! - `0x108` `CPU_INT_TYPE_REG`
//! - `0x10C` `CPU_INT_CLEAR_REG` (W1C)
//! - `0x110` `CPU_INT_EIP_STATUS_REG`
//! - `0x118..0x190` `CPU_INT_PRI_1..31_REG`
//! - `0x194` `CPU_INT_THRESH_REG`

use std::sync::{Arc, Mutex};

use rsemu_core::{AccessWidth, InterruptController, MmioPeripheral, PendingException, SimContext};

use crate::{extract_read, merge_write};

const NUM_SOURCES: usize = 62;
const NUM_CPU_INTS: usize = 32;

/// Shared inner state backing both `InterruptController` and `MmioPeripheral` views.
#[derive(Debug)]
pub struct Esp32C3IntMatrixState {
    source_map: [u8; NUM_SOURCES],
    source_status: u64,
    cpu_int_enable: u32,
    cpu_int_type: u32,
    cpu_int_pending: u32,
    cpu_int_active: u32,
    cpu_int_pri: [u8; NUM_CPU_INTS],
    cpu_int_thresh: u8,
}

impl Default for Esp32C3IntMatrixState {
    fn default() -> Self {
        Self::new()
    }
}

impl Esp32C3IntMatrixState {
    /// Creates a reset interrupt matrix state.
    pub fn new() -> Self {
        Self {
            source_map: [0; NUM_SOURCES],
            source_status: 0,
            cpu_int_enable: 0,
            cpu_int_type: 0,
            cpu_int_pending: 0,
            cpu_int_active: 0,
            cpu_int_pri: [1; NUM_CPU_INTS],
            cpu_int_thresh: 1,
        }
    }

    /// Wraps a new state in `Arc<Mutex<_>>` for sharing between INTC and MMIO views.
    pub fn shared() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self::new()))
    }

    fn reset(&mut self) {
        *self = Self::new();
    }
}

/// `InterruptController` implementation over `Esp32C3IntMatrixState`.
#[derive(Debug, Clone)]
pub struct Esp32C3IntController {
    state: Arc<Mutex<Esp32C3IntMatrixState>>,
}

impl Esp32C3IntController {
    /// Creates a controller backed by `state`.
    pub fn new(state: Arc<Mutex<Esp32C3IntMatrixState>>) -> Self {
        Self { state }
    }
}

impl InterruptController for Esp32C3IntController {
    fn raise_irq(&mut self, source: u32) {
        let idx = source as usize;
        if idx >= NUM_SOURCES {
            return;
        }
        if let Ok(mut s) = self.state.lock() {
            s.source_status |= 1u64 << idx;
            let cpu_line = s.source_map[idx] & 0x1F;
            if cpu_line >= 1 {
                s.cpu_int_pending |= 1u32 << cpu_line;
            }
        }
    }

    fn lower_irq(&mut self, source: u32) {
        let idx = source as usize;
        if idx >= NUM_SOURCES {
            return;
        }
        if let Ok(mut s) = self.state.lock() {
            s.source_status &= !(1u64 << idx);
            let cpu_line = s.source_map[idx] & 0x1F;
            if cpu_line >= 1 {
                let still_asserted =
                    s.source_map.iter().enumerate().any(|(i, &m)| {
                        (m & 0x1F) == cpu_line && (s.source_status & (1u64 << i)) != 0
                    });
                if !still_asserted {
                    s.cpu_int_pending &= !(1u32 << cpu_line);
                }
            }
        }
    }

    fn next_pending(&self) -> Option<PendingException> {
        let s = self.state.lock().ok()?;
        let mut ready = s.cpu_int_enable & s.cpu_int_pending & !s.cpu_int_active;
        let mut best: Option<(u32, u8)> = None;
        while ready != 0 {
            let line = ready.trailing_zeros();
            ready &= ready - 1;
            if line == 0 || line as usize >= NUM_CPU_INTS {
                continue;
            }
            let pri = s.cpu_int_pri[line as usize];
            if pri < s.cpu_int_thresh {
                continue;
            }
            // On ESP32-C3 higher numeric priority is more urgent; invert when populating PendingException.
            if best.is_none_or(|(bl, bp)| pri > bp || (pri == bp && line < bl)) {
                best = Some((line, pri));
            }
        }
        best.map(|(line, pri)| PendingException {
            number: line,
            priority: 15u8.saturating_sub(pri.min(15)),
        })
    }

    fn acknowledge(&mut self, exc_num: u32) {
        if exc_num >= 1
            && (exc_num as usize) < NUM_CPU_INTS
            && let Ok(mut s) = self.state.lock()
        {
            s.cpu_int_active |= 1u32 << exc_num;
            if (s.cpu_int_type & (1u32 << exc_num)) != 0 {
                // Edge-triggered line auto-clears pending bit on accept.
                s.cpu_int_pending &= !(1u32 << exc_num);
            }
        }
    }

    fn complete(&mut self, exc_num: u32) {
        if exc_num >= 1
            && (exc_num as usize) < NUM_CPU_INTS
            && let Ok(mut s) = self.state.lock()
        {
            s.cpu_int_active &= !(1u32 << exc_num);
        }
    }

    fn has_wake_event(&self) -> bool {
        self.next_pending().is_some()
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.reset();
        }
    }
}

/// Register offset layout for ESP32-C2 / ESP32-C3 Interrupt Matrix (`INTERRUPT_CORE0`).
///
/// Reference:
/// - `C3`: ESP32-C3 TRM Chapter 8 (`62` sources, `INTR_STATUS_0` @ `0x0F8`, `CPU_INT_ENABLE` @ `0x104`).
/// - `C2`: `esp32c2-0.30.0/src/interrupt_core0.rs` (`42` sources, `INTR_STATUS_0` @ `0x0AC`,
///   `CPU_INT_ENABLE` @ `0x0B8`, `CPU_INT_PRI[0..31]` @ `0x0C8..0x148`, `CPU_INT_THRESH` @ `0x148`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Esp32C3IntMatrixLayout {
    #[default]
    C3,
    C2,
}

#[derive(Debug, Clone, Copy)]
struct IntMatrixOffsets {
    map_end: u64,
    status0: u64,
    status1: u64,
    enable: u64,
    int_type: u64,
    clear: u64,
    eip_status: u64,
    pri_base: u64,
    pri_end: u64,
    pri_first_idx: usize,
    thresh: u64,
}

impl Esp32C3IntMatrixLayout {
    const fn offsets(self) -> IntMatrixOffsets {
        match self {
            Self::C3 => IntMatrixOffsets {
                map_end: 0x0F4,
                status0: 0x0F8,
                status1: 0x0FC,
                enable: 0x104,
                int_type: 0x108,
                clear: 0x10C,
                eip_status: 0x110,
                pri_base: 0x118,
                pri_end: 0x190,
                pri_first_idx: 1,
                thresh: 0x194,
            },
            Self::C2 => IntMatrixOffsets {
                map_end: 0x0A4,
                status0: 0x0AC,
                status1: 0x0B0,
                enable: 0x0B8,
                int_type: 0x0BC,
                clear: 0x0C0,
                eip_status: 0x0C4,
                pri_base: 0x0C8,
                pri_end: 0x144,
                pri_first_idx: 0,
                thresh: 0x148,
            },
        }
    }
}

/// MMIO view of the ESP32-C2/C3 Interrupt Matrix.
pub struct Esp32C3IntMatrixMmio {
    name: String,
    state: Arc<Mutex<Esp32C3IntMatrixState>>,
    layout: Esp32C3IntMatrixLayout,
}

impl Esp32C3IntMatrixMmio {
    /// Creates an MMIO view backed by `state` using the default ESP32-C3 layout.
    pub fn new(name: impl Into<String>, state: Arc<Mutex<Esp32C3IntMatrixState>>) -> Self {
        Self {
            name: name.into(),
            state,
            layout: Esp32C3IntMatrixLayout::C3,
        }
    }

    /// Selects the register offset layout (`C3` or `C2`).
    pub fn with_layout(mut self, layout: Esp32C3IntMatrixLayout) -> Self {
        self.layout = layout;
        self
    }
}

impl MmioPeripheral for Esp32C3IntMatrixMmio {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let Ok(s) = self.state.lock() else {
            return 0;
        };
        let off = self.layout.offsets();
        let reg = offset & !3;
        let word = match reg {
            r if r <= off.map_end => {
                let idx = (r / 4) as usize;
                s.source_map.get(idx).copied().map(u32::from).unwrap_or(0)
            }
            r if r == off.status0 => s.source_status as u32,
            r if r == off.status1 => (s.source_status >> 32) as u32,
            r if r == off.enable => s.cpu_int_enable,
            r if r == off.int_type => s.cpu_int_type,
            r if r == off.eip_status => s.cpu_int_pending & s.cpu_int_enable,
            r if (off.pri_base..=off.pri_end).contains(&r) => {
                let idx = ((r - off.pri_base) / 4) as usize + off.pri_first_idx;
                s.cpu_int_pri.get(idx).copied().map(u32::from).unwrap_or(0)
            }
            r if r == off.thresh => u32::from(s.cpu_int_thresh),
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let mut wake = false;
        let off = self.layout.offsets();
        if let Ok(mut s) = self.state.lock() {
            let reg = offset & !3;
            let w = merge_write(0, offset, width, value);
            match reg {
                r if r <= off.map_end => {
                    let idx = (r / 4) as usize;
                    if let Some(slot) = s.source_map.get_mut(idx) {
                        let line = (w & 0x1F) as u8;
                        *slot = line;
                        if line >= 1 && (s.source_status & (1u64 << idx)) != 0 {
                            s.cpu_int_pending |= 1u32 << line;
                            wake = (s.cpu_int_enable & (1u32 << line)) != 0;
                        }
                    }
                }
                r if r == off.enable => {
                    s.cpu_int_enable = w;
                    wake = (s.cpu_int_enable & s.cpu_int_pending) != 0;
                }
                r if r == off.int_type => s.cpu_int_type = w,
                r if r == off.clear => s.cpu_int_pending &= !w,
                r if (off.pri_base..=off.pri_end).contains(&r) => {
                    let idx = ((r - off.pri_base) / 4) as usize + off.pri_first_idx;
                    if let Some(slot) = s.cpu_int_pri.get_mut(idx) {
                        *slot = (w & 0xF) as u8;
                    }
                    wake = (s.cpu_int_enable & s.cpu_int_pending) != 0;
                }
                r if r == off.thresh => {
                    s.cpu_int_thresh = (w & 0xF) as u8;
                    wake = (s.cpu_int_enable & s.cpu_int_pending) != 0;
                }
                _ => {}
            }
        }
        if wake {
            ctx.request_cpu_stop();
        }
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.reset();
        }
    }
}
