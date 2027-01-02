//! STM32 Real-Time Clock (`RTC`) peripheral IP block.
//!
//! Reference:
//! - STM32F4 RM0090 Chapter 26 (`RTC`, base `0x4000_2800`, size `0x400`)
//! - STM32G4 RM0440 Chapter 32 (`RTC`)
//!
//! Implemented registers:
//! - `0x00` `RTC_TR`: time register (BCD)
//! - `0x04` `RTC_DR`: date register (BCD, reset `0x0000_2101`)
//! - `0x08` `RTC_CR`: control register
//! - `0x0C` `RTC_ISR`: initialization/status register (`INIT` -> `INITF`, `RSF` auto-set)
//! - `0x10` `RTC_PRER`: prescaler register (reset `0x007F_00FF`)
//! - `0x24` `RTC_WPR`: write protection register (unlock sequence `0xCA`, `0x53`)
//! - `0x50..=0x9C` `RTC_BKP0R..RTC_BKP19R`: backup data registers

use std::collections::HashMap;

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

const REG_TR: u64 = 0x00;
const REG_DR: u64 = 0x04;
const REG_CR: u64 = 0x08;
const REG_ISR: u64 = 0x0C;
const REG_PRER: u64 = 0x10;
const REG_WPR: u64 = 0x24;

const ISR_RSF: u32 = 1 << 5;
const ISR_INITF: u32 = 1 << 6;
const ISR_INIT: u32 = 1 << 7;

/// STM32 RTC peripheral providing calendar shadow sync (`RSF`), init mode (`INITF`),
/// write-protection key handling (`WPR`), and backup registers (`BKP0R..BKP19R`).
#[derive(Debug)]
pub struct Stm32Rtc {
    name: String,
    regs: HashMap<u64, u32>,
    wpr_stage: u8,
    unlocked: bool,
}

impl Stm32Rtc {
    /// Creates a new STM32 RTC peripheral instance.
    pub fn new(name: impl Into<String>) -> Self {
        let mut rtc = Self {
            name: name.into(),
            regs: HashMap::new(),
            wpr_stage: 0,
            unlocked: false,
        };
        rtc.reset();
        rtc
    }
}

impl MmioPeripheral for Stm32Rtc {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let mut word = self.regs.get(&reg).copied().unwrap_or(0);
        if reg == REG_ISR {
            // RM0090 §26.6.4: RSF re-asserts once calendar shadow registers synchronize.
            word |= ISR_RSF;
            if (word & ISR_INIT) != 0 {
                word |= ISR_INITF;
            }
        }
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let cur = self.regs.get(&reg).copied().unwrap_or(0);
        let next = merge_write(cur, offset, width, value);
        match reg {
            REG_WPR => {
                let key = (next & 0xFF) as u8;
                if key == 0xCA {
                    self.wpr_stage = 1;
                } else if key == 0x53 && self.wpr_stage == 1 {
                    self.unlocked = true;
                    self.wpr_stage = 0;
                } else {
                    self.unlocked = false;
                    self.wpr_stage = 0;
                }
            }
            REG_ISR => {
                // Keep INITF mirroring INIT; allow software to clear RSF (re-asserts on read).
                let mut isr = next;
                if (isr & ISR_INIT) != 0 {
                    isr |= ISR_INITF;
                } else {
                    isr &= !ISR_INITF;
                }
                self.regs.insert(REG_ISR, isr);
            }
            REG_TR | REG_DR | REG_CR | REG_PRER => {
                if self.unlocked || reg == REG_CR {
                    self.regs.insert(reg, next);
                }
            }
            _ => {
                self.regs.insert(reg, next);
            }
        }
    }

    fn reset(&mut self) {
        self.regs.clear();
        self.wpr_stage = 0;
        self.unlocked = false;
        self.regs.insert(REG_DR, 0x0000_2101);
        self.regs.insert(REG_ISR, 0x0000_0007 | ISR_RSF);
        self.regs.insert(REG_PRER, 0x007F_00FF);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{ClockTree, EventScheduler, NullInterruptController, PeriphId};

    #[test]
    fn rtc_rsf_syncs_and_init_mode_sets_initf() {
        let mut rtc = Stm32Rtc::new("RTC");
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

        // Unlock write protection (0xCA, 0x53)
        rtc.write(REG_WPR, AccessWidth::Byte, 0xCA, &mut ctx);
        rtc.write(REG_WPR, AccessWidth::Byte, 0x53, &mut ctx);

        // Clear RSF (bit 5) and verify shadow sync re-asserts RSF on read.
        rtc.write(REG_ISR, AccessWidth::Word, 0x00, &mut ctx);
        let isr = rtc.read(REG_ISR, AccessWidth::Word, &mut ctx);
        assert_ne!(isr & ISR_RSF, 0);

        // Enter INIT mode and confirm INITF rises.
        rtc.write(REG_ISR, AccessWidth::Word, ISR_INIT, &mut ctx);
        assert_ne!(
            rtc.read(REG_ISR, AccessWidth::Word, &mut ctx) & ISR_INITF,
            0
        );
    }
}
