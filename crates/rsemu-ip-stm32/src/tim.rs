//! STM32 Basic / General-Purpose / Advanced Timer IP block (`TIM1..TIM17`).
//!
//! Reference: RM0008 Section 15.4, RM0090 Section 18.4, RM0440 Section 28.4.
//! Uses lazy virtual-time counter evaluation for `CNT` reads and exact `EventScheduler`
//! scheduling for update events (`SR.UIF` W0C and `DIER.UIE` interrupt).

use rsemu_core::{
    AccessWidth, EventToken, MmioPeripheral, SimContext, SimTimePs, cycles_to_ps, ps_to_cycles,
};

use crate::{extract_read, merge_write};

const CR1_CEN: u32 = 1 << 0;
const DIER_UIE: u32 = 1 << 0;
const SR_UIF: u32 = 1 << 0;
const EGR_UG: u32 = 1 << 0;
const TAG_UPDATE: u32 = 1;

/// Parameterized STM32 timer IP block.
pub struct Stm32Timer {
    name: String,
    clock_domain: String,
    irq: Option<u32>,
    cr1: u32,
    cr2: u32,
    dier: u32,
    sr: u32,
    ccmr1: u32,
    ccmr2: u32,
    ccer: u32,
    psc: u32,
    arr: u32,
    ccr: [u32; 4],
    anchor_cnt: u32,
    anchor_ps: SimTimePs,
    event: Option<EventToken>,
}

impl Stm32Timer {
    /// Creates a new STM32 timer peripheral instance.
    pub fn new(name: impl Into<String>, clock_domain: impl Into<String>, irq: Option<u32>) -> Self {
        Self {
            name: name.into(),
            clock_domain: clock_domain.into(),
            irq,
            cr1: 0,
            cr2: 0,
            dier: 0,
            sr: 0,
            ccmr1: 0,
            ccmr2: 0,
            ccer: 0,
            psc: 0,
            arr: 0xFFFF,
            ccr: [0; 4],
            anchor_cnt: 0,
            anchor_ps: 0,
            event: None,
        }
    }

    fn tick_hz(&self, ctx: &SimContext<'_>) -> u64 {
        let base = ctx.clock_hz(&self.clock_domain).max(1);
        let div = u64::from(self.psc & 0xFFFF) + 1;
        (base / div).max(1)
    }

    fn current_cnt(&self, ctx: &SimContext<'_>) -> u32 {
        if (self.cr1 & CR1_CEN) == 0 {
            return self.anchor_cnt;
        }
        let elapsed_ps = ctx.now_ps().saturating_sub(self.anchor_ps);
        let ticks = ps_to_cycles(elapsed_ps, self.tick_hz(ctx));
        let period = u64::from(self.arr).saturating_add(1).max(1);
        ((u64::from(self.anchor_cnt).saturating_add(ticks)) % period) as u32
    }

    fn reschedule(&mut self, ctx: &mut SimContext<'_>) {
        if let Some(tok) = self.event.take() {
            ctx.cancel_event(tok);
        }
        if (self.cr1 & CR1_CEN) == 0 {
            return;
        }
        let period = u64::from(self.arr).saturating_add(1).max(1);
        let cnt = u64::from(self.anchor_cnt) % period;
        let ticks_to_overflow = period.saturating_sub(cnt).max(1);
        let delay_ps = cycles_to_ps(ticks_to_overflow, self.tick_hz(ctx)).max(1);
        self.event = Some(ctx.schedule_after(delay_ps, TAG_UPDATE));
    }
}

impl MmioPeripheral for Stm32Timer {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.cr1,
            0x04 => self.cr2,
            0x0C => self.dier,
            0x10 => self.sr,
            0x18 => self.ccmr1,
            0x1C => self.ccmr2,
            0x20 => self.ccer,
            0x24 => self.current_cnt(ctx),
            0x28 => self.psc,
            0x2C => self.arr,
            0x34 => self.ccr[0],
            0x38 => self.ccr[1],
            0x3C => self.ccr[2],
            0x40 => self.ccr[3],
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x00 => {
                self.anchor_cnt = self.current_cnt(ctx);
                self.anchor_ps = ctx.now_ps();
                self.cr1 = merge_write(self.cr1, offset, width, value);
                self.reschedule(ctx);
            }
            0x04 => self.cr2 = merge_write(self.cr2, offset, width, value),
            0x0C => self.dier = merge_write(self.dier, offset, width, value),
            0x10 => {
                // STM32 TIM_SR flags are rc_w0 (write 0 to clear).
                let mask = merge_write(0xFFFF_FFFF, offset, width, value);
                self.sr &= mask;
            }
            0x14 => {
                let egr = merge_write(0, offset, width, value);
                if (egr & EGR_UG) != 0 {
                    self.anchor_cnt = 0;
                    self.anchor_ps = ctx.now_ps();
                    self.sr |= SR_UIF;
                    if (self.dier & DIER_UIE) != 0
                        && let Some(irq) = self.irq
                    {
                        ctx.raise_irq(irq);
                    }
                    self.reschedule(ctx);
                }
            }
            0x18 => self.ccmr1 = merge_write(self.ccmr1, offset, width, value),
            0x1C => self.ccmr2 = merge_write(self.ccmr2, offset, width, value),
            0x20 => self.ccer = merge_write(self.ccer, offset, width, value),
            0x24 => {
                self.anchor_cnt = merge_write(self.current_cnt(ctx), offset, width, value);
                self.anchor_ps = ctx.now_ps();
                self.reschedule(ctx);
            }
            0x28 => {
                self.anchor_cnt = self.current_cnt(ctx);
                self.anchor_ps = ctx.now_ps();
                self.psc = merge_write(self.psc, offset, width, value) & 0xFFFF;
                self.reschedule(ctx);
            }
            0x2C => {
                self.anchor_cnt = self.current_cnt(ctx);
                self.anchor_ps = ctx.now_ps();
                self.arr = merge_write(self.arr, offset, width, value);
                self.reschedule(ctx);
            }
            0x34 => self.ccr[0] = merge_write(self.ccr[0], offset, width, value),
            0x38 => self.ccr[1] = merge_write(self.ccr[1], offset, width, value),
            0x3C => self.ccr[2] = merge_write(self.ccr[2], offset, width, value),
            0x40 => self.ccr[3] = merge_write(self.ccr[3], offset, width, value),
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        if tag != TAG_UPDATE {
            return;
        }
        self.event = None;
        if (self.cr1 & CR1_CEN) == 0 {
            return;
        }
        self.anchor_cnt = 0;
        self.anchor_ps = ctx.now_ps();
        self.sr |= SR_UIF;
        if (self.dier & DIER_UIE) != 0
            && let Some(irq) = self.irq
        {
            ctx.raise_irq(irq);
        }
        // OPM (One Pulse Mode, CR1 bit 3) stops after one update event.
        if (self.cr1 & (1 << 3)) != 0 {
            self.cr1 &= !CR1_CEN;
        } else {
            self.reschedule(ctx);
        }
    }

    fn reset(&mut self) {
        self.cr1 = 0;
        self.cr2 = 0;
        self.dier = 0;
        self.sr = 0;
        self.ccmr1 = 0;
        self.ccmr2 = 0;
        self.ccer = 0;
        self.psc = 0;
        self.arr = 0xFFFF;
        self.ccr = [0; 4];
        self.anchor_cnt = 0;
        self.anchor_ps = 0;
        self.event = None;
    }
}
