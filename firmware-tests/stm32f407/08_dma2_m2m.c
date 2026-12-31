/* Test 08: DMA2 Stream 0 memory-to-memory transfer and TC interrupt (IRQ 56).
 * Source: 0x20002000 (8 words = 32 bytes)
 * Dest:   0x20002100 (8 words = 32 bytes)
 * Verify via: --dump-mem 0x20002100:32
 * Output:
 *   r0 = 0xCAFE0008 on PASS, else 0xBAD00000 | fail
 *   r1 = tc_irq_cnt (expected 1)
 *   r2 = matched_words (expected 8)
 *   r3 = (tcif_seen << 1) | tcif_cleared
 */
#include "stm32f407_min.h"

#define DMA_LISR_TCIF0  (1u << 5)
#define DMA_LISR_HTIF0  (1u << 4)
#define DMA_LIFCR_CTCIF0 (1u << 5)
#define DMA_LIFCR_CHTIF0 (1u << 4)

#define DMA_SxCR_EN     (1u << 0)
#define DMA_SxCR_TCIE   (1u << 4)
#define DMA_SxCR_DIR_M2M (2u << 6)
#define DMA_SxCR_PINC   (1u << 9)
#define DMA_SxCR_MINC   (1u << 10)
#define DMA_SxCR_PSIZE_W (2u << 11)
#define DMA_SxCR_MSIZE_W (2u << 13)

static volatile uint32_t g_tc_cnt = 0;
static volatile uint32_t g_tcif_seen = 0;
static volatile uint32_t g_tcif_cleared = 0;

void DMA2_Stream0_IRQHandler(void) {
    if (DMA2_LISR & DMA_LISR_TCIF0) {
        g_tcif_seen = 1u;
        DMA2_LIFCR = DMA_LIFCR_CTCIF0 | DMA_LIFCR_CHTIF0;
        if ((DMA2_LISR & DMA_LISR_TCIF0) == 0u) {
            g_tcif_cleared = 1u;
        }
        g_tc_cnt++;
    }
}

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
    nvic_enable_irq(56u);      /* DMA2_Stream0 */

    DMA2_S0CR = 0u;
    DMA2_LIFCR = 0x3Du;
    DMA2_S0PAR = (uint32_t)src;
    DMA2_S0M0AR = (uint32_t)dst;
    DMA2_S0NDTR = 8u;
    DMA2_S0CR = DMA_SxCR_DIR_M2M | DMA_SxCR_PINC | DMA_SxCR_MINC
              | DMA_SxCR_PSIZE_W | DMA_SxCR_MSIZE_W | DMA_SxCR_TCIE | DMA_SxCR_EN;

    uint32_t t = 0;
    while (g_tc_cnt == 0u && t < 200000u) { t++; }

    uint32_t matched = 0;
    for (uint32_t i = 0; i < 8; i++) {
        if (dst[i] == src[i]) matched++;
    }
    if (matched != 8u)       fail |= (1u << 0);
    if (g_tc_cnt != 1u)      fail |= (1u << 1);
    if (!g_tcif_seen)        fail |= (1u << 2);
    if (!g_tcif_cleared)     fail |= (1u << 3);

    uint32_t r0 = (fail == 0) ? 0xCAFE0008u : (0xBAD00000u | fail);
    uint32_t r3 = (g_tcif_seen << 1) | g_tcif_cleared;
    halt_regs(r0, g_tc_cnt, matched, r3);
}

void Default_Handler(void) { halt_regs(0xDEAD0008u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16 + 57] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
    [16 ... 71] = Default_Handler,
    [16 + 56] = DMA2_Stream0_IRQHandler,
};
