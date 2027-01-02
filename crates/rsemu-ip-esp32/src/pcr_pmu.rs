//! Next-generation ESP32 (C5/C6/C61/H2/P4) Power, Clock, Watchdog, and LP Timer blocks.
//!
//! References:
//! - ESP32-C6 TRM Chapters 7 (Reset and Clock), 12 (LP Timer), 13 (Watchdog), PMU
//! - `esp32c6-0.24.0` & `esp32h2-0.20.0` PACs (`pcr.rs`, `pmu.rs`, `lp_wdt.rs`, `lp_timer.rs`)

use std::collections::HashMap;

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext, ps_to_cycles};

use crate::{extract_read, merge_write};

const WDT_WKEY: u32 = 0x50D8_3AA1;

/// `PCR.SYSCLK_CONF.SOC_CLK_SEL` encoding variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Esp32PcrLayout {
    /// ESP32-C6 / ESP32-H2: `0=XTAL`, `1=SPLL`, `2=FOSC`.
    #[default]
    V1,
    /// ESP32-C5 / ESP32-C61: `0=XTAL`, `1=RC_FAST`, `2=PLL_F160M`, `3=PLL_F240M`.
    V2,
}

/// Power, Clock & Reset (`PCR`) peripheral for C5/C6/C61/H2/P4.
pub struct Esp32Pcr {
    name: String,
    sysclk_offset: u64,
    cpu_freq_offset: Option<u64>,
    bus_clk_update_offset: u64,
    layout: Esp32PcrLayout,
    xtal_mhz: u32,
    spll_mhz: u32,
    presets: Vec<(u64, u32)>,
    regs: HashMap<u64, u32>,
}

impl Esp32Pcr {
    /// Creates a new `PCR` block with `sysclk_offset` (e.g., `0x110` on C5/C6, `0xE8` on C61, `0x10C` on H2).
    pub fn new(name: impl Into<String>, sysclk_offset: u64, xtal_mhz: u32) -> Self {
        let spll_mhz = if xtal_mhz == 32 { 96 } else { 160 };
        let mut pcr = Self {
            name: name.into(),
            sysclk_offset,
            cpu_freq_offset: None,
            bus_clk_update_offset: 0x148,
            layout: Esp32PcrLayout::V1,
            xtal_mhz,
            spll_mhz,
            presets: Vec::new(),
            regs: HashMap::new(),
        };
        pcr.reset();
        pcr
    }

    /// Overrides the SPLL frequency in MHz (e.g., `96` on ESP32-H2, `160` on ESP32-C6).
    pub fn with_spll_mhz(mut self, spll_mhz: u32) -> Self {
        self.spll_mhz = spll_mhz;
        self
    }

    /// Selects the `SYSCLK_CONF.SOC_CLK_SEL` encoding (`V1` for C6/H2, `V2` for C5/C61).
    pub fn with_layout(mut self, layout: Esp32PcrLayout) -> Self {
        self.layout = layout;
        self
    }

    /// Configures the `CPU_FREQ_CONF` register offset carrying `CPU_DIV_NUM` (bits 7:0).
    pub fn with_cpu_freq_offset(mut self, offset: u64) -> Self {
        self.cpu_freq_offset = Some(offset & !3);
        self
    }

    /// Configures the `BUS_CLK_UPDATE` register offset (WTC bit 0).
    pub fn with_bus_clk_update_offset(mut self, offset: u64) -> Self {
        self.bus_clk_update_offset = offset & !3;
        self
    }

    /// Adds a reset-default register word preset (`offset -> value`).
    pub fn with_preset(mut self, offset: u64, value: u32) -> Self {
        let reg = offset & !3;
        self.presets.push((reg, value));
        self.regs.insert(reg, value);
        self
    }

    fn update_clocks(&self, ctx: &mut SimContext<'_>) {
        let sysclk = self.regs.get(&self.sysclk_offset).copied().unwrap_or(0);
        let sel = (sysclk >> 16) & 0x3;
        let xtal_hz = u64::from(self.xtal_mhz.max(1)) * 1_000_000;
        let (root_hz, is_low_speed) = match self.layout {
            Esp32PcrLayout::V1 => match sel {
                0 => (xtal_hz, true),                                      // XTAL
                1 => (u64::from(self.spll_mhz.max(1)) * 1_000_000, false), // SPLL
                2 => (17_500_000u64, true),                                // FOSC
                _ => (xtal_hz, true),
            },
            Esp32PcrLayout::V2 => match sel {
                0 => (xtal_hz, true),         // XTAL
                1 => (17_500_000u64, true),   // RC_FAST
                2 => (160_000_000u64, false), // PLL_F160M
                _ => (240_000_000u64, false), // PLL_F240M
            },
        };
        let eff_cpu = if is_low_speed {
            let ls_div = u64::from(sysclk & 0xFF).saturating_add(1);
            root_hz / ls_div
        } else {
            let cpu_div = self
                .cpu_freq_offset
                .and_then(|off| self.regs.get(&off).copied())
                .map(|r| u64::from(r & 0xFF).saturating_add(1))
                .unwrap_or(1);
            root_hz / cpu_div
        };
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
        let mut next = merge_write(cur, offset, width, value);
        if reg == self.bus_clk_update_offset {
            // PCR_BUS_CLK_UPDATE_REG bit 0 is WTC (auto-clears immediately).
            next &= !1;
        }
        self.regs.insert(reg, next);
        if reg == self.sysclk_offset
            || reg == self.bus_clk_update_offset
            || self.cpu_freq_offset == Some(reg)
        {
            self.update_clocks(ctx);
        }
    }

    fn reset(&mut self) {
        self.regs.clear();
        // Bits 24:30 store XTAL frequency in MHz.
        self.regs
            .insert(self.sysclk_offset, (self.xtal_mhz & 0x7F) << 24);
        for &(reg, val) in &self.presets {
            self.regs.insert(reg, val);
        }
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

/// Analog I2C Master (`I2C_ANA_MST`) stub for ESP32-S3/C5/C6/C61/H2/P4 BBPLL calibration.
///
/// Mirrors `ANA_CONF0.CAL_DONE` (bit 24 at `cal_done_offset`, default `0x18` on C6/H2 or `0x00`
/// relative to `0x6000_E040` on S3) asserted and `I2C_CTRL.BUSY` (`0x00`/`0x04` bit 25) clear.
pub struct Esp32I2cAnaMst {
    name: String,
    cal_done_offset: u64,
    regs: HashMap<u64, u32>,
}

impl Esp32I2cAnaMst {
    pub fn new(name: impl Into<String>) -> Self {
        let mut s = Self {
            name: name.into(),
            cal_done_offset: 0x18,
            regs: HashMap::new(),
        };
        s.reset();
        s
    }

    /// Configures the register offset carrying `ANA_CONF0.CAL_DONE` (bit 24).
    pub fn with_cal_done_offset(mut self, offset: u64) -> Self {
        self.cal_done_offset = offset & !3;
        self.reset();
        self
    }
}

impl MmioPeripheral for Esp32I2cAnaMst {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let mut word = self.regs.get(&reg).copied().unwrap_or(0);
        if (reg == 0x00 || reg == 0x04) && reg != self.cal_done_offset {
            word &= !(1 << 25); // BUSY = 0
        }
        if reg == self.cal_done_offset {
            word |= 1 << 24; // ANA_CONF0.CAL_DONE = 1
        }
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let cur = self.regs.get(&reg).copied().unwrap_or(0);
        let mut next = merge_write(cur, offset, width, value);
        if (reg == 0x00 || reg == 0x04) && reg != self.cal_done_offset {
            next &= !(1 << 25); // complete analog I2C register write immediately
        }
        self.regs.insert(reg, next);
    }

    fn reset(&mut self) {
        self.regs.clear();
        self.regs.insert(self.cal_done_offset, 1 << 24);
    }
}

/// ESP32-P4 `HP_SYS_CLKRST` clock/PLL calibration and divider controller (`0x500E_6000`).
///
/// References:
/// - `esp32p4-0.3.0/src/hp_sys_clkrst.rs` & `esp-hal-1.2.3/src/soc/esp32p4/clocks.rs`
/// - `0x004` (`ROOT_CLK_CTRL0`): bit 4 `SOC_CLK_DIV_UPDATE` auto-clears on write (WTC).
/// - `0x0BC` (`ANA_PLL_CTRL0`): read-only `*_CAL_END` bits (`0x155`: PLLA/CPLL/SDIO/SPLL/MPLL)
///   read as `1` so PLL calibration wait loops complete immediately.
pub struct Esp32P4HpSysClkrst {
    name: String,
    regs: HashMap<u64, u32>,
}

impl Esp32P4HpSysClkrst {
    const ROOT_CLK_CTRL0: u64 = 0x004;
    const SOC_CLK_DIV_UPDATE: u32 = 1 << 4;
    const ANA_PLL_CTRL0: u64 = 0x0BC;
    /// `PLLA_CAL_END`(0) | `CPU_PLL_CAL_END`(2) | `SDIO_PLL_CAL_END`(4) | `SYS_PLL_CAL_END`(6) | `MSPI_CAL_END`(8).
    const ANA_PLL_CAL_END_MASK: u32 = 0x155;

    pub fn new(name: impl Into<String>) -> Self {
        let mut s = Self {
            name: name.into(),
            regs: HashMap::new(),
        };
        s.reset();
        s
    }
}

impl MmioPeripheral for Esp32P4HpSysClkrst {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let mut word = self.regs.get(&reg).copied().unwrap_or(0);
        if reg == Self::ANA_PLL_CTRL0 {
            word |= Self::ANA_PLL_CAL_END_MASK;
        }
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let cur = self.regs.get(&reg).copied().unwrap_or(0);
        let mut next = merge_write(cur, offset, width, value);
        if reg == Self::ROOT_CLK_CTRL0 {
            next &= !Self::SOC_CLK_DIV_UPDATE;
        }
        self.regs.insert(reg, next);
    }

    fn reset(&mut self) {
        self.regs.clear();
        self.regs
            .insert(Self::ANA_PLL_CTRL0, Self::ANA_PLL_CAL_END_MASK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{ClockTree, EventScheduler, NullInterruptController, PeriphId};

    #[test]
    fn pcr_bus_clk_update_auto_clears() {
        let mut pcr = Esp32Pcr::new("PCR", 0x10C, 32);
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

        pcr.write(0x148, AccessWidth::Word, 0x3, &mut ctx);
        assert_eq!(pcr.read(0x148, AccessWidth::Word, &mut ctx), 0x2);
    }

    #[test]
    fn pcr_spll_clock_h2_vs_c6() {
        let mut pcr_h2 = Esp32Pcr::new("PCR", 0x10C, 32);
        let mut pcr_c6 = Esp32Pcr::new("PCR", 0x110, 40);
        let mut pcr_custom = Esp32Pcr::new("PCR", 0x110, 40).with_spll_mhz(240);

        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        {
            let mut ctx = SimContext::new(
                0,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            );
            pcr_h2.write(0x10C, AccessWidth::Word, 1 << 16, &mut ctx);
            assert_eq!(ctx.clock_hz("cpu"), 96_000_000);
            assert_eq!(ctx.clock_hz("xtal"), 32_000_000);

            pcr_c6.write(0x110, AccessWidth::Word, 1 << 16, &mut ctx);
            assert_eq!(ctx.clock_hz("cpu"), 160_000_000);
            assert_eq!(ctx.clock_hz("xtal"), 40_000_000);

            pcr_custom.write(0x110, AccessWidth::Word, 1 << 16, &mut ctx);
            assert_eq!(ctx.clock_hz("cpu"), 240_000_000);
        }
    }

    #[test]
    fn pcr_v2_soc_clk_sel_and_cpu_divider() {
        let mut pcr_c5 = Esp32Pcr::new("PCR", 0x110, 40)
            .with_layout(Esp32PcrLayout::V2)
            .with_cpu_freq_offset(0x118)
            .with_bus_clk_update_offset(0x144);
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

        // sel=1 -> RC_FAST (17.5 MHz)
        pcr_c5.write(0x110, AccessWidth::Word, 1 << 16, &mut ctx);
        assert_eq!(ctx.clock_hz("cpu"), 17_500_000);
        // sel=2 -> PLL_F160M, cpu_div_num=1 -> 80 MHz
        pcr_c5.write(0x110, AccessWidth::Word, 2 << 16, &mut ctx);
        pcr_c5.write(0x118, AccessWidth::Word, 1, &mut ctx);
        pcr_c5.write(0x144, AccessWidth::Word, 1, &mut ctx);
        assert_eq!(pcr_c5.read(0x144, AccessWidth::Word, &mut ctx), 0);
        assert_eq!(ctx.clock_hz("cpu"), 80_000_000);
        // sel=3 -> PLL_F240M, cpu_div_num=0 -> 240 MHz
        pcr_c5.write(0x118, AccessWidth::Word, 0, &mut ctx);
        pcr_c5.write(0x110, AccessWidth::Word, 3 << 16, &mut ctx);
        assert_eq!(ctx.clock_hz("cpu"), 240_000_000);
    }

    #[test]
    fn pcr_preset_survives_reset() {
        let mut pcr = Esp32Pcr::new("PCR", 0x110, 40).with_preset(0x01C, 0x0000_0500);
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

        assert_eq!(pcr.read(0x01C, AccessWidth::Word, &mut ctx), 0x0000_0500);
        pcr.write(0x01C, AccessWidth::Word, 0x1234, &mut ctx);
        assert_eq!(pcr.read(0x01C, AccessWidth::Word, &mut ctx), 0x1234);
        pcr.reset();
        assert_eq!(pcr.read(0x01C, AccessWidth::Word, &mut ctx), 0x0000_0500);
    }

    #[test]
    fn p4_hp_sys_clkrst_pll_cal_end_and_div_update() {
        let mut clkrst = Esp32P4HpSysClkrst::new("HP_SYS_CLKRST");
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

        // ANA_PLL_CTRL0 (0x0BC) always reports *_CAL_END bits (0x155) ready.
        assert_eq!(
            clkrst.read(0x0BC, AccessWidth::Word, &mut ctx) & 0x155,
            0x155
        );
        // ROOT_CLK_CTRL0 (0x004) bit 4 (SOC_CLK_DIV_UPDATE) auto-clears.
        clkrst.write(0x004, AccessWidth::Word, 0x1F, &mut ctx);
        assert_eq!(clkrst.read(0x004, AccessWidth::Word, &mut ctx), 0x0F);
    }
}
