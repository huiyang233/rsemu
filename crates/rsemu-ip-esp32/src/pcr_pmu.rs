//! Next-generation ESP32 (C5/C6/C61/H2/P4) Power, Clock, Watchdog, and LP Timer blocks.
//!
//! References:
//! - ESP32-C6 TRM Chapters 7 (Reset and Clock), 12 (LP Timer), 13 (Watchdog), PMU
//! - `esp32c6-0.24.0` & `esp32h2-0.20.0` PACs (`pcr.rs`, `pmu.rs`, `lp_wdt.rs`, `lp_timer.rs`)

use std::collections::HashMap;

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext, ps_to_cycles};

use crate::{extract_read, merge_write};

const WDT_WKEY: u32 = 0x50D8_3AA1;

/// Power, Clock & Reset (`PCR`) peripheral for C5/C6/C61/H2/P4.
pub struct Esp32Pcr {
    name: String,
    sysclk_offset: u64,
    xtal_mhz: u32,
    regs: HashMap<u64, u32>,
}

impl Esp32Pcr {
    /// Creates a new `PCR` block with `sysclk_offset` (e.g., `0x110` on C6, `0x10C` on H2).
    pub fn new(name: impl Into<String>, sysclk_offset: u64, xtal_mhz: u32) -> Self {
        let mut pcr = Self {
            name: name.into(),
            sysclk_offset,
            xtal_mhz,
            regs: HashMap::new(),
        };
        pcr.reset();
        pcr
    }

    fn update_clocks(&self, word: u32, ctx: &mut SimContext<'_>) {
        let sel = (word >> 16) & 0x3;
        let xtal_hz = u64::from(self.xtal_mhz.max(1)) * 1_000_000;
        let cpu_hz = match sel {
            0 => xtal_hz,        // XTAL
            1 => 160_000_000u64, // SPLL default
            2 => 17_500_000u64,  // FOSC
            _ => xtal_hz,
        };
        let ls_div = u64::from(word & 0xFF).saturating_add(1);
        let eff_cpu = if sel == 0 { cpu_hz / ls_div } else { cpu_hz };
        ctx.set_clock_hz("cpu", eff_cpu.max(1));
        ctx.set_clock_hz("xtal", xtal_hz);
    }
}

impl MmioPeripheral for Esp32Pcr {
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
        if reg == self.sysclk_offset {
            self.update_clocks(next, ctx);
        }
    }

    fn reset(&mut self) {
        self.regs.clear();
        // Bits 24:30 store XTAL frequency in MHz.
        self.regs
            .insert(self.sysclk_offset, (self.xtal_mhz & 0x7F) << 24);
    }
}

/// Power Management Unit (`PMU`) register store with ready/state defaults.
pub struct Esp32Pmu {
    name: String,
    regs: HashMap<u64, u32>,
}

impl Esp32Pmu {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            regs: HashMap::new(),
        }
    }
}

impl MmioPeripheral for Esp32Pmu {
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
        self.regs
            .insert(reg, merge_write(cur, offset, width, value));
    }

    fn reset(&mut self) {
        self.regs.clear();
    }
}

/// Low-Power Watchdog Timer (`LP_WDT`) with write-protect key gating.
pub struct Esp32LpWdt {
    name: String,
    wdt_config: [u32; 5],
    wdt_wprotect: u32,
    swd_conf: u32,
    swd_wprotect: u32,
    int_ena: u32,
    int_raw: u32,
}

impl Esp32LpWdt {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            wdt_config: [0; 5],
            wdt_wprotect: 0,
            swd_conf: 0,
            swd_wprotect: 0,
            int_ena: 0,
            int_raw: 0,
        }
    }
}

impl MmioPeripheral for Esp32LpWdt {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00..=0x10 => self.wdt_config[(reg / 4) as usize],
            0x18 => self.wdt_wprotect,
            0x1C => self.swd_conf,
            0x20 => self.swd_wprotect,
            0x24 => self.int_raw,
            0x28 => self.int_raw & self.int_ena,
            0x2C => self.int_ena,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let w = merge_write(0, offset, width, value);
        match reg {
            0x00..=0x10 if self.wdt_wprotect == WDT_WKEY => {
                let idx = (reg / 4) as usize;
                self.wdt_config[idx] = merge_write(self.wdt_config[idx], offset, width, value);
            }
            0x18 => self.wdt_wprotect = w,
            0x1C if self.swd_wprotect == 0x8F1D_312A || self.swd_wprotect == WDT_WKEY => {
                self.swd_conf = merge_write(self.swd_conf, offset, width, value);
            }
            0x20 => self.swd_wprotect = w,
            0x2C => self.int_ena = merge_write(self.int_ena, offset, width, value),
            0x30 => self.int_raw &= !w,
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.wdt_config = [0; 5];
        self.wdt_wprotect = 0;
        self.swd_conf = 0;
        self.swd_wprotect = 0;
        self.int_ena = 0;
        self.int_raw = 0;
    }
}

/// Low-Power Timer (`LP_TIMER`) returning virtual-time counter latches.
pub struct Esp32LpTimer {
    name: String,
    freq_hz: u64,
    tar_low: [u32; 2],
    tar_high: [u32; 2],
    latched: u64,
    int_ena: u32,
    int_raw: u32,
}

impl Esp32LpTimer {
    pub fn new(name: impl Into<String>, freq_hz: u64) -> Self {
        Self {
            name: name.into(),
            freq_hz: freq_hz.max(1),
            tar_low: [0; 2],
            tar_high: [0; 2],
            latched: 0,
            int_ena: 0,
            int_raw: 0,
        }
    }
}

impl MmioPeripheral for Esp32LpTimer {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.tar_low[0],
            0x04 => self.tar_high[0],
            0x08 => self.tar_low[1],
            0x0C => self.tar_high[1],
            0x14 | 0x1C => self.latched as u32,
            0x18 | 0x20 => ((self.latched >> 32) & 0xFFFF) as u32,
            0x28 | 0x38 => self.int_raw,
            0x2C | 0x3C => self.int_raw & self.int_ena,
            0x30 | 0x40 => self.int_ena,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let w = merge_write(0, offset, width, value);
        match reg {
            0x00 => self.tar_low[0] = w,
            0x04 => self.tar_high[0] = w,
            0x08 => self.tar_low[1] = w,
            0x0C => self.tar_high[1] = w,
            0x10 => {
                // UPDATE bit latches current LP counter derived from virtual time.
                self.latched = ps_to_cycles(ctx.now_ps(), self.freq_hz);
            }
            0x30 | 0x40 => self.int_ena = w,
            0x34 | 0x44 => self.int_raw &= !w,
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.tar_low = [0; 2];
        self.tar_high = [0; 2];
        self.latched = 0;
        self.int_ena = 0;
        self.int_raw = 0;
    }
}

/// Analog I2C Master (`I2C_ANA_MST`) stub for C5/C6/C61/H2/P4 BBPLL calibration.
///
/// Mirrors `ANA_CONF0.CAL_DONE` (`0x18` bit 24) asserted and `I2C_CTRL.BUSY` (`0x00`/`0x04` bit 25) clear.
pub struct Esp32I2cAnaMst {
    name: String,
    regs: HashMap<u64, u32>,
}

impl Esp32I2cAnaMst {
    pub fn new(name: impl Into<String>) -> Self {
        let mut s = Self {
            name: name.into(),
            regs: HashMap::new(),
        };
        s.reset();
        s
    }
}

impl MmioPeripheral for Esp32I2cAnaMst {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let mut word = self.regs.get(&reg).copied().unwrap_or(0);
        match reg {
            0x00 | 0x04 => word &= !(1 << 25), // BUSY = 0
            0x18 => word |= 1 << 24,           // ANA_CONF0.CAL_DONE = 1
            _ => {}
        }
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let cur = self.regs.get(&reg).copied().unwrap_or(0);
        let mut next = merge_write(cur, offset, width, value);
        if reg == 0x00 || reg == 0x04 {
            next &= !(1 << 25); // complete analog I2C register write immediately
        }
        self.regs.insert(reg, next);
    }

    fn reset(&mut self) {
        self.regs.clear();
        self.regs.insert(0x18, 1 << 24);
    }
}
