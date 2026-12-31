#![no_std]
#![no_main]

use core::fmt::Write;
use cortex_m::asm;
use cortex_m_rt::entry;
use embedded_hal::i2c::I2c as _;
use embedded_hal::spi::SpiBus;
use panic_halt as _;
use stm32g4xx_hal::prelude::*;
use stm32g4xx_hal::pwr::PwrExt;
use stm32g4xx_hal::rcc::{Config, PllConfig, PllMDiv, PllNMul, PllRDiv, PllSrc};
use stm32g4xx_hal::serial::FullConfig;
use stm32g4xx_hal::spi::{Mode, Phase, Polarity};
use stm32g4xx_hal::stm32;
use stm32g4xx_hal::time::RateExtU32;

const RESULT_ADDR: *mut u32 = 0x2000_0000 as *mut u32;

fn finish(fail_mask: u32) -> ! {
    let code = if fail_mask == 0 {
        0xCAFE_0431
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
    let dp = stm32::Peripherals::take().unwrap();
    let cp = cortex_m::Peripherals::take().unwrap();

    let pwr = dp
        .PWR
        .constrain()
        .vos(stm32g4xx_hal::pwr::VoltageScale::Range1 { enable_boost: true })
        .freeze();
    let mut rcc = dp.RCC.freeze(
        Config::pll().pll_cfg(PllConfig {
            mux: PllSrc::HSI,
            m: PllMDiv::DIV_4,
            n: PllNMul::MUL_85,
            r: Some(PllRDiv::DIV_2),
            q: None,
            p: None,
        }),
        pwr,
    );

    let mut fail = 0u32;

    let gpioa = dp.GPIOA.split(&mut rcc);
    let gpiob = dp.GPIOB.split(&mut rcc);

    // 1. GPIO output + input
    let mut led = gpioa.pa1.into_push_pull_output();
    let btn = gpioa.pa2.into_floating_input();
    let _ = led.set_high();
    let _ = led.set_low();
    let _ = led.set_high();
    if btn.is_low() {
        fail |= 1 << 0;
    }

    // 2. USART1 TX/RX @ 115200
    let tx_pin = gpioa.pa9.into_alternate();
    let rx_pin = gpioa.pa10.into_alternate();
    let (mut tx, mut rx) = dp
        .USART1
        .usart(
            tx_pin,
            rx_pin,
            FullConfig::default().baudrate(115_200.bps()),
            &mut rcc,
        )
        .unwrap()
        .split();
    let _ = tx.write_str("HAL_G4:");
    let mut rx_buf = [0u8; 2];
    for slot in &mut rx_buf {
        let mut tries = 200_000u32;
        loop {
            match stm32g4xx_hal::hal_02::serial::Read::read(&mut rx) {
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
    let sck = gpioa.pa5.into_alternate();
    let miso = gpioa.pa6.into_alternate();
    let mosi = gpioa.pa7.into_alternate();
    let mut spi = dp.SPI1.spi(
        (sck, miso, mosi),
        Mode {
            polarity: Polarity::IdleLow,
            phase: Phase::CaptureOnFirstTransition,
        },
        4u32.MHz(),
        &mut rcc,
    );
    let mut spi_buf = [0xA5u8, 0x5A, 0x12, 0x34];
    let _ = spi.transfer_in_place(&mut spi_buf);
    if spi_buf != [0x5Au8, 0xA5, 0xED, 0xCB] {
        fail |= 1 << 3;
    }

    // 4. I2C1 master write (SSD1306 @ 0x3C)
    let scl = gpiob.pb8.into_alternate_open_drain();
    let sda = gpiob.pb7.into_alternate_open_drain();
    let mut i2c = dp.I2C1.i2c(
        (sda, scl),
        stm32g4xx_hal::i2c::Config::new(100u32.kHz()),
        &mut rcc,
    );
    if i2c.write(0x3Cu8, &[0x00, 0xAF]).is_err() {
        fail |= 1 << 4;
    }
    if i2c.write(0x3Cu8, &[0x40, 0xAA, 0x55, 0xFF]).is_err() {
        fail |= 1 << 4;
    }

    // 5. SysTick delay (1 ms)
    let mut delay = cp.SYST.delay(&rcc.clocks);
    delay.delay_ms(1u32);

    if fail == 0 {
        let _ = tx.write_str(":PASS\n");
    } else {
        let _ = write!(tx, ":FAIL={fail:#x}\n");
    }
    finish(fail);
}
