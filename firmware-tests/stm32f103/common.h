#ifndef STM32F103_COMMON_H
#define STM32F103_COMMON_H

#include <stdint.h>

#define REG32(addr) (*(volatile uint32_t *)(addr))
#define REG16(addr) (*(volatile uint16_t *)(addr))
#define REG8(addr)  (*(volatile uint8_t *)(addr))

/* Cortex-M3 Core Peripherals */
#define SYST_CSR    REG32(0xE000E010u)
#define SYST_RVR    REG32(0xE000E014u)
#define SYST_CVR    REG32(0xE000E018u)
#define SYST_CALIB  REG32(0xE000E01Cu)

#define NVIC_ISER0  REG32(0xE000E100u)
#define NVIC_ISER1  REG32(0xE000E104u)
#define NVIC_ICER0  REG32(0xE000E180u)
#define NVIC_ICER1  REG32(0xE000E184u)
#define NVIC_ISPR0  REG32(0xE000E200u)
#define NVIC_ISPR1  REG32(0xE000E204u)
#define NVIC_ICPR0  REG32(0xE000E280u)
#define NVIC_ICPR1  REG32(0xE000E284u)

static inline void nvic_enable_irq(uint32_t irq) {
    if (irq < 32u) {
        NVIC_ISER0 = 1u << irq;
    } else if (irq < 64u) {
        NVIC_ISER1 = 1u << (irq - 32u);
    }
}

/* Result mailbox placed at 0x20004000 */
typedef struct {
    uint32_t magic;      /* 0xCAFE0103 PASS, 0xDEAD0103 FAIL */
    uint32_t fail_mask;  /* bitmask of failed sub-checks */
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

#define RESULT ((volatile test_result_t *)0x20004000u)

#define MAGIC_PASS 0xCAFE0103u
#define MAGIC_FAIL 0xDEAD0103u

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

/* Peripheral bases (RM0008 Table 3) */
#define TIM2_BASE   0x40000000u
#define I2C1_BASE   0x40005400u
#define GPIOA_BASE  0x40010800u
#define GPIOB_BASE  0x40010C00u
#define GPIOC_BASE  0x40011000u
#define SPI1_BASE   0x40013000u
#define USART1_BASE 0x40013800u
#define DMA1_BASE   0x40020000u
#define RCC_BASE    0x40021000u
#define FLASH_BASE  0x40022000u

/* RCC (RM0008 7.3) */
#define RCC_CR      REG32(RCC_BASE + 0x00u)
#define RCC_CFGR    REG32(RCC_BASE + 0x04u)
#define RCC_CIR     REG32(RCC_BASE + 0x08u)
#define RCC_AHBENR  REG32(RCC_BASE + 0x14u)
#define RCC_APB2ENR REG32(RCC_BASE + 0x18u)
#define RCC_APB1ENR REG32(RCC_BASE + 0x1Cu)

/* FLASH (RM0008 3.7) */
#define FLASH_ACR   REG32(FLASH_BASE + 0x00u)

/* GPIO v1 (RM0008 9.2) */
#define GPIO_CRL(b)  REG32((b) + 0x00u)
#define GPIO_CRH(b)  REG32((b) + 0x04u)
#define GPIO_IDR(b)  REG32((b) + 0x08u)
#define GPIO_ODR(b)  REG32((b) + 0x0Cu)
#define GPIO_BSRR(b) REG32((b) + 0x10u)
#define GPIO_BRR(b)  REG32((b) + 0x14u)

/* Peripheral bit-band alias (RM0008 / ARMv7-M) */
#define PERIPH_BB_ALIAS(addr, bit) \
    (0x42000000u + (((addr) - 0x40000000u) * 32u) + ((bit) * 4u))

/* USART1 v1 (RM0008 27.6) */
#define USART_SR(b)  REG32((b) + 0x00u)
#define USART_DR(b)  REG32((b) + 0x04u)
#define USART_BRR(b) REG32((b) + 0x08u)
#define USART_CR1(b) REG32((b) + 0x0Cu)
#define USART_CR2(b) REG32((b) + 0x10u)
#define USART_CR3(b) REG32((b) + 0x14u)

/* SPI1 v1 (RM0008 25.5) */
#define SPI_CR1(b)   REG32((b) + 0x00u)
#define SPI_CR2(b)   REG32((b) + 0x04u)
#define SPI_SR(b)    REG32((b) + 0x08u)
#define SPI_DR(b)    REG32((b) + 0x0Cu)
#define SPI_DR16(b)  REG16((b) + 0x0Cu)
#define SPI_DR8(b)   REG8((b) + 0x0Cu)

/* I2C1 v1 (RM0008 26.6) */
#define I2C_CR1(b)   REG32((b) + 0x00u)
#define I2C_CR2(b)   REG32((b) + 0x04u)
#define I2C_OAR1(b)  REG32((b) + 0x08u)
#define I2C_DR(b)    REG32((b) + 0x10u)
#define I2C_SR1(b)   REG32((b) + 0x14u)
#define I2C_SR2(b)   REG32((b) + 0x18u)
#define I2C_CCR(b)   REG32((b) + 0x1Cu)
#define I2C_TRISE(b) REG32((b) + 0x20u)

/* TIM2 (RM0008 15.4) */
#define TIM_CR1(b)   REG32((b) + 0x00u)
#define TIM_DIER(b)  REG32((b) + 0x0Cu)
#define TIM_SR(b)    REG32((b) + 0x10u)
#define TIM_EGR(b)   REG32((b) + 0x14u)
#define TIM_CNT(b)   REG32((b) + 0x24u)
#define TIM_PSC(b)   REG32((b) + 0x28u)
#define TIM_ARR(b)   REG32((b) + 0x2Cu)

/* DMA1 v1 (RM0008 13.4) */
#define DMA_ISR(b)    REG32((b) + 0x00u)
#define DMA_IFCR(b)   REG32((b) + 0x04u)
#define DMA_CCR1(b)   REG32((b) + 0x08u)
#define DMA_CNDTR1(b) REG32((b) + 0x0Cu)
#define DMA_CPAR1(b)  REG32((b) + 0x10u)
#define DMA_CMAR1(b)  REG32((b) + 0x14u)

static inline int rcc_f1_init_72mhz(void) {
    /* Enable HSE */
    RCC_CR |= (1u << 16);
    for (uint32_t i = 0; i < 100000u; i++) {
        if (RCC_CR & (1u << 17)) break;
    }
    if ((RCC_CR & (1u << 17)) == 0u) return -1;

    /* Flash 2 wait states, prefetch enable */
    FLASH_ACR = (FLASH_ACR & ~0x7u) | 0x12u;

    /* HPRE=/1, PPRE1=/2 (36MHz), PPRE2=/1 (72MHz), PLLSRC=HSE, PLLMUL=x9 (7<<18) */
    uint32_t cfgr = 0;
    cfgr |= (0u << 4);   /* HPRE /1 */
    cfgr |= (4u << 8);   /* PPRE1 /2 */
    cfgr |= (0u << 11);  /* PPRE2 /1 */
    cfgr |= (1u << 16);  /* PLLSRC = HSE */
    cfgr |= (7u << 18);  /* PLLMUL = 9 */
    RCC_CFGR = cfgr;

    /* Enable PLL */
    RCC_CR |= (1u << 24);
    for (uint32_t i = 0; i < 100000u; i++) {
        if (RCC_CR & (1u << 25)) break;
    }
    if ((RCC_CR & (1u << 25)) == 0u) return -2;

    /* Select PLL as SYSCLK */
    RCC_CFGR = (RCC_CFGR & ~0x3u) | 0x2u;
    for (uint32_t i = 0; i < 100000u; i++) {
        if (((RCC_CFGR >> 2) & 0x3u) == 0x2u) return 0;
    }
    return -3;
}

#endif
