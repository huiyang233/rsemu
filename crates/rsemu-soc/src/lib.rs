//! Declarative SoC assembly layer (Layer 3).
//!
//! Reads a `SocConfig` JSON manifest (plus optional CMSIS SVD XML) and wires together a
//! `CpuBackend`, `InterruptController`, `AddressSpace`, clock tree, and vendor IP instances
//! into a ready-to-run `rsemu_core::SimMachine`.

pub mod builder;
pub mod schema;
pub mod topology;

pub use builder::{BoardDevices, BoardHandles, CpuEngine, SocBuilder};
pub use schema::{
    AliasConfig, BitBandConfig, FallbackRangeConfig, IntcConfig, MemoryRegionEntryConfig,
    SocArchConfig, SocConfig, SocPeripheralConfig,
};
pub use topology::{
    AssembledTopology, GpioEndpointRef, LinkConfig, LocalPinRef, NodeExpectation, RfEndpointRef,
    TopologyBuilder, TopologyConfig, TopologyNodeConfig, UartEndpointRef,
};
