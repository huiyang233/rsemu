//! Generic shared-ownership wrapper for attaching one peripheral to multiple buses.

use rsemu_core::{
    AccessWidth, AnalogSource, FrameUpdate, GpioListener, I2cSlave, ParallelDevice, SpiSlave,
    UartDevice,
};
use std::sync::{Arc, Mutex, MutexGuard};

/// Thread-safe shared wrapper around `Arc<Mutex<T>>` forwarding all `rsemu-core` bus traits.
///
/// This lets a single device instance (for example an `St7789`) be registered on
/// both an SPI bus and one or more GPIO pin listeners without boilerplate adapters.
#[derive(Debug)]
pub struct SharedDevice<T> {
    inner: Arc<Mutex<T>>,
}

impl<T> Clone for SharedDevice<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> SharedDevice<T> {
    /// Wraps a peripheral value in a new `Arc<Mutex<T>>`.
    pub fn new(device: T) -> Self {
        Self {
            inner: Arc::new(Mutex::new(device)),
        }
    }

    /// Wraps an existing `Arc<Mutex<T>>`.
    pub fn from_arc(inner: Arc<Mutex<T>>) -> Self {
        Self { inner }
    }

    /// Returns a reference to the underlying `Arc<Mutex<T>>`.
    pub fn inner(&self) -> &Arc<Mutex<T>> {
        &self.inner
    }

    /// Acquires the inner mutex guard, returning `None` if poisoned.
    pub fn lock(&self) -> Option<MutexGuard<'_, T>> {
        self.inner.lock().ok()
    }
}

impl<T: SpiSlave> SpiSlave for SharedDevice<T> {
    fn transfer(&mut self, mosi: u8) -> u8 {
        self.lock().map_or(0, |mut d| d.transfer(mosi))
    }

    fn chip_select(&mut self, active: bool) {
        if let Some(mut d) = self.lock() {
            d.chip_select(active);
        }
    }

    fn reset(&mut self) {
        if let Some(mut d) = self.lock() {
            d.reset();
        }
    }

    fn poll_frame(&mut self) -> Option<FrameUpdate> {
        self.lock()?.poll_frame()
    }

    fn gpio_pin_changed(&mut self, port: char, pin: u8, high: bool) {
        if let Some(mut d) = self.lock() {
            d.gpio_pin_changed(port, pin, high);
        }
    }
}

impl<T: I2cSlave> I2cSlave for SharedDevice<T> {
    fn address(&mut self, addr7: u8, read: bool) -> bool {
        self.lock().is_some_and(|mut d| d.address(addr7, read))
    }

    fn write_byte(&mut self, data: u8) {
        if let Some(mut d) = self.lock() {
            d.write_byte(data);
        }
    }

    fn read_byte(&mut self) -> u8 {
        self.lock().map_or(0, |mut d| d.read_byte())
    }

    fn stop(&mut self) {
        if let Some(mut d) = self.lock() {
            d.stop();
        }
    }

    fn reset(&mut self) {
        if let Some(mut d) = self.lock() {
            d.reset();
        }
    }

    fn poll_frame(&mut self) -> Option<FrameUpdate> {
        self.lock()?.poll_frame()
    }
}

impl<T: UartDevice> UartDevice for SharedDevice<T> {
    fn on_tx(&mut self, byte: u8) {
        if let Some(mut d) = self.lock() {
            d.on_tx(byte);
        }
    }

    fn poll_rx(&mut self) -> Option<u8> {
        self.lock()?.poll_rx()
    }

    fn reset(&mut self) {
        if let Some(mut d) = self.lock() {
            d.reset();
        }
    }
}

impl<T: GpioListener> GpioListener for SharedDevice<T> {
    fn pin_changed(&mut self, port: char, pin: u8, high: bool) {
        if let Some(mut d) = self.lock() {
            d.pin_changed(port, pin, high);
        }
    }
}

impl<T: ParallelDevice> ParallelDevice for SharedDevice<T> {
    fn write(&mut self, addr: u32, data: u32, width: AccessWidth) {
        if let Some(mut d) = self.lock() {
            d.write(addr, data, width);
        }
    }

    fn read(&mut self, addr: u32, width: AccessWidth) -> u32 {
        self.lock().map_or(0, |mut d| d.read(addr, width))
    }

    fn reset(&mut self) {
        if let Some(mut d) = self.lock() {
            d.reset();
        }
    }

    fn poll_frame(&mut self) -> Option<FrameUpdate> {
        self.lock()?.poll_frame()
    }
}

impl<T: AnalogSource> AnalogSource for SharedDevice<T> {
    fn sample(&mut self, channel: u8) -> u16 {
        self.lock().map_or(0, |mut d| d.sample(channel))
    }
}
