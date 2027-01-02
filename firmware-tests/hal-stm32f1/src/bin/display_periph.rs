#![no_std]
#![no_main]

use core::fmt::Write;
use core::panic::PanicInfo;
use cortex_m::asm;
use cortex_m_rt::{entry, exception, ExceptionFrame};
use embedded_hal::digital::OutputPin;
use embedded_hal::spi::SpiBus;
use stm32f1xx_hal::i2c::{BlockingI2c, Mode as I2cMode};
use stm32f1xx_hal::pac;
use stm32f1xx_hal::prelude::*;
use stm32f1xx_hal::rcc::Config;
use stm32f1xx_hal::serial::{Config as SerialConfig, Serial};
use stm32f1xx_hal::spi::{Mode, Phase, Polarity, Spi};

const MAILBOX_ADDR: *mut u32 = 0x2000_4F00 as *mut u32;
const PASS_MAGIC: u32 = 0xCAFE_F104;

const FAIL_ST7789: u32 = 1 << 0;
const FAIL_SSD1306: u32 = 1 << 1;
const FAIL_I2C2_RD: u32 = 1 << 2;
const FAIL_I2C2_DATA: u32 = 1 << 3;

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), 0xDEAD_BAD0);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), 0xFFFF_FFFF);
    }
    loop {
        asm::wfi();
    }
}

#[exception]
unsafe fn HardFault(ef: &ExceptionFrame) -> ! {
    core::ptr::write_volatile(MAILBOX_ADDR.add(0), 0xDEAD_FA01);
    core::ptr::write_volatile(MAILBOX_ADDR.add(1), ef.pc());
    loop {
        asm::wfi();
    }
}

fn st7789_cmd<S, CS, DC>(spi: &mut S, cs: &mut CS, dc: &mut DC, cmd: u8, data: &[u8]) -> bool
where
    S: SpiBus<u8>,
    CS: OutputPin,
    DC: OutputPin,
{
    let _ = cs.set_low();
    let _ = dc.set_low();
    if spi.write(&[cmd]).is_err() {
        let _ = cs.set_high();
        return false;
    }
    if !data.is_empty() {
        let _ = dc.set_high();
        if spi.write(data).is_err() {
            let _ = cs.set_high();
            return false;
        }
    }
    let _ = cs.set_high();
    true
}

#[entry]
fn main() -> ! {
    let dp = pac::Peripherals::take().unwrap();
    let mut cp = cortex_m::Peripherals::take().unwrap();
    cp.DCB.enable_trace();
    cp.DWT.enable_cycle_counter();

    let mut flash = dp.FLASH.constrain();
    let rcc = dp.RCC.constrain();
    let mut clocks = rcc.freeze(
        Config::hse(8.MHz())
            .sysclk(72.MHz())
            .pclk1(36.MHz())
            .pclk2(72.MHz()),
        &mut flash.acr,
    );

    let mut gpioa = dp.GPIOA.split(&mut clocks);
    let mut gpiob = dp.GPIOB.split(&mut clocks);

    let tx_pin = gpioa.pa9.into_alternate_push_pull(&mut gpioa.crh);
    let rx_pin = gpioa.pa10;
    let serial = Serial::new(
        dp.USART1,
        (tx_pin, rx_pin),
        SerialConfig::default().baudrate(115_200.bps()),
        &mut clocks,
    );
    let (mut tx, _rx) = serial.split();

    let mut fail = 0u32;

    // 1. SPI1 ST7789 (CS = PA4, DC = PA3)
    let mut dc = gpioa.pa3.into_push_pull_output(&mut gpioa.crl);
    let mut cs = gpioa.pa4.into_push_pull_output(&mut gpioa.crl);
    let _ = cs.set_high();
    let _ = dc.set_low();
    let sck = gpioa.pa5.into_alternate_push_pull(&mut gpioa.crl);
    let miso = gpioa.pa6;
    let mosi = gpioa.pa7.into_alternate_push_pull(&mut gpioa.crl);
    let mut spi1 = Spi::new(
        dp.SPI1,
        (Some(sck), Some(miso), Some(mosi)),
        Mode {
            polarity: Polarity::IdleLow,
            phase: Phase::CaptureOnFirstTransition,
        },
        8.MHz(),
        &mut clocks,
    );

    let mut ok = true;
    ok &= st7789_cmd(&mut spi1, &mut cs, &mut dc, 0x01, &[]); // SWRESET
    ok &= st7789_cmd(&mut spi1, &mut cs, &mut dc, 0x11, &[]); // SLPOUT
    ok &= st7789_cmd(&mut spi1, &mut cs, &mut dc, 0x3A, &[0x55]); // COLMOD RGB565
    ok &= st7789_cmd(&mut spi1, &mut cs, &mut dc, 0x36, &[0x00]); // MADCTL
    ok &= st7789_cmd(&mut spi1, &mut cs, &mut dc, 0x21, &[]); // INVON
    ok &= st7789_cmd(&mut spi1, &mut cs, &mut dc, 0x29, &[]); // DISPON
    // Fill 16x16 rectangle (x: 0..15, y: 0..15) with RGB565 0xF800
    ok &= st7789_cmd(&mut spi1, &mut cs, &mut dc, 0x2A, &[0x00, 0x00, 0x00, 0x0F]);
    ok &= st7789_cmd(&mut spi1, &mut cs, &mut dc, 0x2B, &[0x00, 0x00, 0x00, 0x0F]);
    let _ = cs.set_low();
    let _ = dc.set_low();
    ok &= SpiBus::write(&mut spi1, &[0x2C]).is_ok();
    let _ = dc.set_high();
    let row = [0xF8u8, 0x00u8, 0x07u8, 0xE0u8, 0x00u8, 0x1Fu8, 0xFFu8, 0xFFu8];
    for _ in 0..64 {
        if SpiBus::write(&mut spi1, &row).is_err() {
            ok = false;
            break;
        }
    }
    let _ = cs.set_high();
    if !ok {
        fail |= FAIL_ST7789;
    }

    // 2. I2C1 SSD1306 @ 0x3C
    let scl1 = gpiob.pb6.into_alternate_open_drain(&mut gpiob.crl);
    let sda1 = gpiob.pb7.into_alternate_open_drain(&mut gpiob.crl);
    let mut i2c1 = BlockingI2c::new(
        dp.I2C1,
        (scl1, sda1),
        I2cMode::standard(100.kHz()),
        &mut clocks,
        1000,
        10,
        1000,
        1000,
    );
    let mut i2c1_ok = true;
    i2c1_ok &= i2c1.write(0x3C, &[0x00, 0xAE, 0x20, 0x00, 0x8D, 0x14, 0xAF]).is_ok();
    i2c1_ok &= i2c1.write(0x3C, &[0x00, 0x21, 0x00, 0x0F, 0x22, 0x00, 0x01]).is_ok();
    i2c1_ok &= i2c1.write(
        0x3C,
        &[
            0x40, 0xAA, 0x55, 0xFF, 0x0F, 0xF0, 0xCC, 0x33, 0xAA, 0x55, 0xFF, 0x0F, 0xF0, 0xCC,
            0x33, 0xAA, 0x55,
        ],
    ).is_ok();
    if !i2c1_ok {
        fail |= FAIL_SSD1306;
    }

    // 3. I2C2 multi-byte read (@ 0x50, expect [0x11, 0x22, 0x33, 0x44])
    let scl2 = gpiob.pb10.into_alternate_open_drain(&mut gpiob.crh);
    let sda2 = gpiob.pb11.into_alternate_open_drain(&mut gpiob.crh);
    let mut i2c2 = BlockingI2c::new(
        dp.I2C2,
        (scl2, sda2),
        I2cMode::standard(100.kHz()),
        &mut clocks,
        1000,
        10,
        1000,
        1000,
    );
    let mut rd_buf = [0u8; 4];
    if i2c2.read(0x50, &mut rd_buf).is_err() {
        fail |= FAIL_I2C2_RD;
    } else if rd_buf != [0x11, 0x22, 0x33, 0x44] {
        fail |= FAIL_I2C2_DATA;
    }

    let rd_word = u32::from_be_bytes(rd_buf);
    let magic = if fail == 0 {
        PASS_MAGIC
    } else {
        0xDEAD_0000 | (fail & 0xFFFF)
    };
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), magic);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), fail);
        core::ptr::write_volatile(MAILBOX_ADDR.add(2), rd_word);
        core::ptr::write_volatile(MAILBOX_ADDR.add(3), 256);
    }

    if fail == 0 {
        let _ = write!(
            tx,
            "HAL_F1_DISP:ST7789=OK:SSD1306=OK:I2C2_RD={rd_word:08x}:PASS\n"
        );
    } else {
        let _ = write!(
            tx,
            "HAL_F1_DISP:I2C2_RD={rd_word:08x}:FAIL=0x{fail:x}\n"
        );
    }

    loop {
        asm::wfi();
    }
}
