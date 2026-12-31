#ifndef STM32G431_COMMON_H
#define STM32G431_COMMON_H

#include <stdint.h>

#define REG32(addr) (*(volatile uint32_t *)(addr))
#define REG16(addr) (*(volatile uint16_t *)(addr))
#define REG8(addr)  (*(volatile uint8_t *)(addr))

/* Cortex-M4 Core Peripherals */
#define SYST_CSR    REG32(0xE000E010u)
#define SYST_RVR    REG32(0xE000E014u)
#define SYST_CVR    REG32(0xE000E018u)

#define NVIC_ISER0  REG32(0xE000E100u)
#define NVIC_ISER1  REG32(0xE000E104u)

static inline void nvic_enable_irq(uint32_t irq) {
    if (irq < 32u) {
        NVIC_ISER0 = 1u << irq;
    } else if (irq < 64u) {
        NVIC_ISER1 = 1u << (irq - 32u);
    }
}

/* Result mailbox placed at 0x20007000 */
typedef struct {
    uint32_t magic;      /* 0xCAFE0431 PASS, 0xDEAD0431 FAIL */
    uint32_t fail_mask;
    uint32_t v0;
    uint32_t v1;
    uint32_t v2;
    uint32_t v3;
    uint32_t v4;
    uint32_t v5;
    uint32_t v6;
    uint32_t v7;
    uint32_t v8;
    uint32_t v9;
    uint32_t v10;
    uint32_t v11;
    uint32_t v12;
    uint32_t v13;
} test_result_t;

#define RESULT ((volatile test_result_t *)0x20007000u)

#define MAGIC_PASS 0xCAFE0431u
#define MAGIC_FAIL 0xDEAD0431u

static inline void finish(uint32_t fail_mask) {
    RESULT->fail_mask = fail_mask;
    RESULT->magic = (fail_mask == 0u) ? MAGIC_PASS : MAGIC_FAIL;
    register uint32_t r0 __asm__("r0") = RESULT->magic;
    register uint32_t r1 __asm__("r1") = fail_mask;
    register uint32_t r2 __asm__("r2") = RESULT->v0;
    register uint32_t r3 __asm__("r3") = RESULT->v1;
    __asm__ volatile(
        "1: b 1b\n"
        :
        : "r"(r0), "r"(r1), "r"(r2), "r"(r3)
        : "memory"
    );
    __builtin_unreachable();
}

/* Peripheral bases (RM0440 Table 3) */
#define TIM2_BASE   0x40000000u
#define I2C1_BASE   0x40005400u
#define SPI1_BASE   0x40013000u
#define USART1_BASE 0x40013800u
#define DMA1_BASE   0x40020000u
#define RCC_BASE    0x40021000u
#define FLASH_BASE  0x40022000u
#define GPIOA_BASE  0x48000000u
#define GPIOB_BASE  0x48000400u
#define GPIOC_BASE  0x48000800u

/* RCC G4 (RM0440 7.4) */
#define RCC_CR       REG32(RCC_BASE + 0x00u)
#define RCC_CFGR     REG32(RCC_BASE + 0x08u)
#define RCC_PLLCFGR  REG32(RCC_BASE + 0x0Cu)
#define RCC_AHB1ENR  REG32(RCC_BASE + 0x48u)
#define RCC_AHB2ENR  REG32(RCC_BASE + 0x4Cu)
#define RCC_APB1ENR1 REG32(RCC_BASE + 0x58u)
#define RCC_APB2ENR  REG32(RCC_BASE + 0x60u)

#define FLASH_ACR    REG32(FLASH_BASE + 0x00u)

/* GPIO v2 (RM0440 9.4) */
#define GPIO_MODER(b)   REG32((b) + 0x00u)
#define GPIO_OTYPER(b)  REG32((b) + 0x04u)
#define GPIO_OSPEEDR(b) REG32((b) + 0x08u)
#define GPIO_PUPDR(b)   REG32((b) + 0x0Cu)
#define GPIO_IDR(b)     REG32((b) + 0x10u)
#define GPIO_ODR(b)     REG32((b) + 0x14u)
#define GPIO_BSRR(b)    REG32((b) + 0x18u)
#define GPIO_BRR(b)     REG32((b) + 0x28u)

/* USART v2 (RM0440 37.5) */
#define USART_CR1(b) REG32((b) + 0x00u)
#define USART_CR2(b) REG32((b) + 0x04u)
#define USART_CR3(b) REG32((b) + 0x08u)
#define USART_BRR(b) REG32((b) + 0x0Cu)
#define USART_ISR(b) REG32((b) + 0x1Cu)
#define USART_ICR(b) REG32((b) + 0x20u)
#define USART_RDR(b) REG32((b) + 0x24u)
#define USART_TDR(b) REG32((b) + 0x28u)

/* SPI v2 (RM0440 39.7) */
#define SPI_CR1(b)   REG32((b) + 0x00u)
#define SPI_CR2(b)   REG32((b) + 0x04u)
#define SPI_SR(b)    REG32((b) + 0x08u)
#define SPI_DR16(b)  REG16((b) + 0x0Cu)
#define SPI_DR8(b)   REG8((b) + 0x0Cu)

/* I2C v2 (RM0440 36.7) */
#define I2C_CR1(b)     REG32((b) + 0x00u)
#define I2C_CR2(b)     REG32((b) + 0x04u)
#define I2C_TIMINGR(b) REG32((b) + 0x10u)
#define I2C_ISR(b)     REG32((b) + 0x18u)
#define I2C_ICR(b)     REG32((b) + 0x1Cu)
#define I2C_RXDR(b)    REG32((b) + 0x24u)
#define I2C_TXDR(b)    REG32((b) + 0x28u)

/* TIM2 (RM0440 28.4) */
#define TIM_CR1(b)   REG32((b) + 0x00u)
#define TIM_DIER(b)  REG32((b) + 0x0Cu)
#define TIM_SR(b)    REG32((b) + 0x10u)
#define TIM_EGR(b)   REG32((b) + 0x14u)
#define TIM_CNT(b)   REG32((b) + 0x24u)
#define TIM_PSC(b)   REG32((b) + 0x28u)
#define TIM_ARR(b)   REG32((b) + 0x2Cu)

/* DMA1 v1 (RM0440 11.6) */
#define DMA_ISR(b)    REG32((b) + 0x00u)
#define DMA_IFCR(b)   REG32((b) + 0x04u)
#define DMA_CCR1(b)   REG32((b) + 0x08u)
#define DMA_CNDTR1(b) REG32((b) + 0x0Cu)
#define DMA_CPAR1(b)  REG32((b) + 0x10u)
#define DMA_CMAR1(b)  REG32((b) + 0x14u)

static inline int rcc_g4_init_170mhz(void) {
    /* Ensure HSI16 is enabled and ready */
    RCC_CR |= (1u << 8);
    for (uint32_t i = 0; i < 100000u; i++) {
        if (RCC_CR & (1u << 10)) break;
    }
    if ((RCC_CR & (1u << 10)) == 0u) return -1;

    FLASH_ACR = (FLASH_ACR & ~0xFu) | 0x4u;

    /* Disable PLL before configuring */
    RCC_CR &= ~(1u << 24);
    for (uint32_t i = 0; i < 100000u; i++) {
        if ((RCC_CR & (1u << 25)) == 0u) break;
    }

    /* PLLSRC=HSI16(2), PLLM=4(3<<4), PLLN=85(85<<8), PLLREN=1(1<<24), PLLR=/2(0<<25)
     * VCO = 16 / 4 * 85 = 340MHz, PLLR = 170MHz */
    RCC_PLLCFGR = (2u << 0) | (3u << 4) | (85u << 8) | (1u << 24) | (0u << 25);

    RCC_CR |= (1u << 24);
    for (uint32_t i = 0; i < 100000u; i++) {
        if (RCC_CR & (1u << 25)) break;
    }
    if ((RCC_CR & (1u << 25)) == 0u) return -2;

    /* HPRE=/1, PPRE1=/2 (85MHz), PPRE2=/1 (170MHz), SW=PLL(3) */
    RCC_CFGR = (0u << 4) | (4u << 8) | (0u << 11) | (3u << 0);
    for (uint32_t i = 0; i < 100000u; i++) {
        if (((RCC_CFGR >> 2) & 0x3u) == 3u) return 0;
    }
    return -3;
}

#endif
