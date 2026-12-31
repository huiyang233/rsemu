/* Shared minimal STM32F407 register definitions (RM0090). */
#ifndef STM32F407_MIN_H
#define STM32F407_MIN_H

#include <stdint.h>

#define REG32(addr) (*(volatile uint32_t *)(addr))
#define REG16(addr) (*(volatile uint16_t *)(addr))
#define REG8(addr)  (*(volatile uint8_t  *)(addr))

/* Cortex-M4 Core Peripherals */
#define SCB_ICSR        REG32(0xE000ED04u)
#define SCB_VTOR        REG32(0xE000ED08u)
#define SYST_CSR        REG32(0xE000E010u)
#define SYST_RVR        REG32(0xE000E014u)
#define SYST_CVR        REG32(0xE000E018u)
#define NVIC_ISER(n)    REG32(0xE000E100u + 4u * (n))
#define NVIC_ICER(n)    REG32(0xE000E180u + 4u * (n))
#define NVIC_ISPR(n)    REG32(0xE000E200u + 4u * (n))
#define NVIC_ICPR(n)    REG32(0xE000E280u + 4u * (n))
#define NVIC_IPR(n)     REG8 (0xE000E400u + (n))

static inline void nvic_enable_irq(uint32_t irq) {
    NVIC_ISER(irq >> 5) = 1u << (irq & 31u);
}

static inline void done(uint32_t r0, uint32_t r1, uint32_t r2, uint32_t r3) {
    register uint32_t _r0 __asm__("r0") = r0;
    register uint32_t _r1 __asm__("r1") = r1;
    register uint32_t _r2 __asm__("r2") = r2;
    register uint32_t _r3 __asm__("r3") = r3;
    for (;;) {
        __asm__ volatile("wfi" :: "r"(_r0), "r"(_r1), "r"(_r2), "r"(_r3) : "memory");
    }
}

static inline void halt_regs(uint32_t r0, uint32_t r1, uint32_t r2, uint32_t r3) {
    register uint32_t _r0 __asm__("r0") = r0;
    register uint32_t _r1 __asm__("r1") = r1;
    register uint32_t _r2 __asm__("r2") = r2;
    register uint32_t _r3 __asm__("r3") = r3;
    __asm__ volatile("1: b 1b" :: "r"(_r0), "r"(_r1), "r"(_r2), "r"(_r3) : "memory");
    __builtin_unreachable();
}

/* RCC (RM0090 7.3) */
#define RCC_BASE        0x40023800u
#define RCC_CR          REG32(RCC_BASE + 0x00u)
#define RCC_PLLCFGR     REG32(RCC_BASE + 0x04u)
#define RCC_CFGR        REG32(RCC_BASE + 0x08u)
#define RCC_AHB1ENR     REG32(RCC_BASE + 0x30u)
#define RCC_APB1ENR     REG32(RCC_BASE + 0x40u)
#define RCC_APB2ENR     REG32(RCC_BASE + 0x44u)

/* FLASH (RM0090 3.9) */
#define FLASH_BASE      0x40023C00u
#define FLASH_ACR       REG32(FLASH_BASE + 0x00u)

/* GPIO (RM0090 8.4) */
#define GPIOA_BASE      0x40020000u
#define GPIOA_MODER     REG32(GPIOA_BASE + 0x00u)
#define GPIOA_OTYPER    REG32(GPIOA_BASE + 0x04u)
#define GPIOA_OSPEEDR   REG32(GPIOA_BASE + 0x08u)
#define GPIOA_PUPDR     REG32(GPIOA_BASE + 0x0Cu)
#define GPIOA_IDR       REG32(GPIOA_BASE + 0x10u)
#define GPIOA_ODR       REG32(GPIOA_BASE + 0x14u)
#define GPIOA_BSRR      REG32(GPIOA_BASE + 0x18u)
#define GPIOA_LCKR      REG32(GPIOA_BASE + 0x1Cu)
#define GPIOA_AFRL      REG32(GPIOA_BASE + 0x20u)
#define GPIOA_AFRH      REG32(GPIOA_BASE + 0x24u)

#define GPIOB_BASE      0x40020400u
#define GPIOB_MODER     REG32(GPIOB_BASE + 0x00u)
#define GPIOB_IDR       REG32(GPIOB_BASE + 0x10u)
#define GPIOB_ODR       REG32(GPIOB_BASE + 0x14u)
#define GPIOB_BSRR      REG32(GPIOB_BASE + 0x18u)

/* EXTI (RM0090 12.3) */
#define EXTI_BASE       0x40013C00u
#define EXTI_IMR        REG32(EXTI_BASE + 0x00u)
#define EXTI_EMR        REG32(EXTI_BASE + 0x04u)
#define EXTI_RTSR       REG32(EXTI_BASE + 0x08u)
#define EXTI_FTSR       REG32(EXTI_BASE + 0x0Cu)
#define EXTI_SWIER      REG32(EXTI_BASE + 0x10u)
#define EXTI_PR         REG32(EXTI_BASE + 0x14u)

/* TIM2 (RM0090 18.4) */
#define TIM2_BASE       0x40000000u
#define TIM2_CR1        REG32(TIM2_BASE + 0x00u)
#define TIM2_DIER       REG32(TIM2_BASE + 0x0Cu)
#define TIM2_SR         REG32(TIM2_BASE + 0x10u)
#define TIM2_EGR        REG32(TIM2_BASE + 0x14u)
#define TIM2_CNT        REG32(TIM2_BASE + 0x24u)
#define TIM2_PSC        REG32(TIM2_BASE + 0x28u)
#define TIM2_ARR        REG32(TIM2_BASE + 0x2Cu)

/* USART1 (RM0090 30.6) */
#define USART1_BASE     0x40011000u
#define USART1_SR       REG32(USART1_BASE + 0x00u)
#define USART1_DR       REG32(USART1_BASE + 0x04u)
#define USART1_BRR      REG32(USART1_BASE + 0x08u)
#define USART1_CR1      REG32(USART1_BASE + 0x0Cu)
#define USART1_CR2      REG32(USART1_BASE + 0x10u)

/* SPI1 (RM0090 28.5) */
#define SPI1_BASE       0x40013000u
#define SPI1_CR1        REG32(SPI1_BASE + 0x00u)
#define SPI1_CR2        REG32(SPI1_BASE + 0x04u)
#define SPI1_SR         REG32(SPI1_BASE + 0x08u)
#define SPI1_DR         REG32(SPI1_BASE + 0x0Cu)

/* I2C1 (RM0090 27.6) */
#define I2C1_BASE       0x40005400u
#define I2C1_CR1        REG32(I2C1_BASE + 0x00u)
#define I2C1_CR2        REG32(I2C1_BASE + 0x04u)
#define I2C1_DR         REG32(I2C1_BASE + 0x10u)
#define I2C1_SR1        REG32(I2C1_BASE + 0x14u)
#define I2C1_SR2        REG32(I2C1_BASE + 0x18u)
#define I2C1_CCR        REG32(I2C1_BASE + 0x1Cu)
#define I2C1_TRISE      REG32(I2C1_BASE + 0x20u)

/* DMA2 (RM0090 10.5) */
#define DMA2_BASE       0x40026400u
#define DMA2_LISR       REG32(DMA2_BASE + 0x00u)
#define DMA2_HISR       REG32(DMA2_BASE + 0x04u)
#define DMA2_LIFCR      REG32(DMA2_BASE + 0x08u)
#define DMA2_HIFCR      REG32(DMA2_BASE + 0x0Cu)
#define DMA2_S0CR       REG32(DMA2_BASE + 0x10u)
#define DMA2_S0NDTR     REG32(DMA2_BASE + 0x14u)
#define DMA2_S0PAR      REG32(DMA2_BASE + 0x18u)
#define DMA2_S0M0AR     REG32(DMA2_BASE + 0x1Cu)

/* ADC1 (RM0090 13.13) */
#define ADC1_BASE       0x40012000u
#define ADC1_SR         REG32(ADC1_BASE + 0x00u)
#define ADC1_CR1        REG32(ADC1_BASE + 0x04u)
#define ADC1_CR2        REG32(ADC1_BASE + 0x08u)
#define ADC1_SMPR2      REG32(ADC1_BASE + 0x10u)
#define ADC1_SQR1       REG32(ADC1_BASE + 0x2Cu)
#define ADC1_SQR3       REG32(ADC1_BASE + 0x34u)
#define ADC1_DR         REG32(ADC1_BASE + 0x4Cu)

/* Standard startup helper: copy .data and zero .bss. */
extern uint32_t _sidata, _sdata, _edata, _sbss, _ebss, _estack;

static inline void startup_init(void) {
    uint32_t *src = &_sidata;
    uint32_t *dst = &_sdata;
    while (dst < &_edata) {
        *dst++ = *src++;
    }
    dst = &_sbss;
    while (dst < &_ebss) {
        *dst++ = 0;
    }
}

#endif
