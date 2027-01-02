//! STM32 ADC peripheral IP block supporting F1 (RM0008), F4 (RM0090), and G4/ADCv3 (RM0440).
//!
//! Register layouts:
//! - **F1** (RM0008 Section 11.12): `0x00` SR, `0x04` CR1, `0x08` CR2 (`ADON` bit 0,
//!   `CONT` bit 1, `CAL` bit 2, `RSTCAL` bit 3, `SWSTART` bit 22), `0x0C..0x10` SMPR1..2,
//!   `0x2C..0x34` SQR1..3 (`L` in SQR1[23:20]), `0x4C` DR.
//! - **F4** (RM0090 Section 13.13): same layout as F1, with `SWSTART` at CR2 bit 30.
//! - **G4** (RM0440 Section 21.7, ADCv3): `0x00` ISR (`ADRDY` bit 0, `EOC` bit 2, `EOS` bit 3,
//!   W1C), `0x04` IER (`EOCIE` bit 2, `EOSIE` bit 3), `0x08` CR (`ADEN` bit 0, `ADDIS` bit 1,
//!   `ADSTART` bit 2, `ADSTP` bit 4, `ADCAL` bit 31), `0x0C` CFGR (`CONT` bit 13),
//!   `0x14..0x18` SMPR1..2, `0x30..0x3C` SQR1..4 (`L` in SQR1[3:0]), `0x40` DR.
//!
//! Uses lazy conversion timestamps in polling mode (no `EventScheduler` event per sample
//! unless `EOCIE`/`EOSIE` is enabled).

use std::sync::{Arc, Mutex};

use rsemu_core::{
    AccessWidth, AnalogSource, DmaReqState, EventToken, MmioPeripheral, SimContext, SimTimePs,
    cycles_to_ps,
};

use crate::{extract_read, merge_write};

// F1 / F4 classic register bits.
const SR_EOC: u32 = 1 << 1;
const CR1_EOCIE: u32 = 1 << 5;
const CR2_ADON: u32 = 1 << 0;
const CR2_CONT: u32 = 1 << 1;
const CR2_CAL: u32 = 1 << 2;
const CR2_RSTCAL: u32 = 1 << 3;
const CR2_DMA: u32 = 1 << 8;
const CR2_SWSTART_F1: u32 = 1 << 22;
const CR2_SWSTART_F4: u32 = 1 << 30;

// G4 (ADCv3) register bits.
const G4_ISR_ADRDY: u32 = 1 << 0;
const G4_ISR_EOC: u32 = 1 << 2;
const G4_ISR_EOS: u32 = 1 << 3;
const G4_IER_EOCIE: u32 = 1 << 2;
const G4_IER_EOSIE: u32 = 1 << 3;
const G4_CR_ADEN: u32 = 1 << 0;
const G4_CR_ADDIS: u32 = 1 << 1;
const G4_CR_ADSTART: u32 = 1 << 2;
const G4_CR_JADSTART: u32 = 1 << 3;
const G4_CR_ADSTP: u32 = 1 << 4;
const G4_CR_JADSTP: u32 = 1 << 5;
const G4_CR_ADCAL: u32 = 1 << 31;
const G4_CR_W1S_MASK: u32 = G4_CR_ADEN
    | G4_CR_ADDIS
    | G4_CR_ADSTART
    | G4_CR_JADSTART
    | G4_CR_ADSTP
    | G4_CR_JADSTP
    | G4_CR_ADCAL;
const G4_CFGR_DMAEN: u32 = 1 << 0;
const G4_CFGR_CONT: u32 = 1 << 13;

const TAG_EOC: u32 = 1;

/// Hardware register-layout variant for `Stm32Adc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AdcVariant {
    /// STM32F1 classic ADC (RM0008): `SWSTART` at CR2 bit 22, `CAL`/`RSTCAL`, `ADON` re-trigger.
    F1,
    /// STM32F4 classic ADC (RM0090): `SWSTART` at CR2 bit 30.
    #[default]
    F4,
    /// STM32G4 ADCv3 (RM0440): `ISR`/`IER`/`CR`/`CFGR`/`SQR1..4`/`DR@0x40`.
    G4,
}

/// Shared injection handle for overriding raw 12-bit ADC channel values in tests or GUI.
#[derive(Debug, Clone)]
pub struct AdcInputHandle {
    channels: Arc<Mutex<[u16; 19]>>,
}

impl AdcInputHandle {
    /// Sets the 12-bit sample value (`0..=4095`) for the given ADC channel.
    pub fn set_channel(&self, channel: u8, value: u16) {
        if let Ok(mut ch) = self.channels.lock()
            && let Some(slot) = ch.get_mut(channel as usize)
        {
            *slot = value.min(4095);
        }
    }
}

/// STM32 ADC peripheral with virtual conversion timing and optional `AnalogSource`.
pub struct Stm32Adc {
    name: String,
    clock_domain: String,
    irq: Option<u32>,
    variant: AdcVariant,
    source: Option<Box<dyn AnalogSource>>,
    injected_channels: Arc<Mutex<[u16; 19]>>,
    sr: u32,
    cr1: u32,
    cr2: u32,
    cfgr: u32,
    smpr1: u32,
    smpr2: u32,
    sqr1: u32,
    sqr2: u32,
    sqr3: u32,
    sqr4: u32,
    dr: u32,
    scan_idx: u8,
    conv_pending: bool,
    next_step_after_dr: bool,
    conv_done_ps: SimTimePs,
    event: Option<EventToken>,
}

impl Stm32Adc {
    /// Creates a new STM32 ADC peripheral instance defaulting to `AdcVariant::F4`.
    pub fn new(
        name: impl Into<String>,
        clock_domain: impl Into<String>,
        irq: Option<u32>,
        source: Option<Box<dyn AnalogSource>>,
    ) -> Self {
        Self::new_with_variant(name, clock_domain, irq, source, AdcVariant::F4)
    }

    /// Creates a new STM32 ADC peripheral instance for an explicit hardware variant.
    pub fn new_with_variant(
        name: impl Into<String>,
        clock_domain: impl Into<String>,
        irq: Option<u32>,
        source: Option<Box<dyn AnalogSource>>,
        variant: AdcVariant,
    ) -> Self {
        Self {
            name: name.into(),
            clock_domain: clock_domain.into(),
            irq,
            variant,
            source,
            injected_channels: Arc::new(Mutex::new([0; 19])),
            sr: 0,
            cr1: 0,
            cr2: 0,
            cfgr: 0,
            smpr1: 0,
            smpr2: 0,
            sqr1: 0,
            sqr2: 0,
            sqr3: 0,
            sqr4: 0,
            dr: 0,
            scan_idx: 0,
            conv_pending: false,
            next_step_after_dr: false,
            conv_done_ps: 0,
            event: None,
        }
    }

    /// Returns a handle for injecting 12-bit analog values per channel.
    pub fn input_handle(&self) -> AdcInputHandle {
        AdcInputHandle {
            channels: Arc::clone(&self.injected_channels),
        }
    }

    fn conv_time_ps(&self, ctx: &SimContext<'_>) -> SimTimePs {
        let adc_clk = ctx.clock_hz(&self.clock_domain).max(1);
        let ch = self.channel_at(self.scan_idx);
        let cycles: u64 = match self.variant {
            AdcVariant::F1 => {
                // RM0008 §11.12.4/5: SMPR2 (ch 0..9), SMPR1 (ch 10..17), plus 12.5 SAR cycles.
                let smp = if ch < 10 {
                    (self.smpr2 >> (u32::from(ch) * 3)) & 0x7
                } else if ch <= 17 {
                    (self.smpr1 >> (u32::from(ch - 10) * 3)) & 0x7
                } else {
                    0
                };
                match smp {
                    0 => 14,
                    1 => 20,
                    2 => 26,
                    3 => 41,
                    4 => 54,
                    5 => 68,
                    6 => 84,
                    _ => 252,
                }
            }
            AdcVariant::F4 => {
                // RM0090 §13.13.4/5: SMPR2 (ch 0..9), SMPR1 (ch 10..18), plus 12 SAR cycles.
                let smp = if ch < 10 {
                    (self.smpr2 >> (u32::from(ch) * 3)) & 0x7
                } else if ch <= 18 {
                    (self.smpr1 >> (u32::from(ch - 10) * 3)) & 0x7
                } else {
                    0
                };
                match smp {
                    0 => 15,
                    1 => 27,
                    2 => 40,
                    3 => 68,
                    4 => 96,
                    5 => 124,
                    6 => 156,
                    _ => 492,
                }
            }
            AdcVariant::G4 => {
                // RM0440 §21.7.6/7: SMPR1 (ch 0..9), SMPR2 (ch 10..18), plus 12.5 SAR cycles.
                let smp = if ch < 10 {
                    (self.smpr1 >> (u32::from(ch) * 3)) & 0x7
                } else if ch <= 18 {
                    (self.smpr2 >> (u32::from(ch - 10) * 3)) & 0x7
                } else {
                    0
                };
                match smp {
                    0 => 15,
                    1 => 19,
                    2 => 25,
                    3 => 37,
                    4 => 60,
                    5 => 105,
                    6 => 260,
                    _ => 653,
                }
            }
        };
        cycles_to_ps(cycles, adc_clk).max(1)
    }

    fn eoc_bit(&self) -> u32 {
        match self.variant {
            AdcVariant::F1 | AdcVariant::F4 => SR_EOC,
            AdcVariant::G4 => G4_ISR_EOC,
        }
    }

    fn dma_enabled(&self) -> bool {
        match self.variant {
            AdcVariant::F1 | AdcVariant::F4 => (self.cr2 & CR2_DMA) != 0,
            AdcVariant::G4 => (self.cfgr & G4_CFGR_DMAEN) != 0,
        }
    }

    fn sequence_len(&self) -> u8 {
        match self.variant {
            AdcVariant::F1 | AdcVariant::F4 => (((self.sqr1 >> 20) & 0xF) as u8) + 1,
            AdcVariant::G4 => ((self.sqr1 & 0xF) as u8) + 1,
        }
    }

    fn channel_at(&self, step: u8) -> u8 {
        let s = u32::from(step);
        let ch = match self.variant {
            AdcVariant::F1 | AdcVariant::F4 => match step {
                0..=5 => (self.sqr3 >> (s * 5)) & 0x1F,
                6..=11 => (self.sqr2 >> ((s - 6) * 5)) & 0x1F,
                12..=15 => (self.sqr1 >> ((s - 12) * 5)) & 0x1F,
                _ => 0,
            },
            AdcVariant::G4 => match step {
                0..=3 => (self.sqr1 >> (6 + s * 6)) & 0x1F,
                4..=8 => (self.sqr2 >> ((s - 4) * 6)) & 0x1F,
                9..=13 => (self.sqr3 >> ((s - 9) * 6)) & 0x1F,
                14..=15 => (self.sqr4 >> ((s - 14) * 6)) & 0x1F,
                _ => 0,
            },
        };
        ch as u8
    }

    fn is_continuous(&self) -> bool {
        match self.variant {
            AdcVariant::F1 | AdcVariant::F4 => (self.cr2 & CR2_CONT) != 0,
            AdcVariant::G4 => (self.cfgr & G4_CFGR_CONT) != 0,
        }
    }

    fn irq_enabled(&self) -> bool {
        match self.variant {
            AdcVariant::F1 | AdcVariant::F4 => (self.cr1 & CR1_EOCIE) != 0,
            AdcVariant::G4 => (self.cr1 & (G4_IER_EOCIE | G4_IER_EOSIE)) != 0,
        }
    }

    fn sample_channel(&mut self, channel: u8) -> u16 {
        if let Some(src) = self.source.as_mut() {
            src.sample(channel).min(4095)
        } else {
            self.injected_channels
                .lock()
                .ok()
                .and_then(|c| c.get(channel as usize).copied())
                .unwrap_or(0)
        }
    }

    fn start_sequence(&mut self, ctx: &mut SimContext<'_>) {
        self.scan_idx = 0;
        self.next_step_after_dr = false;
        self.schedule_next_step(ctx);
    }

    fn schedule_next_step(&mut self, ctx: &mut SimContext<'_>) {
        let delay_ps = self.conv_time_ps(ctx);
        self.conv_pending = true;
        self.conv_done_ps = ctx.now_ps().saturating_add(delay_ps);
        if let Some(tok) = self.event.take() {
            ctx.cancel_event(tok);
        }
        if self.irq_enabled() || self.dma_enabled() {
            self.event = Some(ctx.schedule_after(delay_ps, TAG_EOC));
        }
    }

    fn read_dr(&mut self, ctx: &mut SimContext<'_>) -> u32 {
        let eoc_bit = match self.variant {
            AdcVariant::F1 | AdcVariant::F4 => SR_EOC,
            AdcVariant::G4 => G4_ISR_EOC,
        };
        if (self.sr & eoc_bit) == 0 {
            self.finish_conversion_if_due(ctx.now_ps(), ctx);
        }
        let val = self.dr;
        self.sr &= !eoc_bit;
        // Start the deferred next scan/continuous step once the unread sample has been drained.
        if self.next_step_after_dr {
            self.next_step_after_dr = false;
            self.schedule_next_step(ctx);
        }
        val
    }

    /// Completes any due conversion lazily without overwriting an unread `DR` sample.
    fn finish_conversion_if_due(&mut self, now_ps: SimTimePs, ctx: &mut SimContext<'_>) {
        if !self.conv_pending || now_ps < self.conv_done_ps {
            return;
        }
        let ch = self.channel_at(self.scan_idx);
        self.dr = u32::from(self.sample_channel(ch));
        let seq_len = self.sequence_len();
        let is_last = self.scan_idx.saturating_add(1) >= seq_len;

        match self.variant {
            AdcVariant::F1 | AdcVariant::F4 => {
                self.sr |= SR_EOC;
            }
            AdcVariant::G4 => {
                self.sr |= G4_ISR_EOC;
                if is_last {
                    self.sr |= G4_ISR_EOS;
                }
            }
        }

        self.conv_pending = false;
        if !is_last {
            self.scan_idx += 1;
            self.next_step_after_dr = true;
        } else {
            self.scan_idx = 0;
            if self.is_continuous() {
                self.next_step_after_dr = true;
            } else {
                self.next_step_after_dr = false;
                if self.variant == AdcVariant::G4 {
                    self.cr2 &= !G4_CR_ADSTART;
                }
            }
        }

        let should_raise = match self.variant {
            AdcVariant::F1 | AdcVariant::F4 => (self.cr1 & CR1_EOCIE) != 0,
            AdcVariant::G4 => {
                ((self.cr1 & G4_IER_EOCIE) != 0) || (is_last && (self.cr1 & G4_IER_EOSIE) != 0)
            }
        };
        if should_raise && let Some(irq) = self.irq {
            ctx.raise_irq(irq);
        }
        if self.dma_enabled() {
            ctx.notify_dma_req();
        }
    }

    fn read_g4(&mut self, reg: u64, ctx: &mut SimContext<'_>) -> u32 {
        match reg {
            0x00 => {
                self.finish_conversion_if_due(ctx.now_ps(), ctx);
                self.sr
            }
            0x04 => self.cr1,
            0x08 => self.cr2,
            0x0C => self.cfgr,
            0x14 => self.smpr1,
            0x18 => self.smpr2,
            0x30 => self.sqr1,
            0x34 => self.sqr2,
            0x38 => self.sqr3,
            0x3C => self.sqr4,
            0x40 => self.read_dr(ctx),
            _ => 0,
        }
    }

    fn write_g4(
        &mut self,
        reg: u64,
        offset: u64,
        width: AccessWidth,
        value: u32,
        ctx: &mut SimContext<'_>,
    ) {
        match reg {
            0x00 => {
                // ISR is W1C.
                let clr = merge_write(0, offset, width, value);
                self.sr &= !clr;
            }
            0x04 => self.cr1 = merge_write(self.cr1, offset, width, value),
            0x08 => {
                // In ADC_CR (RM0440 §21.7.3), ADEN/ADDIS/ADSTART/JADSTART/ADSTP/JADSTP/ADCAL
                // are write-1-only control bits: writing 0 to them must not clear them.
                let written = merge_write(0, offset, width, value);
                let merged_non_w1s = merge_write(self.cr2, offset, width, value) & !G4_CR_W1S_MASK;
                let next = merged_non_w1s | ((self.cr2 | written) & G4_CR_W1S_MASK);
                let mut cr = next & !G4_CR_ADCAL; // ADCAL self-clears immediately
                if (written & G4_CR_ADDIS) != 0 {
                    cr &= !(G4_CR_ADEN | G4_CR_ADDIS | G4_CR_ADSTART | G4_CR_ADSTP);
                    self.sr &= !G4_ISR_ADRDY;
                    self.conv_pending = false;
                    self.next_step_after_dr = false;
                    if let Some(tok) = self.event.take() {
                        ctx.cancel_event(tok);
                    }
                } else if (written & G4_CR_ADEN) != 0 {
                    self.sr |= G4_ISR_ADRDY;
                }
                if (written & G4_CR_ADSTP) != 0 {
                    cr &= !(G4_CR_ADSTART | G4_CR_ADSTP);
                    self.conv_pending = false;
                    self.next_step_after_dr = false;
                    if let Some(tok) = self.event.take() {
                        ctx.cancel_event(tok);
                    }
                }
                self.cr2 = cr;
                if (written & G4_CR_ADSTART) != 0 && (self.cr2 & G4_CR_ADEN) != 0 {
                    self.start_sequence(ctx);
                }
            }
            0x0C => {
                let prev_dma = self.dma_enabled();
                self.cfgr = merge_write(self.cfgr, offset, width, value);
                let now_dma = self.dma_enabled();
                if now_dma && !prev_dma && (self.sr & G4_ISR_EOC) != 0 {
                    ctx.notify_dma_req();
                } else if !now_dma
                    && !self.irq_enabled()
                    && let Some(tok) = self.event.take()
                {
                    ctx.cancel_event(tok);
                } else if now_dma && self.conv_pending && self.event.is_none() {
                    let delay = self.conv_done_ps.saturating_sub(ctx.now_ps()).max(1);
                    self.event = Some(ctx.schedule_after(delay, TAG_EOC));
                }
            }
            0x14 => self.smpr1 = merge_write(self.smpr1, offset, width, value),
            0x18 => self.smpr2 = merge_write(self.smpr2, offset, width, value),
            0x30 => self.sqr1 = merge_write(self.sqr1, offset, width, value),
            0x34 => self.sqr2 = merge_write(self.sqr2, offset, width, value),
            0x38 => self.sqr3 = merge_write(self.sqr3, offset, width, value),
            0x3C => self.sqr4 = merge_write(self.sqr4, offset, width, value),
            _ => {}
        }
    }
}

impl MmioPeripheral for Stm32Adc {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = if self.variant == AdcVariant::G4 {
            self.read_g4(reg, ctx)
        } else {
            match reg {
                0x00 => {
                    self.finish_conversion_if_due(ctx.now_ps(), ctx);
                    self.sr
                }
                0x04 => self.cr1,
                0x08 => self.cr2,
                0x0C => self.smpr1,
                0x10 => self.smpr2,
                0x2C => self.sqr1,
                0x30 => self.sqr2,
                0x34 => self.sqr3,
                0x4C => self.read_dr(ctx),
                _ => 0,
            }
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        if self.variant == AdcVariant::G4 {
            self.write_g4(reg, offset, width, value, ctx);
            return;
        }
        match reg {
            0x00 => {
                let mask = merge_write(0xFFFF_FFFF, offset, width, value);
                self.sr &= mask;
            }
            0x04 => self.cr1 = merge_write(self.cr1, offset, width, value),
            0x08 => {
                let prev_adon = (self.cr2 & CR2_ADON) != 0;
                let prev_dma = self.dma_enabled();
                let next = merge_write(self.cr2, offset, width, value);
                let (swstart_bit, start) = match self.variant {
                    AdcVariant::F1 => {
                        let sw = (next & CR2_SWSTART_F1) != 0;
                        // Per RM0008 Section 11.3.1, writing ADON=1 while already enabled starts conversion.
                        let adon_retrigger = prev_adon
                            && (next & CR2_ADON) != 0
                            && (next & (CR2_CAL | CR2_RSTCAL)) == 0;
                        (CR2_SWSTART_F1, sw || adon_retrigger)
                    }
                    AdcVariant::F4 | AdcVariant::G4 => {
                        (CR2_SWSTART_F4, (next & CR2_SWSTART_F4) != 0)
                    }
                };
                self.cr2 = if self.variant == AdcVariant::F1 {
                    next & !(swstart_bit | CR2_CAL | CR2_RSTCAL)
                } else {
                    next & !swstart_bit
                };
                let now_adon = (self.cr2 & CR2_ADON) != 0;
                let now_dma = self.dma_enabled();
                if prev_adon && !now_adon {
                    self.conv_pending = false;
                    self.next_step_after_dr = false;
                    if let Some(tok) = self.event.take() {
                        ctx.cancel_event(tok);
                    }
                } else if start {
                    self.start_sequence(ctx);
                } else if now_dma && !prev_dma && (self.sr & SR_EOC) != 0 {
                    ctx.notify_dma_req();
                } else if !now_dma
                    && !self.irq_enabled()
                    && let Some(tok) = self.event.take()
                {
                    ctx.cancel_event(tok);
                } else if now_dma && self.conv_pending && self.event.is_none() {
                    let delay = self.conv_done_ps.saturating_sub(ctx.now_ps()).max(1);
                    self.event = Some(ctx.schedule_after(delay, TAG_EOC));
                }
            }
            0x0C => self.smpr1 = merge_write(self.smpr1, offset, width, value),
            0x10 => self.smpr2 = merge_write(self.smpr2, offset, width, value),
            0x2C => self.sqr1 = merge_write(self.sqr1, offset, width, value),
            0x30 => self.sqr2 = merge_write(self.sqr2, offset, width, value),
            0x34 => self.sqr3 = merge_write(self.sqr3, offset, width, value),
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        if tag != TAG_EOC {
            return;
        }
        self.event = None;
        self.finish_conversion_if_due(self.conv_done_ps, ctx);
    }

    fn dma_req_state(
        &mut self,
        offset: u64,
        is_write: bool,
        ctx: &mut SimContext<'_>,
    ) -> DmaReqState {
        let dr_off = match self.variant {
            AdcVariant::F1 | AdcVariant::F4 => 0x4C,
            AdcVariant::G4 => 0x40,
        };
        if (offset & !3) != dr_off || is_write {
            return DmaReqState::AlwaysReady;
        }
        self.finish_conversion_if_due(ctx.now_ps(), ctx);
        if self.dma_enabled() && (self.sr & self.eoc_bit()) != 0 {
            DmaReqState::Ready
        } else {
            DmaReqState::NotReady
        }
    }

    fn reset(&mut self) {
        self.sr = 0;
        self.cr1 = 0;
        self.cr2 = 0;
        self.cfgr = 0;
        self.smpr1 = 0;
        self.smpr2 = 0;
        self.sqr1 = 0;
        self.sqr2 = 0;
        self.sqr3 = 0;
        self.sqr4 = 0;
        self.dr = 0;
        self.scan_idx = 0;
        self.conv_pending = false;
        self.next_step_after_dr = false;
        self.conv_done_ps = 0;
        self.event = None;
    }
}

#[cfg(test)]
mod tests {
    use rsemu_core::{ClockTree, EventScheduler, NullInterruptController, PeriphId, ms_to_ps};

    use super::*;

    #[test]
    fn g4_adc_cr_w1s_preserves_aden_and_triggers_conversion() {
        let mut adc = Stm32Adc::new_with_variant("ADC1", "pclk2", Some(18), None, AdcVariant::G4);
        adc.input_handle().set_channel(1, 2048);

        let mut clocks = ClockTree::new();
        clocks.set_hz("pclk2", 16_000_000);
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
            adc.write(0x30, AccessWidth::Word, 1 << 6, &mut ctx); // L=0, SQ1=1
            adc.write(0x08, AccessWidth::Word, G4_CR_ADEN, &mut ctx);
            assert_ne!(
                adc.read(0x00, AccessWidth::Word, &mut ctx) & G4_ISR_ADRDY,
                0
            );
            // Write ADVREGEN (bit 28) | ADSTART with ADEN bit 0 = 0.
            let advregen = 1 << 28;
            adc.write(0x08, AccessWidth::Word, advregen | G4_CR_ADSTART, &mut ctx);
            let cr = adc.read(0x08, AccessWidth::Word, &mut ctx);
            assert_ne!(cr & G4_CR_ADEN, 0);
            assert_ne!(cr & advregen, 0);
            assert_ne!(cr & G4_CR_ADSTART, 0);
        }

        let mut ctx = SimContext::new(
            ms_to_ps(1),
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        let isr = adc.read(0x00, AccessWidth::Word, &mut ctx);
        assert_ne!(isr & G4_ISR_EOC, 0);
        // Single-conversion mode clears ADSTART when complete while keeping ADEN=1.
        let cr_done = adc.read(0x08, AccessWidth::Word, &mut ctx);
        assert_ne!(cr_done & G4_CR_ADEN, 0);
        assert_eq!(cr_done & G4_CR_ADSTART, 0);
        assert_eq!(adc.read(0x40, AccessWidth::Word, &mut ctx), 2048);
    }
}
