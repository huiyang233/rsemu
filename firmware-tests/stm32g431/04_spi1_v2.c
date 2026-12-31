#include "common.h"

int main(void) {
    uint32_t fail = 0;
    if (rcc_g4_init_170mhz() != 0) {
        finish(1u << 0);
    }

    /* Enable SPI1 clock on APB2 (bit 12) */
    RCC_APB2ENR |= (1u << 12);

    /* Test 1: 8-bit mode, FRXTH=1 (RXNE generated when FIFO >= 8-bit) */
    SPI_CR1(SPI1_BASE) = 0u;
    SPI_CR2(SPI1_BASE) = (7u << 8) | (1u << 12); /* DS=8-bit, FRXTH=1 */
    SPI_CR1(SPI1_BASE) = (1u << 9) | (1u << 8) | (3u << 3) | (1u << 2) | (1u << 6);

    const uint8_t tx8[4] = {0x11, 0x22, 0xA5, 0x5A};
    uint8_t rx8[4] = {0};
    uint32_t mismatch8 = 0;
    for (int i = 0; i < 4; i++) {
        while ((SPI_SR(SPI1_BASE) & (1u << 1)) == 0u) {
        }
        SPI_DR8(SPI1_BASE) = tx8[i];
        while ((SPI_SR(SPI1_BASE) & (1u << 0)) == 0u) {
        }
        rx8[i] = SPI_DR8(SPI1_BASE);
        if (rx8[i] != (uint8_t)(tx8[i] ^ 0xFFu)) {
            mismatch8 |= (1u << i);
        }
    }
    RESULT->v0 = ((uint32_t)rx8[0] << 24) | ((uint32_t)rx8[1] << 16) | ((uint32_t)rx8[2] << 8) | rx8[3];
    RESULT->v1 = mismatch8;
    if (mismatch8 != 0u) {
        fail |= (1u << 1);
    }

    /* Test 2: 16-bit mode, FRXTH=0 (RXNE generated when FIFO >= 16-bit) */
    SPI_CR1(SPI1_BASE) &= ~(1u << 6);
    SPI_CR2(SPI1_BASE) = (15u << 8) | (0u << 12); /* DS=16-bit, FRXTH=0 */
    SPI_CR1(SPI1_BASE) |= (1u << 6);

    while ((SPI_SR(SPI1_BASE) & (1u << 1)) == 0u) {
    }
    SPI_DR16(SPI1_BASE) = 0x1234u;
    while ((SPI_SR(SPI1_BASE) & (1u << 0)) == 0u) {
    }
    uint16_t rx16 = SPI_DR16(SPI1_BASE);
    RESULT->v2 = rx16;
    if (rx16 != (uint16_t)(0x1234u ^ 0xFFFFu)) {
        fail |= (1u << 2);
    }

    /* Test 3: 8-bit data packing with FRXTH=0 (2x 8-bit writes -> 16-bit FIFO read) */
    SPI_CR1(SPI1_BASE) &= ~(1u << 6);
    SPI_CR2(SPI1_BASE) = (7u << 8) | (0u << 12); /* DS=8-bit, FRXTH=0 */
    SPI_CR1(SPI1_BASE) |= (1u << 6);

    SPI_DR8(SPI1_BASE) = 0xABu;
    uint32_t sr_after_1byte = SPI_SR(SPI1_BASE);
    SPI_DR8(SPI1_BASE) = 0xCDu;
    uint32_t wait = 100000u;
    while ((SPI_SR(SPI1_BASE) & (1u << 0)) == 0u && --wait > 0u) {
    }
    uint32_t sr_after_2byte = SPI_SR(SPI1_BASE);
    uint16_t rx_packed = SPI_DR16(SPI1_BASE);
    RESULT->v3 = sr_after_1byte;
    RESULT->v4 = sr_after_2byte;
    RESULT->v5 = rx_packed;
    /* Expect RXNE=0 after 1 byte when FRXTH=0, RXNE=1 after 2 bytes */
    if ((sr_after_1byte & (1u << 0)) != 0u) {
        fail |= (1u << 3);
    }
    if ((sr_after_2byte & (1u << 0)) == 0u) {
        fail |= (1u << 4);
    }
    /* First byte (0xAB^0xFF=0x54) in low byte, second (0xCD^0xFF=0x32) in high byte (RM0440 FIFO) */
    if (rx_packed != 0x3254u) {
        fail |= (1u << 5);
    }

    finish(fail);
}
