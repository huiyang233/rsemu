#![no_std]
#![no_main]

use core::fmt::Write;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicU32, Ordering};
use cortex_m::asm;
use cortex_m::peripheral::syst::SystClkSource;
use cortex_m_rt::{entry, exception, ExceptionFrame};
use stm32f1xx_hal::pac::{self, interrupt};
use stm32f1xx_hal::prelude::*;
use stm32f1xx_hal::rcc::Config;
use stm32f1xx_hal::serial::{Config as SerialConfig, Serial};

const MAILBOX_ADDR: *mut u32 = 0x2000_4F00 as *mut u32;
const PASS_MAGIC: u32 = 0xCAFE_F101;

const FAIL_TIM2: u32 = 1 << 0;
const FAIL_DMA_M2M: u32 = 1 << 1;
const FAIL_DMA_M2M_HT: u32 = 1 << 2;
const FAIL_DMA_M2P: u32 = 1 << 3;
const FAIL_ADC_CAL: u32 = 1 << 4;
const FAIL_ADC_VAL: u32 = 1 << 5;
const FAIL_EXTI_SWIER: u32 = 1 << 6;
const FAIL_EXTI_PR: u32 = 1 << 7;
const FAIL_BITBAND: u32 = 1 << 8;
const FAIL_SYSTICK_WFI: u32 = 1 << 9;

static SYSTICK_COUNT: AtomicU32 = AtomicU32::new(0);
static TIM2_COUNT: AtomicU32 = AtomicU32::new(0);
static EXTI0_COUNT: AtomicU32 = AtomicU32::new(0);
static DMA_CH1_FLAGS: AtomicU32 = AtomicU32::new(0); // bit0=HT, bit1=TC, bit2=TE
static DMA_CH4_FLAGS: AtomicU32 = AtomicU32::new(0); // bit0=HT, bit1=TC, bit2=TE

static mut BB_TARGET: u32 = 0;
static DMA_SRC: [u32; 8] = [
    0x1122_3344,
    0x5566_7788,
    0x99AA_BBCC,
    0xDDEE_FF00,
    0xCAFE_BABE,
    0x0123_4567,
    0x89AB_CDEF,
    0xA55A_3CC3,
];
static mut DMA_DST: [u32; 8] = [0; 8];
static DMA_UART_MSG: &[u8] = b"DMA_M2P:";

static FINAL_MAGIC: AtomicU32 = AtomicU32::new(0);
static FINAL_FAIL: AtomicU32 = AtomicU32::new(0);
static FINAL_ADC: AtomicU32 = AtomicU32::new(0);
static FINAL_DMA_INFO: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
fn update_mailbox() {
    let tim = TIM2_COUNT.load(Ordering::Relaxed);
    let exti = EXTI0_COUNT.load(Ordering::Relaxed);
    let adc = FINAL_ADC.load(Ordering::Relaxed);
    let dma = FINAL_DMA_INFO.load(Ordering::Relaxed);
    let magic = FINAL_MAGIC.load(Ordering::Relaxed);
    let fail = FINAL_FAIL.load(Ordering::Relaxed);
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), magic);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), fail);
        core::ptr::write_volatile(MAILBOX_ADDR.add(2), (dma << 16) | (tim & 0xFFFF));
        core::ptr::write_volatile(MAILBOX_ADDR.add(3), (exti << 16) | (adc & 0xFFFF));
    }
}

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

#[exception]
fn SysTick() {
    SYSTICK_COUNT.fetch_add(1, Ordering::Relaxed);
}

#[interrupt]
fn TIM2() {
    let tim2 = unsafe { &*pac::TIM2::ptr() };
    if tim2.sr().read().uif().bit_is_set() {
        tim2.sr().modify(|_, w| w.uif().clear());
        TIM2_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

#[interrupt]
fn EXTI0() {
    let exti = unsafe { &*pac::EXTI::ptr() };
    if exti.pr().read().pr0().bit_is_set() {
        exti.pr().write(|w| w.pr0().clear_bit_by_one());
        EXTI0_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

#[interrupt]
fn DMA1_CHANNEL1() {
    let dma = unsafe { &*pac::DMA1::ptr() };
    let isr = dma.isr().read();
    let mut flags = DMA_CH1_FLAGS.load(Ordering::Relaxed);
    if isr.htif1().bit_is_set() {
        flags |= 1 << 0;
    }
    if isr.tcif1().bit_is_set() {
        flags |= 1 << 1;
    }
    if isr.teif1().bit_is_set() {
        flags |= 1 << 2;
    }
    DMA_CH1_FLAGS.store(flags, Ordering::Relaxed);
    dma.ifcr().write(|w| w.cgif1().set_bit());
}

#[interrupt]
fn DMA1_CHANNEL4() {
    let dma = unsafe { &*pac::DMA1::ptr() };
    let isr = dma.isr().read();
    let mut flags = DMA_CH4_FLAGS.load(Ordering::Relaxed);
    if isr.htif4().bit_is_set() {
        flags |= 1 << 0;
    }
    if isr.tcif4().bit_is_set() {
        flags |= 1 << 1;
    }
    if isr.teif4().bit_is_set() {
        flags |= 1 << 2;
    }
    DMA_CH4_FLAGS.store(flags, Ordering::Relaxed);
    dma.ifcr().write(|w| w.cgif4().set_bit());
}

#[entry]
fn main() -> ! {
    let dp = pac::Peripherals::take().unwrap();
    let mut cp = cortex_m::Peripherals::take().unwrap();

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

    // 1. SysTick 1 kHz (72 MHz / 72000 = 1 ms)
    cp.SYST.set_clock_source(SystClkSource::Core);
    cp.SYST.set_reload(72_000 - 1);
    cp.SYST.clear_current();
    cp.SYST.enable_interrupt();
    cp.SYST.enable_counter();

    // 2. SRAM Bit-Band test on BB_TARGET bit 7
    unsafe {
        let addr = core::ptr::addr_of_mut!(BB_TARGET) as u32;
        core::ptr::write_volatile(addr as *mut u32, 0);
        let alias = (0x2200_0000 + (addr - 0x2000_0000) * 32 + 7 * 4) as *mut u32;
        core::ptr::write_volatile(alias, 1);
        let set_val = core::ptr::read_volatile(addr as *const u32);
        core::ptr::write_volatile(alias, 0);
        let clr_val = core::ptr::read_volatile(addr as *const u32);
        if set_val != (1 << 7) || clr_val != 0 {
            fail |= FAIL_BITBAND;
        }
    }

    // 3. TIM2 1 ms periodic update IRQ (>= 3 times)
    let rcc_raw = unsafe { &*pac::RCC::ptr() };
    rcc_raw.apb1enr().modify(|_, w| w.tim2en().set_bit());
    let tim2 = unsafe { &*pac::TIM2::ptr() };
    // TIM2CLK = 2 * PCLK1 = 72 MHz -> 1 MHz counter -> 1 ms period
    tim2.psc().write(|w| unsafe { w.psc().bits(71) });
    tim2.arr().write(|w| unsafe { w.arr().bits(999) });
    tim2.egr().write(|w| w.ug().set_bit());
    tim2.sr().write(|w| w.uif().clear());
    tim2.dier().write(|w| w.uie().set_bit());
    unsafe {
        pac::NVIC::unmask(pac::Interrupt::TIM2);
    }
    tim2.cr1().write(|w| w.cen().set_bit());

    let t_start = SYSTICK_COUNT.load(Ordering::Relaxed);
    while TIM2_COUNT.load(Ordering::Relaxed) < 3 {
        if SYSTICK_COUNT.load(Ordering::Relaxed).wrapping_sub(t_start) > 20 {
            break;
        }
        asm::wfi();
    }
    tim2.cr1().modify(|_, w| w.cen().clear_bit());
    let tim_cnt = TIM2_COUNT.load(Ordering::Relaxed);
    if tim_cnt < 3 {
        fail |= FAIL_TIM2;
    }

    // 4. DMA1 Channel1 M2M (8 x u32 = 32 bytes) with HT + TC IRQ
    rcc_raw.ahbenr().modify(|_, w| w.dma1en().set_bit());
    let dma = unsafe { &*pac::DMA1::ptr() };
    DMA_CH1_FLAGS.store(0, Ordering::Relaxed);
    unsafe {
        pac::NVIC::unmask(pac::Interrupt::DMA1_CHANNEL1);
    }
    let ch1 = dma.ch(0);
    ch1.cr().reset();
    ch1.par()
        .write(|w| unsafe { w.pa().bits(DMA_SRC.as_ptr() as u32) });
    ch1.mar()
        .write(|w| unsafe { w.ma().bits(core::ptr::addr_of_mut!(DMA_DST) as u32) });
    ch1.ndtr()
        .write(|w| unsafe { w.ndt().bits(DMA_SRC.len() as u16) });
    ch1.cr().write(|w| {
        w.mem2mem()
            .set_bit()
            .pl()
            .high()
            .msize()
            .bits32()
            .psize()
            .bits32()
            .minc()
            .set_bit()
            .pinc()
            .set_bit()
            .dir()
            .from_peripheral()
            .tcie()
            .set_bit()
            .htie()
            .set_bit()
            .teie()
            .set_bit()
            .en()
            .set_bit()
    });
    let t_dma = SYSTICK_COUNT.load(Ordering::Relaxed);
    while (DMA_CH1_FLAGS.load(Ordering::Relaxed) & (1 << 1)) == 0 {
        if SYSTICK_COUNT.load(Ordering::Relaxed).wrapping_sub(t_dma) > 10 {
            break;
        }
        asm::nop();
    }
    let ch1_flags = DMA_CH1_FLAGS.load(Ordering::Relaxed);
    let m2m_match = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(DMA_DST)) == DMA_SRC };
    if (ch1_flags & (1 << 1)) == 0 || (ch1_flags & (1 << 2)) != 0 || !m2m_match {
        fail |= FAIL_DMA_M2M;
    }
    if (ch1_flags & (1 << 0)) == 0 {
        fail |= FAIL_DMA_M2M_HT;
    }

    // 5. DMA1 Channel4 M2P to USART1->DR
    let usart1 = unsafe { &*pac::USART1::ptr() };
    usart1.cr3().modify(|_, w| w.dmat().set_bit());
    DMA_CH4_FLAGS.store(0, Ordering::Relaxed);
    unsafe {
        pac::NVIC::unmask(pac::Interrupt::DMA1_CHANNEL4);
    }
    let ch4 = dma.ch(3);
    ch4.cr().reset();
    ch4.par()
        .write(|w| unsafe { w.pa().bits(usart1.dr().as_ptr() as u32) });
    ch4.mar()
        .write(|w| unsafe { w.ma().bits(DMA_UART_MSG.as_ptr() as u32) });
    ch4.ndtr()
        .write(|w| unsafe { w.ndt().bits(DMA_UART_MSG.len() as u16) });
    ch4.cr().write(|w| {
        w.pl()
            .medium()
            .msize()
            .bits8()
            .psize()
            .bits8()
            .minc()
            .set_bit()
            .pinc()
            .clear_bit()
            .dir()
            .from_memory()
            .tcie()
            .set_bit()
            .htie()
            .set_bit()
            .teie()
            .set_bit()
            .en()
            .set_bit()
    });
    let t_m2p = SYSTICK_COUNT.load(Ordering::Relaxed);
    while (DMA_CH4_FLAGS.load(Ordering::Relaxed) & (1 << 1)) == 0 {
        if SYSTICK_COUNT.load(Ordering::Relaxed).wrapping_sub(t_m2p) > 15 {
            break;
        }
        asm::nop();
    }
    let ch4_flags = DMA_CH4_FLAGS.load(Ordering::Relaxed);
    if (ch4_flags & (1 << 1)) == 0 || (ch4_flags & (1 << 2)) != 0 {
        fail |= FAIL_DMA_M2P;
    }
    usart1.cr3().modify(|_, w| w.dmat().clear_bit());

    // 6. ADC1 (F1): ADCPRE=/6 (12 MHz), ADON, RSTCAL + CAL self-clear, CH1 single sample
    rcc_raw.cfgr().modify(|_, w| w.adcpre().div6());
    rcc_raw.apb2enr().modify(|_, w| w.adc1en().set_bit());
    let adc1 = unsafe { &*pac::ADC1::ptr() };
    adc1.cr2().modify(|_, w| w.adon().set_bit());
    for _ in 0..64 {
        asm::nop();
    }
    // Reset calibration (RSTCAL bit 3)
    adc1.cr2().modify(|_, w| w.rstcal().set_bit());
    let mut tries = 10_000u32;
    while adc1.cr2().read().rstcal().bit_is_set() && tries > 0 {
        tries -= 1;
    }
    // Start calibration (CAL bit 2)
    adc1.cr2().modify(|_, w| w.cal().set_bit());
    let mut cal_tries = 10_000u32;
    while adc1.cr2().read().cal().bit_is_set() && cal_tries > 0 {
        cal_tries -= 1;
    }
    if tries == 0 || cal_tries == 0 {
        fail |= FAIL_ADC_CAL;
    }

    // Select channel 1 in regular sequence 1, software trigger
    adc1.sqr1().write(|w| unsafe { w.l().bits(0) });
    adc1.sqr3().write(|w| unsafe { w.sq1().bits(1) });
    adc1.smpr2().modify(|_, w| w.smp1().cycles55_5());
    adc1.cr2()
        .modify(|_, w| w.extsel().swstart().exttrig().set_bit());
    adc1.sr().write(|w| w.eoc().clear_bit());
    adc1.cr2().modify(|_, w| w.swstart().set_bit());
    let mut adc_tries = 50_000u32;
    while adc1.sr().read().eoc().bit_is_clear() && adc_tries > 0 {
        adc_tries -= 1;
    }
    let adc_val = adc1.dr().read().data().bits() as u32;
    if adc_tries == 0 || adc_val != 2048 {
        fail |= FAIL_ADC_VAL;
    }

    // 7. EXTI0: SWIER software trigger test, verify PR cleared by W1C, keep armed for post-run --exti 0:rising
    rcc_raw.apb2enr().modify(|_, w| w.afioen().set_bit());
    let exti = unsafe { &*pac::EXTI::ptr() };
    exti.rtsr().modify(|_, w| w.tr0().set_bit());
    exti.imr().modify(|_, w| w.mr0().set_bit());
    exti.pr().write(|w| w.pr0().clear_bit_by_one());
    EXTI0_COUNT.store(0, Ordering::Relaxed);
    unsafe {
        pac::NVIC::unmask(pac::Interrupt::EXTI0);
    }
    exti.swier().write(|w| w.swier0().set_bit());
    asm::dsb();
    asm::isb();
    let exti_cnt = EXTI0_COUNT.load(Ordering::Relaxed);
    if exti_cnt < 1 {
        fail |= FAIL_EXTI_SWIER;
    }
    if exti.pr().read().pr0().bit_is_set() {
        fail |= FAIL_EXTI_PR;
    }

    // 8. WFI SysTick check (wait until >= 10 ms total ticks)
    let wfi_start = SYSTICK_COUNT.load(Ordering::Relaxed);
    let mut loops = 0u32;
    while SYSTICK_COUNT.load(Ordering::Relaxed) < 10 && loops < 100 {
        asm::wfi();
        loops += 1;
    }
    let syst_cnt = SYSTICK_COUNT.load(Ordering::Relaxed);
    if syst_cnt < 10 || syst_cnt <= wfi_start && wfi_start < 10 {
        fail |= FAIL_SYSTICK_WFI;
    }

    let dma_info = (ch1_flags & 0xF) | ((ch4_flags & 0xF) << 4);
    let magic = if fail == 0 {
        PASS_MAGIC
    } else {
        0xDEAD_0000 | (fail & 0xFFFF)
    };
    FINAL_MAGIC.store(magic, Ordering::Relaxed);
    FINAL_FAIL.store(fail, Ordering::Relaxed);
    FINAL_ADC.store(adc_val, Ordering::Relaxed);
    FINAL_DMA_INFO.store(dma_info, Ordering::Relaxed);

    if fail == 0 {
        let _ = write!(
            tx,
            "HAL_F1_IRQ:TIM={tim_cnt}:DMA=OK:ADC={adc_val}:EXTI={exti_cnt}:BB=OK:SYST={syst_cnt}:PASS\n"
        );
    } else {
        let _ = write!(
            tx,
            "HAL_F1_IRQ:TIM={tim_cnt}:DMA=0x{dma_info:x}:ADC={adc_val}:EXTI={exti_cnt}:SYST={syst_cnt}:FAIL=0x{fail:x}\n"
        );
    }

    loop {
        update_mailbox();
        asm::wfi();
    }
}
