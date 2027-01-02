//! ESP32-C3 / C6 / H2 / S3 System Timer (`SYSTIMER`, size `0x1000`).
//!
//! Reference: ESP32-C3 TRM Chapter 10 (System Timer); register layout verified against
//! `esp32c3`, `esp32c6`, `esp32h2`, and `esp32s3` SVD/PAC definitions.
//! Runs at fixed 16 MHz counter frequency using lazy timestamps for UNIT0 and
//! `EventScheduler` for TARGET0..2 periodic or one-shot alarms.
//!
//! Register map (implemented subset):
//! - `0x000` `CONF` (RW): bit 31 `CLK_EN`, bits 24/23/22 `TARGET0/1/2_WORK_EN`
//! - `0x004` `UNIT0_OP` (RW/RO): bit 30 `UPDATE` (WO), bit 29 `VALUE_VALID` (RO)
//! - `0x008` `UNIT1_OP` (RW/RO): bit 30 `UPDATE` (WO), bit 29 `VALUE_VALID` (RO)
//! - `0x00C..=0x010` `UNIT0_LOAD_{HI,LO}` (RW): UNIT0 load values
//! - `0x014..=0x018` `UNIT1_LOAD_{HI,LO}` (RW): UNIT1 load values
//! - `0x01C..=0x030` `TARGET{0..2}_{HI,LO}` (RW): comparator target values (52-bit)
//! - `0x034..=0x03C` `TARGET{0..2}_CONF` (RW): bit 31 `TIMER_UNIT_SEL`, bit 30 `PERIOD_MODE`, bits 25:0 `PERIOD`
//! - `0x040..=0x044` `UNIT0_VALUE_{HI,LO}` (RO): latched UNIT0 counter value
//! - `0x048..=0x04C` `UNIT1_VALUE_{HI,LO}` (RO): latched UNIT1 counter value
//! - `0x050..=0x058` `COMP{0..2}_LOAD` (WO): bit 0 syncs target/period and arms comparator
//! - `0x05C` / `0x060` `UNIT{0,1}_LOAD` (WO): bit 0 loads `UNIT{0,1}_LOAD_{HI,LO}` into counter
//! - `0x064` `INT_ENA` (RW): bits 2:0 `TARGET{2..0}_INT_ENA`
//! - `0x068` `INT_RAW` (RO): bits 2:0 `TARGET{2..0}_INT_RAW`
//! - `0x06C` `INT_CLR` (W1C): bits 2:0 `TARGET{2..0}_INT_CLR`
//! - `0x070` `INT_ST` (RO): bits 2:0 `INT_RAW & INT_ENA`
//!
//! Unmodeled: ETM tasks, core stall gating.

use rsemu_core::{
    AccessWidth, EventToken, MmioPeripheral, SimContext, SimTimePs, cycles_to_ps, ps_to_cycles,
};

use crate::{extract_read, merge_write};

const SYSTIMER_HZ: u64 = 16_000_000;
const TAG_TARGET_BASE: u32 = 10;
const CONF_TARGET0_WORK_EN_BIT: u32 = 24;
const TARGET_CONF_UNIT_SEL: u32 = 1 << 31;
const TARGET_CONF_PERIOD_MODE: u32 = 1 << 30;
const TARGET_CONF_PERIOD_MASK: u32 = 0x03FF_FFFF;

#[derive(Debug, Default, Clone, Copy)]
struct CounterUnit {
    anchor_ps: SimTimePs,
    base_val: u64,
    latched: u64,
    load_hi: u32,
    load_lo: u32,
}

impl CounterUnit {
    fn value(&self, now_ps: SimTimePs) -> u64 {
        let elapsed_ps = now_ps.saturating_sub(self.anchor_ps);
        let ticks = ps_to_cycles(elapsed_ps, SYSTIMER_HZ);
        self.base_val.wrapping_add(ticks) & ((1u64 << 52) - 1)
    }

    fn latch(&mut self, now_ps: SimTimePs) {
        self.latched = self.value(now_ps);
    }

    fn apply_load(&mut self, now_ps: SimTimePs) {
        self.base_val = ((u64::from(self.load_hi & 0x000F_FFFF) << 32) | u64::from(self.load_lo))
            & ((1u64 << 52) - 1);
        self.anchor_ps = now_ps;
        self.latched = self.base_val;
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct TargetAlarm {
    hi: u32,
    lo: u32,
    conf: u32,
    loaded: bool,
    event: Option<EventToken>,
}

/// ESP32-C3 SYSTIMER peripheral.
pub struct Esp32C3Systimer {
    name: String,
    irq_sources: [Option<u32>; 3],
    conf: u32,
    units: [CounterUnit; 2],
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
            units: [CounterUnit::default(); 2],
            targets: [TargetAlarm::default(); 3],
            int_ena: 0,
            int_raw: 0,
        }
    }

    fn target_work_en(&self, idx: usize) -> bool {
        (self.conf & (1u32 << (CONF_TARGET0_WORK_EN_BIT - idx as u32))) != 0
    }

    fn cancel_target(&mut self, idx: usize, ctx: &mut SimContext<'_>) {
        if let Some(tok) = self.targets[idx].event.take() {
            ctx.cancel_event(tok);
        }
    }

    fn arm_target(&mut self, idx: usize, ctx: &mut SimContext<'_>) {
        self.cancel_target(idx, ctx);
        let conf = self.targets[idx].conf;
        let is_period = (conf & TARGET_CONF_PERIOD_MODE) != 0;
        let delay_ticks = if is_period {
            u64::from(conf & TARGET_CONF_PERIOD_MASK).max(1)
        } else {
            let target_val = (u64::from(self.targets[idx].hi & 0x000F_FFFF) << 32)
                | u64::from(self.targets[idx].lo);
            let unit_idx = usize::from((conf & TARGET_CONF_UNIT_SEL) != 0);
            let now_val = self.units[unit_idx].value(ctx.now_ps());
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
            0x004 | 0x008 => 1 << 29, // UNIT{0,1}_OP: VALUE_VALID always set after update
            0x00C => self.units[0].load_hi,
            0x010 => self.units[0].load_lo,
            0x014 => self.units[1].load_hi,
            0x018 => self.units[1].load_lo,
            0x040 => (self.units[0].latched >> 32) as u32,
            0x044 => self.units[0].latched as u32,
            0x048 => (self.units[1].latched >> 32) as u32,
            0x04C => self.units[1].latched as u32,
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
            0x000 => {
                let prev = self.conf;
                self.conf = merge_write(self.conf, offset, width, value);
                for idx in 0..3 {
                    let mask = 1u32 << (CONF_TARGET0_WORK_EN_BIT - idx as u32);
                    let was_en = (prev & mask) != 0;
                    let now_en = (self.conf & mask) != 0;
                    if was_en && !now_en {
                        self.cancel_target(idx, ctx);
                    } else if !was_en && now_en && self.targets[idx].loaded {
                        self.arm_target(idx, ctx);
                    }
                }
            }
            0x004 => {
                // UNIT0_OP bit 30 latches current counter value.
                if (w & (1 << 30)) != 0 {
                    self.units[0].latch(ctx.now_ps());
                }
            }
            0x008 => {
                // UNIT1_OP bit 30 latches current counter value.
                if (w & (1 << 30)) != 0 {
                    self.units[1].latch(ctx.now_ps());
                }
            }
            0x00C => {
                self.units[0].load_hi = merge_write(self.units[0].load_hi, offset, width, value);
            }
            0x010 => {
                self.units[0].load_lo = merge_write(self.units[0].load_lo, offset, width, value);
            }
            0x014 => {
                self.units[1].load_hi = merge_write(self.units[1].load_hi, offset, width, value);
            }
            0x018 => {
                self.units[1].load_lo = merge_write(self.units[1].load_lo, offset, width, value);
            }
            0x01C..=0x030 => {
                let rel = reg - 0x01C;
                let idx = (rel / 8) as usize;
                if idx < 3 {
                    if rel.is_multiple_of(8) {
                        self.targets[idx].hi =
                            merge_write(self.targets[idx].hi, offset, width, value);
                    } else {
                        self.targets[idx].lo =
                            merge_write(self.targets[idx].lo, offset, width, value);
                    }
                }
            }
            0x034..=0x03C => {
                let idx = ((reg - 0x034) / 4) as usize;
                if idx < 3 {
                    self.targets[idx].conf =
                        merge_write(self.targets[idx].conf, offset, width, value);
                    if self.target_work_en(idx)
                        && (self.targets[idx].loaded
                            || (self.targets[idx].conf & TARGET_CONF_PERIOD_MODE) != 0)
                    {
                        self.arm_target(idx, ctx);
                    }
                }
            }
            0x050..=0x058 => {
                // COMP0_LOAD (0x50), COMP1_LOAD (0x54), COMP2_LOAD (0x58).
                let idx = ((reg - 0x050) / 4) as usize;
                if idx < 3 && (w & 1) != 0 {
                    self.targets[idx].loaded = true;
                    if self.target_work_en(idx) {
                        self.arm_target(idx, ctx);
                    }
                }
            }
            0x05C => {
                if (w & 1) != 0 {
                    self.units[0].apply_load(ctx.now_ps());
                }
            }
            0x060 => {
                if (w & 1) != 0 {
                    self.units[1].apply_load(ctx.now_ps());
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
            // Re-arm automatically in periodic mode while comparator work enable is active.
            if (self.targets[idx].conf & TARGET_CONF_PERIOD_MODE) != 0 && self.target_work_en(idx) {
                self.arm_target(idx, ctx);
            }
        }
    }

    fn reset(&mut self) {
        self.conf = 1 << 31;
        self.units = [CounterUnit::default(); 2];
        self.targets = [TargetAlarm::default(); 3];
        self.int_ena = 0;
        self.int_raw = 0;
    }
}
