/* Diagnostic probe (polling, no NVIC):
 * Tests DMA2 Stream 0 M2M transfer + TCIF flag, and ADC1 SWSTART + EOC flag + DR value.
 */
#include "stm32f407_min.h"

void Reset_Handler(void) {
    startup_init();
    uint32_t fail = 0;

    volatile uint32_t *src = (volatile uint32_t *)0x20002000u;
    volatile uint32_t *dst = (volatile uint32_t *)0x20002100u;
    for (uint32_t i = 0; i < 8; i++) {
        src[i] = 0x11220000u + (i * 0x0101u);
        dst[i] = 0u;
    }

    RCC_AHB1ENR |= (1u << 22); /* DMA2EN */
    RCC_APB2ENR |= (1u << 8);  /* ADC1EN */

    /* 1. DMA2 Stream 0 M2M polling */
    (void)DMA2_LISR; /* pre-read 0x4002_6000 */
    DMA2_S0CR = 0u;
    DMA2_LIFCR = 0x3Du;
    DMA2_S0PAR = (uint32_t)src;
    DMA2_S0M0AR = (uint32_t)dst;
    DMA2_S0NDTR = 8u;
    DMA2_S0CR = (2u << 6) | (1u << 9) | (1u << 10) | (2u << 11) | (2u << 13) | 1u;

    uint32_t t = 0;
    while (((DMA2_LISR & (1u << 5)) == 0u) && t < 200000u) { t++; }
    uint32_t dma_tc = (DMA2_LISR & (1u << 5)) ? 1u : 0u;
    if (!dma_tc) fail |= (1u << 0);
    DMA2_LIFCR = (1u << 5);
    if (DMA2_LISR & (1u << 5)) fail |= (1u << 1);

    uint32_t matched = 0;
    for (uint32_t i = 0; i < 8; i++) {
        if (dst[i] == src[i]) matched++;
    }
    if (matched != 8u) fail |= (1u << 2);

    /* 2. ADC1 SWSTART polling */
    (void)ADC1_SR; /* pre-read 0x4001_2000 */
    ADC1_SQR1 = 0u;
    ADC1_SQR3 = 5u;
    ADC1_CR2  = 1u;
    ADC1_CR2 |= (1u << 30);

    t = 0;
    while (((ADC1_SR & (1u << 1)) == 0u) && t < 200000u) { t++; }
    uint32_t adc_eoc = (ADC1_SR & (1u << 1)) ? 1u : 0u;
    if (!adc_eoc) fail |= (1u << 3);
    uint32_t sample = ADC1_DR;
    if (sample != 2345u) fail |= (1u << 4);
    if (ADC1_SR & (1u << 1)) fail |= (1u << 5);

    uint32_t r0 = (fail == 0) ? 0xCAFE1003u : (0xBAD10000u | fail);
    halt_regs(r0, sample, matched, (dma_tc << 1) | adc_eoc);
}

void Default_Handler(void) { halt_regs(0xDEAD1003u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
};
