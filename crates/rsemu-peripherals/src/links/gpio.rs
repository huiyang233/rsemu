//! Directional GPIO wire connecting a source MCU output pin to a target MCU input pin.

use std::sync::{Arc, Mutex};

use rsemu_core::GpioListener;

/// Snapshot of activity observed on a [`GpioWire`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GpioWireStats {
    pub transitions: u64,
    pub last_level: Option<bool>,
}

type GpioSink = Arc<Mutex<Option<Box<dyn FnMut(bool) + Send>>>>;

/// Thread-safe handle for inspecting [`GpioWire`] state and attaching a downstream sink.
#[derive(Clone)]
pub struct GpioWireHandle {
    stats: Arc<Mutex<GpioWireStats>>,
    sink: GpioSink,
}

impl GpioWireHandle {
    /// Installs or replaces the target input callback invoked whenever the source pin changes.
    pub fn set_sink<F>(&self, sink: F)
    where
        F: FnMut(bool) + Send + 'static,
    {
        if let Ok(mut slot) = self.sink.lock() {
            *slot = Some(Box::new(sink));
        }
        // Propagate the last known level immediately if one was already driven before wiring.
        let last = self.stats.lock().ok().and_then(|s| s.last_level);
        if let Some(level) = last
            && let Ok(mut slot) = self.sink.lock()
            && let Some(cb) = slot.as_mut()
        {
            cb(level);
        }
    }

    /// Returns a snapshot of observed transitions and the latest driven level.
    pub fn stats(&self) -> GpioWireStats {
        self.stats.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

/// Virtual wire listening to a source GPIO pin and forwarding level changes to a target sink.
pub struct GpioWire {
    source_port: Option<char>,
    source_pin: u8,
    invert: bool,
    stats: Arc<Mutex<GpioWireStats>>,
    sink: GpioSink,
}

impl GpioWire {
    /// Creates a new GPIO wire listening on `(source_port, source_pin)`.
    /// Pass `source_port = None` to match any port character emitted by the bound peripheral.
    pub fn new(source_port: Option<char>, source_pin: u8, invert: bool) -> (Self, GpioWireHandle) {
        let stats = Arc::new(Mutex::new(GpioWireStats::default()));
        let sink: GpioSink = Arc::new(Mutex::new(None));
        let handle = GpioWireHandle {
            stats: stats.clone(),
            sink: sink.clone(),
        };
        let wire = Self {
            source_port: source_port.map(|c| c.to_ascii_uppercase()),
            source_pin,
            invert,
            stats,
            sink,
        };
        (wire, handle)
    }
}

impl GpioListener for GpioWire {
    fn pin_changed(&mut self, port: char, pin: u8, high: bool) {
        if pin != self.source_pin {
            return;
        }
        if let Some(expected) = self.source_port
            && port.to_ascii_uppercase() != expected
        {
            return;
        }
        let out_level = if self.invert { !high } else { high };
        if let Ok(mut s) = self.stats.lock() {
            s.transitions = s.transitions.saturating_add(1);
            s.last_level = Some(out_level);
        }
        if let Ok(mut slot) = self.sink.lock()
            && let Some(cb) = slot.as_mut()
        {
            cb(out_level);
        }
    }
}
