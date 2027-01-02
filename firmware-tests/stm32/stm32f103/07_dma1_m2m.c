#include "common.h"

static volatile uint32_t g_dma_tc = 0;
static volatile uint32_t g_dma_ht = 0;
static volatile uint32_t g_dma_isr_snap = 0;

void DMA1_Ch1_Handler(void) {
    uint32_t isr = DMA_ISR(DMA1_BASE);
    g_dma_isr_snap |= isr;
    if (isr & (1u << 2)) { /* HTIF1 */
        g_dma_ht++;
        DMA_IFCR(DMA1_BASE) = (1u << 2);
    }
    if (isr & (1u << 1)) { /* TCIF1 */
        g_dma_tc++;
        DMA_IFCR(DMA1_BASE) = (1u << 1) | (1u << 0); /* CTCIF1 | CGIF1 */
    }
}

int main(void) {
    uint32_t fail = 0;
    if (rcc_f1_init_72mhz() != 0) {
        finish(1u << 0);
    }

    volatile uint32_t *src = (volatile uint32_t *)0x20003000u;
    volatile uint32_t *dst = (volatile uint32_t *)0x20003100u;
    for (uint32_t i = 0; i < 16u; i++) {
        src[i] = 0x1000A000u + (i * 0x0101u);
        dst[i] = 0xDEADBEEFu;
    }

    /* Enable DMA1 clock on AHB (bit 0) */
    RCC_AHBENR |= (1u << 0);

    nvic_enable_irq(11u);
    DMA_CPAR1(DMA1_BASE) = (uint32_t)src;
    DMA_CMAR1(DMA1_BASE) = (uint32_t)dst;
    DMA_CNDTR1(DMA1_BASE) = 16u;
    /* MEM2MEM(14)=1, PL(13:12)=2, MSIZE(11:10)=2(32b), PSIZE(9:8)=2(32b),
     * MINC(7)=1, PINC(6)=1, HTIE(2)=1, TCIE(1)=1, EN(0)=1 */
    DMA_CCR1(DMA1_BASE) = (1u << 14) | (2u << 12) | (2u << 10) | (2u << 8)
                        | (1u << 7) | (1u << 6) | (1u << 2) | (1u << 1) | (1u << 0);

    uint32_t timeout = 200000u;
    while (g_dma_tc == 0u && --timeout > 0u) {
        __asm__ volatile("wfi");
    }

    uint32_t mismatch = 0;
    for (uint32_t i = 0; i < 16u; i++) {
        if (dst[i] != src[i]) {
            mismatch |= (1u << i);
        }
    }

    RESULT->v0 = g_dma_tc;
    RESULT->v1 = g_dma_ht;
    RESULT->v2 = g_dma_isr_snap;
    RESULT->v3 = DMA_CNDTR1(DMA1_BASE);
    RESULT->v4 = mismatch;
    RESULT->v5 = DMA_ISR(DMA1_BASE);

    if (g_dma_tc == 0u) {
        fail |= (1u << 1);
    }
    if (g_dma_ht == 0u) {
        fail |= (1u << 2);
    }
    if (DMA_CNDTR1(DMA1_BASE) != 0u) {
        fail |= (1u << 3);
    }
    if (mismatch != 0u) {
        fail |= (1u << 4);
    }
    if ((DMA_ISR(DMA1_BASE) & 0xFu) != 0u) {
        fail |= (1u << 5);
    }

    finish(fail);
}
