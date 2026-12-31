/* Test 06a: SPI1 v1 polling loopback (--spi-loopback SPI1 --spi-xor 0xFF)
 * and BSY/TXE timing check immediately after writing DR.
 * Output:
 *   r0 = 0xCAFE0061 on PASS, else 0xBAD00000 | fail
 *   r1 = bsy_seen_immediately | (wait_iters << 8)
 *   r2 = packed received bytes for [0xA5, 0x3C, 0x00, 0x55] (expected 0xAAFFC35A)
 *   r3 = txe_low_immediately
 */
#include "stm32f407_min.h"

#define SPI_SR_RXNE (1u << 0)
#define SPI_SR_TXE  (1u << 1)
#define SPI_SR_BSY  (1u << 7)

#define SPI_CR1_MSTR (1u << 2)
#define SPI_CR1_BR_DIV256 (7u << 3) /* slow enough to observe BSY/TXE timing */
#define SPI_CR1_SPE  (1u << 6)
#define SPI_CR1_SSI  (1u << 8)
#define SPI_CR1_SSM  (1u << 9)

void Reset_Handler(void) {
    startup_init();
    uint32_t fail = 0;

    RCC_APB2ENR |= (1u << 12); /* SPI1EN */
    SPI1_CR1 = SPI_CR1_MSTR | SPI_CR1_BR_DIV256 | SPI_CR1_SSM | SPI_CR1_SSI | SPI_CR1_SPE;

    const uint8_t tx[4] = { 0xA5u, 0x3Cu, 0x00u, 0x55u };
    uint32_t rx_packed = 0;
    uint32_t bsy_seen = 0;
    uint32_t txe_low = 0;
    uint32_t total_wait = 0;

    for (uint32_t i = 0; i < 4; i++) {
        while ((SPI1_SR & SPI_SR_TXE) == 0u) {}
        SPI1_DR = tx[i];
        if (i == 0) {
            uint32_t sr0 = SPI1_SR;
            bsy_seen = (sr0 & SPI_SR_BSY) ? 1u : 0u;
            txe_low  = (sr0 & SPI_SR_TXE) ? 0u : 1u;
            if (!bsy_seen) fail |= (1u << 0);
        }
        uint32_t t = 0;
        while (((SPI1_SR & SPI_SR_RXNE) == 0u) && t < 100000u) { t++; }
        total_wait += t;
        if ((SPI1_SR & SPI_SR_RXNE) == 0u) {
            fail |= (1u << 1);
            break;
        }
        uint8_t r = (uint8_t)(SPI1_DR & 0xFFu);
        rx_packed |= ((uint32_t)r << (8u * i));
        if (r != (uint8_t)(tx[i] ^ 0xFFu)) {
            fail |= (1u << (2 + i));
        }
    }
    while ((SPI1_SR & SPI_SR_BSY) != 0u) {}

    uint32_t r0 = (fail == 0) ? 0xCAFE0061u : (0xBAD00000u | fail);
    uint32_t r1 = bsy_seen | (total_wait << 8);
    halt_regs(r0, r1, rx_packed, txe_low);
}

void Default_Handler(void) { halt_regs(0xDEAD0061u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
};
