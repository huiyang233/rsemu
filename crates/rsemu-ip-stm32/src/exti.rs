//! STM32 External Interrupt / Event Controller (EXTI).
//!
//! Reference: RM0008 Section 10.3 / RM0090 Section 12.3.
//! Register map:
//! - `0x00` IMR (RW)
//! - `0x04` EMR (RW)
//! - `0x08` RTSR (RW)
//! - `0x0C` FTSR (RW)
//! - `0x10` SWIER (RW)
//! - `0x14` PR (W1C)

use std::sync::{Arc, Mutex};

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

#[derive(Debug, Default)]
struct ExtiInner {
    imr: u32,
    emr: u32,
    rtsr: u32,
    ftsr: u32,
    pr: u32,
    irqs: [Option<u32>; 32],
}

/// Shared handle allowing GPIO or tests to trigger external edge events on EXTI lines.
#[derive(Debug, Clone)]
pub struct ExtiHandle {
    inner: Arc<Mutex<ExtiInner>>,
}

impl ExtiHandle {
    /// Injects an edge transition on EXTI line `line` (`0..32`), returning the NVIC IRQ to raise if enabled.
    pub fn trigger_edge(&self, line: u8, rising: bool) -> Option<u32> {
        let idx = line as usize;
        if idx >= 32 {
            return None;
        }
        let mut inner = self.inner.lock().ok()?;
        let bit = 1u32 << idx;
        let matched = if rising {
            (inner.rtsr & bit) != 0
        } else {
            (inner.ftsr & bit) != 0
        };
        if matched && (inner.imr & bit) != 0 {
            inner.pr |= bit;
            return inner.irqs[idx];
        }
        None
    }
}

/// STM32 EXTI peripheral.
pub struct Stm32Exti {
    name: String,
    inner: Arc<Mutex<ExtiInner>>,
}

impl Stm32Exti {
    /// Creates a new EXTI controller mapping lines to optional NVIC IRQ numbers.
    pub fn new(name: impl Into<String>, irqs: [Option<u32>; 32]) -> Self {
        Self {
            name: name.into(),
            inner: Arc::new(Mutex::new(ExtiInner {
                irqs,
                ..ExtiInner::default()
            })),
        }
    }

    /// Returns a standard STM32 EXTI line-to-IRQ table (lines 0..4, 5..9, 10..15).
    pub fn default_line_irqs() -> [Option<u32>; 32] {
        let mut irqs = [None; 32];
        irqs[0] = Some(6);
        irqs[1] = Some(7);
        irqs[2] = Some(8);
        irqs[3] = Some(9);
        irqs[4] = Some(10);
        for item in &mut irqs[5..=9] {
            *item = Some(23);
        }
        for item in &mut irqs[10..=15] {
            *item = Some(40);
        }
        irqs
    }

    /// Returns a handle for injecting external edge events.
    pub fn handle(&self) -> ExtiHandle {
        ExtiHandle {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl MmioPeripheral for Stm32Exti {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let Ok(inner) = self.inner.lock() else {
            return 0;
        };
        let reg = offset & !3;
        let word = match reg {
            0x00 => inner.imr,
            0x04 => inner.emr,
            0x08 => inner.rtsr,
            0x0C => inner.ftsr,
            0x14 => inner.pr,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let mut to_raise = Vec::new();
        if let Ok(mut inner) = self.inner.lock() {
            let reg = offset & !3;
            match reg {
                0x00 => inner.imr = merge_write(inner.imr, offset, width, value),
                0x04 => inner.emr = merge_write(inner.emr, offset, width, value),
                0x08 => inner.rtsr = merge_write(inner.rtsr, offset, width, value),
                0x0C => inner.ftsr = merge_write(inner.ftsr, offset, width, value),
                0x10 => {
                    let sw = merge_write(0, offset, width, value) & inner.imr;
                    inner.pr |= sw;
                    for line in 0..32 {
                        if (sw & (1u32 << line)) != 0
                            && let Some(irq) = inner.irqs[line]
                        {
                            to_raise.push(irq);
                        }
                    }
                }
                0x14 => {
                    // PR is W1C (write 1 to clear).
                    let clr = merge_write(0, offset, width, value);
                    inner.pr &= !clr;
                }
                _ => {}
            }
        }
        for irq in to_raise {
            ctx.raise_irq(irq);
        }
    }

    fn reset(&mut self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.imr = 0;
            inner.emr = 0;
            inner.rtsr = 0;
            inner.ftsr = 0;
            inner.pr = 0;
        }
    }
}
