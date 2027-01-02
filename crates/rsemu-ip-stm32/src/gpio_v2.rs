//! STM32 GPIO v2 IP block (STM32F0/F2/F3/F4/F7/G0/G4/L0/L4/H7/U5).
//!
//! Reference: STM32F4xx RM0090 Section 8.4, STM32G4xx RM0440 Section 9.4.
//! Register map:
//! - `0x00` MODER (RW)
//! - `0x04` OTYPER (RW)
//! - `0x08` OSPEEDR (RW)
//! - `0x0C` PUPDR (RW)
//! - `0x10` IDR (RO)
//! - `0x14` ODR (RW)
//! - `0x18` BSRR (WO) — bits[15:0] set, bits[31:16] reset
//! - `0x1C` LCKR (RW)
//! - `0x20` AFRL (RW)
//! - `0x24` AFRH (RW)
//! - `0x28` BRR (WO) — bits[15:0] reset

use std::sync::{Arc, Mutex};

use rsemu_core::{AccessWidth, GpioListener, MmioPeripheral, SimContext};

use crate::{ExtiHandle, GpioInputHandle, extract_read, merge_write};

/// STM32 v2 GPIO port peripheral.
pub struct Stm32GpioV2 {
    name: String,
    port: char,
    moder: u32,
    otyper: u32,
    ospeedr: u32,
    pupdr: u32,
    odr: u32,
    lckr: u32,
    afrl: u32,
    afrh: u32,
    input_mask: Arc<Mutex<u16>>,
    driven_mask: Arc<Mutex<u16>>,
    last_input_mask: u16,
    exti: Option<ExtiHandle>,
    listeners: Vec<(Option<u8>, Box<dyn GpioListener>)>,
}

impl Stm32GpioV2 {
    /// Creates a new GPIO v2 port instance.
    pub fn new(name: impl Into<String>, port: char) -> Self {
        Self {
            name: name.into(),
            port,
            moder: 0,
            otyper: 0,
            ospeedr: 0,
            pupdr: 0,
            odr: 0,
            lckr: 0,
            afrl: 0,
            afrh: 0,
            input_mask: Arc::new(Mutex::new(0)),
            driven_mask: Arc::new(Mutex::new(0)),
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
        GpioInputHandle::new(Arc::clone(&self.input_mask), Arc::clone(&self.driven_mask))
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

    fn pullup_mask(&self) -> u32 {
        let mut mask = 0u32;
        for pin in 0..16u32 {
            let pupd = (self.pupdr >> (pin * 2)) & 0x3;
            if pupd == 0b01 {
                mask |= 1u32 << pin;
            }
        }
        mask
    }

    fn output_mode_mask(&self) -> u32 {
        let mut mask = 0u32;
        for pin in 0..16u32 {
            let mode = (self.moder >> (pin * 2)) & 0x3;
            if mode == 0b01 {
                mask |= 1u32 << pin;
            }
        }
        mask
    }
}

impl MmioPeripheral for Stm32GpioV2 {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.moder,
            0x04 => self.otyper,
            0x08 => self.ospeedr,
            0x0C => self.pupdr,
            0x10 => {
                let ext = self.input_mask.lock().map(|m| u32::from(*m)).unwrap_or(0);
                let driven = self.driven_mask.lock().map(|m| u32::from(*m)).unwrap_or(0);
                let out_mask = self.output_mode_mask();
                let pullup = self.pullup_mask();
                let input_bits = (ext & driven) | (pullup & !driven);
                (self.odr & out_mask) | (input_bits & !out_mask)
            }
            0x14 => self.odr,
            0x1C => self.lckr,
            0x20 => self.afrl,
            0x24 => self.afrh,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x00 => self.moder = merge_write(self.moder, offset, width, value),
            0x04 => self.otyper = merge_write(self.otyper, offset, width, value) & 0xFFFF,
            0x08 => self.ospeedr = merge_write(self.ospeedr, offset, width, value),
            0x0C => self.pupdr = merge_write(self.pupdr, offset, width, value),
            0x14 => {
                let next = merge_write(self.odr, offset, width, value);
                self.apply_odr_change(next);
            }
            0x18 => {
                let w = merge_write(0, offset, width, value);
                let set_bits = w & 0xFFFF;
                let reset_bits = (w >> 16) & 0xFFFF;
                // Per RM0090, if both BSy and BRy are set, set takes priority over reset.
                self.apply_odr_change((self.odr & !reset_bits) | set_bits);
            }
            0x1C => self.lckr = merge_write(self.lckr, offset, width, value),
            0x20 => self.afrl = merge_write(self.afrl, offset, width, value),
            0x24 => self.afrh = merge_write(self.afrh, offset, width, value),
            0x28 => {
                let w = merge_write(0, offset, width, value);
                self.apply_odr_change(self.odr & !(w & 0xFFFF));
            }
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
        self.moder = 0;
        self.otyper = 0;
        self.ospeedr = 0;
        self.pupdr = 0;
        self.odr = 0;
        self.lckr = 0;
        self.afrl = 0;
        self.afrh = 0;
        self.last_input_mask = self.input_mask.lock().map(|m| *m).unwrap_or(0);
    }
}
