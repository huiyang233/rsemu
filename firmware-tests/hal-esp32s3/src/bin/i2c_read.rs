#![no_std]
#![no_main]
#![feature(asm_experimental_arch)]

use core::fmt::Write;
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::main;
use esp_hal::uart::{Config as UartConfig, Uart};

const RESULT_ADDR: *mut u32 = 0x3FCF_F000 as *mut u32;
const PASS_MAGIC: u32 = 0xCAFE_5304;

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, 0xDEAD_BAD0);
    }
    loop {
        // Xtensa ISA Reference Manual: WAITI 0 waits for any enabled interrupt.
        unsafe { core::arch::asm!("waiti 0") };
    }
}

fn finish(fail_mask: u32) -> ! {
    let code = if fail_mask == 0 {
        PASS_MAGIC
    } else {
        0xDEAD_0000 | (fail_mask & 0xFFFF)
    };
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, code);
        core::ptr::write_volatile(RESULT_ADDR.add(1), fail_mask);
    }
    loop {
        unsafe { core::arch::asm!("waiti 0") };
    }
}

#[main]
fn main() -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default());
    let mut uart = Uart::new(peripherals.UART0, UartConfig::default()).unwrap();
    let mut fail = 0u32;

    // I2C0 multi-byte read (@ 0x50, --i2c-read-seq I2C0:0x50:11223344)
    let mut i2c = I2c::new(peripherals.I2C0, I2cConfig::default()).unwrap();
    let mut buf = [0u8; 4];
    if i2c.read(0x50, &mut buf).is_err() || buf != [0x11, 0x22, 0x33, 0x44] {
        fail |= 1 << 0;
    }

    if fail == 0 {
        let _ = write!(uart, "HAL_S3_I2C_RD:PASS\n");
    } else {
        let _ = write!(uart, "HAL_S3_I2C_RD:FAIL={fail:#x}:BUF={buf:02x?}\n");
    }
    let _ = uart.flush();
    finish(fail);
}
