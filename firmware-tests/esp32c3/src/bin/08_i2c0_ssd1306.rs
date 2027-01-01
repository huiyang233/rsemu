#![no_std]
#![no_main]

use esp32c3_fw::*;

const I2C_CTR: usize = I2C0_BASE + 0x04;
const I2C_DATA: usize = I2C0_BASE + 0x1C;
const I2C_INT_RAW: usize = I2C0_BASE + 0x20;
const I2C_INT_CLR: usize = I2C0_BASE + 0x24;
const I2C_COMD0: usize = I2C0_BASE + 0x58;
const I2C_COMD1: usize = I2C0_BASE + 0x5C;
const I2C_COMD2: usize = I2C0_BASE + 0x60;

const CTR_TRANS_START: u32 = 1 << 5;
const INT_TRANS_COMPLETE: u32 = 1 << 7;
const INT_NACK: u32 = 1 << 10;

const OP_WRITE: u32 = 1 << 11;
const OP_STOP: u32 = 2 << 11;
const OP_RSTART: u32 = 6 << 11;
const CMD_DONE: u32 = 1 << 31;

const SSD1306_ADDR7: u8 = 0x3C;

fn i2c_write_seq(control: u8, payload: &[u8]) -> (u32, u32) {
    // Clear previous interrupts.
    reg_write32(I2C_INT_CLR, INT_TRANS_COMPLETE | INT_NACK);
    // Queue [addr_w, control, payload...] into TX FIFO (max 32 bytes).
    reg_write32(I2C_DATA, ((SSD1306_ADDR7 << 1) | 0) as u32);
    reg_write32(I2C_DATA, control as u32);
    for &b in payload {
        reg_write32(I2C_DATA, b as u32);
    }
    let total = (2 + payload.len()) as u32;
    reg_write32(I2C_COMD0, OP_RSTART);
    reg_write32(I2C_COMD1, OP_WRITE | total);
    reg_write32(I2C_COMD2, OP_STOP);
    reg_write32(I2C_CTR, CTR_TRANS_START);

    let mut raw = 0u32;
    for _ in 0..200_000u32 {
        raw = reg_read32(I2C_INT_RAW);
        if (raw & (INT_TRANS_COMPLETE | INT_NACK)) != 0 {
            break;
        }
    }
    let comd2 = reg_read32(I2C_COMD2);
    (comd2, raw)
}

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(_mcause: u32) {}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    let mut pass = 0u32;
    let mut fail = 0u32;

    uart_puts("TEST:08_i2c0_ssd1306\n");

    // 1. Send SSD1306 init commands (control byte 0x00) in chunks <= 30 bytes.
    let init_cmds: [u8; 10] = [
        0xAE, // Display off
        0x20, 0x00, // Horizontal addressing mode
        0x21, 0x00, 0x7F, // Column range 0..127
        0x22, 0x00, 0x07, // Page range 0..7
        0xAF, // Display on
    ];
    let (c2, raw) = i2c_write_seq(0x00, &init_cmds);
    if check("i2c_init_cmd_done", (c2 & CMD_DONE) != 0, c2, CMD_DONE) {
        pass += 1;
    } else {
        fail += 1;
    }
    if check(
        "i2c_init_trans_complete_no_nack",
        (raw & INT_TRANS_COMPLETE) != 0 && (raw & INT_NACK) == 0,
        raw,
        INT_TRANS_COMPLETE,
    ) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 2. Write 16 * 16 = 256 non-zero data bytes (control byte 0x40) to SSD1306 GDDRAM.
    let pattern: [u8; 16] = [
        0xFF, 0x81, 0x81, 0xFF, 0x00, 0xAA, 0x55, 0xAA,
        0xF0, 0x0F, 0xF0, 0x0F, 0x3C, 0x42, 0x42, 0x3C,
    ];
    let mut data_ok = true;
    for _ in 0..16 {
        let (dc2, draw) = i2c_write_seq(0x40, &pattern);
        if (dc2 & CMD_DONE) == 0 || (draw & INT_TRANS_COMPLETE) == 0 || (draw & INT_NACK) != 0 {
            data_ok = false;
        }
    }
    if check("i2c_data_writes_ok", data_ok, data_ok as u32, 1) {
        pass += 1;
    } else {
        fail += 1;
    }

    report_summary(pass, fail);
    halt_wfi();
}
