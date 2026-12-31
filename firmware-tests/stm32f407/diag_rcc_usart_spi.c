/* Diagnostic probe (read-before-write on each MMIO page to avoid issue #1):
 * Tests RCC F4 PLL (168MHz), USART1 polling TX timing + RX echo, SPI1 loopback + BSY timing.
 * Run with: --uart USART1 --uart-rx "Hi" --spi-loopback SPI1 --spi-xor 0xFF --max-insns 200000
 */
#include "stm32f407_min.h"

#define SR_TXE  (1u << 7)
#define SR_TC   (1u << 6)
#define SR_RXNE (1u << 5)
#define SPI_SR_RXNE (1u << 0)
#define SPI_SR_TXE  (1u << 1)
#define SPI_SR_BSY  (1u << 7)

void Reset_Handler(void) {
    startup_init();
    uint32_t fail = 0;

    /* Pre-read RCC page (0x4002_3000) via RCC_CR */
    (void)RCC_CR;
    FLASH_ACR = 5u;

    /* 1. RCC F4 PLL: 8MHz HSE / 8 * 336 / 2 = 168MHz */
    RCC_CR |= (1u << 16);
    while ((RCC_CR & (1u << 17)) == 0u) {}
    RCC_PLLCFGR = (8u << 0) | (336u << 6) | (0u << 16) | (1u << 22) | (7u << 24);
    RCC_CR |= (1u << 24);
    while ((RCC_CR & (1u << 25)) == 0u) {}
    RCC_CFGR = (0u << 4) | (5u << 10) | (4u << 13) | (2u << 0);
    while (((RCC_CFGR >> 2) & 0x3u) != 2u) {}

    /* Enable USART1 & SPI1 on APB2 */
    RCC_APB2ENR |= (1u << 4) | (1u << 12);

    /* 2. USART1 polling TX + timing + RX echo (APB2 = 84MHz, BRR = 729 -> ~115226 baud) */
    (void)USART1_SR; /* pre-read 0x4001_1000 */
    USART1_BRR = 729u;
    USART1_CR1 = (1u << 13) | (1u << 3) | (1u << 2);
    USART1_DR = 'P';
    uint32_t usart_txe_low = ((USART1_SR & SR_TXE) == 0u) ? 1u : 0u;
    if (!usart_txe_low) fail |= (1u << 0);
    uint32_t usart_wait = 0;
    while (((USART1_SR & SR_TXE) == 0u) && usart_wait < 500000u) { usart_wait++; }
    while ((USART1_SR & SR_TC) == 0u) {}

    uint32_t rx_ok = 0;
    for (uint32_t i = 0; i < 2; i++) {
        uint32_t t = 0;
        while (((USART1_SR & SR_RXNE) == 0u) && t < 100000u) { t++; }
        if (USART1_SR & SR_RXNE) {
            uint8_t c = (uint8_t)(USART1_DR & 0xFFu);
            while ((USART1_SR & SR_TXE) == 0u) {}
            USART1_DR = c;
            while ((USART1_SR & SR_TC) == 0u) {}
            rx_ok++;
        }
    }
    if (rx_ok != 2u) fail |= (1u << 1);

    /* 3. SPI1 loopback + BSY timing */
    (void)SPI1_SR; /* pre-read 0x4001_3000 */
    SPI1_CR1 = (1u << 2) | (7u << 3) | (1u << 9) | (1u << 8) | (1u << 6);
    const uint8_t tx[4] = { 0xA5u, 0x3Cu, 0x00u, 0x55u };
    uint32_t rx_packed = 0;
    uint32_t spi_bsy_low = 0;
    for (uint32_t i = 0; i < 4; i++) {
        while ((SPI1_SR & SPI_SR_TXE) == 0u) {}
        SPI1_DR = tx[i];
        if (i == 0) {
            spi_bsy_low = (SPI1_SR & SPI_SR_BSY) ? 1u : 0u;
            if (!spi_bsy_low) fail |= (1u << 2);
        }
        uint32_t t = 0;
        while (((SPI1_SR & SPI_SR_RXNE) == 0u) && t < 100000u) { t++; }
        uint8_t r = (uint8_t)(SPI1_DR & 0xFFu);
        rx_packed |= ((uint32_t)r << (8u * i));
        uint8_t exp = (uint8_t)(tx[i] ^ 0xFFu);
        if (r != exp) fail |= (1u << (3 + i));
    }
    while (SPI1_SR & SPI_SR_BSY) {}

    uint32_t r0 = (fail == 0) ? 0xCAFE1001u : (0xBAD10000u | fail);
    uint32_t r1 = (usart_txe_low) | (spi_bsy_low << 1) | (rx_ok << 2) | (usart_wait << 8);
    halt_regs(r0, r1, rx_packed, RCC_CFGR);
}

void Default_Handler(void) { halt_regs(0xDEAD1001u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
};
