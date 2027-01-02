/* Test 10: USART1 0x00 byte RX + RXNEIE WFI wakeup + DMA2 M2P (RAM -> USART1.DR).
 * Run with: --uart USART1 --uart-rx-hex 00A5
 * Output:
 *   r0 = 0xCAFE0010 on PASS, else 0xBAD00000 | fail
 *   r1 = rx_count (expected 2)
 *   r2 = (rx_buf[0] << 8) | rx_buf[1] (expected 0x00A5)
 *   r3 = dma_tc_count (expected 1)
 */
#include "stm32f407_min.h"

#define USART_SR_TXE     (1u << 7)
#define USART_SR_TC      (1u << 6)
#define USART_SR_RXNE    (1u << 5)
#define USART_CR1_UE     (1u << 13)
#define USART_CR1_RXNEIE (1u << 5)
#define USART_CR1_TE     (1u << 3)
#define USART_CR1_RE     (1u << 2)

#define DMA_LISR_TCIF0   (1u << 5)
#define DMA_LIFCR_CTCIF0 (1u << 5)
#define DMA_SxCR_EN      (1u << 0)
#define DMA_SxCR_TCIE    (1u << 4)
#define DMA_SxCR_DIR_M2P (1u << 6)
#define DMA_SxCR_MINC    (1u << 10)

static volatile uint32_t g_rx_count = 0;
static volatile uint8_t  g_rx_buf[4];
static volatile uint32_t g_dma_tc = 0;

void USART1_IRQHandler(void) {
    if (USART1_SR & USART_SR_RXNE) {
        uint8_t b = (uint8_t)(USART1_DR & 0xFFu);
        if (g_rx_count < 4u) {
            g_rx_buf[g_rx_count] = b;
        }
        g_rx_count++;
    }
}

void DMA2_Stream0_IRQHandler(void) {
    if (DMA2_LISR & DMA_LISR_TCIF0) {
        DMA2_LIFCR = DMA_LIFCR_CTCIF0;
        g_dma_tc++;
    }
}

void Reset_Handler(void) {
    startup_init();
    uint32_t fail = 0;

    RCC_APB2ENR |= (1u << 4);  /* USART1EN */
    RCC_AHB1ENR |= (1u << 22); /* DMA2EN */

    USART1_BRR = 16000000u / 115200u;
    USART1_CR1 = USART_CR1_UE | USART_CR1_TE | USART_CR1_RE | USART_CR1_RXNEIE;
    nvic_enable_irq(37u); /* USART1 */
    nvic_enable_irq(56u); /* DMA2_Stream0 */

    /* Wake from WFI on RXNEIE for 0x00 and 0xA5 bytes. */
    uint32_t guard = 0;
    while (g_rx_count < 2u && guard < 1000u) {
        __asm__ volatile("wfi");
        guard++;
    }
    if (g_rx_count != 2u) fail |= (1u << 0);
    if (g_rx_buf[0] != 0x00u) fail |= (1u << 1);
    if (g_rx_buf[1] != 0xA5u) fail |= (1u << 2);

    /* Clear TC while idle and confirm it stays cleared (tx_busy fix). */
    USART1_SR = ~USART_SR_TC;
    if ((USART1_SR & USART_SR_TC) != 0u) fail |= (1u << 3);

    /* DMA2 Stream 0 M2P: RAM "M2P!" -> USART1.DR (MINC=1, PINC=0, byte). */
    static const char msg[] = "M2P!";
    DMA2_S0CR = 0u;
    DMA2_LIFCR = 0x3Du;
    DMA2_S0PAR = 0x40011004u; /* USART1.DR */
    DMA2_S0M0AR = (uint32_t)msg;
    DMA2_S0NDTR = 4u;
    DMA2_S0CR = DMA_SxCR_DIR_M2P | DMA_SxCR_MINC | DMA_SxCR_TCIE | DMA_SxCR_EN;

    guard = 0;
    while (g_dma_tc == 0u && guard < 1000u) {
        __asm__ volatile("wfi");
        guard++;
    }
    if (g_dma_tc != 1u) fail |= (1u << 4);
    if (DMA2_S0NDTR != 0u) fail |= (1u << 5);

    uint32_t r0 = (fail == 0u) ? 0xCAFE0010u : (0xBAD00000u | fail);
    uint32_t r2 = ((uint32_t)g_rx_buf[0] << 8) | g_rx_buf[1];
    halt_regs(r0, g_rx_count, r2, g_dma_tc);
}

void Default_Handler(void) { halt_regs(0xDEAD0010u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16 + 57] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
    [16 ... 71] = Default_Handler,
    [16 + 37] = USART1_IRQHandler,
    [16 + 56] = DMA2_Stream0_IRQHandler,
};
