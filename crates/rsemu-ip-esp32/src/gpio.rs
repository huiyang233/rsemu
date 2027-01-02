//! ESP32 GPIO Controller (supports ESP32-C2/C3/C5/C6/C61/H2/P4/S31, up to 64 pins).
//!
//! References:
//! - V1 layout (C2/C3/C6/H2/P4): ESP32-C3 TRM Chapter 5 (IO MUX and GPIO Matrix).
//!   - Bank 0 (pins 0..=31): `0x04` OUT / `0x08` W1TS / `0x0C` W1TC, `0x20` ENABLE / `0x24` W1TS /
//!     `0x28` W1TC, `0x3C` IN, `0x44` STATUS / `0x48` W1TS / `0x4C` W1TC, `0x5C` PCPU_INT.
//!   - Bank 1 (pins 32..=63): `0x10` OUT1 / `0x14` W1TS / `0x18` W1TC, `0x2C` ENABLE1 / `0x30` W1TS /
//!     `0x34` W1TC, `0x40` IN1, `0x50` STATUS1 / `0x54` W1TS / `0x58` W1TC, `0x68` PCPU_INT1.
//!   - Per-pin config: `0x74 + 4 * n` (`PINn`, `INT_TYPE` bits 9:7, `INT_ENA` bits 17:13).
//! - V2 layout (C5/C61/S31): `esp32c5-0.3.0/src/gpio.rs` & `esp32c61-0.4.0/src/gpio.rs`.
//!   - Bank 0 (pins 0..=31): `0x04` OUT / `0x08` W1TS / `0x0C` W1TC, `0x34` ENABLE / `0x38` W1TS /
//!     `0x3C` W1TC, `0x64` IN, `0x74` STATUS / `0x78` W1TS / `0x7C` W1TC, `0xA4` PCPU_INT.
//!   - Bank 1 (pins 32..=63): `0x10` OUT1 / `0x14` W1TS / `0x18` W1TC, `0x40` ENABLE1 / `0x44` W1TS /
//!     `0x48` W1TC, `0x68` IN1, `0x80` STATUS1 / `0x84` W1TS / `0x88` W1TC, `0xAC` PCPU_INT1.
//!   - Per-pin config: `0xD4 + 4 * n` (`PINn`, `INT_TYPE` bits 9:7, `INT_ENA` bits 17:13).

use std::sync::{Arc, Mutex};

use rsemu_core::{AccessWidth, GpioListener, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

const DEFAULT_NUM_PINS: usize = 22;
const MAX_PINS: usize = 64;

/// Register offset layout variant for ESP32 GPIO controllers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Esp32GpioLayout {
    /// Classic layout used on ESP32-C2/C3/C6/H2/P4/S3 (`IN` @ `0x3C`, `PIN0` @ `0x74`).
    #[default]
    V1,
    /// Shifted layout used on ESP32-C5/C61/S31 (`IN` @ `0x64`, `PIN0` @ `0xD4`).
    V2,
}

#[derive(Debug, Clone, Copy)]
struct GpioOffsets {
    enable: u64,
    enable_w1ts: u64,
    enable_w1tc: u64,
    enable1: u64,
    enable1_w1ts: u64,
    enable1_w1tc: u64,
    in0: u64,
    in1: u64,
    status: u64,
    status_w1ts: u64,
    status_w1tc: u64,
    status1: u64,
    status1_w1ts: u64,
    status1_w1tc: u64,
    pcpu_int: u64,
    pcpu_int1: u64,
    pin_base: u64,
}

impl Esp32GpioLayout {
    const fn offsets(self) -> GpioOffsets {
        match self {
            Self::V1 => GpioOffsets {
                enable: 0x20,
                enable_w1ts: 0x24,
                enable_w1tc: 0x28,
                enable1: 0x2C,
                enable1_w1ts: 0x30,
                enable1_w1tc: 0x34,
                in0: 0x3C,
                in1: 0x40,
                status: 0x44,
                status_w1ts: 0x48,
                status_w1tc: 0x4C,
                status1: 0x50,
                status1_w1ts: 0x54,
                status1_w1tc: 0x58,
                pcpu_int: 0x5C,
                pcpu_int1: 0x68,
                pin_base: 0x74,
            },
            Self::V2 => GpioOffsets {
                enable: 0x34,
                enable_w1ts: 0x38,
                enable_w1tc: 0x3C,
                enable1: 0x40,
                enable1_w1ts: 0x44,
                enable1_w1tc: 0x48,
                in0: 0x64,
                in1: 0x68,
                status: 0x74,
                status_w1ts: 0x78,
                status_w1tc: 0x7C,
                status1: 0x80,
                status1_w1ts: 0x84,
                status1_w1tc: 0x88,
                pcpu_int: 0xA4,
                pcpu_int1: 0xAC,
                pin_base: 0xD4,
            },
        }
    }
}

fn pin_mask_for(num_pins: usize) -> u64 {
    if num_pins >= 64 {
        u64::MAX
    } else {
        (1u64 << num_pins) - 1
    }
}

/// Shared handle to inject external GPIO pin levels into `Esp32C3Gpio`.
#[derive(Debug, Clone)]
pub struct Esp32GpioInputHandle {
    mask: Arc<Mutex<u64>>,
    num_pins: usize,
}

impl Esp32GpioInputHandle {
    /// Drives GPIO pin `0..num_pins` high or low externally.
    pub fn set_pin(&self, pin: u8, high: bool) {
        if usize::from(pin) >= self.num_pins {
            return;
        }
        if let Ok(mut mask) = self.mask.lock() {
            if high {
                *mask |= 1u64 << pin;
            } else {
                *mask &= !(1u64 << pin);
            }
        }
    }

    /// Reads the current external input pin mask.
    pub fn get_mask(&self) -> u64 {
        self.mask.lock().map(|m| *m).unwrap_or(0)
    }
}

/// ESP32 RISC-V GPIO peripheral (configurable pin count up to 64 and V1/V2 register layouts).
pub struct Esp32C3Gpio {
    name: String,
    irq_source: Option<u32>,
    layout: Esp32GpioLayout,
    num_pins: usize,
    pin_mask: u64,
    out: u64,
    enable: u64,
    status: u64,
    pins: Vec<u32>,
    input_mask: Arc<Mutex<u64>>,
    last_input_mask: u64,
    listeners: Vec<(Option<u8>, Box<dyn GpioListener>)>,
}

impl Esp32C3Gpio {
    /// Creates a new ESP32-C3 GPIO peripheral instance with default 22 pins (`0..=21`).
    pub fn new(name: impl Into<String>, irq_source: Option<u32>) -> Self {
        Self::with_num_pins(name, irq_source, DEFAULT_NUM_PINS)
    }

    /// Creates a new ESP32 GPIO peripheral instance with `num_pins` (`1..=64`).
    pub fn with_num_pins(
        name: impl Into<String>,
        irq_source: Option<u32>,
        num_pins: usize,
    ) -> Self {
        let count = num_pins.clamp(1, MAX_PINS);
        Self {
            name: name.into(),
            irq_source,
            layout: Esp32GpioLayout::V1,
            num_pins: count,
            pin_mask: pin_mask_for(count),
            out: 0,
            enable: 0,
            status: 0,
            pins: vec![0; count],
            input_mask: Arc::new(Mutex::new(0)),
            last_input_mask: 0,
            listeners: Vec::new(),
        }
    }

    /// Selects the register offset layout (`V1` for C2/C3/C6/H2/P4, `V2` for C5/C61/S31).
    pub fn with_layout(mut self, layout: Esp32GpioLayout) -> Self {
        self.layout = layout;
        self
    }

    /// Returns a handle for injecting external pin states.
    pub fn input_handle(&self) -> Esp32GpioInputHandle {
        Esp32GpioInputHandle {
            mask: Arc::clone(&self.input_mask),
            num_pins: self.num_pins,
        }
    }

    /// Registers a `GpioListener` for a specific pin or all pins (`None`).
    pub fn add_listener(&mut self, pin: Option<u8>, listener: Box<dyn GpioListener>) {
        self.listeners.push((pin, listener));
    }

    fn apply_out(&mut self, next: u64) {
        let next = next & self.pin_mask;
        let diff = self.out ^ next;
        self.out = next;
        if diff == 0 {
            return;
        }
        for pin in 0..self.num_pins as u8 {
            let bit = 1u64 << pin;
            if (diff & bit) != 0 {
                let high = (next & bit) != 0;
                for (filter, listener) in &mut self.listeners {
                    if filter.is_none() || *filter == Some(pin) {
                        listener.pin_changed('0', pin, high);
                    }
                }
            }
        }
    }

    fn update_status_irq(&self, ctx: &mut SimContext<'_>) {
        if let Some(src) = self.irq_source {
            if self.status != 0 {
                ctx.raise_irq(src);
            } else {
                ctx.lower_irq(src);
            }
        }
    }

    fn effective_in(&self) -> u64 {
        let ext = self.input_mask.lock().map(|m| *m).unwrap_or(0) & self.pin_mask;
        (self.out & self.enable) | (ext & !self.enable)
    }
}

impl MmioPeripheral for Esp32C3Gpio {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let off = self.layout.offsets();
        let pin_end = off.pin_base + (self.num_pins as u64) * 4;
        let word = match reg {
            0x04 => self.out as u32,
            0x10 => (self.out >> 32) as u32,
            r if r == off.enable => self.enable as u32,
            r if r == off.enable1 => (self.enable >> 32) as u32,
            r if r == off.in0 => self.effective_in() as u32,
            r if r == off.in1 => (self.effective_in() >> 32) as u32,
            r if r == off.status || r == off.pcpu_int => self.status as u32,
            r if r == off.status1 || r == off.pcpu_int1 => (self.status >> 32) as u32,
            r if (off.pin_base..pin_end).contains(&r) => {
                let idx = ((r - off.pin_base) / 4) as usize;
                self.pins.get(idx).copied().unwrap_or(0)
            }
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let w = merge_write(0, offset, width, value);
        let off = self.layout.offsets();
        let pin_end = off.pin_base + (self.num_pins as u64) * 4;
        match reg {
            0x04 => {
                let lo = merge_write(self.out as u32, offset, width, value);
                self.apply_out((self.out & !0xFFFF_FFFF) | u64::from(lo));
            }
            0x08 => self.apply_out(self.out | u64::from(w)),
            0x0C => self.apply_out(self.out & !u64::from(w)),
            0x10 => {
                let hi = merge_write((self.out >> 32) as u32, offset, width, value);
                self.apply_out((self.out & 0xFFFF_FFFF) | (u64::from(hi) << 32));
            }
            0x14 => self.apply_out(self.out | (u64::from(w) << 32)),
            0x18 => self.apply_out(self.out & !(u64::from(w) << 32)),
            r if r == off.enable => {
                let lo = merge_write(self.enable as u32, offset, width, value);
                self.enable = ((self.enable & !0xFFFF_FFFF) | u64::from(lo)) & self.pin_mask;
            }
            r if r == off.enable_w1ts => self.enable = (self.enable | u64::from(w)) & self.pin_mask,
            r if r == off.enable_w1tc => self.enable &= !u64::from(w),
            r if r == off.enable1 => {
                let hi = merge_write((self.enable >> 32) as u32, offset, width, value);
                self.enable = ((self.enable & 0xFFFF_FFFF) | (u64::from(hi) << 32)) & self.pin_mask;
            }
            r if r == off.enable1_w1ts => {
                self.enable = (self.enable | (u64::from(w) << 32)) & self.pin_mask;
            }
            r if r == off.enable1_w1tc => self.enable &= !(u64::from(w) << 32),
            r if r == off.status => {
                let lo = merge_write(self.status as u32, offset, width, value);
                self.status = ((self.status & !0xFFFF_FFFF) | u64::from(lo)) & self.pin_mask;
                self.update_status_irq(ctx);
            }
            r if r == off.status_w1ts => {
                self.status = (self.status | u64::from(w)) & self.pin_mask;
                if self.status != 0 {
                    self.update_status_irq(ctx);
                }
            }
            r if r == off.status_w1tc => {
                self.status &= !u64::from(w);
                if self.status == 0 {
                    self.update_status_irq(ctx);
                }
            }
            r if r == off.status1 => {
                let hi = merge_write((self.status >> 32) as u32, offset, width, value);
                self.status = ((self.status & 0xFFFF_FFFF) | (u64::from(hi) << 32)) & self.pin_mask;
                self.update_status_irq(ctx);
            }
            r if r == off.status1_w1ts => {
                self.status = (self.status | (u64::from(w) << 32)) & self.pin_mask;
                if self.status != 0 {
                    self.update_status_irq(ctx);
                }
            }
            r if r == off.status1_w1tc => {
                self.status &= !(u64::from(w) << 32);
                if self.status == 0 {
                    self.update_status_irq(ctx);
                }
            }
            r if (off.pin_base..pin_end).contains(&r) => {
                let idx = ((r - off.pin_base) / 4) as usize;
                if let Some(slot) = self.pins.get_mut(idx) {
                    *slot = merge_write(*slot, offset, width, value);
                }
            }
            _ => {}
        }
    }

    fn poll_external(&mut self, ctx: &mut SimContext<'_>) {
        let cur = self.input_mask.lock().map(|m| *m).unwrap_or(0) & self.pin_mask;
        let diff = cur ^ self.last_input_mask;
        self.last_input_mask = cur;
        let prev_status = self.status;
        for (pin, &cfg) in self.pins.iter().enumerate() {
            let int_ena = (cfg >> 13) & 0x1F;
            if int_ena == 0 {
                continue;
            }
            let int_type = (cfg >> 7) & 0x7;
            let bit = 1u64 << pin;
            let changed = (diff & bit) != 0;
            let high = (cur & bit) != 0;
            let triggered = match int_type {
                1 => changed && high,  // rising edge
                2 => changed && !high, // falling edge
                3 => changed,          // any edge
                4 => !high,            // low level
                5 => high,             // high level
                _ => false,
            };
            if triggered {
                self.status |= bit;
            }
        }
        if self.status != prev_status
            && self.status != 0
            && let Some(src) = self.irq_source
        {
            ctx.raise_irq(src);
        }
    }

    fn reset(&mut self) {
        self.out = 0;
        self.enable = 0;
        self.status = 0;
        self.pins.fill(0);
        self.last_input_mask = self.input_mask.lock().map(|m| *m).unwrap_or(0) & self.pin_mask;
    }
}
