//! ESP32 RF/PHY calibration register stub (`FE`, `FE2`, `BB`, `NRX`, etc.).
//!
//! Provides read/write backing storage with optional preset values so closed-source `libphy`
//! calibration polling loops see ready/done bits immediately. Each distinct unmodeled register
//! offset is logged once via `tracing::debug!`.

use std::collections::{HashMap, HashSet};

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};
use tracing::debug;

use crate::{extract_read, merge_write};

/// Generic RW register stub for ESP32 analog/RF/PHY peripheral blocks.
pub struct Esp32PhyStub {
    name: String,
    presets: HashMap<u64, u32>,
    regs: HashMap<u64, u32>,
    seen_reads: HashSet<u64>,
    seen_writes: HashSet<u64>,
}

impl Esp32PhyStub {
    /// Creates a new PHY stub with all registers initialized to zero.
    pub fn new(name: impl Into<String>) -> Self {
        Self::with_presets(name, HashMap::new())
    }

    /// Creates a new PHY stub seeded with `presets` (restored on `reset()`).
    pub fn with_presets(name: impl Into<String>, presets: HashMap<u64, u32>) -> Self {
        let aligned: HashMap<u64, u32> = presets.into_iter().map(|(k, v)| (k & !3, v)).collect();
        let regs = aligned.clone();
        Self {
            name: name.into(),
            presets: aligned,
            regs,
            seen_reads: HashSet::new(),
            seen_writes: HashSet::new(),
        }
    }
}

impl MmioPeripheral for Esp32PhyStub {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = self.regs.get(&reg).copied().unwrap_or(0);
        if self.seen_reads.insert(reg) {
            debug!(
                periph = %self.name,
                offset = format_args!("{reg:#06x}"),
                value = format_args!("{word:#010x}"),
                "PHY stub first read"
            );
        }
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let cur = self.regs.get(&reg).copied().unwrap_or(0);
        let next = merge_write(cur, offset, width, value);
        self.regs.insert(reg, next);
        if self.seen_writes.insert(reg) {
            debug!(
                periph = %self.name,
                offset = format_args!("{reg:#06x}"),
                value = format_args!("{next:#010x}"),
                "PHY stub first write"
            );
        }
    }

    fn reset(&mut self) {
        self.regs = self.presets.clone();
        self.seen_reads.clear();
        self.seen_writes.clear();
    }
}
