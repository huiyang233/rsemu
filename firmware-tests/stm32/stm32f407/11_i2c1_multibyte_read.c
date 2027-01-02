/* Test 11: I2C1 multi-byte (3B) and single-byte (1B) Master Read.
 * Run with: --i2c-read-seq I2C1:0x50:11223344
 * Output:
 *   r0 = 0xCAFE0011 on PASS, else 0xBAD00000 | fail
 *   r1 = (b0 << 24) | (b1 << 16) | (b2 << 8) | b3 (expected 0x11223344)
 */
#include "stm32f407_min.h"

#define I2C_CR1_PE    (1u << 0)
#define I2C_CR1_START (1u << 8)
#define I2C_CR1_STOP  (1u << 9)
#define I2C_CR1_ACK   (1u << 10)
#define I2C_SR1_SB    (1u << 0)
#define I2C_SR1_ADDR  (1u << 1)
#define I2C_SR1_RXNE  (1u << 6)

void Reset_Handler(void) {
    startup_init();
    uint32_t fail = 0;

    RCC_APB1ENR |= (1u << 21); /* I2C1EN */
    I2C1_CR2 = 16u;
    I2C1_CCR = 80u; /* 100kHz @ 16MHz */
    I2C1_TRISE = 17u;
    I2C1_CR1 = I2C_CR1_PE | I2C_CR1_ACK;

    /* 3-byte Master Read from 0x50. */
    I2C1_CR1 |= I2C_CR1_START;
    uint32_t t = 0;
    while (!(I2C1_SR1 & I2C_SR1_SB) && t < 100000u) t++;
    I2C1_DR = (0x50u << 1) | 1u;
    t = 0;
    while (!(I2C1_SR1 & I2C_SR1_ADDR) && t < 100000u) t++;
    (void)I2C1_SR2;

    uint8_t b[4] = {0, 0, 0, 0};
    for (uint32_t i = 0; i < 3u; i++) {
        t = 0;
        while (!(I2C1_SR1 & I2C_SR1_RXNE) && t < 200000u) t++;
        if (t >= 200000u) fail |= (1u << i);
        if (i == 2u) {
            I2C1_CR1 &= ~I2C_CR1_ACK;
            I2C1_CR1 |= I2C_CR1_STOP;
        }
        b[i] = (uint8_t)(I2C1_DR & 0xFFu);
    }

    /* 1-byte Master Read (RM0090: ACK=0, STOP=1 before DR read). */
    I2C1_CR1 &= ~I2C_CR1_ACK;
    I2C1_CR1 |= I2C_CR1_START;
    t = 0;
    while (!(I2C1_SR1 & I2C_SR1_SB) && t < 100000u) t++;
    I2C1_DR = (0x50u << 1) | 1u;
    t = 0;
    while (!(I2C1_SR1 & I2C_SR1_ADDR) && t < 100000u) t++;
    (void)I2C1_SR2;
    I2C1_CR1 |= I2C_CR1_STOP;
    t = 0;
    while (!(I2C1_SR1 & I2C_SR1_RXNE) && t < 200000u) t++;
    if (t >= 200000u) fail |= (1u << 3);
    b[3] = (uint8_t)(I2C1_DR & 0xFFu);

    uint32_t packed = ((uint32_t)b[0] << 24) | ((uint32_t)b[1] << 16)
                    | ((uint32_t)b[2] << 8) | b[3];
    if (packed != 0x11223344u) fail |= (1u << 4);

    uint32_t r0 = (fail == 0u) ? 0xCAFE0011u : (0xBAD00000u | fail);
    halt_regs(r0, packed, 0, 0);
}

void Default_Handler(void) { halt_regs(0xDEAD0011u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16 + 32] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
    [16 ... 47] = Default_Handler,
};
