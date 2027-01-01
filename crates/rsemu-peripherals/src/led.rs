//! Indicator LED peripheral driven by a GPIO pin.

use crate::PinMapping;
use rsemu_core::GpioListener;
use std::sync::{Arc, Mutex};
use tracing::trace;

/// Thread-safe read handle for querying an [`Led`]'s current illuminated state.
#[derive(Debug, Clone)]
pub struct LedHandle {
    on: Arc<Mutex<bool>>,
}

impl LedHandle {
    /// Returns `true` if the LED is currently illuminated.
    pub fn is_on(&self) -> bool {
        self.on.lock().map(|v| *v).unwrap_or(false)
    }
}

/// Indicator LED wired to a single GPIO output pin.
pub struct Led {
    id: String,
    pin: PinMapping,
    port_upper: Option<char>,
    active_low: bool,
    level_high: bool,
    last_on: Option<bool>,
    on_state: Arc<Mutex<bool>>,
    #[allow(clippy::type_complexity)]
    on_change: Option<Box<dyn FnMut(&str, bool) + Send>>,
}

impl std::fmt::Debug for Led {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Led")
            .field("id", &self.id)
            .field("pin", &self.pin)
            .field("active_low", &self.active_low)
            .field("level_high", &self.level_high)
            .field("last_on", &self.last_on)
            .finish()
    }
}

impl Led {
    /// Creates a new LED bound to `pin`.
    ///
    /// Initial pin level defaults to high (`true`), so an `active_low` LED
    /// starts off and an active-high LED starts on.
    pub fn new(id: String, pin: PinMapping, active_low: bool) -> Self {
        let port_upper = pin.normalized_port();
        let initial_on = !active_low;
        Self {
            id,
            pin,
            port_upper,
            active_low,
            level_high: true,
            last_on: None,
            on_state: Arc::new(Mutex::new(initial_on)),
            on_change: None,
        }
    }

    /// Attaches a callback invoked whenever the LED state transitions: `cb(id, on)`.
    #[allow(clippy::type_complexity)]
    pub fn with_callback(mut self, cb: Box<dyn FnMut(&str, bool) + Send>) -> Self {
        self.on_change = Some(cb);
        self
    }

    /// Returns a cloneable handle for reading the LED state from UI or tests.
    pub fn handle(&self) -> LedHandle {
        LedHandle {
            on: Arc::clone(&self.on_state),
        }
    }

    /// Returns `true` if the LED is currently illuminated.
    pub fn is_on(&self) -> bool {
        if self.active_low {
            !self.level_high
        } else {
            self.level_high
        }
    }

    /// Returns the LED identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the GPIO pin mapping driving this LED.
    pub fn pin(&self) -> &PinMapping {
        &self.pin
    }

    fn update_level(&mut self, high: bool) {
        self.level_high = high;
        let on = self.is_on();
        if let Ok(mut slot) = self.on_state.lock() {
            *slot = on;
        }
        if self.last_on == Some(on) {
            return;
        }
        self.last_on = Some(on);
        let state = if on { "on" } else { "off" };
        trace!(
            "led.{} = {} (P{}{})",
            self.id,
            state,
            self.port_upper.unwrap_or('?'),
            self.pin.pin
        );
        if let Some(cb) = &mut self.on_change {
            cb(&self.id, on);
        }
    }
}

impl GpioListener for Led {
    fn pin_changed(&mut self, port: char, pin: u8, high: bool) {
        if self.port_upper == Some(port.to_ascii_uppercase()) && pin == self.pin.pin {
            self.update_level(high);
        }
    }
}
