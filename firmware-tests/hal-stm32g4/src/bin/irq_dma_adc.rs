#![no_std]
#![no_main]

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use cortex_m::asm;
use cortex_m_rt::{entry, exception, ExceptionFrame};
use embedded_hal::i2c::I2c as _;
use embedded_hal::spi::SpiBus;
use panic_halt as _;
use stm32g4xx_hal::pac::{interrupt, NVIC};
use stm32g4xx_hal::prelude::*;
use stm32g4xx_hal::pwr::PwrExt;
use stm32g4xx_hal::rcc::{Config, PllConfig, PllMDiv, PllNMul, PllRDiv, PllSrc};
use stm32g4xx_hal::serial::FullConfig;
use stm32g4xx_hal::spi::{Mode, Phase, Polarity};
use stm32g4xx_hal::stm32;
use stm32g4xx_hal::time::RateExtU32;

const MAILBOX_ADDR: *mut u32 = 0x2000_7F00 as *mut u32;

const FAIL_TIM2: u32 = 1 << 0;
const FAIL_DMA_DATA: u32 = 1 << 1;
const FAIL_DMA_IRQ: u32 = 1 << 2;
const FAIL_ADC_CAL: u32 = 1 << 3;
const FAIL_ADC_RDY: u32 = 1 << 4;
const FAIL_ADC_CONV: u32 = 1 << 5;
const FAIL_ADC_VAL: u32 = 1 << 6;
const FAIL_EXTI0: u32 = 1 << 7;
const FAIL_UART: u32 = 1 << 8;
const FAIL_SPI: u32 = 1 << 9;
const FAIL_I2C: u32 = 1 << 10;
const FAIL_FPU: u32 = 1 << 11;

static TIM2_CNT: AtomicU32 = AtomicU32::new(0);
static EXTI0_CNT: AtomicU32 = AtomicU32::new(0);
static DMA_IRQ_CNT: AtomicU32 = AtomicU32::new(0);
static DMA_HT_SEEN: AtomicU32 = AtomicU32::new(0);
static DMA_TC_SEEN: AtomicU32 = AtomicU32::new(0);
static FAIL_MASK: AtomicU32 = AtomicU32::new(0);
static ADC_VAL: AtomicU32 = AtomicU32::new(0);

static mut DMA_SRC: [u32; 16] = [0; 16];
static mut DMA_DST: [u32; 16] = [0; 16];

fn update_mailbox() {
    let fail = FAIL_MASK.load(Ordering::Relaxed);
    let code = if fail == 0 {
        0xCAFE_0431
    } else {
        0xDEAD_0000 | (fail & 0xFFFF)
    };
    let tim = TIM2_CNT.load(Ordering::Relaxed);
    let dma_flags = (DMA_HT_SEEN.load(Ordering::Relaxed) << 1)
        | DMA_TC_SEEN.load(Ordering::Relaxed)
        | (DMA_IRQ_CNT.load(Ordering::Relaxed) << 4);
    let exti = EXTI0_CNT.load(Ordering::Relaxed);
    let adc = ADC_VAL.load(Ordering::Relaxed);
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), code);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), fail);
        core::ptr::write_volatile(MAILBOX_ADDR.add(2), ((tim & 0xFFFF) << 16) | (dma_flags & 0xFFFF));
        core::ptr::write_volatile(MAILBOX_ADDR.add(3), ((exti & 0xFFFF) << 16) | (adc & 0xFFFF));
    }
}

#[exception]
unsafe fn HardFault(_ef: &ExceptionFrame) -> ! {
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), 0xDEAD_FA01);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), FAIL_MASK.load(Ordering::Relaxed));
    }
    loop {
        asm::wfi();
    }
}

#[interrupt]
fn TIM2() {
    let tim2 = unsafe { &*stm32::TIM2::ptr() };
    tim2.sr().modify(|_, w| w.uif().clear_bit());
    TIM2_CNT.fetch_add(1, Ordering::Relaxed);
}

#[interrupt]
fn EXTI0() {
    let exti = unsafe { &*stm32::EXTI::ptr() };
    exti.pr1().write(|w| w.pif0().clear_bit_by_one());
    EXTI0_CNT.fetch_add(1, Ordering::Relaxed);
}

#[interrupt]
fn DMA1_CH1() {
    let dma = unsafe { &*stm32::DMA1::ptr() };
    let isr = dma.isr().read().bits();
    if (isr & (1 << 2)) != 0 {
        DMA_HT_SEEN.store(1, Ordering::Relaxed);
    }
    if (isr & (1 << 1)) != 0 {
        DMA_TC_SEEN.store(1, Ordering::Relaxed);
    }
    // Clear GIF1, TCIF1, HTIF1, TEIF1
    dma.ifcr().write(|w| unsafe { w.bits(0x0F) });
    DMA_IRQ_CNT.fetch_add(1, Ordering::Relaxed);
}

fn test_fpu() -> bool {
    let a: f32 = 3.0;
    let b: f32 = 4.0;
    let sum_sq_bits: u32;
    let root_bits: u32;
    unsafe {
        // Ensure CP10/CP11 full access
        let cpacr = 0xE000_ED88 as *mut u32;
        core::ptr::write_volatile(cpacr, core::ptr::read_volatile(cpacr) | (0xF << 20));
        asm::dsb();
        asm::isb();
        core::arch::asm!(
            "vmov s0, {a}",
            "vmov s1, {b}",
            "vmul.f32 s0, s0, s0",
            "vmul.f32 s1, s1, s1",
            "vadd.f32 s2, s0, s1",
            "vsqrt.f32 s3, s2",
            "vmov {sq}, s2",
            "vmov {rt}, s3",
            a = in(reg) a.to_bits(),
            b = in(reg) b.to_bits(),
            sq = out(reg) sum_sq_bits,
            rt = out(reg) root_bits,
            out("s0") _,
            out("s1") _,
            out("s2") _,
            out("s3") _,
        );
    }
    let sum_sq = f32::from_bits(sum_sq_bits);
    let root = f32::from_bits(root_bits);
    let d = (a * 1.5f32 + b) / 2.0f32;
    (sum_sq - 25.0f32).abs() < 0.001 && (root - 5.0f32).abs() < 0.001 && (d - 4.25f32).abs() < 0.001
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

    // 2. USARTv2 TX/RX smoke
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
                        fail |= FAIL_UART;
                        break;
                    }
                }
                Err(_) => {
                    fail |= FAIL_UART;
                    break;
                }
            }
        }
    }
    if rx_buf != *b"OK" {
        fail |= FAIL_UART;
    }

    // 3. SPIv2 loopback smoke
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
        fail |= FAIL_SPI;
    }

    // 4. I2Cv2 write smoke (SSD1306 @ 0x3C)
    let scl = gpiob.pb8.into_alternate_open_drain();
    let sda = gpiob.pb7.into_alternate_open_drain();
    let mut i2c = dp.I2C1.i2c(
        (sda, scl),
        stm32g4xx_hal::i2c::Config::new(100u32.kHz()),
        &mut rcc,
    );
    if i2c.write(0x3Cu8, &[0x00, 0xAF]).is_err()
        || i2c.write(0x3Cu8, &[0x40, 0xAA, 0x55]).is_err()
    {
        fail |= FAIL_I2C;
    }

    // 5. TIM2 1 ms update IRQ (>= 3 times)
    let rcc_raw = unsafe { &*stm32::RCC::ptr() };
    rcc_raw.apb1enr1().modify(|_, w| w.tim2en().set_bit());
    let tim2 = unsafe { &*stm32::TIM2::ptr() };
    tim2.cr1().reset();
    tim2.psc().write(|w| unsafe { w.psc().bits(169) }); // 170 MHz / 170 = 1 MHz
    tim2.arr().write(|w| unsafe { w.bits(999) });      // 1 ms period
    tim2.cnt().write(|w| unsafe { w.bits(0) });
    tim2.sr().write(|w| unsafe { w.bits(0) });
    tim2.dier().write(|w| w.uie().set_bit());
    unsafe { NVIC::unmask(stm32::Interrupt::TIM2) };
    tim2.cr1().write(|w| w.cen().set_bit());

    // Wait for >= 3 TIM2 IRQs using WFI (checks WFI wakeup & virtual time)
    let mut delay = cp.SYST.delay(&rcc.clocks);
    let mut wfi_iters = 0u32;
    while TIM2_CNT.load(Ordering::Relaxed) < 3 && wfi_iters < 30 {
        asm::wfi();
        wfi_iters += 1;
    }
    if TIM2_CNT.load(Ordering::Relaxed) < 3 {
        // Fallback short delay poll to distinguish WFI bug vs TIM2 bug
        for _ in 0..10 {
            delay.delay_ms(1u32);
            if TIM2_CNT.load(Ordering::Relaxed) >= 3 {
                break;
            }
        }
    }
    if TIM2_CNT.load(Ordering::Relaxed) < 3 {
        fail |= FAIL_TIM2;
    }

    // 6. DMA1 Channel 1 M2M transfer (16 words) + HT/TC flags & IRQ
    rcc_raw.ahb1enr().modify(|_, w| w.dma1en().set_bit().dmamux1en().set_bit());
    let src_ptr: u32;
    let dst_ptr: u32;
    unsafe {
        for i in 0..16 {
            DMA_SRC[i] = 0x5A00_0000 | ((i as u32) * 0x1111);
            DMA_DST[i] = 0;
        }
        src_ptr = core::ptr::addr_of!(DMA_SRC) as u32;
        dst_ptr = core::ptr::addr_of_mut!(DMA_DST) as u32;
    }
    let dma = unsafe { &*stm32::DMA1::ptr() };
    let dmamux = unsafe { &*stm32::DMAMUX::ptr() };
    dmamux.ccr(0).write(|w| unsafe { w.dmareq_id().bits(0) }); // MEM2MEM
    dma.ifcr().write(|w| unsafe { w.bits(0x0F) });
    let ch1 = dma.ch1();
    ch1.cr().write(|w| unsafe { w.bits(0) });
    ch1.par().write(|w| unsafe { w.bits(src_ptr) });
    ch1.mar().write(|w| unsafe { w.bits(dst_ptr) });
    ch1.ndtr().write(|w| unsafe { w.bits(16) });
    unsafe { NVIC::unmask(stm32::Interrupt::DMA1_CH1) };
    // MEM2MEM(14) | PL(13:12)=2 | MSIZE(11:10)=2(32b) | PSIZE(9:8)=2(32b) | MINC(7) | PINC(6) | HTIE(2) | TCIE(1) | EN(0)
    ch1.cr().write(|w| unsafe {
        w.bits((1 << 14) | (2 << 12) | (2 << 10) | (2 << 8) | (1 << 7) | (1 << 6) | (1 << 2) | (1 << 1) | 1)
    });

    let mut tries = 100_000u32;
    while tries > 0 {
        let isr = dma.isr().read().bits();
        if (isr & (1 << 2)) != 0 {
            DMA_HT_SEEN.store(1, Ordering::Relaxed);
        }
        if (isr & (1 << 1)) != 0 || DMA_TC_SEEN.load(Ordering::Relaxed) != 0 {
            DMA_TC_SEEN.store(1, Ordering::Relaxed);
            break;
        }
        tries -= 1;
    }
    let dma_data_ok = unsafe { DMA_SRC == DMA_DST };
    if !dma_data_ok {
        fail |= FAIL_DMA_DATA;
    }
    if DMA_IRQ_CNT.load(Ordering::Relaxed) == 0 && DMA_TC_SEEN.load(Ordering::Relaxed) == 0 {
        fail |= FAIL_DMA_IRQ;
    }

    // 7. ADC1 (G4 v3): ADCAL -> ADEN/ADRDY -> CH1 single conversion (expect 2048)
    rcc_raw.ahb2enr().modify(|_, w| w.adc12en().set_bit());
    rcc_raw.ccipr().modify(|_, w| unsafe { w.adc12sel().bits(0b10) }); // SYSCLK
    let adc1 = unsafe { &*stm32::ADC1::ptr() };
    // Exit deep power down, enable voltage regulator
    adc1.cr().write(|w| w.deeppwd().clear_bit().advregen().set_bit());
    for _ in 0..1000 {
        asm::nop();
    }
    // Start calibration (ADCAL bit 31) and wait for self-clear
    adc1.cr().modify(|_, w| w.adcal().set_bit());
    let mut cal_tries = 100_000u32;
    while adc1.cr().read().adcal().bit_is_set() && cal_tries > 0 {
        cal_tries -= 1;
    }
    if cal_tries == 0 {
        fail |= FAIL_ADC_CAL;
    }

    // Clear ADRDY, set ADEN, wait for ADRDY
    adc1.isr().write(|w| w.adrdy().clear_bit_by_one());
    adc1.cr().modify(|_, w| w.aden().set_bit());
    let mut rdy_tries = 100_000u32;
    while adc1.isr().read().adrdy().bit_is_clear() && rdy_tries > 0 {
        rdy_tries -= 1;
    }
    if rdy_tries == 0 {
        fail |= FAIL_ADC_RDY;
    }

    // Configure CH1 as rank 1 (L=0 -> 1 conversion), software start
    adc1.sqr1().write(|w| unsafe { w.l().bits(0).sq1().bits(1) });
    adc1.isr().write(|w| w.eoc().clear_bit_by_one().eos().clear_bit_by_one());
    adc1.cr().modify(|_, w| w.adstart().set_bit());
    let mut conv_tries = 100_000u32;
    while adc1.isr().read().eoc().bit_is_clear() && conv_tries > 0 {
        conv_tries -= 1;
    }
    if conv_tries == 0 {
        fail |= FAIL_ADC_CONV;
    } else {
        let raw = adc1.dr().read().rdata().bits() as u32;
        ADC_VAL.store(raw, Ordering::Relaxed);
        if raw != 2048 {
            fail |= FAIL_ADC_VAL;
        }
    }

    // 8. EXTI0: software trigger inside main + keep armed for post-run --exti 0:rising
    let exti = unsafe { &*stm32::EXTI::ptr() };
    exti.imr1().modify(|_, w| w.im0().set_bit());
    exti.rtsr1().modify(|_, w| w.rt0().set_bit());
    unsafe { NVIC::unmask(stm32::Interrupt::EXTI0) };
    exti.swier1().write(|w| w.swi0().set_bit());
    for _ in 0..200 {
        if EXTI0_CNT.load(Ordering::Relaxed) >= 1 {
            break;
        }
        asm::nop();
    }
    if EXTI0_CNT.load(Ordering::Relaxed) < 1 {
        fail |= FAIL_EXTI0;
    }

    // Flush pre-FPU peripheral results before running FPU check (so missing FPU
    // support in interp doesn't hide TIM2/DMA1/ADC1/EXTI0 results).
    FAIL_MASK.store(fail, Ordering::Relaxed);
    let _ = write!(
        tx,
        "PRE_FPU:TIM={}:DMA={}:DMAIRQ={}:HT={}:TC={}:ADC={}:CR={:#x}:ISR={:#x}:EXTI={}:FAIL={fail:#x}\n",
        TIM2_CNT.load(Ordering::Relaxed),
        if (fail & (FAIL_DMA_DATA | FAIL_DMA_IRQ)) == 0 { "OK" } else { "ERR" },
        DMA_IRQ_CNT.load(Ordering::Relaxed),
        DMA_HT_SEEN.load(Ordering::Relaxed),
        DMA_TC_SEEN.load(Ordering::Relaxed),
        ADC_VAL.load(Ordering::Relaxed),
        adc1.cr().read().bits(),
        adc1.isr().read().bits(),
        EXTI0_CNT.load(Ordering::Relaxed),
    );
    update_mailbox();

    // 9. FPU check (strict; will fault on interp lacking VFP/FPU decoding)
    if !test_fpu() {
        fail |= FAIL_FPU;
    }

    FAIL_MASK.store(fail, Ordering::Relaxed);
    let tim_cnt = TIM2_CNT.load(Ordering::Relaxed);
    let exti_cnt = EXTI0_CNT.load(Ordering::Relaxed);
    let adc_val = ADC_VAL.load(Ordering::Relaxed);
    let dma_ok = (fail & (FAIL_DMA_DATA | FAIL_DMA_IRQ)) == 0;
    let fpu_ok = (fail & FAIL_FPU) == 0;

    if fail == 0 {
        let _ = write!(
            tx,
            "HAL_G4_IRQ:TIM={tim_cnt}:DMA=OK:ADC={adc_val}:EXTI={exti_cnt}:FPU=OK:PASS\n"
        );
    } else {
        let _ = write!(
            tx,
            "HAL_G4_IRQ:TIM={tim_cnt}:DMA={}:ADC={adc_val}:EXTI={exti_cnt}:FPU={}:DMAIRQ={}:HT={}:TC={}:FAIL={fail:#x}\n",
            if dma_ok { "OK" } else { "ERR" },
            if fpu_ok { "OK" } else { "ERR" },
            DMA_IRQ_CNT.load(Ordering::Relaxed),
            DMA_HT_SEEN.load(Ordering::Relaxed),
            DMA_TC_SEEN.load(Ordering::Relaxed),
        );
    }

    loop {
        update_mailbox();
        asm::wfi();
    }
}
