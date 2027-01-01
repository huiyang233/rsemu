#![no_std]
#![no_main]

use esp32c3_fw::*;

fn i2c_write_seq(control: u8, payload: &[u8]) -> (u32, u32) {
    reg_write32(I2C0_BASE + 0x24, (1 << 7) | (1 << 10));
    reg_write32(I2C0_BASE + 0x1C, (0x3C << 1) as u32);
    reg_write32(I2C0_BASE + 0x1C, control as u32);
    for &b in payload {
        reg_write32(I2C0_BASE + 0x1C, b as u32);
    }
    let total = (2 + payload.len()) as u32;
    reg_write32(I2C0_BASE + 0x58, 6 << 11);
    reg_write32(I2C0_BASE + 0x5C, (1 << 11) | total);
    reg_write32(I2C0_BASE + 0x60, 2 << 11);
    reg_write32(I2C0_BASE + 0x04, 1 << 5);
    let mut raw = 0u32;
    for _ in 0..200_000u32 {
        raw = reg_read32(I2C0_BASE + 0x20);
        if (raw & ((1 << 7) | (1 << 10))) != 0 {
            break;
        }
    }
    (reg_read32(I2C0_BASE + 0x60), raw)
}

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(_mcause: u32) {}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    for p in [UART0_BASE, I2C0_BASE] {
        let _ = reg_read32(p);
    }
    let mut pass = 0u32;
    let mut fail = 0u32;

    let init_cmds: [u8; 10] = [0xAE, 0x20, 0x00, 0x21, 0x00, 0x7F, 0x22, 0x00, 0x07, 0xAF];
    let (c2, raw) = i2c_write_seq(0x00, &init_cmds);
    if check("i2c_init_done", (c2 & (1 << 31)) != 0, c2, 1 << 31) { pass += 1; } else { fail += 1; }
    if check("i2c_init_ok", (raw & (1 << 7)) != 0 && (raw & (1 << 10)) == 0, raw, 1 << 7) { pass += 1; } else { fail += 1; }

    let pattern: [u8; 16] = [
        0xFF, 0x81, 0x81, 0xFF, 0x00, 0xAA, 0x55, 0xAA,
        0xF0, 0x0F, 0xF0, 0x0F, 0x3C, 0x42, 0x42, 0x3C,
    ];
    let mut ok = true;
    for _ in 0..16 {
        let (dc2, draw) = i2c_write_seq(0x40, &pattern);
        if (dc2 & (1 << 31)) == 0 || (draw & (1 << 7)) == 0 || (draw & (1 << 10)) != 0 {
            ok = false;
        }
    }
    if check("i2c_data_writes", ok, ok as u32, 1) { pass += 1; } else { fail += 1; }

    report_summary(pass, fail);
    halt_wfi();
}
