//! ESP32-C3 GPIO Controller (`0x6000_4000`, size `0x1000`).
//!
//! Reference: ESP32-C3 TRM Chapter 5 (IO MUX and GPIO Matrix).
//! Supports GPIOs `0..=21`: `OUT`/`W1TS`/`W1TC`, `ENABLE`/`W1TS`/`W1TC`, `IN`,
//! `STATUS`/`W1TS`/`W1TC`, `PINn` (`0x74 + 4*n`), `GpioListener` dispatch, and input injection.

use std::sync::{Arc, Mutex};

use rsemu_core::{AccessWidth, GpioListener, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

const NUM_PINS: usize = 22;
const PIN_MASK: u32 = (1u32 << NUM_PINS) - 1;

/// Shared handle to inject external GPIO pin levels into `Esp32C3Gpio`.
#[derive(Debug, Clone)]
pub struct Esp32GpioInputHandle(pub Arc<Mutex<u32>>);

impl Esp32GpioInputHandle {
    /// Drives GPIO pin `0..22` high or low externally.
    pub fn set_pin(&self, pin: u8, high: bool) {
        if usize::from(pin) >= NUM_PINS {
            return;
        }
        if let Ok(mut mask) = self.0.lock() {
            if high {
                *mask |= 1u32 << pin;
            } else {
                *mask &= !(1u32 << pin);
            }
        }
    }
}

/// ESP32-C3 GPIO peripheral.
pub struct Esp32C3Gpio {
    name: String,
    irq_source: Option<u32>,
    out: u32,
    enable: u32,
    status: u32,
    pins: [u32; NUM_PINS],
    input_mask: Arc<Mutex<u32>>,
    listeners: Vec<(Option<u8>, Box<dyn GpioListener>)>,
}

impl Esp32C3Gpio {
    /// Creates a new ESP32-C3 GPIO peripheral instance.
    pub fn new(name: impl Into<String>, irq_source: Option<u32>) -> Self {
        Self {
            name: name.into(),
            irq_source,
            out: 0,
            enable: 0,
            status: 0,
            pins: [0; NUM_PINS],
            input_mask: Arc::new(Mutex::new(0)),
            listeners: Vec::new(),
        }
    }

    /// Returns a handle for injecting external pin states.
    pub fn input_handle(&self) -> Esp32GpioInputHandle {
        Esp32GpioInputHandle(Arc::clone(&self.input_mask))
    }

    /// Registers a `GpioListener` for a specific pin or all pins (`None`).
    pub fn add_listener(&mut self, pin: Option<u8>, listener: Box<dyn GpioListener>) {
        self.listeners.push((pin, listener));
    }

    fn apply_out(&mut self, next: u32) {
        let next = next & PIN_MASK;
        let diff = self.out ^ next;
        self.out = next;
        if diff == 0 {
            return;
        }
        for pin in 0..NUM_PINS as u8 {
            if (diff & (1u32 << pin)) != 0 {
                let high = (next & (1u32 << pin)) != 0;
                for (filter, listener) in &mut self.listeners {
                    if filter.is_none() || *filter == Some(pin) {
                        listener.pin_changed('0', pin, high);
                    }
                }
            }
        }
    }
}

impl MmioPeripheral for Esp32C3Gpio {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x04 => self.out,
            0x20 => self.enable,
            0x3C => {
                let ext = self.input_mask.lock().map(|m| *m).unwrap_or(0) & PIN_MASK;
                (self.out & self.enable) | (ext & !self.enable)
            }
            0x44 => self.status,
            0x74..=0xC8 => {
                let idx = ((reg - 0x74) / 4) as usize;
                self.pins.get(idx).copied().unwrap_or(0)
            }
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let w = merge_write(0, offset, width, value);
        match reg {
            0x04 => self.apply_out(merge_write(self.out, offset, width, value)),
            0x08 => self.apply_out(self.out | w),
            0x0C => self.apply_out(self.out & !w),
            0x20 => self.enable = merge_write(self.enable, offset, width, value) & PIN_MASK,
            0x24 => self.enable = (self.enable | w) & PIN_MASK,
            0x28 => self.enable &= !w,
            0x44 => self.status = merge_write(self.status, offset, width, value) & PIN_MASK,
            0x48 => {
                self.status = (self.status | w) & PIN_MASK;
                if self.status != 0
                    && let Some(src) = self.irq_source
                {
                    ctx.raise_irq(src);
                }
            }
            0x4C => {
                self.status &= !w;
                if self.status == 0
                    && let Some(src) = self.irq_source
                {
                    ctx.lower_irq(src);
                }
            }
            0x74..=0xC8 => {
                let idx = ((reg - 0x74) / 4) as usize;
                if let Some(slot) = self.pins.get_mut(idx) {
                    *slot = merge_write(*slot, offset, width, value);
                }
            }
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.out = 0;
        self.enable = 0;
        self.status = 0;
        self.pins = [0; NUM_PINS];
    }
}
