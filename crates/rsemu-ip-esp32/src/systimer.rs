//! ESP32-C3 System Timer (`SYSTIMER`, `0x6002_3000`, size `0x1000`).
//!
//! Reference: ESP32-C3 TRM Chapter 10 (System Timer).
//! Runs at fixed 16 MHz counter frequency using lazy timestamps for UNIT0/UNIT1 and
//! `EventScheduler` for TARGET0..2 periodic or one-shot alarms.

use rsemu_core::{
    AccessWidth, EventToken, MmioPeripheral, SimContext, SimTimePs, cycles_to_ps, ps_to_cycles,
};

use crate::{extract_read, merge_write};

const SYSTIMER_HZ: u64 = 16_000_000;
const TAG_TARGET_BASE: u32 = 10;

#[derive(Debug, Default, Clone, Copy)]
struct TargetAlarm {
    hi: u32,
    lo: u32,
    conf: u32,
    event: Option<EventToken>,
}

/// ESP32-C3 SYSTIMER peripheral.
pub struct Esp32C3Systimer {
    name: String,
    irq_sources: [Option<u32>; 3],
    conf: u32,
    unit0_anchor_ps: SimTimePs,
    unit0_base_val: u64,
    unit0_latched: u64,
    targets: [TargetAlarm; 3],
    int_ena: u32,
    int_raw: u32,
}

impl Esp32C3Systimer {
    /// Creates a new SYSTIMER instance with optional interrupt source numbers for TARGET0..2.
    pub fn new(name: impl Into<String>, irq_sources: [Option<u32>; 3]) -> Self {
        Self {
            name: name.into(),
            irq_sources,
            conf: 1 << 31, // CLK_EN default
            unit0_anchor_ps: 0,
            unit0_base_val: 0,
            unit0_latched: 0,
            targets: [TargetAlarm::default(); 3],
            int_ena: 0,
            int_raw: 0,
        }
    }

    fn unit0_value(&self, now_ps: SimTimePs) -> u64 {
        let elapsed_ps = now_ps.saturating_sub(self.unit0_anchor_ps);
        let ticks = ps_to_cycles(elapsed_ps, SYSTIMER_HZ);
        self.unit0_base_val.wrapping_add(ticks) & ((1u64 << 52) - 1)
    }

    fn arm_target(&mut self, idx: usize, ctx: &mut SimContext<'_>) {
        if let Some(tok) = self.targets[idx].event.take() {
            ctx.cancel_event(tok);
        }
        let conf = self.targets[idx].conf;
        let is_period = (conf & (1 << 30)) != 0;
        let delay_ticks = if is_period {
            u64::from(conf & 0x03FF_FFFF).max(1)
        } else {
            let target_val = (u64::from(self.targets[idx].hi & 0x000F_FFFF) << 32)
                | u64::from(self.targets[idx].lo);
            let now_val = self.unit0_value(ctx.now_ps());
            target_val.saturating_sub(now_val).max(1)
        };
        let delay_ps = cycles_to_ps(delay_ticks, SYSTIMER_HZ).max(1);
        self.targets[idx].event = Some(ctx.schedule_after(delay_ps, TAG_TARGET_BASE + idx as u32));
    }
}

impl MmioPeripheral for Esp32C3Systimer {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x000 => self.conf,
            0x004 => 1 << 29, // VALUE_VALID always set after update
            0x040 => (self.unit0_latched >> 32) as u32,
            0x044 => self.unit0_latched as u32,
            0x01C..=0x030 => {
                let rel = reg - 0x01C;
                let idx = (rel / 8) as usize;
                if idx < 3 {
                    if rel.is_multiple_of(8) {
                        self.targets[idx].hi
                    } else {
                        self.targets[idx].lo
                    }
                } else {
                    0
                }
            }
            0x034..=0x03C => {
                let idx = ((reg - 0x034) / 4) as usize;
                self.targets.get(idx).map_or(0, |t| t.conf)
            }
            0x064 => self.int_ena,
            0x068 => self.int_raw,
            0x070 => self.int_raw & self.int_ena,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let w = merge_write(0, offset, width, value);
        match reg {
            0x000 => self.conf = merge_write(self.conf, offset, width, value),
            0x004 => {
                // UNIT0_OP bit 30 latches current counter value.
                if (w & (1 << 30)) != 0 {
                    self.unit0_latched = self.unit0_value(ctx.now_ps());
                }
            }
            0x01C..=0x030 => {
                let rel = reg - 0x01C;
                let idx = (rel / 8) as usize;
                if idx < 3 {
                    if rel.is_multiple_of(8) {
                        self.targets[idx].hi = w;
                    } else {
                        self.targets[idx].lo = w;
                    }
                }
            }
            0x034..=0x03C => {
                let idx = ((reg - 0x034) / 4) as usize;
                if idx < 3 {
                    self.targets[idx].conf = w;
                }
            }
            0x058..=0x060 => {
                let idx = ((reg - 0x058) / 4) as usize;
                if idx < 3 && (w & 1) != 0 {
                    self.arm_target(idx, ctx);
                }
            }
            0x064 => {
                self.int_ena = merge_write(self.int_ena, offset, width, value);
                for idx in 0..3 {
                    if let Some(src) = self.irq_sources[idx] {
                        if (self.int_raw & self.int_ena & (1u32 << idx)) != 0 {
                            ctx.raise_irq(src);
                        } else {
                            ctx.lower_irq(src);
                        }
                    }
                }
            }
            0x06C => {
                // INT_CLR (W1C)
                self.int_raw &= !w;
                for idx in 0..3 {
                    if let Some(src) = self.irq_sources[idx]
                        && (self.int_raw & self.int_ena & (1u32 << idx)) == 0
                    {
                        ctx.lower_irq(src);
                    }
                }
            }
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        if (TAG_TARGET_BASE..TAG_TARGET_BASE + 3).contains(&tag) {
            let idx = (tag - TAG_TARGET_BASE) as usize;
            self.targets[idx].event = None;
            self.int_raw |= 1u32 << idx;
            if (self.int_ena & (1u32 << idx)) != 0
                && let Some(src) = self.irq_sources[idx]
            {
                ctx.raise_irq(src);
            }
            // Re-arm automatically in periodic mode.
            if (self.targets[idx].conf & (1 << 30)) != 0 {
                self.arm_target(idx, ctx);
            }
        }
    }

    fn reset(&mut self) {
        self.conf = 1 << 31;
        self.unit0_anchor_ps = 0;
        self.unit0_base_val = 0;
        self.unit0_latched = 0;
        self.targets = [TargetAlarm::default(); 3];
        self.int_ena = 0;
        self.int_raw = 0;
    }
}
