#![no_std]
#![no_main]

use core::fmt::Write;
use cortex_m::asm;
use cortex_m_rt::{entry, exception};
use embedded_hal::spi::SpiBus;
use panic_halt as _;
use stm32f4xx_hal::gpio::{Output, PushPull, PA3, PA4};
use stm32f4xx_hal::pac;
use stm32f4xx_hal::prelude::*;
use stm32f4xx_hal::rcc::Config;
use stm32f4xx_hal::serial::{Config as SerialConfig, Serial};
use stm32f4xx_hal::spi::{Mode, Phase, Polarity, Spi};

const MAILBOX_ADDR: *mut u32 = 0x2001_FF00 as *mut u32;

fn write_mailbox(magic: u32, fail: u32, word2: u32, word3: u32) {
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), magic);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), fail);
        core::ptr::write_volatile(MAILBOX_ADDR.add(2), word2);
        core::ptr::write_volatile(MAILBOX_ADDR.add(3), word3);
    }
}

#[exception]
unsafe fn HardFault(_ef: &cortex_m_rt::ExceptionFrame) -> ! {
    write_mailbox(0xDEAD_FA01, 0xDEAD_FA01, 0, 0);
    loop {
        asm::wfi();
    }
}

fn st7789_cmd<S: SpiBus<u8>>(
    spi: &mut S,
    cs: &mut PA4<Output<PushPull>>,
    dc: &mut PA3<Output<PushPull>>,
    cmd: u8,
    data: &[u8],
) {
    dc.set_low();
    cs.set_low();
    let _ = spi.write(&[cmd]);
    if !data.is_empty() {
        dc.set_high();
        let _ = spi.write(data);
    }
    cs.set_high();
}

#[entry]
fn main() -> ! {
    let dp = pac::Peripherals::take().unwrap();
    let _cp = cortex_m::Peripherals::take().unwrap();

    let mut rcc = dp.RCC.freeze(
        Config::hse(8.MHz())
            .sysclk(168.MHz())
            .pclk1(42.MHz())
            .pclk2(84.MHz()),
    );

    let gpioa = dp.GPIOA.split(&mut rcc);
    let gpiob = dp.GPIOB.split(&mut rcc);

    let tx_pin = gpioa.pa9.into_alternate();
    let rx_pin = gpioa.pa10.into_alternate();
    let (mut tx, _rx) = Serial::new(
        dp.USART1,
        (tx_pin, rx_pin),
        SerialConfig::default().baudrate(115_200.bps()),
        &mut rcc,
    )
    .unwrap()
    .split();

    let mut fail = 0u32;

    // 1. SPI1 + ST7789 (CS=PA4, DC=PA3)
    let mut cs = gpioa.pa4.into_push_pull_output();
    let mut dc = gpioa.pa3.into_push_pull_output();
    cs.set_high();
    dc.set_high();

    let sck = gpioa.pa5.into_alternate();
    let miso = gpioa.pa6.into_alternate();
    let mosi = gpioa.pa7.into_alternate();
    let mut spi = Spi::new(
        dp.SPI1,
        (Some(sck), Some(miso), Some(mosi)),
        Mode {
            polarity: Polarity::IdleLow,
            phase: Phase::CaptureOnFirstTransition,
        },
        8.MHz(),
        &mut rcc,
    );

    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x01, &[]); // SWRESET
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x11, &[]); // SLPOUT
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x3A, &[0x55]); // COLMOD RGB565
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x36, &[0x00]); // MADCTL
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x21, &[]); // INVON
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x13, &[]); // NORON
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x29, &[]); // DISPON

    // Set 16x16 window (0..15, 0..15) and write 256 non-zero RGB565 pixels
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x2A, &[0x00, 0x00, 0x00, 0x0F]);
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x2B, &[0x00, 0x00, 0x00, 0x0F]);
    dc.set_low();
    cs.set_low();
    let _ = spi.write(&[0x2C]); // RAMWR
    dc.set_high();
    let mut row = [0u8; 32]; // 16 pixels * 2 bytes
    for y in 0..16u16 {
        for x in 0..16u16 {
            let color: u16 = match (x + y) % 3 {
                0 => 0xF800, // Red
                1 => 0x07E0, // Green
                _ => 0x001F, // Blue
            };
            row[(x * 2) as usize] = (color >> 8) as u8;
            row[(x * 2 + 1) as usize] = (color & 0xFF) as u8;
        }
        let _ = spi.write(&row);
    }
    cs.set_high();

    // 2. I2C1 SSD1306 @ 0x3C
    let scl1 = gpiob.pb6.into_alternate_open_drain();
    let sda1 = gpiob.pb7.into_alternate_open_drain();
    let mut i2c1 = dp.I2C1.i2c((scl1, sda1), 100.kHz(), &mut rcc);
    let ssd_init = [
        0x00, 0xAE, 0x20, 0x00, 0xB0, 0xC8, 0x00, 0x10, 0x40, 0x81, 0xFF, 0xA1, 0xA6, 0xA8, 0x3F,
        0xA4, 0xD3, 0x00, 0xD5, 0xF0, 0xD9, 0x22, 0xDA, 0x12, 0xDB, 0x20, 0x8D, 0x14, 0xAF,
    ];
    if i2c1.write(0x3Cu8, &ssd_init).is_err() {
        fail |= 1 << 0;
    }
    let ssd_data = [
        0x40, 0xFF, 0xAA, 0x55, 0xF0, 0x0F, 0xCC, 0x33, 0xFF, 0x81, 0x81, 0x81, 0x81, 0xFF, 0xAA,
        0x55, 0xAA,
    ];
    if i2c1.write(0x3Cu8, &ssd_data).is_err() {
        fail |= 1 << 1;
    }

    // 3. I2C2 multi-byte read (@ 0x50 -> expect 0x11, 0x22, 0x33, 0x44)
    let scl2 = gpiob.pb10.into_alternate_open_drain();
    let sda2 = gpiob.pb11.into_alternate_open_drain();
    let mut i2c2 = dp.I2C2.i2c((scl2, sda2), 100.kHz(), &mut rcc);
    let mut rd_buf = [0u8; 4];
    if i2c2.read(0x50u8, &mut rd_buf).is_err() {
        fail |= 1 << 2;
    }
    if rd_buf != [0x11, 0x22, 0x33, 0x44] {
        fail |= 1 << 3;
    }
    let rd_word = u32::from_be_bytes(rd_buf);

    let magic = if fail == 0 {
        0xCAFE_F403
    } else {
        0xDEAD_0000 | (fail & 0xFFFF)
    };
    write_mailbox(magic, fail, rd_word, 256);

    let _ = write!(
        tx,
        "HAL_F4_DISP:ST7789=SENT:SSD1306={}:I2C2_RD={:08x}",
        if (fail & 0x3) == 0 { "OK" } else { "ERR" },
        rd_word
    );
    if fail == 0 {
        let _ = tx.write_str(":PASS\n");
    } else {
        let _ = write!(tx, ":FAIL={fail:#x}\n");
    }

    loop {
        write_mailbox(magic, fail, rd_word, 256);
        asm::wfi();
    }
}
