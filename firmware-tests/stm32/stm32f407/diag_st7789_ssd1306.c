/* Diagnostic probe (read-before-write on each MMIO page to avoid issue #1):
 * Tests ST7789 over SPI1 and SSD1306 over I2C1.
 */
#include "stm32f407_min.h"

#define SPI_SR_RXNE (1u << 0)
#define SPI_SR_TXE  (1u << 1)
#define SPI_SR_BSY  (1u << 7)
#define PIN_DC (1u << 3)
#define PIN_CS (1u << 4)

static inline void spi_tx(uint8_t b) {
    while ((SPI1_SR & SPI_SR_TXE) == 0u) {}
    SPI1_DR = b;
    while ((SPI1_SR & SPI_SR_RXNE) == 0u) {}
    (void)SPI1_DR;
}

static inline void st_cmd(uint8_t c) {
    GPIOA_BSRR = (PIN_CS << 16) | (PIN_DC << 16);
    spi_tx(c);
    while (SPI1_SR & SPI_SR_BSY) {}
    GPIOA_BSRR = PIN_CS;
}

static inline void st_data_start(void) {
    GPIOA_BSRR = (PIN_CS << 16) | PIN_DC;
}

static inline void st_end(void) {
    while (SPI1_SR & SPI_SR_BSY) {}
    GPIOA_BSRR = PIN_CS;
}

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

    RCC_AHB1ENR |= (1u << 0);
    RCC_APB1ENR |= (1u << 21);
    RCC_APB2ENR |= (1u << 12);

    /* ST7789 */
    (void)GPIOA_MODER;
    GPIOA_MODER = (GPIOA_MODER & ~((3u << 6) | (3u << 8))) | (1u << 6) | (1u << 8);
    GPIOA_BSRR = PIN_CS | PIN_DC;

    (void)SPI1_SR;
    SPI1_CR1 = (1u << 2) | (1u << 9) | (1u << 8) | (1u << 6);

    st_cmd(0x01u);
    st_cmd(0x11u);
    st_cmd(0x3Au); st_data_start(); spi_tx(0x55u); st_end();
    st_cmd(0x2Au); st_data_start(); spi_tx(0); spi_tx(0); spi_tx(0); spi_tx(15); st_end();
    st_cmd(0x2Bu); st_data_start(); spi_tx(0); spi_tx(0); spi_tx(0); spi_tx(15); st_end();
    st_cmd(0x29u);
    st_cmd(0x2Cu); st_data_start();
    for (uint32_t i = 0; i < 256; i++) {
        uint16_t color = (i & 1u) ? 0xF800u : 0x07E0u;
        spi_tx((uint8_t)(color >> 8));
        spi_tx((uint8_t)(color & 0xFFu));
    }
    st_end();

    /* SSD1306 over I2C1 */
    (void)I2C1_SR1;
    I2C1_CR1 = 0u;
    I2C1_CR2 = 16u;
    I2C1_CCR = 80u;
    I2C1_TRISE = 17u;
    I2C1_CR1 = 1u;

    const uint8_t init_cmds[] = { 0x00u, 0xAEu, 0x20u, 0x00u, 0x21u, 0x00u, 0x7Fu, 0x22u, 0x00u, 0x07u, 0x8Du, 0x14u, 0xAFu };
    i2c_send(0x3Cu, init_cmds, sizeof(init_cmds), &fail);

    uint8_t data_pkt[1 + 32];
    data_pkt[0] = 0x40u;
    for (uint32_t i = 0; i < 32; i++) data_pkt[1 + i] = (uint8_t)(0xAAu ^ (i & 0x0Fu));
    uint32_t sent = i2c_send(0x3Cu, data_pkt, sizeof(data_pkt), &fail);

    uint32_t r0 = (fail == 0) ? 0xCAFE1002u : (0xBAD10000u | fail);
    halt_regs(r0, sent, I2C1_SR1, I2C1_SR2);
}

void Default_Handler(void) { halt_regs(0xDEAD1002u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
};
