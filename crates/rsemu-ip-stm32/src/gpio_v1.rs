//! STM32 GPIO v1 IP block (STM32F1 family).
//!
//! Reference: STM32F10x RM0008 Section 9.2.
//! Register map:
//! - `0x00` CRL (RW)
//! - `0x04` CRH (RW)
//! - `0x08` IDR (RO) — merges external input mask and driven output pins
//! - `0x0C` ODR (RW)
//! - `0x10` BSRR (WO) — bits[15:0] set ODR, bits[31:16] reset ODR
//! - `0x14` BRR (WO) — bits[15:0] reset ODR
//! - `0x18` LCKR (RW)

use std::sync::{Arc, Mutex};

use rsemu_core::{AccessWidth, GpioListener, MmioPeripheral, SimContext};

use crate::{ExtiHandle, GpioInputHandle, extract_read, merge_write};

/// STM32F1-style GPIO port peripheral.
pub struct Stm32GpioV1 {
    name: String,
    port: char,
    crl: u32,
    crh: u32,
    odr: u32,
    lckr: u32,
    input_mask: Arc<Mutex<u16>>,
    last_input_mask: u16,
    exti: Option<ExtiHandle>,
    listeners: Vec<(Option<u8>, Box<dyn GpioListener>)>,
}

impl Stm32GpioV1 {
    /// Creates a new GPIO v1 port instance (e.g., `port = 'A'`).
    pub fn new(name: impl Into<String>, port: char) -> Self {
        Self {
            name: name.into(),
            port,
            crl: 0x4444_4444,
            crh: 0x4444_4444,
            odr: 0,
            lckr: 0,
            input_mask: Arc::new(Mutex::new(0)),
            last_input_mask: 0,
            exti: None,
            listeners: Vec::new(),
        }
    }

    /// Attaches an `ExtiHandle` so external pin edges trigger EXTI interrupts.
    pub fn attach_exti(&mut self, exti: ExtiHandle) {
        self.exti = Some(exti);
    }

    /// Returns a thread-safe handle to inject external input levels onto this port.
    pub fn input_handle(&self) -> GpioInputHandle {
        GpioInputHandle::new(Arc::clone(&self.input_mask), Arc::new(Mutex::new(0)))
    }

    /// Attaches a `GpioListener` for either a specific pin or all pins (`None`).
    pub fn add_listener(&mut self, pin: Option<u8>, listener: Box<dyn GpioListener>) {
        self.listeners.push((pin, listener));
    }

    fn apply_odr_change(&mut self, next: u32) {
        let next = next & 0xFFFF;
        let diff = (self.odr ^ next) & 0xFFFF;
        self.odr = next;
        if diff == 0 {
            return;
        }
        for pin in 0..16u8 {
            if (diff & (1u32 << pin)) != 0 {
                let high = (next & (1u32 << pin)) != 0;
                for (filter, listener) in &mut self.listeners {
                    if filter.is_none() || *filter == Some(pin) {
                        listener.pin_changed(self.port, pin, high);
                    }
                }
            }
        }
    }

    fn output_mode_mask(&self) -> u32 {
        let mut mask = 0u32;
        for pin in 0..16u32 {
            let reg = if pin < 8 { self.crl } else { self.crh };
            let shift = (pin % 8) * 4;
            let mode = (reg >> shift) & 0x3;
            if mode != 0 {
                mask |= 1u32 << pin;
            }
        }
        mask
    }
}

impl MmioPeripheral for Stm32GpioV1 {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.crl,
            0x04 => self.crh,
            0x08 => {
                let ext = self.input_mask.lock().map(|m| u32::from(*m)).unwrap_or(0);
                let out_mask = self.output_mode_mask();
                (self.odr & out_mask) | (ext & !out_mask)
            }
            0x0C => self.odr,
            0x18 => self.lckr,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x00 => self.crl = merge_write(self.crl, offset, width, value),
            0x04 => self.crh = merge_write(self.crh, offset, width, value),
            0x0C => {
                let next = merge_write(self.odr, offset, width, value);
                self.apply_odr_change(next);
            }
            0x10 => {
                let w = merge_write(0, offset, width, value);
                let set_bits = w & 0xFFFF;
                let reset_bits = (w >> 16) & 0xFFFF;
                // Per RM0008, if both BSy and BRy are set, set takes priority over reset.
                self.apply_odr_change((self.odr & !reset_bits) | set_bits);
            }
            0x14 => {
                let w = merge_write(0, offset, width, value);
                self.apply_odr_change(self.odr & !(w & 0xFFFF));
            }
            0x18 => self.lckr = merge_write(self.lckr, offset, width, value),
            _ => {}
        }
    }

    fn poll_external(&mut self, ctx: &mut SimContext<'_>) {
        let cur = self.input_mask.lock().map(|m| *m).unwrap_or(0);
        let diff = cur ^ self.last_input_mask;
        if diff == 0 {
            return;
        }
        self.last_input_mask = cur;
        if let Some(exti) = &self.exti {
            for pin in 0..16u8 {
                if (diff & (1u16 << pin)) != 0 {
                    let rising = (cur & (1u16 << pin)) != 0;
                    if let Some(irq) = exti.trigger_edge(pin, rising) {
                        ctx.raise_irq(irq);
                    }
                }
            }
        }
    }

    fn reset(&mut self) {
        self.crl = 0x4444_4444;
        self.crh = 0x4444_4444;
        self.odr = 0;
        self.lckr = 0;
        self.last_input_mask = self.input_mask.lock().map(|m| *m).unwrap_or(0);
    }
}
