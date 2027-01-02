//! ESP32 / ESP32-S3 dual-core Xtensa Interrupt Matrix (`0x600C_2000` on ESP32-S3).
//!
//! Maps up to 100 peripheral interrupt sources (`0x000..=0x18C`, low 5 bits = CPU line `0..=31`)
//! independently for Core 0 (PRO_CPU) and Core 1 (APP_CPU) onto fixed Xtensa LX6/LX7 CPU
//! interrupt lines and their hardware-wired levels (1..=5, 7=NMI).
//!
//! Priority polarity matches `InterpXtensa` / `rsemu-core`:
//! `PendingException.priority = 15u8.saturating_sub(level)` (lower numeric value = higher urgency).
//!
//! Register map (per-core view):
//! - `0x000..=0x18C`: `*_INT_MAP_REG` for sources `0..100` (reset value `0x10`, internal line 16)
//! - `0x190`: `INTR_STATUS_0` (sources `0..31`, shared, read-only)
//! - `0x194`: `INTR_STATUS_1` (sources `32..63`, shared, read-only)
//! - `0x198`: `INTR_STATUS_2` (sources `64..95`, shared, read-only)
//! - `0x19C`: `INTR_STATUS_3` (sources `96..99`, shared, read-only)
//! - `0x1A0`: `CPU_INT_ENABLE` (optional mask helper, defaults to `0xFFFF_FFFF`)
//! - `0x1A4`: `CPU_INT_TYPE` (optional edge-trigger mask helper, defaults to `0` = level)
//! - `0x1A8`: `CPU_INT_CLEAR` (W1C pending clear helper)
//! - `0x1AC`: `CPU_INT_EIP_STATUS` (`pending & enable`, read-only)

use std::sync::{Arc, Mutex};

use rsemu_core::{AccessWidth, InterruptController, MmioPeripheral, PendingException, SimContext};

use crate::{extract_read, merge_write};

/// Number of Xtensa cores supported by the ESP32 / ESP32-S3 interrupt matrix.
pub const NUM_XTENSA_CORES: usize = 2;
/// Maximum number of peripheral interrupt sources routed by the matrix.
pub const NUM_XTENSA_SOURCES: usize = 100;
/// Number of Xtensa CPU interrupt lines (`0..=31`).
pub const NUM_XTENSA_CPU_INTS: usize = 32;
/// Hardware reset value for unmapped `*_INT_MAP_REG` entries on ESP32/ESP32-S3 (line 16).
pub const UNMAPPED_CPU_LINE: u8 = 16;

/// Fixed ESP32 / ESP32-S3 CPU interrupt line -> hardware level table (Level 1..=5, 7 = NMI).
///
/// Internal-only lines:
/// - `6`:  Timer0 (`CCOMPARE0`, L1)
/// - `7`:  Software0 (L1)
/// - `11`: Profiling (L3)
/// - `15`: Timer1 (`CCOMPARE1`, L3)
/// - `16`: Timer2 (`CCOMPARE2`, L5)
/// - `29`: Software1 (L3)
pub const XTENSA_CPU_INT_LEVELS: [u8; NUM_XTENSA_CPU_INTS] = [
    1, 1, 1, 1, 1, 1, // 0..=5   external L1
    1, //                6       internal timer0 L1
    1, //                7       internal sw0 L1
    1, 1, 1, //          8..=10  external L1
    3, //                11      internal profiling L3
    1, 1, //             12..=13 external L1
    7, //                14      NMI (L7)
    3, //                15      internal timer1 L3
    5, //                16      internal timer2 L5
    1, 1, //             17..=18 external L1
    2, 2, 2, //          19..=21 external L2
    3, 3, //             22..=23 external L3
    4, 4, //             24..=25 external L4
    5, //                26      external L5
    3, //                27      external L3
    4, //                28      external L4
    3, //                29      internal sw1 L3
    4, //                30      external L4
    5, //                31      external L5
];

/// Bitmask of Xtensa internal-only lines (not driven by external peripheral matrix inputs).
const INTERNAL_CPU_LINES: u32 = (1 << 6) | (1 << 7) | (1 << 11) | (1 << 15) | (1 << 16) | (1 << 29);

/// Returns the fixed ESP32/ESP32-S3 hardware interrupt level (`1..=5` or `7`) for `cpu_line`.
#[inline]
pub fn xtensa_cpu_int_level(cpu_line: u32) -> u8 {
    XTENSA_CPU_INT_LEVELS
        .get(cpu_line as usize)
        .copied()
        .unwrap_or(1)
}

#[inline]
fn clamp_core(core_id: usize) -> usize {
    core_id.min(NUM_XTENSA_CORES - 1)
}

/// Shared inner state backing both per-core `Esp32XtensaIntController` and `Esp32XtensaIntMatrixMmio`.
#[derive(Debug)]
pub struct Esp32XtensaIntMatrixState {
    source_map: [[u8; NUM_XTENSA_SOURCES]; NUM_XTENSA_CORES],
    source_status: [u64; 2],
    cpu_int_enable: [u32; NUM_XTENSA_CORES],
    cpu_int_type: [u32; NUM_XTENSA_CORES],
    cpu_int_pending: [u32; NUM_XTENSA_CORES],
    cpu_int_active: [u32; NUM_XTENSA_CORES],
}

impl Default for Esp32XtensaIntMatrixState {
    fn default() -> Self {
        Self::new()
    }
}

impl Esp32XtensaIntMatrixState {
    /// Creates a reset dual-core Xtensa interrupt matrix state.
    pub fn new() -> Self {
        Self {
            source_map: [[UNMAPPED_CPU_LINE; NUM_XTENSA_SOURCES]; NUM_XTENSA_CORES],
            source_status: [0; 2],
            cpu_int_enable: [0xFFFF_FFFF; NUM_XTENSA_CORES],
            cpu_int_type: [0; NUM_XTENSA_CORES],
            cpu_int_pending: [0; NUM_XTENSA_CORES],
            cpu_int_active: [0; NUM_XTENSA_CORES],
        }
    }

    /// Wraps a new state in `Arc<Mutex<_>>` for sharing between INTC and MMIO views.
    pub fn shared() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self::new()))
    }

    /// Maps peripheral interrupt `source` (`0..100`) to `cpu_line` (`0..32`) on core 0.
    pub fn map_source(&mut self, source: u32, cpu_line: u8) {
        self.map_source_for_core(0, source, cpu_line);
    }

    /// Maps peripheral interrupt `source` (`0..100`) to `cpu_line` (`0..32`) on `core_id`.
    pub fn map_source_for_core(&mut self, core_id: usize, source: u32, cpu_line: u8) {
        let c = clamp_core(core_id);
        if let Some(slot) = self.source_map[c].get_mut(source as usize) {
            let old_line = u32::from(*slot & 0x1F);
            let new_line = cpu_line & 0x1F;
            *slot = new_line;
            self.recompute_pending_for_line(c, old_line);
            self.recompute_pending_for_line(c, u32::from(new_line));
        }
    }

    /// Sets the optional matrix-level CPU interrupt enable mask for core 0.
    pub fn set_enable_mask(&mut self, mask: u32) {
        self.cpu_int_enable[0] = mask;
    }

    /// Sets the optional matrix-level CPU interrupt enable mask for `core_id`.
    pub fn set_enable_mask_for_core(&mut self, core_id: usize, mask: u32) {
        self.cpu_int_enable[clamp_core(core_id)] = mask;
    }

    /// Sets the optional matrix-level edge-trigger type mask (`1` = edge, `0` = level) for core 0.
    pub fn set_edge_type_mask(&mut self, mask: u32) {
        self.cpu_int_type[0] = mask;
    }

    /// Sets the optional matrix-level edge-trigger type mask (`1` = edge, `0` = level) for `core_id`.
    pub fn set_edge_type_mask_for_core(&mut self, core_id: usize, mask: u32) {
        self.cpu_int_type[clamp_core(core_id)] = mask;
    }

    #[inline]
    fn source_asserted(&self, idx: usize) -> bool {
        let word = idx / 64;
        let bit = 1u64 << (idx % 64);
        word < self.source_status.len() && (self.source_status[word] & bit) != 0
    }

    #[inline]
    fn set_source_asserted(&mut self, idx: usize, asserted: bool) {
        let word = idx / 64;
        let bit = 1u64 << (idx % 64);
        if let Some(slot) = self.source_status.get_mut(word) {
            if asserted {
                *slot |= bit;
            } else {
                *slot &= !bit;
            }
        }
    }

    fn recompute_pending_for_line(&mut self, core: usize, line: u32) {
        let c = clamp_core(core);
        if line >= NUM_XTENSA_CPU_INTS as u32 || (INTERNAL_CPU_LINES & (1u32 << line)) != 0 {
            return;
        }
        let asserted = self.source_map[c]
            .iter()
            .enumerate()
            .any(|(i, &m)| u32::from(m & 0x1F) == line && self.source_asserted(i));
        if asserted {
            self.cpu_int_pending[c] |= 1u32 << line;
        } else if (self.cpu_int_type[c] & (1u32 << line)) == 0 {
            self.cpu_int_pending[c] &= !(1u32 << line);
        }
    }

    fn reset_core(&mut self, core: usize) {
        let c = clamp_core(core);
        self.source_map[c] = [UNMAPPED_CPU_LINE; NUM_XTENSA_SOURCES];
        self.cpu_int_enable[c] = 0xFFFF_FFFF;
        self.cpu_int_type[c] = 0;
        self.cpu_int_pending[c] = 0;
        self.cpu_int_active[c] = 0;
        if c == 0 {
            self.source_status = [0; 2];
        }
    }
}

/// Per-core `InterruptController` implementation over `Esp32XtensaIntMatrixState`.
#[derive(Debug, Clone)]
pub struct Esp32XtensaIntController {
    state: Arc<Mutex<Esp32XtensaIntMatrixState>>,
    core_id: usize,
}

impl Esp32XtensaIntController {
    /// Creates a core-0 controller backed by `state`.
    pub fn new(state: Arc<Mutex<Esp32XtensaIntMatrixState>>) -> Self {
        Self::for_core(state, 0)
    }

    /// Creates a controller for `core_id` (`0..2`) backed by `state`.
    pub fn for_core(state: Arc<Mutex<Esp32XtensaIntMatrixState>>, core_id: usize) -> Self {
        Self {
            state,
            core_id: clamp_core(core_id),
        }
    }
}

impl InterruptController for Esp32XtensaIntController {
    fn raise_irq(&mut self, source: u32) {
        let idx = source as usize;
        if idx >= NUM_XTENSA_SOURCES {
            return;
        }
        if let Ok(mut s) = self.state.lock() {
            s.set_source_asserted(idx, true);
            for core in 0..NUM_XTENSA_CORES {
                let cpu_line = u32::from(s.source_map[core][idx] & 0x1F);
                if cpu_line < NUM_XTENSA_CPU_INTS as u32
                    && (INTERNAL_CPU_LINES & (1u32 << cpu_line)) == 0
                {
                    s.cpu_int_pending[core] |= 1u32 << cpu_line;
                }
            }
        }
    }

    fn lower_irq(&mut self, source: u32) {
        let idx = source as usize;
        if idx >= NUM_XTENSA_SOURCES {
            return;
        }
        if let Ok(mut s) = self.state.lock() {
            s.set_source_asserted(idx, false);
            for core in 0..NUM_XTENSA_CORES {
                let cpu_line = u32::from(s.source_map[core][idx] & 0x1F);
                s.recompute_pending_for_line(core, cpu_line);
            }
        }
    }

    fn next_pending(&self) -> Option<PendingException> {
        let s = self.state.lock().ok()?;
        let c = self.core_id;
        let mut ready = s.cpu_int_enable[c] & s.cpu_int_pending[c] & !s.cpu_int_active[c];
        let mut best: Option<(u32, u8)> = None;
        while ready != 0 {
            let line = ready.trailing_zeros();
            ready &= ready - 1;
            if line as usize >= NUM_XTENSA_CPU_INTS {
                continue;
            }
            let level = xtensa_cpu_int_level(line);
            if best.is_none_or(|(bl, blvl)| level > blvl || (level == blvl && line < bl)) {
                best = Some((line, level));
            }
        }
        // Lower PendingException.priority means higher urgency (matches InterpXtensa).
        best.map(|(line, level)| PendingException {
            number: line,
            priority: 15u8.saturating_sub(level),
        })
    }

    fn acknowledge(&mut self, exc_num: u32) {
        if (exc_num as usize) < NUM_XTENSA_CPU_INTS
            && let Ok(mut s) = self.state.lock()
        {
            let c = self.core_id;
            s.cpu_int_active[c] |= 1u32 << exc_num;
            if (s.cpu_int_type[c] & (1u32 << exc_num)) != 0 {
                s.cpu_int_pending[c] &= !(1u32 << exc_num);
            }
        }
    }

    fn complete(&mut self, exc_num: u32) {
        if (exc_num as usize) < NUM_XTENSA_CPU_INTS
            && let Ok(mut s) = self.state.lock()
        {
            s.cpu_int_active[self.core_id] &= !(1u32 << exc_num);
        }
    }

    fn has_wake_event(&self) -> bool {
        self.next_pending().is_some()
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.reset_core(self.core_id);
        }
    }
}

/// Per-core MMIO view of the ESP32 / ESP32-S3 Xtensa Interrupt Matrix.
pub struct Esp32XtensaIntMatrixMmio {
    name: String,
    state: Arc<Mutex<Esp32XtensaIntMatrixState>>,
    core_id: usize,
    status_base: u64,
}

impl Esp32XtensaIntMatrixMmio {
    /// Creates a core-0 MMIO view backed by `state`.
    pub fn new(name: impl Into<String>, state: Arc<Mutex<Esp32XtensaIntMatrixState>>) -> Self {
        Self::for_core(name, state, 0)
    }

    /// Creates an MMIO view for `core_id` (`0..2`) backed by `state`.
    pub fn for_core(
        name: impl Into<String>,
        state: Arc<Mutex<Esp32XtensaIntMatrixState>>,
        core_id: usize,
    ) -> Self {
        Self {
            name: name.into(),
            state,
            core_id: clamp_core(core_id),
            status_base: 0x190,
        }
    }

    /// Overrides the `INTR_STATUS_0..3` base offset (e.g., `0x18C` on ESP32-S3 with 99 map entries).
    pub fn with_status_base(mut self, status_base: u64) -> Self {
        self.status_base = status_base & !3;
        self
    }
}

impl MmioPeripheral for Esp32XtensaIntMatrixMmio {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let Ok(s) = self.state.lock() else {
            return 0;
        };
        let c = self.core_id;
        let reg = offset & !3;
        let word = if reg >= self.status_base && reg < self.status_base + 16 {
            match (reg - self.status_base) / 4 {
                0 => s.source_status[0] as u32,
                1 => (s.source_status[0] >> 32) as u32,
                2 => s.source_status[1] as u32,
                3 => (s.source_status[1] >> 32) as u32,
                _ => 0,
            }
        } else {
            match reg {
                0x000..=0x18C => {
                    let idx = (reg / 4) as usize;
                    s.source_map[c]
                        .get(idx)
                        .copied()
                        .map(u32::from)
                        .unwrap_or(0)
                }
                0x1A0 => s.cpu_int_enable[c],
                0x1A4 => s.cpu_int_type[c],
                0x1AC => s.cpu_int_pending[c] & s.cpu_int_enable[c],
                _ => 0,
            }
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let mut wake = false;
        if let Ok(mut s) = self.state.lock() {
            let c = self.core_id;
            let reg = offset & !3;
            let w = merge_write(0, offset, width, value);
            match reg {
                0x000..=0x18C => {
                    let idx = (reg / 4) as usize;
                    if idx < NUM_XTENSA_SOURCES {
                        let old_line = u32::from(s.source_map[c][idx] & 0x1F);
                        let new_line = w & 0x1F;
                        s.source_map[c][idx] = new_line as u8;
                        s.recompute_pending_for_line(c, old_line);
                        s.recompute_pending_for_line(c, new_line);
                        wake = (s.cpu_int_enable[c] & s.cpu_int_pending[c] & !s.cpu_int_active[c])
                            != 0;
                    }
                }
                0x1A0 => {
                    s.cpu_int_enable[c] = w;
                    wake = (s.cpu_int_enable[c] & s.cpu_int_pending[c] & !s.cpu_int_active[c]) != 0;
                }
                0x1A4 => s.cpu_int_type[c] = w,
                0x1A8 => s.cpu_int_pending[c] &= !w,
                _ => {}
            }
        }
        if wake {
            ctx.request_cpu_stop();
        }
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.reset_core(self.core_id);
        }
    }
}
