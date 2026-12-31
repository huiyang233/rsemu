/* Test 07: I2C1 v1 master writes driving SSD1306 OLED (addr 0x3C).
 * Run with: --ssd1306-i2c I2C1
 * Follows RM0090 27.3.3 Master transmitter sequence:
 *   START -> wait SB -> write DR=(addr<<1) -> wait ADDR -> read SR1, SR2 ->
 *   write bytes waiting TXE -> wait BTF -> STOP.
 * Output:
 *   r0 = 0xCAFE0007 on PASS (no timeouts), else 0xBAD00000 | fail
 *   r1 = data_bytes_sent (expected 32)
 *   Check runner stdout for ssd1306_bytes_written, ssd1306_nonzero_bytes, ssd1306_frame_ready.
 */
#include "stm32f407_min.h"

#define I2C_CR1_PE    (1u << 0)
#define I2C_CR1_START (1u << 8)
#define I2C_CR1_STOP  (1u << 9)

#define I2C_SR1_SB    (1u << 0)
#define I2C_SR1_ADDR  (1u << 1)
#define I2C_SR1_BTF   (1u << 2)
#define I2C_SR1_TXE   (1u << 7)

static uint32_t i2c_write_packet(uint8_t addr7, const uint8_t *buf, uint32_t len, uint32_t *fail) {
    uint32_t t;
    I2C1_CR1 |= I2C_CR1_START;
    for (t = 0; t < 100000u && (I2C1_SR1 & I2C_SR1_SB) == 0u; t++) {}
    if ((I2C1_SR1 & I2C_SR1_SB) == 0u) { *fail |= (1u << 0); return 0; }

    I2C1_DR = (uint32_t)(addr7 << 1);
    for (t = 0; t < 100000u && (I2C1_SR1 & I2C_SR1_ADDR) == 0u; t++) {}
    if ((I2C1_SR1 & I2C_SR1_ADDR) == 0u) { *fail |= (1u << 1); return 0; }
    (void)I2C1_SR1;
    (void)I2C1_SR2;

    uint32_t sent = 0;
    for (uint32_t i = 0; i < len; i++) {
        for (t = 0; t < 100000u && (I2C1_SR1 & I2C_SR1_TXE) == 0u; t++) {}
        if ((I2C1_SR1 & I2C_SR1_TXE) == 0u) { *fail |= (1u << 2); break; }
        I2C1_DR = buf[i];
        sent++;
    }
    for (t = 0; t < 100000u && (I2C1_SR1 & I2C_SR1_BTF) == 0u; t++) {}
    I2C1_CR1 |= I2C_CR1_STOP;
    return sent;
}

void Reset_Handler(void) {
    startup_init();
    uint32_t fail = 0;

    RCC_APB1ENR |= (1u << 21); /* I2C1EN */
    I2C1_CR1 = 0u;
    I2C1_CR2 = 16u;    /* 16MHz APB1 */
    I2C1_CCR = 80u;    /* 100kHz standard mode */
    I2C1_TRISE = 17u;
    I2C1_CR1 = I2C_CR1_PE;

    /* SSD1306 init sequence (control byte 0x00) */
    const uint8_t init_cmds[] = {
        0x00u,
        0xAEu,             /* Display OFF */
        0x20u, 0x00u,      /* Horizontal addressing mode */
        0x21u, 0x00u, 0x7Fu, /* Column 0..127 */
        0x22u, 0x00u, 0x07u, /* Page 0..7 */
        0x8Du, 0x14u,      /* Charge pump enable */
        0xAFu              /* Display ON */
    };
    i2c_write_packet(0x3Cu, init_cmds, sizeof(init_cmds), &fail);

    /* SSD1306 pixel data (control byte 0x40 + 32 nonzero bytes) */
    uint8_t data_pkt[1 + 32];
    data_pkt[0] = 0x40u;
    for (uint32_t i = 0; i < 32; i++) {
        data_pkt[1 + i] = (uint8_t)(0xAAu ^ (i & 0x0Fu));
    }
    uint32_t sent = i2c_write_packet(0x3Cu, data_pkt, sizeof(data_pkt), &fail);

    uint32_t r0 = (fail == 0) ? 0xCAFE0007u : (0xBAD00000u | fail);
    halt_regs(r0, sent > 0 ? sent - 1 : 0, I2C1_SR1, I2C1_SR2);
}

void Default_Handler(void) { halt_regs(0xDEAD0007u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
};
