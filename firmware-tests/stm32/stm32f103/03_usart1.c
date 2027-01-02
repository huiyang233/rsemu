#include "common.h"

static volatile uint32_t g_ticks = 0;
static const char g_irq_msg[] = "IRQ!";
static volatile uint32_t g_irq_idx = 0;
static volatile uint32_t g_irq_count = 0;
static volatile uint32_t g_irq_done = 0;

void SysTick_Handler(void) {
    g_ticks++;
}

void USART1_Handler(void) {
    uint32_t sr = USART_SR(USART1_BASE);
    if ((sr & (1u << 7)) && (USART_CR1(USART1_BASE) & (1u << 7))) {
        g_irq_count++;
        if (g_irq_msg[g_irq_idx] != '\0') {
            USART_DR(USART1_BASE) = (uint8_t)g_irq_msg[g_irq_idx++];
        } else {
            USART_CR1(USART1_BASE) &= ~(1u << 7); /* disable TXEIE */
            g_irq_done = 1;
        }
    }
}

static uint64_t get_cycles(uint32_t load) {
    uint32_t t1, c1, t2;
    do {
        t1 = g_ticks;
        c1 = SYST_CVR;
        t2 = g_ticks;
    } while (t1 != t2);
    return (uint64_t)t1 * (uint64_t)(load + 1u) + (uint64_t)(load - c1);
}

static void usart1_putc_poll(uint8_t ch) {
    while ((USART_SR(USART1_BASE) & (1u << 7)) == 0u) {
    }
    USART_DR(USART1_BASE) = ch;
}

int main(void) {
    uint32_t fail = 0;
    if (rcc_f1_init_72mhz() != 0) {
        finish(1u << 0);
    }

    /* SysTick at 72MHz, 1ms period for cycle timing */
    const uint32_t load = 71999u;
    SYST_RVR = load;
    SYST_CVR = 0u;
    SYST_CSR = 0x7u;

    /* Enable USART1 clock on APB2 (bit 14) */
    RCC_APB2ENR |= (1u << 14);

    /* 115200 baud @ 72MHz: BRR = 72000000 / 115200 = 625 = 0x0271 */
    USART_BRR(USART1_BASE) = 0x0271u;
    USART_CR1(USART1_BASE) = (1u << 13) | (1u << 3) | (1u << 2); /* UE | TE | RE */

    /* 1. Polling TX timing: send "0123456789ABCDEF" (16 bytes) */
    const char *msg = "0123456789ABCDEF";
    uint64_t c_start = get_cycles(load);
    for (int i = 0; i < 16; i++) {
        usart1_putc_poll((uint8_t)msg[i]);
    }
    /* Wait TC (bit 6) */
    while ((USART_SR(USART1_BASE) & (1u << 6)) == 0u) {
    }
    uint64_t c_end = get_cycles(load);
    uint32_t elapsed_cycles = (uint32_t)(c_end - c_start);
    /* Expected: 16 bytes * 10 bits / 115200s * 72e6 Hz = 100,000 cycles (1388.9 us) */
    RESULT->v0 = elapsed_cycles;
    RESULT->v1 = (elapsed_cycles * 1000u) / 72000u; /* elapsed us */
    if (elapsed_cycles < 80000u || elapsed_cycles > 120000u) {
        fail |= (1u << 1);
    }

    /* 2. Polling RX echo: expect --uart-rx "OK" */
    usart1_putc_poll(':');
    uint32_t rx_count = 0;
    for (int i = 0; i < 2; i++) {
        uint32_t timeout = 200000u;
        while ((USART_SR(USART1_BASE) & (1u << 5)) == 0u && --timeout > 0u) {
        }
        if (timeout == 0u) {
            fail |= (1u << 2);
            break;
        }
        uint8_t b = (uint8_t)(USART_DR(USART1_BASE) & 0xFFu);
        usart1_putc_poll(b);
        rx_count++;
    }
    while ((USART_SR(USART1_BASE) & (1u << 6)) == 0u) {
    }
    RESULT->v2 = rx_count;

    /* 3. Interrupt-driven TX: send "IRQ!" */
    usart1_putc_poll(':');
    while ((USART_SR(USART1_BASE) & (1u << 6)) == 0u) {
    }
    nvic_enable_irq(37u);
    USART_CR1(USART1_BASE) |= (1u << 7); /* TXEIE */
    uint32_t t_wait = 500000u;
    while (!g_irq_done && --t_wait > 0u) {
        __asm__ volatile("wfi");
    }
    while ((USART_SR(USART1_BASE) & (1u << 6)) == 0u) {
    }
    RESULT->v3 = g_irq_done;
    RESULT->v4 = g_irq_count;
    RESULT->v5 = g_irq_idx;
    if (!g_irq_done || g_irq_idx != 4u) {
        fail |= (1u << 3);
    }

    SYST_CSR = 0u;
    finish(fail);
}
