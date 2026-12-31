#include "common.h"

static int i2c_wait_sr1(uint32_t mask, uint32_t timeout) {
    while ((I2C_SR1(I2C1_BASE) & mask) == 0u) {
        if (--timeout == 0u) return -1;
    }
    return 0;
}

static int i2c_write_bytes(uint8_t addr7, const uint8_t *data, uint32_t len) {
    /* Generate START */
    I2C_CR1(I2C1_BASE) |= (1u << 8);
    if (i2c_wait_sr1(1u << 0, 100000u) != 0) return -1; /* SB */

    /* Send 7-bit address + W(0) */
    I2C_DR(I2C1_BASE) = (uint32_t)(addr7 << 1);
    if (i2c_wait_sr1(1u << 1, 100000u) != 0) return -2; /* ADDR */

    /* Clear ADDR by reading SR1 then SR2 (RM0008 26.6.7) */
    (void)I2C_SR1(I2C1_BASE);
    (void)I2C_SR2(I2C1_BASE);

    for (uint32_t i = 0; i < len; i++) {
        if (i2c_wait_sr1(1u << 7, 100000u) != 0) return -3; /* TXE */
        I2C_DR(I2C1_BASE) = data[i];
    }
    if (i2c_wait_sr1(1u << 2, 100000u) != 0) return -4; /* BTF */

    /* Generate STOP */
    I2C_CR1(I2C1_BASE) |= (1u << 9);
    return 0;
}

int main(void) {
    uint32_t fail = 0;
    if (rcc_f1_init_72mhz() != 0) {
        finish(1u << 0);
    }

    /* Enable I2C1 clock on APB1 (bit 21) */
    RCC_APB1ENR |= (1u << 21);

    /* Configure I2C1 for 36MHz APB1, 100kHz standard mode */
    I2C_CR1(I2C1_BASE) = 0u;
    I2C_CR2(I2C1_BASE) = 36u;
    I2C_CCR(I2C1_BASE) = 180u;
    I2C_TRISE(I2C1_BASE) = 37u;
    I2C_CR1(I2C1_BASE) = 1u; /* PE */

    /* SSD1306 init command sequence (Co=0, D/C#=0 -> 0x00) */
    const uint8_t init_cmds[] = {
        0x00,
        0xAE, /* Display OFF */
        0x20, 0x00, /* Horizontal addressing mode */
        0x21, 0x00, 0x7F, /* Column range 0..127 */
        0x22, 0x00, 0x07, /* Page range 0..7 */
        0xAF, /* Display ON */
    };
    int rc1 = i2c_write_bytes(0x3Cu, init_cmds, sizeof(init_cmds));
    RESULT->v0 = (uint32_t)rc1;
    if (rc1 != 0) {
        fail |= (1u << 1);
    }

    /* Send 17-byte data packet (0x40 prefix + 16 non-zero pixel bytes) */
    uint8_t fb[17];
    fb[0] = 0x40;
    for (int i = 0; i < 16; i++) {
        fb[1 + i] = (uint8_t)(0xA5u ^ (uint8_t)i);
    }
    int rc2 = i2c_write_bytes(0x3Cu, fb, sizeof(fb));
    RESULT->v1 = (uint32_t)rc2;
    RESULT->v2 = I2C_SR1(I2C1_BASE);
    RESULT->v3 = I2C_SR2(I2C1_BASE);
    if (rc2 != 0) {
        fail |= (1u << 2);
    }

    finish(fail);
}
