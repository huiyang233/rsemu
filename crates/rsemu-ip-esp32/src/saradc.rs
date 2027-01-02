//! ESP32-C3 `APB_SARADC` peripheral (`0x6004_0000`, size `0x1000`).
//!
//! Reference: ESP32-C3 Technical Reference Manual Chapter 33 (On-Chip Sensor and Analog Signal Processing).
//!
//! Key registers:
//! - `0x020` `APB_SARADC_ONETIME_SAMPLE_REG`:
//!   - bit 31: `APB_SARADC1_ONETIME_SAMPLE`
//!   - bit 30: `APB_SARADC2_ONETIME_SAMPLE`
//!   - bit 29: `APB_SARADC_ONETIME_START`
//!   - bits `[28:25]`: `APB_SARADC_ONETIME_CHANNEL`
//! - `0x02C` `APB_SARADC_1_DATA_STATUS_REG`: 12-bit ADC1 conversion result in bits `[11:0]`
//!   and channel in bits `[16:13]`.
//! - `0x030` `APB_SARADC_2_DATA_STATUS_REG`: 12-bit ADC2 conversion result in bits `[11:0]`
//!   and channel in bits `[16:13]`.
//! - `0x040` `APB_SARADC_INT_ENA_REG`
//! - `0x044` `APB_SARADC_INT_RAW_REG`: bit 31 `ADC1_DONE_INT_RAW`, bit 30 `ADC2_DONE_INT_RAW`.
//! - `0x048` `APB_SARADC_INT_ST_REG`: `INT_RAW & INT_ENA`.
//! - `0x04C` `APB_SARADC_INT_CLR_REG`: write-1-to-clear `INT_RAW`.

use std::collections::HashMap;

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

const REG_ONETIME_SAMPLE: u64 = 0x020;
const REG_1_DATA_STATUS: u64 = 0x02C;
const REG_2_DATA_STATUS: u64 = 0x030;
const REG_INT_ENA: u64 = 0x040;
const REG_INT_RAW: u64 = 0x044;
const REG_INT_ST: u64 = 0x048;
const REG_INT_CLR: u64 = 0x04C;

const ONETIME_ADC1_EN: u32 = 1 << 31;
const ONETIME_ADC2_EN: u32 = 1 << 30;
const ONETIME_START: u32 = 1 << 29;
const INT_ADC1_DONE: u32 = 1 << 31;
const INT_ADC2_DONE: u32 = 1 << 30;

/// Lightweight ESP32-C3 `APB_SARADC` peripheral completing one-time SAR conversions immediately.
#[derive(Debug)]
pub struct Esp32SarAdc {
    name: String,
    irq: Option<u32>,
    regs: HashMap<u64, u32>,
    int_ena: u32,
    int_raw: u32,
    adc1_data: u32,
    adc2_data: u32,
}

impl Esp32SarAdc {
    /// Creates a new ESP32-C3 `APB_SARADC` peripheral.
    pub fn new(name: impl Into<String>, irq: Option<u32>) -> Self {
        Self {
            name: name.into(),
            irq,
            regs: HashMap::new(),
            int_ena: 0,
            int_raw: 0,
            adc1_data: 0x0800,
            adc2_data: 0x0800,
        }
    }

    fn sync_irq(&self, ctx: &mut SimContext<'_>) {
        if let Some(irq) = self.irq {
            if (self.int_raw & self.int_ena) != 0 {
                ctx.raise_irq(irq);
            } else {
                ctx.lower_irq(irq);
            }
        }
    }
}

impl MmioPeripheral for Esp32SarAdc {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            REG_1_DATA_STATUS => self.adc1_data,
            REG_2_DATA_STATUS => self.adc2_data,
            REG_INT_ENA => self.int_ena,
            REG_INT_RAW => self.int_raw,
            REG_INT_ST => self.int_raw & self.int_ena,
            REG_INT_CLR => 0,
            _ => self.regs.get(&reg).copied().unwrap_or(0),
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            REG_INT_ENA => {
                self.int_ena = merge_write(self.int_ena, offset, width, value);
                self.sync_irq(ctx);
            }
            REG_INT_CLR => {
                let clr = merge_write(0, offset, width, value);
                self.int_raw &= !clr;
                self.sync_irq(ctx);
            }
            REG_ONETIME_SAMPLE => {
                let cur = self.regs.get(&reg).copied().unwrap_or(0);
                let next = merge_write(cur, offset, width, value);
                self.regs.insert(reg, next);
                if (next & ONETIME_START) != 0 {
                    let ch = (next >> 25) & 0xF;
                    let sample = (ch << 13) | 0x0800;
                    if (next & ONETIME_ADC2_EN) != 0 && (next & ONETIME_ADC1_EN) == 0 {
                        self.adc2_data = sample;
                        self.int_raw |= INT_ADC2_DONE;
                    } else {
                        self.adc1_data = sample;
                        self.int_raw |= INT_ADC1_DONE;
                        if (next & ONETIME_ADC2_EN) != 0 {
                            self.adc2_data = sample;
                            self.int_raw |= INT_ADC2_DONE;
                        }
                    }
                    self.sync_irq(ctx);
                }
            }
            _ => {
                let cur = self.regs.get(&reg).copied().unwrap_or(0);
                let next = merge_write(cur, offset, width, value);
                self.regs.insert(reg, next);
            }
        }
    }

    fn reset(&mut self) {
        self.regs.clear();
        self.int_ena = 0;
        self.int_raw = 0;
        self.adc1_data = 0x0800;
        self.adc2_data = 0x0800;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{ClockTree, EventScheduler, NullInterruptController, PeriphId};

    #[test]
    fn saradc_onetime_sample_sets_int_raw_and_data() {
        let mut adc = Esp32SarAdc::new("APB_SARADC", None);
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

        // Start ADC1 one-time conversion on channel 2.
        adc.write(
            REG_ONETIME_SAMPLE,
            AccessWidth::Word,
            ONETIME_ADC1_EN | ONETIME_START | (2 << 25),
            &mut ctx,
        );
        let raw = adc.read(REG_INT_RAW, AccessWidth::Word, &mut ctx);
        assert_ne!(raw & INT_ADC1_DONE, 0);
        let data = adc.read(REG_1_DATA_STATUS, AccessWidth::Word, &mut ctx);
        assert_eq!(data & 0x0FFF, 0x0800);
        assert_eq!((data >> 13) & 0xF, 2);

        // Clear interrupt flag.
        adc.write(REG_INT_CLR, AccessWidth::Word, INT_ADC1_DONE, &mut ctx);
        let raw_after = adc.read(REG_INT_RAW, AccessWidth::Word, &mut ctx);
        assert_eq!(raw_after & INT_ADC1_DONE, 0);
    }
}
