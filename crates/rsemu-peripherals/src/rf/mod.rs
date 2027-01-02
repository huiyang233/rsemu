//! Generic virtual RF air medium (`RfMedium`) and SPI radio transceiver models.
//!
//! All radio transceivers (e.g. `Nrf24l01`, and future `Sx1280` / `Sx1262` / `Cc2500`)
//! implement `rsemu-core` bus traits (`SpiSlave`, `GpioListener`) and share a single
//! vendor-agnostic [`RfMedium`] representing the wireless air space.

pub mod medium;
pub mod nrf24l01;

pub use medium::{RfMedium, RfMediumConfig, RfMediumStats, RfModulation, RfPacket};
pub use nrf24l01::{Nrf24Config, Nrf24Handle, Nrf24l01};
