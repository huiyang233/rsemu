/* Diagnostic probe: I2C1 + SSD1306 with pre-read to avoid issue #1.
 * Run with: --ssd1306-i2c I2C1 --max-insns 2000000
 */
#include "stm32f407_min.h"

static uint32_t i2c_send(uint8_t addr7, const uint8_t *buf, uint32_t len, uint32_t *fail) {
    uint32_t t;
    I2C1_CR1 |= (1u << 8);
    for (t = 0; t < 100000u && (I2C1_SR1 & 1u) == 0u; t++) {}
    if ((I2C1_SR1 & 1u) == 0u) { *fail |= (1u << 0); return 0; }
    I2C1_DR = (uint32_t)(addr7 << 1);
    for (t = 0; t < 100000u && (I2C1_SR1 & 2u) == 0u; t++) {}
    if ((I2C1_SR1 & 2u) == 0u) { *fail |= (1u << 1); return 0; }
    (void)I2C1_SR1;
    (void)I2C1_SR2;
    uint32_t sent = 0;
    for (uint32_t i = 0; i < len; i++) {
        for (t = 0; t < 100000u && (I2C1_SR1 & (1u << 7)) == 0u; t++) {}
        if ((I2C1_SR1 & (1u << 7)) == 0u) { *fail |= (1u << 2); break; }
        I2C1_DR = buf[i];
        sent++;
    }
    for (t = 0; t < 100000u && (I2C1_SR1 & (1u << 2)) == 0u; t++) {}
    I2C1_CR1 |= (1u << 9);
    return sent;
}

void Reset_Handler(void) {
    startup_init();
    uint32_t fail = 0;

    RCC_APB1ENR |= (1u << 21);
    (void)I2C1_SR1;
    I2C1_CR1 = 0u;
    I2C1_CR2 = 16u;
    I2C1_CCR = 80u;
    I2C1_TRISE = 17u;
    I2C1_CR1 = 1u;

    const uint8_t init_cmds[] = { 0x00u, 0xAEu, 0x20u, 0x00u, 0x8Du, 0x14u, 0xAFu };
    i2c_send(0x3Cu, init_cmds, sizeof(init_cmds), &fail);

    const uint8_t data_pkt[] = { 0x40u, 0xAAu, 0x55u, 0xFFu, 0x0Fu };
    uint32_t sent = i2c_send(0x3Cu, data_pkt, sizeof(data_pkt), &fail);

    uint32_t r0 = (fail == 0) ? 0xCAFE1004u : (0xBAD10000u | fail);
    halt_regs(r0, sent > 0 ? sent - 1 : 0, I2C1_SR1, I2C1_SR2);
}

void Default_Handler(void) { halt_regs(0xDEAD1004u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
};
