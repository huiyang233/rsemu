#include "common.h"

static volatile uint32_t g_ticks = 0;

void SysTick_Handler(void) {
    g_ticks++;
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

int main(void) {
    uint32_t fail = 0;
    if (rcc_f1_init_72mhz() != 0) {
        finish(1u << 0);
    }

    const uint32_t load = 71999u;
    SYST_RVR = load;
    SYST_CVR = 0u;
    SYST_CSR = 0x7u;

    /* Enable SPI1 clock on APB2 (bit 12) */
    RCC_APB2ENR |= (1u << 12);

    /* Configure SPI1: MSTR(2)=1, BR=/16 (3<<3 -> 4.5MHz), SSM(9)=1, SSI(8)=1, SPE(6)=1 */
    SPI_CR1(SPI1_BASE) = (1u << 9) | (1u << 8) | (3u << 3) | (1u << 2) | (1u << 6);

    const uint8_t tx[8] = {0xA5, 0x5A, 0x00, 0xFF, 0x12, 0x34, 0x7E, 0x81};
    uint8_t rx[8] = {0};

    uint64_t c_start = get_cycles(load);
    uint32_t bsy_seen = 0;
    for (int i = 0; i < 8; i++) {
        while ((SPI_SR(SPI1_BASE) & (1u << 1)) == 0u) {
        }
        SPI_DR(SPI1_BASE) = tx[i];
        if (SPI_SR(SPI1_BASE) & (1u << 7)) {
            bsy_seen++;
        }
        while ((SPI_SR(SPI1_BASE) & (1u << 0)) == 0u) {
        }
        rx[i] = (uint8_t)(SPI_DR(SPI1_BASE) & 0xFFu);
    }
    while (SPI_SR(SPI1_BASE) & (1u << 7)) {
    }
    uint64_t c_end = get_cycles(load);

    uint32_t mismatch = 0;
    for (int i = 0; i < 8; i++) {
        if (rx[i] != (uint8_t)(tx[i] ^ 0xFFu)) {
            mismatch |= (1u << i);
        }
    }
    uint32_t elapsed = (uint32_t)(c_end - c_start);
    /* Expected: 8 bytes * 8 bits * 16 (BR=/16) = 1024 cycles (~14.22 us) */
    RESULT->v0 = elapsed;
    RESULT->v1 = bsy_seen;
    RESULT->v2 = mismatch;
    RESULT->v3 = ((uint32_t)rx[0] << 24) | ((uint32_t)rx[1] << 16) | ((uint32_t)rx[2] << 8) | rx[3];
    RESULT->v4 = ((uint32_t)rx[4] << 24) | ((uint32_t)rx[5] << 16) | ((uint32_t)rx[6] << 8) | rx[7];

    if (mismatch != 0u) {
        fail |= (1u << 1);
    }
    if (bsy_seen == 0u) {
        fail |= (1u << 2);
    }
    if (elapsed < 700u || elapsed > 3000u) {
        fail |= (1u << 3);
    }

    /* Quick 16-bit DFF test */
    SPI_CR1(SPI1_BASE) &= ~(1u << 6);
    SPI_CR1(SPI1_BASE) |= (1u << 11); /* DFF = 16-bit */
    SPI_CR1(SPI1_BASE) |= (1u << 6);
    while ((SPI_SR(SPI1_BASE) & (1u << 1)) == 0u) {
    }
    SPI_DR16(SPI1_BASE) = 0xCAFEu;
    while ((SPI_SR(SPI1_BASE) & (1u << 0)) == 0u) {
    }
    uint16_t rx16 = SPI_DR16(SPI1_BASE);
    RESULT->v5 = rx16;
    if (rx16 != (uint16_t)(0xCAFEu ^ 0xFFFFu)) {
        fail |= (1u << 4);
    }

    SYST_CSR = 0u;
    finish(fail);
}
