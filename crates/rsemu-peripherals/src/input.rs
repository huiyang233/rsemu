//! Interactive board input peripherals: push button and analog potentiometer.

use crate::PinMapping;
use rsemu_core::AnalogSource;
use std::sync::{Arc, Mutex};

/// Maximum 12-bit ADC sample value.
pub const ADC_12BIT_MAX: u16 = 4095;

// ---------------------------------------------------------------------------
// Button
// ---------------------------------------------------------------------------

/// Momentary push button connected to a GPIO input pin.
#[derive(Debug, Clone)]
pub struct Button {
    id: String,
    pin: PinMapping,
    active_low: bool,
    pressed: bool,
}

impl Button {
    /// Creates a new button in the released state.
    ///
    /// When `active_low` is `true` (internal/external pull-up), the idle logic
    /// level is high (`true`) and pressing pulls the pin low (`false`).
    pub fn new(id: impl Into<String>, pin: PinMapping, active_low: bool) -> Self {
        Self {
            id: id.into(),
            pin,
            active_low,
            pressed: false,
        }
    }

    /// Returns the button identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the GPIO pin mapping for this button.
    pub fn pin(&self) -> &PinMapping {
        &self.pin
    }

    /// Returns `true` if pressing the button drives the pin LOW.
    pub fn is_active_low(&self) -> bool {
        self.active_low
    }

    /// Returns `true` if the button is currently pressed.
    pub fn is_pressed(&self) -> bool {
        self.pressed
    }

    /// Presses the button.
    pub fn press(&mut self) {
        self.pressed = true;
    }

    /// Releases the button.
    pub fn release(&mut self) {
        self.pressed = false;
    }

    /// Sets the pressed state explicitly.
    pub fn set_pressed(&mut self, pressed: bool) {
        self.pressed = pressed;
    }

    /// Toggles the pressed state and returns the new state.
    pub fn toggle(&mut self) -> bool {
        self.pressed = !self.pressed;
        self.pressed
    }

    /// Returns the resulting electrical logic level (`true` = high, `false` = low).
    pub fn logic_level(&self) -> bool {
        self.active_low ^ self.pressed
    }
}

// ---------------------------------------------------------------------------
// Potentiometer
// ---------------------------------------------------------------------------

/// Thread-safe handle for adjusting a [`Potentiometer`]'s 12-bit value at runtime.
#[derive(Debug, Clone)]
pub struct PotentiometerHandle {
    channel: u8,
    value: Arc<Mutex<u16>>,
}

impl PotentiometerHandle {
    /// Sets the raw 12-bit value (clamped to `0..=4095`).
    pub fn set_value(&self, value: u16) {
        if let Ok(mut v) = self.value.lock() {
            *v = value.min(ADC_12BIT_MAX);
        }
    }

    /// Sets the value from a normalized ratio in `0.0..=1.0`.
    pub fn set_normalized(&self, ratio: f32) {
        let clamped = ratio.clamp(0.0, 1.0);
        let raw = (clamped * f32::from(ADC_12BIT_MAX)).round() as u16;
        self.set_value(raw);
    }

    /// Returns the current 12-bit value (`0..=4095`).
    pub fn value(&self) -> u16 {
        self.value.lock().map(|v| *v).unwrap_or(0)
    }

    /// Returns the ADC channel index assigned to this potentiometer.
    pub fn channel(&self) -> u8 {
        self.channel
    }
}

impl AnalogSource for PotentiometerHandle {
    fn sample(&mut self, channel: u8) -> u16 {
        if channel == self.channel {
            self.value()
        } else {
            0
        }
    }
}

/// Single-channel analog potentiometer implementing [`AnalogSource`].
#[derive(Debug, Clone)]
pub struct Potentiometer {
    id: String,
    pin: PinMapping,
    handle: PotentiometerHandle,
}

impl Potentiometer {
    /// Creates a new potentiometer bound to `pin` and ADC `channel`, starting at `0`.
    pub fn new(id: impl Into<String>, pin: PinMapping, channel: u8) -> Self {
        Self {
            id: id.into(),
            pin,
            handle: PotentiometerHandle {
                channel,
                value: Arc::new(Mutex::new(0)),
            },
        }
    }

    /// Returns a cloneable handle sharing this potentiometer's value.
    pub fn handle(&self) -> PotentiometerHandle {
        self.handle.clone()
    }

    /// Returns the potentiometer identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the GPIO pin mapping for this potentiometer.
    pub fn pin(&self) -> &PinMapping {
        &self.pin
    }

    /// Returns the ADC channel index assigned to this potentiometer.
    pub fn channel(&self) -> u8 {
        self.handle.channel()
    }

    /// Sets the raw 12-bit value (clamped to `0..=4095`).
    pub fn set_value(&self, value: u16) {
        self.handle.set_value(value);
    }

    /// Sets the value from a normalized ratio in `0.0..=1.0`.
    pub fn set_normalized(&self, ratio: f32) {
        self.handle.set_normalized(ratio);
    }

    /// Returns the current 12-bit value (`0..=4095`).
    pub fn value(&self) -> u16 {
        self.handle.value()
    }
}

impl AnalogSource for Potentiometer {
    fn sample(&mut self, channel: u8) -> u16 {
        self.handle.sample(channel)
    }
}
