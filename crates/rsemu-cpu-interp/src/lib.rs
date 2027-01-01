//! Pure-Rust, WASM-compatible high-performance CPU backends for ARM Cortex-M and RISC-V RV32.
//!
//! Designed around a 2-level 4 KB fast page table (`FastMem`) and flat-arena pre-decoded
//! basic-block caches so both native and `wasm32-unknown-unknown` builds run with minimal
//! per-instruction overhead and zero `unsafe` code.

pub mod arm_m;
pub mod fast_mem;
pub mod riscv32;
pub mod xtensa;

pub use arm_m::{ArmMProfile, InterpArmM};
pub use fast_mem::{FastMem, FastStore};
pub use riscv32::{InterpRiscv32, Riscv32Profile};
pub use xtensa::{InterpXtensa, XtensaProfile};
