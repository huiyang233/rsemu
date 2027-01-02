//! Generic virtual RF air medium (`RfMedium`) and SPI radio transceiver models.
//!
//! All radio transceivers (e.g. `Nrf24l01`, and future `Sx1280` / `Sx1262` / `Cc2500`)
//! implement `rsemu-core` bus traits (`SpiSlave`, `GpioListener`) and share a single
//! vendor-agnostic [`RfMedium`] representing the wireless air space.

pub mod medium;
pub mod nrf24l01;
pub mod sx126x;
pub mod sx1280;
pub mod transparent;

pub use medium::{
    RfCaptureOutcome, RfCaptureRecord, RfMedium, RfMediumConfig, RfMediumStats, RfModulation,
    RfPacket, RfPosition,
};
pub use nrf24l01::{Nrf24Config, Nrf24Handle, Nrf24l01};
pub use sx126x::{Sx1262, Sx1262Config, Sx1262Handle};
pub use sx1280::{Sx1280, Sx1280Config, Sx1280Handle};
pub use transparent::{TransparentRadio, TransparentRadioConfig};
