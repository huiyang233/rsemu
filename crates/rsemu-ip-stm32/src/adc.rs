//! STM32 ADC peripheral IP block (STM32F1/F4 classic register layout).
//!
//! Reference: RM0090 Section 13.13.
//! Register map: `0x00` SR, `0x04` CR1, `0x08` CR2, `0x0C..0x10` SMPR1..2,
//! `0x2C..0x34` SQR1..3, `0x4C` DR.

use std::sync::{Arc, Mutex};

use rsemu_core::{AccessWidth, AnalogSource, EventToken, MmioPeripheral, SimContext, cycles_to_ps};

use crate::{extract_read, merge_write};

const SR_EOC: u32 = 1 << 1;
const CR1_EOCIE: u32 = 1 << 5;
const CR2_SWSTART: u32 = 1 << 30;
const TAG_EOC: u32 = 1;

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
    source: Option<Box<dyn AnalogSource>>,
    injected_channels: Arc<Mutex<[u16; 19]>>,
    sr: u32,
    cr1: u32,
    cr2: u32,
    smpr1: u32,
    smpr2: u32,
    sqr1: u32,
    sqr2: u32,
    sqr3: u32,
    dr: u32,
    event: Option<EventToken>,
}

impl Stm32Adc {
    /// Creates a new STM32 ADC peripheral instance.
    pub fn new(
        name: impl Into<String>,
        clock_domain: impl Into<String>,
        irq: Option<u32>,
        source: Option<Box<dyn AnalogSource>>,
    ) -> Self {
        Self {
            name: name.into(),
            clock_domain: clock_domain.into(),
            irq,
            source,
            injected_channels: Arc::new(Mutex::new([0; 19])),
            sr: 0,
            cr1: 0,
            cr2: 0,
            smpr1: 0,
            smpr2: 0,
            sqr1: 0,
            sqr2: 0,
            sqr3: 0,
            dr: 0,
            event: None,
        }
    }

    /// Returns a handle for injecting 12-bit analog values per channel.
    pub fn input_handle(&self) -> AdcInputHandle {
        AdcInputHandle {
            channels: Arc::clone(&self.injected_channels),
        }
    }

    fn current_channel(&self) -> u8 {
        (self.sqr3 & 0x1F) as u8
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
}

impl MmioPeripheral for Stm32Adc {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.sr,
            0x04 => self.cr1,
            0x08 => self.cr2,
            0x0C => self.smpr1,
            0x10 => self.smpr2,
            0x2C => self.sqr1,
            0x30 => self.sqr2,
            0x34 => self.sqr3,
            0x4C => {
                // Reading DR clears EOC per RM0090.
                self.sr &= !SR_EOC;
                self.dr
            }
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x00 => {
                let mask = merge_write(0xFFFF_FFFF, offset, width, value);
                self.sr &= mask;
            }
            0x04 => self.cr1 = merge_write(self.cr1, offset, width, value),
            0x08 => {
                let next = merge_write(self.cr2, offset, width, value);
                let start = (next & CR2_SWSTART) != 0;
                self.cr2 = next & !CR2_SWSTART;
                if start {
                    if let Some(tok) = self.event.take() {
                        ctx.cancel_event(tok);
                    }
                    // Typical 12-bit SAR conversion time: ~15 ADC clock cycles.
                    let adc_clk = ctx.clock_hz(&self.clock_domain).max(1);
                    let delay_ps = cycles_to_ps(15, adc_clk).max(1);
                    self.event = Some(ctx.schedule_after(delay_ps, TAG_EOC));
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
        let ch = self.current_channel();
        self.dr = u32::from(self.sample_channel(ch));
        self.sr |= SR_EOC;
        if (self.cr1 & CR1_EOCIE) != 0
            && let Some(irq) = self.irq
        {
            ctx.raise_irq(irq);
        }
    }

    fn reset(&mut self) {
        self.sr = 0;
        self.cr1 = 0;
        self.cr2 = 0;
        self.smpr1 = 0;
        self.smpr2 = 0;
        self.sqr1 = 0;
        self.sqr2 = 0;
        self.sqr3 = 0;
        self.dr = 0;
        self.event = None;
    }
}
