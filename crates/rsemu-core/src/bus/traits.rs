use crate::bus::access::{AccessWidth, CanFrame};
use crate::time::SimTimePs;

// ---------------------------------------------------------------------------
// Bus device traits — each bus type has its own trait reflecting its protocol
// ---------------------------------------------------------------------------

/// A display frame update, produced by poll_frame().
#[derive(Debug, Clone)]
pub struct FrameUpdate {
    pub width: u16,
    pub height: u16,
    pub pixels: Vec<u32>, // Little-endian RGBA ([R, G, B, A]), row-major
}

/// SPI slave device — reflects full-duplex transfer timing.
pub trait SpiSlave: Send {
    /// SPI transfer: master sends `mosi`, slave returns `miso` synchronously.
    fn transfer(&mut self, mosi: u8) -> u8;

    /// CS (chip select) line changed.
    fn chip_select(&mut self, active: bool);

    /// Device reset.
    fn reset(&mut self);

    /// Optional: poll for a new display frame. Default returns None.
    fn poll_frame(&mut self) -> Option<FrameUpdate> {
        None
    }

    /// Optional: GPIO pin change on this device (e.g., DC/RS pin).
    /// Default does nothing. Devices that listen to GPIO pins override this.
    fn gpio_pin_changed(&mut self, _port: char, _pin: u8, _high: bool) {}

    /// Returns `true` when this slave tracks chip-select externally via a dedicated
    /// GPIO `CSN` listener, telling SPI controllers not to auto-deassert CS between
    /// back-to-back host transactions.
    fn uses_manual_cs(&self) -> bool {
        false
    }
}

/// I2C slave device — reflects START / address / read-write / STOP timing.
pub trait I2cSlave: Send {
    /// After START, bus sends 7-bit address + R/W direction.
    /// Return `true` to ACK (address matched).
    /// `addr7` range: 0x00..=0x7F.
    fn address(&mut self, addr7: u8, read: bool) -> bool;

    /// Master write mode: one byte received from bus.
    fn write_byte(&mut self, data: u8);

    /// Master read mode: device provides one byte to bus.
    fn read_byte(&mut self) -> u8;

    /// STOP condition.
    fn stop(&mut self);

    /// Device reset.
    fn reset(&mut self);

    /// Optional: poll for a new display frame. Default returns None.
    fn poll_frame(&mut self) -> Option<FrameUpdate> {
        None
    }
}

/// UART device — bidirectional, asynchronous.
pub trait UartDevice: Send {
    /// MCU TX: firmware wrote a byte to DR.
    fn on_tx(&mut self, byte: u8);

    /// MCU RX: firmware reads DR. Device returns a byte from its internal buffer,
    /// or `None` if empty (bus will not set RXNE).
    fn poll_rx(&mut self) -> Option<u8>;

    /// Device reset.
    fn reset(&mut self);
}

/// Parallel bus device (FSMC / memory-mapped LCD).
pub trait ParallelDevice: Send {
    fn write(&mut self, addr: u32, data: u32, width: AccessWidth);
    fn read(&mut self, addr: u32, width: AccessWidth) -> u32;
    fn reset(&mut self);

    /// Optional: poll for a new display frame. Default returns None.
    fn poll_frame(&mut self) -> Option<FrameUpdate> {
        None
    }
}

/// GPIO pin-change listener (for DC/RS control lines, LEDs, buttons, etc.).
pub trait GpioListener: Send {
    fn pin_changed(&mut self, port: char, pin: u8, high: bool);
}

/// Analog signal source (ADC input).
pub trait AnalogSource: Send {
    /// Sample a channel, return 0-4095 (12-bit).
    fn sample(&mut self, channel: u8) -> u16;
}

/// Analog signal sink (DAC output).
pub trait AnalogSink: Send {
    /// DAC output on a channel.
    fn output(&mut self, channel: u8, value: u16);
}

/// CAN node (stub).
pub trait CanNode: Send {
    fn receive_frame(&mut self, frame: &CanFrame);
    fn poll_tx(&mut self) -> Option<CanFrame>;
}

/// USB device (stub).
pub trait UsbDevice: Send {
    fn setup_packet(&mut self, pkt: &[u8]);
    fn data_in(&mut self, endpoint: u8, data: &[u8]);
    fn poll_data_out(&mut self, endpoint: u8) -> Option<Vec<u8>>;
}

/// Raw 802.11 frame delivered from a virtual wireless medium to an on-chip Wi-Fi MAC.
#[derive(Debug, Clone)]
pub struct WifiRxFrame {
    /// Raw 802.11 MAC frame bytes (excluding FCS unless explicitly included).
    pub data: Vec<u8>,
    /// Simulated RSSI in dBm (e.g., -45).
    pub rssi: i8,
    /// 2.4 GHz Wi-Fi channel number (1..=14).
    pub channel: u8,
}

/// Virtual 802.11 wireless medium attached to an on-chip Wi-Fi MAC peripheral.
pub trait WifiMedium: Send {
    /// Called when the MCU MAC transmits an 802.11 frame on `channel`.
    fn tx_frame(&mut self, channel: u8, frame: &[u8]);
    /// Polls for the next inbound 802.11 frame ready at `now_ps` (also drives virtual AP beacons / timers).
    fn poll_rx(&mut self, now_ps: SimTimePs) -> Option<WifiRxFrame>;
    /// Notifies the medium that the MCU radio tuned to `channel`.
    fn set_channel(&mut self, _channel: u8) {}
    /// Notifies the medium of the MCU's active station/AP MAC address.
    fn set_mac(&mut self, _mac: [u8; 6]) {}
    /// Resets medium state on MCU reset.
    fn reset(&mut self) {}
}

/// Shared inter-machine communication medium synchronized with [`crate::MultiMachine`].
///
/// Media such as cross-linked UARTs, virtual RF channels, CAN buses, or multi-STA Wi-Fi
/// switches implement this trait so `MultiMachine` can advance their virtual time and
/// query the earliest pending delivery timestamp when all nodes are sleeping in `WFI`.
pub trait LinkMedium: Send {
    /// Notifies the medium of the current synchronized global virtual time.
    fn sync_time(&mut self, _now_ps: SimTimePs) {}

    /// Returns the earliest virtual timestamp at which a pending in-flight message
    /// becomes deliverable, if any. Used for global `WFI` fast-forwarding.
    fn next_delivery_ps(&self) -> Option<SimTimePs> {
        None
    }

    /// Resets any queued in-flight data and internal medium state.
    fn reset(&mut self) {}
}
