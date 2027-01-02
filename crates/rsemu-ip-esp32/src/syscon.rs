//! ESP32-C3 System Control (`0x600C_0000`) and RTC_CNTL / Watchdog (`0x6000_8000`).
//!
//! Reference: ESP32-C3 TRM Chapter 6 (Reset and Clock) and Chapter 12 (Watchdog Timers).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

const WDT_WKEY: u32 = 0x50D8_3AA1;

/// Shared ESP32-S3 dual-core boot/stall state coordinating `SYSTEM` and `RTC_CNTL`.
#[derive(Debug)]
pub struct Esp32SmpBootState {
    pub boot_addr: u32,
    pub clkgate_en: bool,
    pub reseting: bool,
    pub runstall: bool,
    pub rtc_stall_c0: u8,
    pub rtc_stall_c1: u8,
    pub core1_started: bool,
}

impl Default for Esp32SmpBootState {
    fn default() -> Self {
        Self {
            boot_addr: 0,
            clkgate_en: false,
            reseting: true,
            runstall: false,
            rtc_stall_c0: 0,
            rtc_stall_c1: 0,
            core1_started: false,
        }
    }
}

impl Esp32SmpBootState {
    /// Allocates a new shared SMP boot state handle initialized to power-on reset defaults.
    pub fn shared() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self::default()))
    }

    /// Resets all boot/stall control bits back to power-on defaults.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Evaluates whether Core 1 should run and emits dynamic start/halt requests on transitions.
    ///
    /// On ESP32-S3, `SYSTEM_CORE_1_CONTROL_1_REG` (`boot_addr`) is only sampled when releasing
    /// Core 1 from reset; `esp-hal`'s `start_core1_init` immediately clears it back to `0` while
    /// Core 1 is already running, so clearing `boot_addr` must NOT halt Core 1.
    pub fn evaluate(&mut self, ctx: &mut SimContext<'_>) {
        let rtc_stalled = ((self.rtc_stall_c1 << 2) | (self.rtc_stall_c0 & 0x3)) == 0x86;
        let run_enabled = self.clkgate_en && !self.reseting && !self.runstall && !rtc_stalled;
        if run_enabled && !self.core1_started && self.boot_addr != 0 {
            self.core1_started = true;
            ctx.request_core_start(1, Some(u64::from(self.boot_addr)));
        } else if !run_enabled && self.core1_started {
            self.core1_started = false;
            ctx.request_core_halt(1);
        }
    }
}

/// ESP32-C3 SYSTEM peripheral controlling CPU/PLL clock selection, peripheral clock/reset gating,
/// and software-triggered interrupts (`CPU_INTR_FROM_CPU_0..3` at `0x0028..=0x0034`).
pub struct Esp32C3System {
    name: String,
    regs: HashMap<u64, u32>,
    sw_irqs: [Option<u32>; 4],
    pll_max_hz: u64,
    pll_apb_hz: u64,
    smp_boot: Option<Arc<Mutex<Esp32SmpBootState>>>,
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
            pll_max_hz: 160_000_000,
            pll_apb_hz: 80_000_000,
            smp_boot: None,
        };
        s.reset();
        s
    }

    /// Overrides the PLL-derived maximum CPU clock (`cpuperiod_sel=1`) and APB clock
    /// (e.g., `120_000_000` / `40_000_000` on ESP32-C2; defaults are `160_000_000` / `80_000_000`).
    pub fn with_pll_clocks(mut self, pll_max_hz: u64, pll_apb_hz: u64) -> Self {
        self.pll_max_hz = pll_max_hz.max(1);
        self.pll_apb_hz = pll_apb_hz.max(1);
        self
    }

    /// Wires ESP32-S3 Core 1 boot/reset/stall control state.
    pub fn with_smp_boot(mut self, smp_boot: Arc<Mutex<Esp32SmpBootState>>) -> Self {
        self.smp_boot = Some(smp_boot);
        // On ESP32-S3, CORE_1_CONTROL_0.RESETING (bit 2) defaults to 1 at reset.
        self.regs.insert(0x0000, 1 << 2);
        self
    }

    fn sysclk_conf_offset(&self) -> u64 {
        if self.smp_boot.is_some() {
            0x0060
        } else {
            0x0058
        }
    }

    fn cpu_per_conf_offset(&self) -> u64 {
        if self.smp_boot.is_some() {
            0x0010
        } else {
            0x0008
        }
    }

    fn update_clocks(&self, ctx: &mut SimContext<'_>) {
        let sysclk_conf = self
            .regs
            .get(&self.sysclk_conf_offset())
            .copied()
            .unwrap_or(0);
        let cpu_per_conf = self
            .regs
            .get(&self.cpu_per_conf_offset())
            .copied()
            .unwrap_or(0);
        let soc_clk_sel = (sysclk_conf >> 10) & 0x3;
        let cpu_hz = match soc_clk_sel {
            1 => {
                // PLL clock: cpuperiod_sel=0 -> 80MHz, 1 -> 160MHz (C3/S3) or 120MHz (C2),
                // 2 -> 240MHz on ESP32-S3.
                match cpu_per_conf & 0x3 {
                    2 if self.smp_boot.is_some() => self.pll_max_hz,
                    1 if self.smp_boot.is_some() => 160_000_000,
                    1 => self.pll_max_hz,
                    _ => 80_000_000,
                }
            }
            2 => 17_500_000, // RC_FAST_CLK
            _ => {
                let pre_div = u64::from((sysclk_conf & 0x3FF) + 1);
                (40_000_000 / pre_div).max(1)
            }
        };
        ctx.set_clock_hz("cpu", cpu_hz);
        ctx.set_clock_hz(
            "apb",
            if soc_clk_sel == 1 {
                self.pll_apb_hz
            } else {
                cpu_hz
            },
        );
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
        if (reg == 0x0000 || reg == 0x0004)
            && let Some(smp) = &self.smp_boot
        {
            if let Ok(mut s) = smp.lock() {
                if reg == 0x0000 {
                    s.runstall = (next & (1 << 0)) != 0;
                    s.clkgate_en = (next & (1 << 1)) != 0;
                    s.reseting = (next & (1 << 2)) != 0;
                } else {
                    s.boot_addr = next;
                }
                s.evaluate(ctx);
            }
        } else if reg == self.sysclk_conf_offset() || reg == self.cpu_per_conf_offset() {
            self.update_clocks(ctx);
        } else {
            // ESP32-C3: CPU_INTR_FROM_CPU_0..3 at 0x0028..=0x0034;
            // ESP32-S3 (smp_boot present): CPU_INTR_FROM_CPU_0..3 at 0x0030..=0x003C.
            let sw_base = if self.smp_boot.is_some() {
                0x0030
            } else {
                0x0028
            };
            if reg >= sw_base && reg <= sw_base + 12 {
                let idx = ((reg - sw_base) / 4) as usize;
                if let Some(irq) = self.sw_irqs[idx] {
                    if (next & 1) != 0 {
                        ctx.raise_irq(irq);
                        ctx.request_cpu_stop();
                    } else {
                        ctx.lower_irq(irq);
                    }
                }
            }
        }
    }

    fn reset(&mut self) {
        self.regs.clear();
        self.regs.insert(self.sysclk_conf_offset(), 0); // XTAL 40MHz default
        if let Some(smp) = &self.smp_boot {
            // ESP32-S3: PERIP_CLK_EN0 is at 0x0018; do not clobber CPU_PER_CONF at 0x0010.
            self.regs.insert(0x0018, 0xFFFF_FFFF);
            self.regs.insert(0x0000, 1 << 2); // RESETING=1
            if let Ok(mut s) = smp.lock() {
                s.reset();
            }
        } else {
            self.regs.insert(0x0010, 0xFFFF_FFFF); // peripheral clocks enabled stub
        }
    }
}

/// ESP32-C3 RTC_CNTL block (RTC WDT write-protect `0x50D8_3AA1`, reset cause, clock regs).
pub struct Esp32C3RtcCntl {
    name: String,
    regs: HashMap<u64, u32>,
    wdt_wprotect: u32,
    smp_boot: Option<Arc<Mutex<Esp32SmpBootState>>>,
}

impl Esp32C3RtcCntl {
    /// Creates a new ESP32-C3 RTC_CNTL peripheral instance.
    pub fn new(name: impl Into<String>) -> Self {
        let mut r = Self {
            name: name.into(),
            regs: HashMap::new(),
            wdt_wprotect: 0,
            smp_boot: None,
        };
        r.reset();
        r
    }

    /// Wires ESP32-S3 Core 1 RTC stall bits (`OPTIONS0[1:0]` and `SW_CPU_STALL[25:20]`).
    pub fn with_smp_boot(mut self, smp_boot: Arc<Mutex<Esp32SmpBootState>>) -> Self {
        self.smp_boot = Some(smp_boot);
        self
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

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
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
                let next = merge_write(cur, offset, width, value);
                self.regs.insert(reg, next);
                if (reg == 0x0000 || reg == 0x00BC)
                    && let Some(smp) = &self.smp_boot
                    && let Ok(mut s) = smp.lock()
                {
                    if reg == 0x0000 {
                        s.rtc_stall_c0 = (next & 0x3) as u8;
                    } else {
                        s.rtc_stall_c1 = ((next >> 20) & 0x3F) as u8;
                    }
                    s.evaluate(ctx);
                }
            }
        }
    }

    fn reset(&mut self) {
        self.regs.clear();
        self.wdt_wprotect = 0;
        // Report power-on reset cause (1) on RESET_STATE0.
        self.regs.insert(0x0034, 1);
        if let Some(smp) = &self.smp_boot
            && let Ok(mut s) = smp.lock()
        {
            s.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{ClockTree, CoreControlOp, EventScheduler, NullInterruptController, PeriphId};

    fn with_ctx(
        clocks: &mut ClockTree,
        sched: &mut EventScheduler,
        intc: &mut NullInterruptController,
        stop: &mut bool,
        ops: &mut Vec<CoreControlOp>,
        f: impl FnOnce(&mut SimContext<'_>),
    ) {
        let mut ctx =
            SimContext::new(0, clocks, sched, intc, PeriphId(0), stop, None).with_core_ops(ops);
        f(&mut ctx);
    }

    #[test]
    fn smp_boot_state_starts_and_halts_core1_via_system_and_rtc() {
        let smp = Esp32SmpBootState::shared();
        let mut sys = Esp32C3System::new("SYSTEM").with_smp_boot(smp.clone());
        let mut rtc = Esp32C3RtcCntl::new("RTC_CNTL").with_smp_boot(smp.clone());

        let mut clocks = ClockTree::new();
        clocks.set_hz("cpu", 40_000_000);
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        let mut ops = Vec::new();

        // S3 reset default: RESETING (bit 2) = 1.
        with_ctx(
            &mut clocks,
            &mut sched,
            &mut intc,
            &mut stop,
            &mut ops,
            |ctx| {
                assert_eq!(sys.read(0x0000, AccessWidth::Word, ctx), 1 << 2);
                // Writing 0x0008 on S3 must NOT call C3's update_clocks.
                sys.write(0x0008, AccessWidth::Word, 0x1, ctx);
            },
        );
        assert_eq!(clocks.hz("cpu"), 40_000_000);
        assert!(ops.is_empty());

        // Set boot address, enable clock gate, still in reset -> no start yet.
        with_ctx(
            &mut clocks,
            &mut sched,
            &mut intc,
            &mut stop,
            &mut ops,
            |ctx| {
                sys.write(0x0004, AccessWidth::Word, 0x4200_8000, ctx);
                sys.write(0x0000, AccessWidth::Word, (1 << 2) | (1 << 1), ctx);
            },
        );
        assert!(ops.is_empty());

        // Release reset -> emits Start { core: 1, entry_addr: Some(0x4200_8000) }.
        with_ctx(
            &mut clocks,
            &mut sched,
            &mut intc,
            &mut stop,
            &mut ops,
            |ctx| {
                sys.write(0x0000, AccessWidth::Word, 1 << 1, ctx);
            },
        );
        assert_eq!(
            ops,
            vec![CoreControlOp::Start {
                core: 1,
                entry_addr: Some(0x4200_8000)
            }]
        );
        ops.clear();

        // RTC stall magic 0x86 => c1=0x21 (bits 25:20), c0=0x2 (bits 1:0) -> halts core 1.
        with_ctx(
            &mut clocks,
            &mut sched,
            &mut intc,
            &mut stop,
            &mut ops,
            |ctx| {
                rtc.write(0x0000, AccessWidth::Word, 0x2, ctx);
                rtc.write(0x00BC, AccessWidth::Word, 0x21 << 20, ctx);
            },
        );
        assert_eq!(ops, vec![CoreControlOp::Halt { core: 1 }]);
        ops.clear();

        // Clearing RTC stall restarts core 1.
        with_ctx(
            &mut clocks,
            &mut sched,
            &mut intc,
            &mut stop,
            &mut ops,
            |ctx| {
                rtc.write(0x00BC, AccessWidth::Word, 0, ctx);
            },
        );
        assert_eq!(
            ops,
            vec![CoreControlOp::Start {
                core: 1,
                entry_addr: Some(0x4200_8000)
            }]
        );
        ops.clear();

        // Setting RUNSTALL (bit 0) halts core 1.
        with_ctx(
            &mut clocks,
            &mut sched,
            &mut intc,
            &mut stop,
            &mut ops,
            |ctx| {
                sys.write(0x0000, AccessWidth::Word, (1 << 1) | (1 << 0), ctx);
            },
        );
        assert_eq!(ops, vec![CoreControlOp::Halt { core: 1 }]);
        ops.clear();

        // Reset clears shared SMP boot state.
        sys.reset();
        assert!(!smp.lock().unwrap().core1_started);
        assert!(smp.lock().unwrap().reseting);
        assert_eq!(smp.lock().unwrap().boot_addr, 0);
    }

    #[test]
    fn c2_pll_clock_override() {
        let mut sys = Esp32C3System::new("SYSTEM").with_pll_clocks(120_000_000, 40_000_000);
        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        let mut ops = Vec::new();
        with_ctx(
            &mut clocks,
            &mut sched,
            &mut intc,
            &mut stop,
            &mut ops,
            |ctx| {
                sys.write(0x0008, AccessWidth::Word, 1, ctx); // cpuperiod_sel=1
                sys.write(0x0058, AccessWidth::Word, 1 << 10, ctx); // soc_clk_sel=PLL
            },
        );
        assert_eq!(clocks.hz("cpu"), 120_000_000);
        assert_eq!(clocks.hz("apb"), 40_000_000);
    }
}
