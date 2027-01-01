//! Virtual bidirectional UART terminal device.

use rsemu_core::UartDevice;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Debug, Default)]
struct VirtualUartState {
    tx: Vec<u8>,
    rx: VecDeque<u8>,
}

/// Thread-safe handle for reading captured TX bytes and injecting RX bytes.
#[derive(Debug, Clone)]
pub struct VirtualUartHandle {
    state: Arc<Mutex<VirtualUartState>>,
}

impl VirtualUartHandle {
    /// Queues bytes for the MCU to receive on subsequent `poll_rx()` calls.
    pub fn push_rx(&self, bytes: &[u8]) {
        if let Ok(mut s) = self.state.lock() {
            s.rx.extend(bytes.iter().copied());
        }
    }

    /// Returns a copy of all captured TX bytes.
    pub fn tx_bytes(&self) -> Vec<u8> {
        self.state.lock().map(|s| s.tx.clone()).unwrap_or_default()
    }

    /// Returns all captured TX bytes decoded as lossy UTF-8.
    pub fn tx_string(&self) -> String {
        let bytes = self.tx_bytes();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Drains and returns all captured TX bytes.
    pub fn take_tx(&self) -> Vec<u8> {
        self.state
            .lock()
            .map(|mut s| std::mem::take(&mut s.tx))
            .unwrap_or_default()
    }

    /// Clears both TX capture buffer and pending RX queue.
    pub fn clear(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.tx.clear();
            s.rx.clear();
        }
    }

    /// Number of bytes waiting in the RX queue.
    pub fn rx_len(&self) -> usize {
        self.state.lock().map(|s| s.rx.len()).unwrap_or(0)
    }

    /// Number of bytes currently in the TX capture buffer.
    pub fn tx_len(&self) -> usize {
        self.state.lock().map(|s| s.tx.len()).unwrap_or(0)
    }
}

impl UartDevice for VirtualUartHandle {
    fn on_tx(&mut self, byte: u8) {
        if let Ok(mut s) = self.state.lock() {
            s.tx.push(byte);
        }
    }

    fn poll_rx(&mut self) -> Option<u8> {
        self.state.lock().ok()?.rx.pop_front()
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.rx.clear();
        }
    }
}

/// Virtual UART device implementing [`UartDevice`] with TX capture and RX FIFO.
#[derive(Debug, Clone)]
pub struct VirtualUart {
    handle: VirtualUartHandle,
}

impl Default for VirtualUart {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualUart {
    /// Creates a new empty virtual UART.
    pub fn new() -> Self {
        Self {
            handle: VirtualUartHandle {
                state: Arc::new(Mutex::new(VirtualUartState::default())),
            },
        }
    }

    /// Returns a cloneable handle sharing this UART's buffers.
    pub fn handle(&self) -> VirtualUartHandle {
        self.handle.clone()
    }

    /// Queues bytes for the MCU to receive.
    pub fn push_rx(&self, bytes: &[u8]) {
        self.handle.push_rx(bytes);
    }

    /// Returns a copy of all captured TX bytes.
    pub fn tx_bytes(&self) -> Vec<u8> {
        self.handle.tx_bytes()
    }

    /// Returns all captured TX bytes decoded as lossy UTF-8.
    pub fn tx_string(&self) -> String {
        self.handle.tx_string()
    }

    /// Drains and returns all captured TX bytes.
    pub fn take_tx(&self) -> Vec<u8> {
        self.handle.take_tx()
    }

    /// Clears both TX and RX buffers.
    pub fn clear(&self) {
        self.handle.clear();
    }
}

impl UartDevice for VirtualUart {
    fn on_tx(&mut self, byte: u8) {
        self.handle.on_tx(byte);
    }

    fn poll_rx(&mut self) -> Option<u8> {
        self.handle.poll_rx()
    }

    fn reset(&mut self) {
        self.handle.reset();
    }
}
