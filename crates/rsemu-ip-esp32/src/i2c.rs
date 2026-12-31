//! ESP32-C3 I2C Controller (`I2C0`, `0x6001_3000`, size `0x1000`).
//!
//! Reference: ESP32-C3 TRM Chapter 27 (I2C Controller).
//! Executes `COMD0..7` opcode sequences (`6`=RSTART, `1`=WRITE, `3`=READ, `2`=STOP, `4`=END)
//! when `CTR.TRANS_START` (bit 5) is written, forwarding bytes to `I2cSlave`.

use std::collections::VecDeque;

use rsemu_core::{AccessWidth, I2cSlave, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

const CTR_TRANS_START: u32 = 1 << 5;
const INT_TRANS_COMPLETE: u32 = 1 << 7;
const INT_END_DETECT: u32 = 1 << 3;
const INT_NACK: u32 = 1 << 10;

/// ESP32-C3 I2C master peripheral.
pub struct Esp32C3I2c {
    name: String,
    irq_source: Option<u32>,
    slave: Option<Box<dyn I2cSlave>>,
    ctr: u32,
    tx_fifo: VecDeque<u8>,
    rx_fifo: VecDeque<u8>,
    int_raw: u32,
    int_ena: u32,
    comd: [u32; 8],
    addressed: bool,
    last_ack: bool,
}

impl Esp32C3I2c {
    /// Creates a new ESP32-C3 I2C peripheral instance.
    pub fn new(
        name: impl Into<String>,
        irq_source: Option<u32>,
        slave: Option<Box<dyn I2cSlave>>,
    ) -> Self {
        Self {
            name: name.into(),
            irq_source,
            slave,
            ctr: 0,
            tx_fifo: VecDeque::new(),
            rx_fifo: VecDeque::new(),
            int_raw: 0,
            int_ena: 0,
            comd: [0; 8],
            addressed: false,
            last_ack: true,
        }
    }

    fn execute_commands(&mut self, ctx: &mut SimContext<'_>) {
        for i in 0..8 {
            let cmd = self.comd[i];
            let opcode = (cmd >> 11) & 0x7;
            let byte_num = (cmd & 0xFF) as usize;
            match opcode {
                6 => {
                    // RSTART / START
                    self.addressed = false;
                }
                1 => {
                    // WRITE bytes from TX FIFO
                    for _ in 0..byte_num {
                        let Some(b) = self.tx_fifo.pop_front() else {
                            break;
                        };
                        if !self.addressed {
                            let ack = self
                                .slave
                                .as_mut()
                                .is_some_and(|s| s.address(b >> 1, (b & 1) != 0));
                            self.last_ack = ack;
                            if !ack {
                                self.int_raw |= INT_NACK;
                            }
                            self.addressed = true;
                        } else if let Some(s) = self.slave.as_mut() {
                            s.write_byte(b);
                            self.last_ack = true;
                        }
                    }
                }
                3 => {
                    // READ bytes into RX FIFO
                    for _ in 0..byte_num {
                        let b = self.slave.as_mut().map_or(0xFF, |s| s.read_byte());
                        self.rx_fifo.push_back(b);
                    }
                }
                2 => {
                    // STOP
                    if let Some(s) = self.slave.as_mut() {
                        s.stop();
                    }
                    self.addressed = false;
                    self.comd[i] |= 1 << 31; // COMMAND_DONE
                    self.int_raw |= INT_TRANS_COMPLETE;
                    break;
                }
                4 => {
                    // END
                    self.comd[i] |= 1 << 31;
                    self.int_raw |= INT_END_DETECT;
                    break;
                }
                _ => break,
            }
            self.comd[i] |= 1 << 31;
        }
        if (self.int_raw & self.int_ena) != 0
            && let Some(src) = self.irq_source
        {
            ctx.raise_irq(src);
        }
    }
}

impl MmioPeripheral for Esp32C3I2c {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x04 => self.ctr,
            0x08 => {
                let rx_cnt = (self.rx_fifo.len().min(31)) as u32;
                let tx_cnt = (self.tx_fifo.len().min(31)) as u32;
                u32::from(self.last_ack) | (rx_cnt << 8) | (tx_cnt << 18)
            }
            0x1C => u32::from(self.rx_fifo.pop_front().unwrap_or(0)),
            0x20 => self.int_raw,
            0x28 => self.int_ena,
            0x2C => self.int_raw & self.int_ena,
            0x58..=0x74 => self.comd[((reg - 0x58) / 4) as usize],
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let w = merge_write(0, offset, width, value);
        match reg {
            0x04 => {
                self.ctr = w & !CTR_TRANS_START;
                if (w & CTR_TRANS_START) != 0 {
                    self.execute_commands(ctx);
                }
            }
            0x1C => {
                if self.tx_fifo.len() < 32 {
                    self.tx_fifo.push_back((value & 0xFF) as u8);
                }
            }
            0x24 => {
                // INT_CLR (W1C)
                self.int_raw &= !w;
                if (self.int_raw & self.int_ena) == 0
                    && let Some(src) = self.irq_source
                {
                    ctx.lower_irq(src);
                }
            }
            0x28 => {
                self.int_ena = w;
                if let Some(src) = self.irq_source {
                    if (self.int_raw & self.int_ena) != 0 {
                        ctx.raise_irq(src);
                    } else {
                        ctx.lower_irq(src);
                    }
                }
            }
            0x58..=0x74 => self.comd[((reg - 0x58) / 4) as usize] = w,
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.ctr = 0;
        self.tx_fifo.clear();
        self.rx_fifo.clear();
        self.int_raw = 0;
        self.int_ena = 0;
        self.comd = [0; 8];
        self.addressed = false;
        self.last_ack = true;
        if let Some(slave) = self.slave.as_mut() {
            slave.reset();
        }
    }
}
