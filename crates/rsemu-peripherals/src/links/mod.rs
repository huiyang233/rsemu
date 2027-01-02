//! Inter-board virtual link media (UART cross-links, GPIO wires, etc.).
//!
//! All links operate strictly through `rsemu-core` bus traits (`UartDevice`,
//! `GpioListener`, `LinkMedium`) and remain vendor-agnostic and WASM-compatible.

pub mod can;
pub mod gpio;
pub mod uart;

pub use can::{CanBusConfig, CanBusEndpoint, CanBusStats, VirtualCanBus};
pub use gpio::{GpioWire, GpioWireHandle, GpioWireStats};
pub use uart::{UartCrossLink, UartLinkConfig, UartLinkEndpoint, UartLinkStats};
