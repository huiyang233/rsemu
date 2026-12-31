//! Unicorn-engine CPU execution backends implementing `rsemu_core::CpuBackend`.
//!
//! Supports:
//! - ARM Cortex-M family (`CortexM0`, `CortexM0Plus`, `CortexM3`, `CortexM4`, `CortexM7`, `CortexM33`)
//! - RISC-V RV32 (`Rv32Imc`, `Rv32Imac`) for chips such as ESP32-C3 / ESP32-C6

pub mod arm_m;
pub mod hook_bridge;
pub mod riscv32;

pub use arm_m::{ArmMProfile, UnicornArmM};
pub use riscv32::{Riscv32Profile, UnicornRiscv32};
