#![no_std]
#![no_main]

use core::fmt::Write;
use cortex_m::asm;
use cortex_m_rt::entry;
use embedded_hal::spi::SpiBus;
use panic_halt as _;
use stm32f1xx_hal::i2c::{BlockingI2c, Mode as I2cMode};
use stm32f1xx_hal::pac;
use stm32f1xx_hal::prelude::*;
use stm32f1xx_hal::rcc::Config;
use stm32f1xx_hal::serial::{Config as SerialConfig, Serial};
use stm32f1xx_hal::spi::{Mode, Phase, Polarity, Spi};

const RESULT_ADDR: *mut u32 = 0x2000_0000 as *mut u32;

fn finish(fail_mask: u32) -> ! {
    let code = if fail_mask == 0 {
        0xCAFE_F103
    } else {
        0xDEAD_0000 | (fail_mask & 0xFFFF)
    };
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, code);
        core::ptr::write_volatile(RESULT_ADDR.add(1), fail_mask);
        core::arch::asm!(
            "mov r0, {code}",
            "mov r1, {fail}",
            code = in(reg) code,
            fail = in(reg) fail_mask,
        );
    }
    loop {
        asm::wfi();
    }
}

#[entry]
fn main() -> ! {
    let mut dp = pac::Peripherals::take().unwrap();
    let cp = cortex_m::Peripherals::take().unwrap();

    let mut flash = dp.FLASH.constrain();
    let rcc = dp.RCC.constrain();
    let mut clocks = rcc.freeze(
        Config::hse(8.MHz())
            .sysclk(72.MHz())
            .pclk1(36.MHz())
            .pclk2(72.MHz()),
        &mut flash.acr,
    );

    let mut fail = 0u32;

    let mut gpioa = dp.GPIOA.split(&mut clocks);
    let mut gpiob = dp.GPIOB.split(&mut clocks);
    let mut afio = dp.AFIO.constrain(&mut clocks);

    // 1. GPIO output + input
    let mut led = gpioa.pa1.into_push_pull_output(&mut gpioa.crl);
    let btn = gpioa.pa2.into_floating_input(&mut gpioa.crl);
    let _ = led.set_high();
    let _ = led.set_low();
    let _ = led.set_high();
    if btn.is_low() {
        fail |= 1 << 0;
    }

    // 2. USART1 TX/RX @ 115200
    let tx_pin = gpioa.pa9.into_alternate_push_pull(&mut gpioa.crh);
    let rx_pin = gpioa.pa10;
    let serial = Serial::new(
        dp.USART1,
        (tx_pin, rx_pin),
        SerialConfig::default().baudrate(115_200.bps()),
        &mut clocks,
    );
    let (mut tx, mut rx) = serial.split();
    let _ = tx.write_str("HAL_F1:");
    let mut rx_buf = [0u8; 2];
    for slot in &mut rx_buf {
        let mut tries = 100_000u32;
        loop {
            match rx.read() {
                Ok(b) => {
                    *slot = b;
                    break;
                }
                Err(nb::Error::WouldBlock) => {
                    tries = tries.saturating_sub(1);
                    if tries == 0 {
                        fail |= 1 << 1;
                        break;
                    }
                }
                Err(_) => {
                    fail |= 1 << 1;
                    break;
                }
            }
        }
    }
    if rx_buf != *b"OK" {
        fail |= 1 << 2;
    }
    let _ = tx.write_str("RX=");
    let _ = core::str::from_utf8(&rx_buf).map(|s| tx.write_str(s));

    // 3. SPI1 master loopback (xor 0xFF)
    let sck = gpioa.pa5.into_alternate_push_pull(&mut gpioa.crl);
    let miso = gpioa.pa6;
    let mosi = gpioa.pa7.into_alternate_push_pull(&mut gpioa.crl);
    let mut spi = Spi::new(
        dp.SPI1,
        (Some(sck), Some(miso), Some(mosi)),
        Mode {
            polarity: Polarity::IdleLow,
            phase: Phase::CaptureOnFirstTransition,
        },
        4.MHz(),
        &mut clocks,
    );
    let mut spi_buf = [0xA5u8, 0x5A, 0x12, 0x34];
    let _ = spi.transfer_in_place(&mut spi_buf);
    if spi_buf != [0x5Au8, 0xA5, 0xED, 0xCB] {
        fail |= 1 << 3;
    }

    // 4. I2C1 master write (SSD1306 @ 0x3C)
    let scl = gpiob.pb6.into_alternate_open_drain(&mut gpiob.crl);
    let sda = gpiob.pb7.into_alternate_open_drain(&mut gpiob.crl);
    let mut i2c = BlockingI2c::new(
        dp.I2C1,
        (scl, sda),
        I2cMode::standard(100.kHz()),
        &mut clocks,
        1000,
        10,
        1000,
        1000,
    );
    if i2c.write(0x3C, &[0x00, 0xAF]).is_err() {
        fail |= 1 << 4;
    }
    if i2c.write(0x3C, &[0x40, 0xAA, 0x55, 0xFF]).is_err() {
        fail |= 1 << 4;
    }

    // 5. SysTick delay (1 ms)
    let mut delay = cp.SYST.delay(&clocks.clocks);
    delay.delay_ms(1u32);

    let _ = afio;
    if fail == 0 {
        let _ = tx.write_str(":PASS\n");
    } else {
        let _ = write!(tx, ":FAIL={fail:#x}\n");
    }
    finish(fail);
}
