//! ESP32-S3 `SENS` / SAR ADC control peripheral (`0x6000_8800`, size `0x400`).
//!
//! Reference: ESP32-S3 TRM Chapter 39 (On-Chip Sensor and Analog Signal Processing).
//!
//! Key registers:
//! - `0x00C` `SENS_SAR_MEAS1_CTRL2_REG`: bit 17 `MEAS1_START_SAR`, bit 16 `MEAS1_DONE_SAR`,
//!   bits `[15:0]` `MEAS1_DATA_SAR`.
//! - `0x030` `SENS_SAR_MEAS2_CTRL2_REG`: bit 17 `MEAS2_START_SAR`, bit 16 `MEAS2_DONE_SAR`,
//!   bits `[15:0]` `MEAS2_DATA_SAR`.

use std::collections::HashMap;

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

const REG_MEAS1_CTRL2: u64 = 0x00C;
const REG_MEAS2_CTRL2: u64 = 0x030;
const MEAS_DONE_SAR: u32 = 1 << 16;
const MEAS_START_SAR: u32 = 1 << 17;

/// Lightweight ESP32-S3 `SENS` / SAR ADC controller completing SAR conversions immediately.
#[derive(Debug)]
pub struct Esp32Sens {
    name: String,
    regs: HashMap<u64, u32>,
}

impl Esp32Sens {
    /// Creates a new ESP32-S3 `SENS` peripheral.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            regs: HashMap::new(),
        }
    }
}

impl MmioPeripheral for Esp32Sens {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = self.regs.get(&reg).copied().unwrap_or(0);
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let cur = self.regs.get(&reg).copied().unwrap_or(0);
        let mut next = merge_write(cur, offset, width, value);
        if (reg == REG_MEAS1_CTRL2 || reg == REG_MEAS2_CTRL2) && (next & MEAS_START_SAR) != 0 {
            // Complete conversion immediately: assert DONE_SAR (bit 16) with a deterministic sample.
            next = (next & !0xFFFF) | MEAS_DONE_SAR | 0x0800;
        }
        self.regs.insert(reg, next);
    }

    fn reset(&mut self) {
        self.regs.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{ClockTree, EventScheduler, NullInterruptController, PeriphId};

    #[test]
    fn sens_start_sar_sets_done_sar() {
        let mut sens = Esp32Sens::new("SENS");
        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );

        sens.write(REG_MEAS2_CTRL2, AccessWidth::Word, MEAS_START_SAR, &mut ctx);
        let v = sens.read(REG_MEAS2_CTRL2, AccessWidth::Word, &mut ctx);
        assert_ne!(v & MEAS_DONE_SAR, 0);
        assert_eq!(v & 0xFFFF, 0x0800);
    }
}
