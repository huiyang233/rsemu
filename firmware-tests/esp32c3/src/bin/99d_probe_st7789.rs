#![no_std]
#![no_main]

use esp32c3_fw::*;

const PIN_DC: u32 = 1 << 3;
const PIN_CS: u32 = 1 << 4;
const CMD_USR: u32 = 1 << 24;

fn spi_send_bytes(bytes: &[u8]) {
    let mut off = 0usize;
    while off < bytes.len() {
        let chunk = (bytes.len() - off).min(64);
        let mut w = 0usize;
        while w * 4 < chunk {
            let base = off + w * 4;
            let b0 = bytes.get(base).copied().unwrap_or(0) as u32;
            let b1 = bytes.get(base + 1).copied().unwrap_or(0) as u32;
            let b2 = bytes.get(base + 2).copied().unwrap_or(0) as u32;
            let b3 = bytes.get(base + 3).copied().unwrap_or(0) as u32;
            reg_write32(SPI2_BASE + 0x98 + w * 4, b0 | (b1 << 8) | (b2 << 16) | (b3 << 24));
            w += 1;
        }
        reg_write32(SPI2_BASE + 0x1C, (chunk * 8 - 1) as u32);
        reg_write32(SPI2_BASE + 0x00, CMD_USR);
        while (reg_read32(SPI2_BASE + 0x00) & CMD_USR) != 0 {}
        off += chunk;
    }
}

fn st7789_cmd(cmd: u8) {
    reg_write32(GPIO_BASE + 0x0C, PIN_DC);
    reg_write32(GPIO_BASE + 0x0C, PIN_CS);
    spi_send_bytes(&[cmd]);
    reg_write32(GPIO_BASE + 0x08, PIN_CS);
}

fn st7789_data(data: &[u8]) {
    reg_write32(GPIO_BASE + 0x08, PIN_DC);
    reg_write32(GPIO_BASE + 0x0C, PIN_CS);
    spi_send_bytes(data);
    reg_write32(GPIO_BASE + 0x08, PIN_CS);
}

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(_mcause: u32) {}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    for p in [UART0_BASE, GPIO_BASE, SPI2_BASE, I2C0_BASE] {
        let _ = reg_read32(p);
    }

    // ST7789 test
    reg_write32(GPIO_BASE + 0x24, PIN_DC | PIN_CS);
    reg_write32(GPIO_BASE + 0x08, PIN_DC | PIN_CS);
    reg_write32(SPI2_BASE + 0x0C, 1 << 31);
    st7789_cmd(0x11);
    st7789_cmd(0x3A);
    st7789_data(&[0x55]);
    st7789_cmd(0x29);
    st7789_cmd(0x2A);
    st7789_data(&[0x00, 0x00, 0x00, 0x1F]);
    st7789_cmd(0x2B);
    st7789_data(&[0x00, 0x00, 0x00, 0x1F]);
    st7789_cmd(0x2C);
    let mut row = [0u8; 64];
    let mut i = 0;
    while i < 64 {
        row[i] = 0xF8;
        row[i + 1] = 0x00;
        i += 2;
    }
    reg_write32(GPIO_BASE + 0x08, PIN_DC);
    reg_write32(GPIO_BASE + 0x0C, PIN_CS);
    for _ in 0..32 {
        spi_send_bytes(&row);
    }
    reg_write32(GPIO_BASE + 0x08, PIN_CS);

    uart_puts("ST7789_PROBE_DONE\n");
    halt_wfi();
}
