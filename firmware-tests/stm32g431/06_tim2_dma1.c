#include "common.h"

static volatile uint32_t g_systick_ms = 0;
static volatile uint32_t g_tim2_irqs = 0;
static volatile uint32_t g_w0c_fail = 0;
static volatile uint32_t g_last_ms = 0;
static volatile uint32_t g_dma_tc = 0;
static volatile uint32_t g_dma_ht = 0;

void SysTick_Handler(void) {
    g_systick_ms++;
}

void TIM2_Handler(void) {
    if (TIM_SR(TIM2_BASE) & 1u) {
        TIM_SR(TIM2_BASE) = 1u; /* W0C: writing 1 must NOT clear UIF */
        if ((TIM_SR(TIM2_BASE) & 1u) == 0u) {
            g_w0c_fail++;
        }
        TIM_SR(TIM2_BASE) = ~1u; /* Clear UIF with 0 */
        g_tim2_irqs++;
        g_last_ms = g_systick_ms;
    }
}

void DMA1_Ch1_Handler(void) {
    uint32_t isr = DMA_ISR(DMA1_BASE);
    if (isr & (1u << 2)) {
        g_dma_ht++;
        DMA_IFCR(DMA1_BASE) = (1u << 2);
    }
    if (isr & (1u << 1)) {
        g_dma_tc++;
        DMA_IFCR(DMA1_BASE) = (1u << 1) | (1u << 0);
    }
}

int main(void) {
    uint32_t fail = 0;
    if (rcc_g4_init_170mhz() != 0) {
        finish(1u << 0);
    }

    /* SysTick 1ms @ 170MHz */
    SYST_RVR = 169999u;
    SYST_CVR = 0u;
    SYST_CSR = 0x7u;

    /* 1. TIM2: APB1=85MHz (PPRE1=/2) -> TIM2CLK = 2 * PCLK1 = 170MHz.
     * PSC = 16999 -> 10kHz, ARR = 19 -> 2ms period */
    RCC_APB1ENR1 |= (1u << 0);
    TIM_PSC(TIM2_BASE) = 16999u;
    TIM_ARR(TIM2_BASE) = 19u;
    TIM_EGR(TIM2_BASE) = 1u;
    TIM_SR(TIM2_BASE) = 0u;
    TIM_DIER(TIM2_BASE) = 1u;
    nvic_enable_irq(28u);
    TIM_CR1(TIM2_BASE) = 1u;

    uint32_t timeout = 400000u;
    while (g_tim2_irqs < 5u && g_systick_ms < 50u && --timeout > 0u) {
        __asm__ volatile("wfi");
    }
    TIM_CR1(TIM2_BASE) = 0u;
    SYST_CSR = 0u;

    RESULT->v0 = g_tim2_irqs;
    RESULT->v1 = g_w0c_fail;
    RESULT->v2 = g_last_ms;
    RESULT->v3 = g_systick_ms;
    if (g_tim2_irqs < 5u) fail |= (1u << 1);
    if (g_w0c_fail != 0u) fail |= (1u << 2);
    if (g_last_ms < 8u || g_last_ms > 12u) fail |= (1u << 3);

    /* 2. DMA1 Channel 1 M2M */
    volatile uint32_t *src = (volatile uint32_t *)0x20005000u;
    volatile uint32_t *dst = (volatile uint32_t *)0x20005100u;
    for (uint32_t i = 0; i < 16u; i++) {
        src[i] = 0x43100000u + (i * 0x1111u);
        dst[i] = 0xBAD0BEEFu;
    }

    RCC_AHB1ENR |= (1u << 0);
    nvic_enable_irq(11u);
    DMA_CPAR1(DMA1_BASE) = (uint32_t)src;
    DMA_CMAR1(DMA1_BASE) = (uint32_t)dst;
    DMA_CNDTR1(DMA1_BASE) = 16u;
    DMA_CCR1(DMA1_BASE) = (1u << 14) | (2u << 12) | (2u << 10) | (2u << 8)
                        | (1u << 7) | (1u << 6) | (1u << 2) | (1u << 1) | (1u << 0);

    timeout = 200000u;
    while (g_dma_tc == 0u && --timeout > 0u) {
        __asm__ volatile("wfi");
    }

    uint32_t mismatch = 0;
    for (uint32_t i = 0; i < 16u; i++) {
        if (dst[i] != src[i]) mismatch |= (1u << i);
    }
    RESULT->v4 = g_dma_tc;
    RESULT->v5 = g_dma_ht;
    RESULT->v6 = DMA_CNDTR1(DMA1_BASE);
    RESULT->v7 = mismatch;
    if (g_dma_tc == 0u) fail |= (1u << 4);
    if (g_dma_ht == 0u) fail |= (1u << 5);
    if (DMA_CNDTR1(DMA1_BASE) != 0u) fail |= (1u << 6);
    if (mismatch != 0u) fail |= (1u << 7);

    finish(fail);
}
