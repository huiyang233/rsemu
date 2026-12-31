/* Diagnostic probe: ST7789 2 pixels over SPI1 with pre-read to avoid issue #1.
 * Run with: --st7789-spi SPI1 --st7789-cs GPIOA:4 --st7789-dc GPIOA:3 --max-insns 2000000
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

void Reset_Handler(void) {
    startup_init();
    RCC_AHB1ENR |= (1u << 0);
    RCC_APB2ENR |= (1u << 12);

    (void)GPIOA_MODER;
    GPIOA_MODER = (GPIOA_MODER & ~((3u << 6) | (3u << 8))) | (1u << 6) | (1u << 8);
    GPIOA_BSRR = PIN_CS | PIN_DC;

    (void)SPI1_SR;
    SPI1_CR1 = (1u << 2) | (1u << 9) | (1u << 8) | (1u << 6);

    st_cmd(0x2Au); /* CASET 0..1 */
    GPIOA_BSRR = (PIN_CS << 16) | PIN_DC;
    spi_tx(0); spi_tx(0); spi_tx(0); spi_tx(1);
    while (SPI1_SR & SPI_SR_BSY) {}
    GPIOA_BSRR = PIN_CS;

    st_cmd(0x2Bu); /* RASET 0..0 */
    GPIOA_BSRR = (PIN_CS << 16) | PIN_DC;
    spi_tx(0); spi_tx(0); spi_tx(0); spi_tx(0);
    while (SPI1_SR & SPI_SR_BSY) {}
    GPIOA_BSRR = PIN_CS;

    st_cmd(0x2Cu); /* RAMWR: 2 RGB565 pixels */
    GPIOA_BSRR = (PIN_CS << 16) | PIN_DC;
    spi_tx(0xF8u); spi_tx(0x00u);
    spi_tx(0x07u); spi_tx(0xE0u);
    while (SPI1_SR & SPI_SR_BSY) {}
    GPIOA_BSRR = PIN_CS;

    halt_regs(0xCAFE1005u, 2, 0, 0);
}

void Default_Handler(void) { halt_regs(0xDEAD1005u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
};
