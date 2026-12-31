/* Test 05: USART1 v1 polling TX (baud-rate TXE timing check),
 * RX echo (--uart-rx "Hi"), and interrupt-driven TX (TXEIE + TCIE, IRQ 37).
 * Uses default 16MHz APB2 clock, BRR = 139 (~115200 baud, ~86.8 us/byte).
 * Output:
 *   UART TX should emit: "P" (poll), "Hi" (echo), "IT!" (irq TX) -> "PHiIT!"
 *   r0 = 0xCAFE0005 on PASS, else 0xBAD00000 | fail
 *   r1 = txe_low_immediately (expected 1) | (txe_wait_iters << 8)
 *   r2 = (txe_irq_cnt << 8) | tc_irq_cnt
 *   r3 = rx_echo_len (expected 2)
 */
#include "stm32f407_min.h"

#define SR_TC   (1u << 6)
#define SR_TXE  (1u << 7)
#define SR_RXNE (1u << 5)
#define CR1_RE   (1u << 2)
#define CR1_TE   (1u << 3)
#define CR1_TCIE (1u << 6)
#define CR1_TXEIE (1u << 7)
#define CR1_UE   (1u << 13)

static const char g_msg[] = "IT!";
static volatile uint32_t g_idx = 0;
static volatile uint32_t g_txe_irqs = 0;
static volatile uint32_t g_tc_irqs = 0;
static volatile uint32_t g_tx_done = 0;

void USART1_IRQHandler(void) {
    uint32_t sr = USART1_SR;
    if ((USART1_CR1 & CR1_TXEIE) && (sr & SR_TXE)) {
        g_txe_irqs++;
        if (g_msg[g_idx] != '\0') {
            USART1_DR = (uint8_t)g_msg[g_idx++];
        } else {
            USART1_CR1 &= ~CR1_TXEIE;
            USART1_CR1 |= CR1_TCIE;
        }
    }
    if ((USART1_CR1 & CR1_TCIE) && (USART1_SR & SR_TC)) {
        g_tc_irqs++;
        USART1_CR1 &= ~CR1_TCIE;
        g_tx_done = 1u;
    }
}

void Reset_Handler(void) {
    startup_init();
    uint32_t fail = 0;

    RCC_APB2ENR |= (1u << 4); /* USART1EN */
    USART1_BRR = 139u;        /* 16MHz / 115200 */
    USART1_CR1 = CR1_UE | CR1_TE | CR1_RE;

    /* 1. Polling TX timing check: immediately after DR write, SR.TXE should be 0 */
    USART1_DR = 'P';
    uint32_t sr_after = USART1_SR;
    uint32_t txe_low = ((sr_after & SR_TXE) == 0u) ? 1u : 0u;
    if (!txe_low) fail |= (1u << 0);

    uint32_t wait_iters = 0;
    while (((USART1_SR & SR_TXE) == 0u) && wait_iters < 200000u) {
        wait_iters++;
    }
    if ((USART1_SR & SR_TXE) == 0u) fail |= (1u << 1);
    while (((USART1_SR & SR_TC) == 0u)) {}

    /* 2. RX echo: read 2 bytes from --uart-rx "Hi" and echo them */
    uint32_t rx_count = 0;
    for (uint32_t i = 0; i < 2; i++) {
        uint32_t t = 0;
        while (((USART1_SR & SR_RXNE) == 0u) && t < 50000u) { t++; }
        if (USART1_SR & SR_RXNE) {
            uint8_t ch = (uint8_t)(USART1_DR & 0xFFu);
            while ((USART1_SR & SR_TXE) == 0u) {}
            USART1_DR = ch;
            while ((USART1_SR & SR_TC) == 0u) {}
            rx_count++;
        }
    }
    if (rx_count != 2u) fail |= (1u << 2);

    /* 3. Interrupt-driven TX via TXEIE + TCIE */
    nvic_enable_irq(37u);
    USART1_CR1 |= CR1_TXEIE;
    uint32_t t = 0;
    while (!g_tx_done && t < 500000u) {
        t++;
    }
    if (!g_tx_done)      fail |= (1u << 3);
    if (g_txe_irqs < 3u) fail |= (1u << 4);
    if (g_tc_irqs  < 1u) fail |= (1u << 5);

    uint32_t r0 = (fail == 0) ? 0xCAFE0005u : (0xBAD00000u | fail);
    uint32_t r1 = txe_low | (wait_iters << 8);
    uint32_t r2 = (g_txe_irqs << 8) | (g_tc_irqs & 0xFFu);
    halt_regs(r0, r1, r2, rx_count);
}

void Default_Handler(void) { halt_regs(0xDEAD0005u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16 + 38] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
    [16 ... 52] = Default_Handler,
    [16 + 37] = USART1_IRQHandler,
};
