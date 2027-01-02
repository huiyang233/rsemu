//! ESP32-C3 Timer Group (`TIMG0` `0x6001_F000`, `TIMG1` `0x6002_0000`).
//!
//! Reference: ESP32-C3 TRM Chapter 11 (Timer Group).
//! Includes Timer0 (prescaler, lazy 54-bit counter latch, alarm interrupt) and WDT registers
//! guarded by write-protect key `0x50D8_3AA1`.

use rsemu_core::{
    AccessWidth, EventToken, MmioPeripheral, SimContext, SimTimePs, cycles_to_ps, ps_to_cycles,
};

use crate::{extract_read, merge_write};

const WDT_WKEY: u32 = 0x50D8_3AA1;
const TAG_ALARM: u32 = 1;
/// Reset value per ESP32-C3 TRM §11.5: `INCREASE=1`, `AUTORELOAD=1`, `DIVIDER=1` (`0x6000_2000`).
const T0_CONFIG_RESET: u32 = (1 << 30) | (1 << 29) | (1 << 13);

/// ESP32-C3 Timer Group peripheral.
pub struct Esp32C3Timg {
    name: String,
    clock_domain: String,
    irq_source: Option<u32>,
    t0_config: u32,
    t0_anchor_val: u64,
    t0_anchor_ps: SimTimePs,
    t0_latched: u64,
    t0_alarm: u64,
    t0_load: u64,
    t0_event: Option<EventToken>,
    wdt_config: [u32; 6],
    wdt_wprotect: u32,
    rtccalicfg: u32,
    rtccalicfg1: u32,
    rtccalicfg2: u32,
    int_ena: u32,
    int_raw: u32,
}

impl Esp32C3Timg {
    /// Creates a new Timer Group instance.
    pub fn new(
        name: impl Into<String>,
        clock_domain: impl Into<String>,
        irq_source: Option<u32>,
    ) -> Self {
        Self {
            name: name.into(),
            clock_domain: clock_domain.into(),
            irq_source,
            t0_config: T0_CONFIG_RESET,
            t0_anchor_val: 0,
            t0_anchor_ps: 0,
            t0_latched: 0,
            t0_alarm: 0,
            t0_load: 0,
            t0_event: None,
            wdt_config: [0; 6],
            wdt_wprotect: 0,
            rtccalicfg: 0,
            rtccalicfg1: 0,
            rtccalicfg2: 0,
            int_ena: 0,
            int_raw: 0,
        }
    }

    fn tick_hz(&self, ctx: &SimContext<'_>) -> u64 {
        let base = ctx.clock_hz(&self.clock_domain).max(1);
        let raw_div = (self.t0_config >> 13) & 0xFFFF;
        let div = match raw_div {
            0 => 65_536u64,
            1 | 2 => 2u64,
            d => u64::from(d),
        };
        (base / div).max(1)
    }

    fn current_t0(&self, ctx: &SimContext<'_>) -> u64 {
        if (self.t0_config & (1 << 31)) == 0 {
            return self.t0_anchor_val;
        }
        let elapsed_ps = ctx.now_ps().saturating_sub(self.t0_anchor_ps);
        let ticks = ps_to_cycles(elapsed_ps, self.tick_hz(ctx));
        if (self.t0_config & (1 << 30)) != 0 {
            self.t0_anchor_val.wrapping_add(ticks)
        } else {
            self.t0_anchor_val.wrapping_sub(ticks)
        }
    }

    fn reschedule_alarm(&mut self, ctx: &mut SimContext<'_>) {
        if let Some(tok) = self.t0_event.take() {
            ctx.cancel_event(tok);
        }
        let enabled = (self.t0_config & (1 << 31)) != 0;
        let alarm_en = (self.t0_config & (1 << 10)) != 0;
        if !enabled || !alarm_en {
            return;
        }
        let cur = self.current_t0(ctx);
        let diff = if (self.t0_config & (1 << 30)) != 0 {
            self.t0_alarm.saturating_sub(cur)
        } else {
            cur.saturating_sub(self.t0_alarm)
        };
        let delay_ps = cycles_to_ps(diff.max(1), self.tick_hz(ctx)).max(1);
        self.t0_event = Some(ctx.schedule_after(delay_ps, TAG_ALARM));
    }
}

impl MmioPeripheral for Esp32C3Timg {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.t0_config,
            0x04 => self.t0_latched as u32,
            0x08 => (self.t0_latched >> 32) as u32,
            0x10 => self.t0_alarm as u32,
            0x14 => (self.t0_alarm >> 32) as u32,
            0x18 => self.t0_load as u32,
            0x1C => (self.t0_load >> 32) as u32,
            0x48..=0x5C => self.wdt_config[((reg - 0x48) / 4) as usize],
            0x64 => self.wdt_wprotect,
            0x68 => self.rtccalicfg,
            0x6C => self.rtccalicfg1,
            0x70 => self.int_ena,
            0x74 => self.int_raw,
            0x78 => self.int_raw & self.int_ena,
            0x80 => self.rtccalicfg2,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let w = merge_write(0, offset, width, value);
        match reg {
            0x00 => {
                self.t0_anchor_val = self.current_t0(ctx);
                self.t0_anchor_ps = ctx.now_ps();
                self.t0_config = merge_write(self.t0_config, offset, width, value);
                self.reschedule_alarm(ctx);
            }
            0x0C => {
                // T0UPDATE latches current counter value.
                self.t0_latched = self.current_t0(ctx);
            }
            0x10 => {
                self.t0_alarm = (self.t0_alarm & !0xFFFF_FFFF) | u64::from(w);
                self.reschedule_alarm(ctx);
            }
            0x14 => {
                self.t0_alarm = (self.t0_alarm & 0xFFFF_FFFF) | (u64::from(w) << 32);
                self.reschedule_alarm(ctx);
            }
            0x18 => self.t0_load = (self.t0_load & !0xFFFF_FFFF) | u64::from(w),
            0x1C => self.t0_load = (self.t0_load & 0xFFFF_FFFF) | (u64::from(w) << 32),
            0x20 => {
                self.t0_anchor_val = self.t0_load;
                self.t0_anchor_ps = ctx.now_ps();
                self.reschedule_alarm(ctx);
            }
            0x48..=0x5C => {
                if self.wdt_wprotect == WDT_WKEY {
                    self.wdt_config[((reg - 0x48) / 4) as usize] = w;
                }
            }
            0x64 => self.wdt_wprotect = w,
            0x68 => {
                let mut next = merge_write(self.rtccalicfg, offset, width, value);
                if (next & (1 << 31)) != 0 {
                    // Complete RTC slow clock calibration immediately with ~136 kHz ratio vs 40 MHz XTAL.
                    let slow_cycles = u64::from((next >> 16) & 0x7FFF).max(1);
                    let xtal_cycles = (slow_cycles.saturating_mul(40_000_000) / 136_000).max(1);
                    self.rtccalicfg1 = ((xtal_cycles & 0x01FF_FFFF) as u32) << 7;
                    next |= 1 << 15; // RTC_CALI_RDY
                }
                self.rtccalicfg = next;
            }
            0x80 => {
                self.rtccalicfg2 = merge_write(self.rtccalicfg2, offset, width, value);
            }
            0x70 => {
                self.int_ena = merge_write(self.int_ena, offset, width, value);
                if let Some(src) = self.irq_source {
                    if (self.int_raw & self.int_ena) != 0 {
                        ctx.raise_irq(src);
                    } else {
                        ctx.lower_irq(src);
                    }
                }
            }
            0x7C => {
                // INT_CLR (W1C)
                self.int_raw &= !w;
                if (self.int_raw & self.int_ena) == 0
                    && let Some(src) = self.irq_source
                {
                    ctx.lower_irq(src);
                }
            }
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        if tag != TAG_ALARM {
            return;
        }
        self.t0_event = None;
        self.int_raw |= 1 << 0;
        if (self.t0_config & (1 << 29)) != 0 {
            self.t0_anchor_val = self.t0_load;
            self.t0_anchor_ps = ctx.now_ps();
        }
        if (self.int_ena & (1 << 0)) != 0
            && let Some(src) = self.irq_source
        {
            ctx.raise_irq(src);
        }
        self.reschedule_alarm(ctx);
    }

    fn reset(&mut self) {
        self.t0_config = T0_CONFIG_RESET;
        self.t0_anchor_val = 0;
        self.t0_anchor_ps = 0;
        self.t0_latched = 0;
        self.t0_alarm = 0;
        self.t0_load = 0;
        self.t0_event = None;
        self.wdt_config = [0; 6];
        self.wdt_wprotect = 0;
        self.rtccalicfg = 0;
        self.rtccalicfg1 = 0;
        self.rtccalicfg2 = 0;
        self.int_ena = 0;
        self.int_raw = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{ClockTree, EventScheduler, NullInterruptController, PeriphId};

    fn with_ctx(now_ps: SimTimePs, apb_hz: u64, f: impl FnOnce(&mut SimContext<'_>)) {
        let mut clocks = ClockTree::new();
        clocks.set_hz("apb", apb_hz);
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        let mut ctx = SimContext::new(
            now_ps,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        f(&mut ctx);
    }

    #[test]
    fn t0_config_reset_value() {
        let mut timg = Esp32C3Timg::new("TIMG0", "apb", None);
        with_ctx(0, 80_000_000, |ctx| {
            assert_eq!(timg.read(0x00, AccessWidth::Word, ctx), 0x6000_2000);
            timg.write(0x00, AccessWidth::Word, 0, ctx);
            assert_eq!(timg.read(0x00, AccessWidth::Word, ctx), 0);
        });
        timg.reset();
        with_ctx(0, 80_000_000, |ctx| {
            assert_eq!(timg.read(0x00, AccessWidth::Word, ctx), 0x6000_2000);
        });
    }

    #[test]
    fn tick_hz_divider_mapping() {
        let mut timg = Esp32C3Timg::new("TIMG0", "apb", None);
        let base = 80_000_000u64;
        with_ctx(0, base, |ctx| {
            timg.t0_config = 0 << 13;
            assert_eq!(timg.tick_hz(ctx), base / 65_536);
            timg.t0_config = 1 << 13;
            assert_eq!(timg.tick_hz(ctx), base / 2);
            timg.t0_config = 2 << 13;
            assert_eq!(timg.tick_hz(ctx), base / 2);
            timg.t0_config = 80 << 13;
            assert_eq!(timg.tick_hz(ctx), base / 80);
        });
    }
}
