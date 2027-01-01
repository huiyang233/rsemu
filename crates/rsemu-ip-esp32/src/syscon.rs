//! ESP32-C3 System Control (`0x600C_0000`) and RTC_CNTL / Watchdog (`0x6000_8000`).
//!
//! Reference: ESP32-C3 TRM Chapter 6 (Reset and Clock) and Chapter 12 (Watchdog Timers).

use std::collections::HashMap;

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

const WDT_WKEY: u32 = 0x50D8_3AA1;

/// ESP32-C3 SYSTEM peripheral controlling CPU/PLL clock selection, peripheral clock/reset gating,
/// and software-triggered interrupts (`CPU_INTR_FROM_CPU_0..3` at `0x0028..=0x0034`).
pub struct Esp32C3System {
    name: String,
    regs: HashMap<u64, u32>,
    sw_irqs: [Option<u32>; 4],
}

impl Esp32C3System {
    /// Creates a new ESP32-C3 SYSTEM peripheral instance with no software IRQ wiring.
    pub fn new(name: impl Into<String>) -> Self {
        Self::with_sw_irqs(name, [None; 4])
    }

    /// Creates a new ESP32-C3 SYSTEM peripheral wired to `CPU_INTR_FROM_CPU_0..3` IRQ sources.
    pub fn with_sw_irqs(name: impl Into<String>, sw_irqs: [Option<u32>; 4]) -> Self {
        let mut s = Self {
            name: name.into(),
            regs: HashMap::new(),
            sw_irqs,
        };
        s.reset();
        s
    }

    fn update_clocks(&self, ctx: &mut SimContext<'_>) {
        let sysclk_conf = self.regs.get(&0x0058).copied().unwrap_or(0);
        let cpu_per_conf = self.regs.get(&0x0008).copied().unwrap_or(0);
        let soc_clk_sel = (sysclk_conf >> 10) & 0x3;
        let cpu_hz = match soc_clk_sel {
            1 => {
                // PLL clock: cpuperiod_sel=0 -> 80MHz, 1 -> 160MHz
                if (cpu_per_conf & 0x3) == 1 {
                    160_000_000
                } else {
                    80_000_000
                }
            }
            2 => 17_500_000, // RC_FAST_CLK
            _ => {
                let pre_div = u64::from((sysclk_conf & 0x3FF) + 1);
                (40_000_000 / pre_div).max(1)
            }
        };
        ctx.set_clock_hz("cpu", cpu_hz);
        ctx.set_clock_hz("apb", if soc_clk_sel == 1 { 80_000_000 } else { cpu_hz });
    }
}

impl MmioPeripheral for Esp32C3System {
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
        let next = merge_write(cur, offset, width, value);
        self.regs.insert(reg, next);
        if reg == 0x0008 || reg == 0x0058 {
            self.update_clocks(ctx);
        } else if (0x0028..=0x0034).contains(&reg) {
            let idx = ((reg - 0x0028) / 4) as usize;
            if let Some(irq) = self.sw_irqs[idx] {
                if (next & 1) != 0 {
                    ctx.raise_irq(irq);
                } else {
                    ctx.lower_irq(irq);
                }
            }
        }
    }

    fn reset(&mut self) {
        self.regs.clear();
        self.regs.insert(0x0058, 0); // XTAL 40MHz default
        self.regs.insert(0x0010, 0xFFFF_FFFF); // peripheral clocks enabled stub
    }
}

/// ESP32-C3 RTC_CNTL block (RTC WDT write-protect `0x50D8_3AA1`, reset cause, clock regs).
pub struct Esp32C3RtcCntl {
    name: String,
    regs: HashMap<u64, u32>,
    wdt_wprotect: u32,
}

impl Esp32C3RtcCntl {
    /// Creates a new ESP32-C3 RTC_CNTL peripheral instance.
    pub fn new(name: impl Into<String>) -> Self {
        let mut r = Self {
            name: name.into(),
            regs: HashMap::new(),
            wdt_wprotect: 0,
        };
        r.reset();
        r
    }
}

impl MmioPeripheral for Esp32C3RtcCntl {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00A8 => self.wdt_wprotect,
            _ => self.regs.get(&reg).copied().unwrap_or(0),
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x00A8 => self.wdt_wprotect = merge_write(self.wdt_wprotect, offset, width, value),
            0x0090..=0x00A4 => {
                // RTC WDT config/feed protected by WDTWPROTECT key.
                if self.wdt_wprotect == WDT_WKEY {
                    let cur = self.regs.get(&reg).copied().unwrap_or(0);
                    self.regs
                        .insert(reg, merge_write(cur, offset, width, value));
                }
            }
            _ => {
                let cur = self.regs.get(&reg).copied().unwrap_or(0);
                self.regs
                    .insert(reg, merge_write(cur, offset, width, value));
            }
        }
    }

    fn reset(&mut self) {
        self.regs.clear();
        self.wdt_wprotect = 0;
        // Report power-on reset cause (1) on RESET_STATE0.
        self.regs.insert(0x0034, 1);
    }
}
