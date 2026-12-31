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
    uint32_t isr = USART_ISR(USART1_BASE);
    if ((isr & (1u << 7)) && (USART_CR1(USART1_BASE) & (1u << 7))) {
        g_irq_count++;
        if (g_irq_msg[g_irq_idx] != '\0') {
            USART_TDR(USART1_BASE) = (uint8_t)g_irq_msg[g_irq_idx++];
        } else {
            USART_CR1(USART1_BASE) &= ~(1u << 7);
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
    while ((USART_ISR(USART1_BASE) & (1u << 7)) == 0u) {
    }
    USART_TDR(USART1_BASE) = ch;
}

int main(void) {
    uint32_t fail = 0;
    if (rcc_g4_init_170mhz() != 0) {
        finish(1u << 0);
    }

    const uint32_t load = 169999u;
    SYST_RVR = load;
    SYST_CVR = 0u;
    SYST_CSR = 0x7u;

    /* Enable USART1 clock on APB2 (bit 14) */
    RCC_APB2ENR |= (1u << 14);

    /* 115200 baud @ 170MHz: BRR = 170000000 / 115200 = 1476 = 0x05C4 */
    USART_BRR(USART1_BASE) = 1476u;
    USART_CR1(USART1_BASE) = (1u << 0) | (1u << 3) | (1u << 2); /* UE | TE | RE */

    /* Check TEACK (21) and REACK (22) */
    uint32_t isr_init = USART_ISR(USART1_BASE);
    RESULT->v0 = isr_init;
    if ((isr_init & ((1u << 21) | (1u << 22))) != ((1u << 21) | (1u << 22))) {
        fail |= (1u << 1);
    }

    /* 1. Polling TX timing: 16 bytes at 115200 baud */
    const char *msg = "0123456789ABCDEF";
    uint64_t c_start = get_cycles(load);
    for (int i = 0; i < 16; i++) {
        usart1_putc_poll((uint8_t)msg[i]);
    }
    while ((USART_ISR(USART1_BASE) & (1u << 6)) == 0u) {
    }
    uint64_t c_end = get_cycles(load);
    uint32_t elapsed_cycles = (uint32_t)(c_end - c_start);
    uint32_t elapsed_us = (uint32_t)((c_end - c_start) / 170u);
    RESULT->v1 = elapsed_cycles;
    RESULT->v2 = elapsed_us;
    /* Expected: 16 * 10 / 115200 = 1388.9 us */
    if (elapsed_us < 1100u || elapsed_us > 1700u) {
        fail |= (1u << 2);
    }

    /* Test ICR.TCCF clears TC (bit 6) */
    USART_ICR(USART1_BASE) = (1u << 6);
    RESULT->v3 = USART_ISR(USART1_BASE);
    if ((RESULT->v3 & (1u << 6)) != 0u) {
        fail |= (1u << 3);
    }

    /* 2. Polling RX echo: expect --uart-rx "G4" */
    usart1_putc_poll(':');
    uint32_t rx_count = 0;
    for (int i = 0; i < 2; i++) {
        uint32_t timeout = 400000u;
        while ((USART_ISR(USART1_BASE) & (1u << 5)) == 0u && --timeout > 0u) {
        }
        if (timeout == 0u) {
            fail |= (1u << 4);
            break;
        }
        uint8_t b = (uint8_t)(USART_RDR(USART1_BASE) & 0xFFu);
        usart1_putc_poll(b);
        rx_count++;
    }
    while ((USART_ISR(USART1_BASE) & (1u << 6)) == 0u) {
    }
    RESULT->v4 = rx_count;

    /* 3. Interrupt-driven TX: send "IRQ!" */
    usart1_putc_poll(':');
    while ((USART_ISR(USART1_BASE) & (1u << 6)) == 0u) {
    }
    nvic_enable_irq(37u);
    USART_CR1(USART1_BASE) |= (1u << 7); /* TXEIE */
    uint32_t t_wait = 500000u;
    while (!g_irq_done && --t_wait > 0u) {
        __asm__ volatile("wfi");
    }
    while ((USART_ISR(USART1_BASE) & (1u << 6)) == 0u) {
    }
    RESULT->v5 = g_irq_done;
    RESULT->v6 = g_irq_count;
    RESULT->v7 = g_irq_idx;
    if (!g_irq_done || g_irq_idx != 4u) {
        fail |= (1u << 5);
    }

    SYST_CSR = 0u;
    finish(fail);
}
