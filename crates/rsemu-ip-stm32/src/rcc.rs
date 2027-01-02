//! STM32 Reset and Clock Control (RCC) IP block.
//!
//! References:
//! - STM32F10x RM0008 Section 7.3 (variant `F1`)
//! - STM32F4xx RM0090 Section 6.3 (variant `F4`)
//! - STM32G4xx RM0440 Section 7.4 (variant `G4`)
//!
//! Mirrors oscillator ready flags accurately and recomputes `cpu`, `hclk`, `pclk1`,
//! and `pclk2` domains in `ClockTree` whenever PLL or prescaler registers change.

use std::collections::HashMap;

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

/// RCC register map variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RccVariant {
    F1,
    F4,
    G4,
}

/// STM32 RCC peripheral updating `ClockTree` dynamically.
#[derive(Debug)]
pub struct Stm32Rcc {
    name: String,
    variant: RccVariant,
    hsi_hz: u64,
    hse_hz: u64,
    regs: HashMap<u64, u32>,
}

impl Stm32Rcc {
    /// Creates a new STM32 RCC instance with default reset values.
    pub fn new(name: impl Into<String>, variant: RccVariant, hsi_hz: u64, hse_hz: u64) -> Self {
        let mut rcc = Self {
            name: name.into(),
            variant,
            hsi_hz: hsi_hz.max(1),
            hse_hz: hse_hz.max(1),
            regs: HashMap::new(),
        };
        rcc.reset();
        rcc
    }

    fn cr_offset(&self) -> u64 {
        0x00
    }

    fn pllcfgr_offset(&self) -> Option<u64> {
        match self.variant {
            RccVariant::F1 => None,
            RccVariant::F4 => Some(0x04),
            RccVariant::G4 => Some(0x0C),
        }
    }

    fn cfgr_offset(&self) -> u64 {
        match self.variant {
            RccVariant::F1 => 0x04,
            RccVariant::F4 | RccVariant::G4 => 0x08,
        }
    }

    fn bdcr_offset(&self) -> u64 {
        match self.variant {
            RccVariant::F1 => 0x20,
            RccVariant::F4 => 0x70,
            RccVariant::G4 => 0x90,
        }
    }

    fn csr_offset(&self) -> u64 {
        match self.variant {
            RccVariant::F1 => 0x24,
            RccVariant::F4 => 0x74,
            RccVariant::G4 => 0x94,
        }
    }

    fn mirror_ready_bits(&self, reg: u64, value: u32) -> u32 {
        let mut out = value;
        if reg == self.cr_offset() {
            match self.variant {
                RccVariant::F1 | RccVariant::F4 => {
                    set_bit_if(&mut out, 1, (value & (1 << 0)) != 0); // HSIRDY
                    set_bit_if(&mut out, 17, (value & (1 << 16)) != 0); // HSERDY
                    set_bit_if(&mut out, 25, (value & (1 << 24)) != 0); // PLLRDY
                    if self.variant == RccVariant::F4 {
                        set_bit_if(&mut out, 27, (value & (1 << 26)) != 0); // PLLI2SRDY
                        set_bit_if(&mut out, 29, (value & (1 << 28)) != 0); // PLLSAIRDY
                    }
                }
                RccVariant::G4 => {
                    set_bit_if(&mut out, 10, (value & (1 << 8)) != 0); // HSIRDY
                    set_bit_if(&mut out, 17, (value & (1 << 16)) != 0); // HSERDY
                    set_bit_if(&mut out, 25, (value & (1 << 24)) != 0); // PLLRDY
                }
            }
        } else if reg == self.cfgr_offset() {
            let sw = value & 0x3;
            out = (out & !(0x3 << 2)) | (sw << 2);
        } else if reg == self.bdcr_offset() {
            set_bit_if(&mut out, 1, (value & (1 << 0)) != 0); // LSERDY
        } else if reg == self.csr_offset() {
            set_bit_if(&mut out, 1, (value & (1 << 0)) != 0); // LSIRDY
        }
        out
    }

    fn recompute_clocks(&self, ctx: &mut SimContext<'_>) {
        let cr = self.regs.get(&self.cr_offset()).copied().unwrap_or(0);
        let cfgr = self.regs.get(&self.cfgr_offset()).copied().unwrap_or(0);
        let clocks = match self.variant {
            RccVariant::F1 => self.compute_f1_clocks(cr, cfgr),
            RccVariant::F4 => {
                let pllcfgr = self.regs.get(&0x04).copied().unwrap_or(0x2400_3010);
                self.compute_f4_clocks(cr, cfgr, pllcfgr)
            }
            RccVariant::G4 => {
                let pllcfgr = self.regs.get(&0x0C).copied().unwrap_or(0x0000_1000);
                self.compute_g4_clocks(cr, cfgr, pllcfgr)
            }
        };
        let pclk1_tim = apb_tim_clk(clocks.pclk1, clocks.apb1_div);
        let pclk2_tim = apb_tim_clk(clocks.pclk2, clocks.apb2_div);
        ctx.set_clock_hz("sysclk", clocks.sysclk.max(1));
        ctx.set_clock_hz("cpu", clocks.hclk.max(1));
        ctx.set_clock_hz("hclk", clocks.hclk.max(1));
        ctx.set_clock_hz("pclk1", clocks.pclk1.max(1));
        ctx.set_clock_hz("pclk2", clocks.pclk2.max(1));
        ctx.set_clock_hz("pclk1_tim", pclk1_tim.max(1));
        ctx.set_clock_hz("pclk2_tim", pclk2_tim.max(1));
    }

    fn compute_f1_clocks(&self, cr: u32, cfgr: u32) -> ComputedClocks {
        let sysclk = match cfgr & 0x3 {
            0b00 => self.hsi_hz,
            0b01 => {
                if (cr & (1 << 17)) != 0 {
                    self.hse_hz
                } else {
                    self.hsi_hz
                }
            }
            0b10 => {
                let src = if (cfgr & (1 << 16)) == 0 {
                    self.hsi_hz / 2
                } else if (cfgr & (1 << 17)) == 0 {
                    self.hse_hz
                } else {
                    self.hse_hz / 2
                };
                let mul = ((cfgr >> 18) & 0xF).min(14) as u64 + 2;
                src.saturating_mul(mul)
            }
            _ => self.hsi_hz,
        };
        let hclk = sysclk / ahb_div((cfgr >> 4) & 0xF);
        let apb1_div = apb_div((cfgr >> 8) & 0x7);
        let apb2_div = apb_div((cfgr >> 11) & 0x7);
        let pclk1 = hclk / apb1_div;
        let pclk2 = hclk / apb2_div;
        ComputedClocks {
            sysclk,
            hclk,
            pclk1,
            pclk2,
            apb1_div,
            apb2_div,
        }
    }

    fn compute_f4_clocks(&self, cr: u32, cfgr: u32, pllcfgr: u32) -> ComputedClocks {
        let sysclk = match cfgr & 0x3 {
            0b00 => self.hsi_hz,
            0b01 => {
                if (cr & (1 << 17)) != 0 {
                    self.hse_hz
                } else {
                    self.hsi_hz
                }
            }
            0b10 => {
                let src = if (pllcfgr & (1 << 22)) != 0 {
                    self.hse_hz
                } else {
                    self.hsi_hz
                };
                let m = u64::from((pllcfgr & 0x3F).max(1));
                let n = u64::from(((pllcfgr >> 6) & 0x1FF).max(1));
                let p = match (pllcfgr >> 16) & 0x3 {
                    0 => 2u64,
                    1 => 4,
                    2 => 6,
                    _ => 8,
                };
                (src / m).saturating_mul(n) / p
            }
            _ => self.hsi_hz,
        };
        let hclk = sysclk / ahb_div((cfgr >> 4) & 0xF);
        let apb1_div = apb_div((cfgr >> 10) & 0x7);
        let apb2_div = apb_div((cfgr >> 13) & 0x7);
        let pclk1 = hclk / apb1_div;
        let pclk2 = hclk / apb2_div;
        ComputedClocks {
            sysclk,
            hclk,
            pclk1,
            pclk2,
            apb1_div,
            apb2_div,
        }
    }

    fn compute_g4_clocks(&self, cr: u32, cfgr: u32, pllcfgr: u32) -> ComputedClocks {
        let sysclk = match cfgr & 0x3 {
            0b01 => self.hsi_hz,
            0b10 => {
                if (cr & (1 << 17)) != 0 {
                    self.hse_hz
                } else {
                    self.hsi_hz
                }
            }
            0b11 => {
                let src = match pllcfgr & 0x3 {
                    0b10 => self.hsi_hz,
                    0b11 => self.hse_hz,
                    _ => self.hsi_hz,
                };
                let m = u64::from(((pllcfgr >> 4) & 0xF) + 1);
                let n = u64::from(((pllcfgr >> 8) & 0x7F).max(1));
                let r = match (pllcfgr >> 25) & 0x3 {
                    0 => 2u64,
                    1 => 4,
                    2 => 6,
                    _ => 8,
                };
                (src / m).saturating_mul(n) / r
            }
            _ => self.hsi_hz,
        };
        let hclk = sysclk / ahb_div((cfgr >> 4) & 0xF);
        let apb1_div = apb_div((cfgr >> 8) & 0x7);
        let apb2_div = apb_div((cfgr >> 11) & 0x7);
        let pclk1 = hclk / apb1_div;
        let pclk2 = hclk / apb2_div;
        ComputedClocks {
            sysclk,
            hclk,
            pclk1,
            pclk2,
            apb1_div,
            apb2_div,
        }
    }
}

impl MmioPeripheral for Stm32Rcc {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = self.regs.get(&reg).copied().unwrap_or(0);
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let cur = self.regs.get(&reg).copied().unwrap_or(0);
        let merged = merge_write(cur, offset, width, value);
        let updated = self.mirror_ready_bits(reg, merged);
        self.regs.insert(reg, updated);

        if reg == self.cr_offset()
            || reg == self.cfgr_offset()
            || self.pllcfgr_offset() == Some(reg)
        {
            self.recompute_clocks(ctx);
        }
    }

    fn reset(&mut self) {
        self.regs.clear();
        match self.variant {
            RccVariant::F1 => {
                self.regs.insert(0x00, 0x0000_0083); // HSI on + ready
            }
            RccVariant::F4 => {
                self.regs.insert(0x00, 0x0000_0083);
                self.regs.insert(0x04, 0x2400_3010);
            }
            RccVariant::G4 => {
                self.regs.insert(0x00, 0x0000_0500); // HSI16 on + ready
                self.regs.insert(0x08, 0x0000_0005); // SW=HSI16, SWS=HSI16
                self.regs.insert(0x0C, 0x0000_1000);
            }
        }
    }
}

fn set_bit_if(word: &mut u32, bit: u32, cond: bool) {
    if cond {
        *word |= 1u32 << bit;
    } else {
        *word &= !(1u32 << bit);
    }
}

fn ahb_div(bits: u32) -> u64 {
    match bits {
        0..=7 => 1,
        8 => 2,
        9 => 4,
        10 => 8,
        11 => 16,
        12 => 64,
        13 => 128,
        14 => 256,
        _ => 512,
    }
}

struct ComputedClocks {
    sysclk: u64,
    hclk: u64,
    pclk1: u64,
    pclk2: u64,
    apb1_div: u64,
    apb2_div: u64,
}

fn apb_tim_clk(pclk: u64, apb_div: u64) -> u64 {
    if apb_div == 1 {
        pclk
    } else {
        pclk.saturating_mul(2)
    }
}

fn apb_div(bits: u32) -> u64 {
    match bits {
        0..=3 => 1,
        4 => 2,
        5 => 4,
        6 => 8,
        _ => 16,
    }
}

#[cfg(test)]
mod tests {
    use rsemu_core::{ClockTree, EventScheduler, NullInterruptController, PeriphId};

    use super::*;

    #[test]
    fn rcc_f4_publishes_apb_timer_multiplier_clocks() {
        let mut rcc = Stm32Rcc::new("RCC", RccVariant::F4, 16_000_000, 8_000_000);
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

        // HSE=8MHz, PLL M=8, N=200, P=2 -> SYSCLK=HCLK=100MHz.
        rcc.write(0x00, AccessWidth::Word, (1 << 16) | (1 << 24), &mut ctx);
        let pllcfgr = 8 | (200 << 6) | (1 << 22);
        rcc.write(0x04, AccessWidth::Word, pllcfgr, &mut ctx);
        // SW=PLL(2), PPRE1=/2 (4<<10), PPRE2=/1 (0<<13).
        rcc.write(0x08, AccessWidth::Word, 2 | (4 << 10), &mut ctx);

        assert_eq!(clocks.hz("cpu"), 100_000_000);
        assert_eq!(clocks.hz("pclk1"), 50_000_000);
        assert_eq!(clocks.hz("pclk1_tim"), 100_000_000);
        assert_eq!(clocks.hz("pclk2"), 100_000_000);
        assert_eq!(clocks.hz("pclk2_tim"), 100_000_000);
    }
}
