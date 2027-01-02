/* Test 06b: SPI1 driving ST7789 display.
 * Run with: --st7789-spi SPI1 --st7789-cs GPIOA:4 --st7789-dc GPIOA:3
 * Sends SWRESET, SLPOUT, COLMOD(16-bit), CASET(0..15), RASET(0..15), DISPON, RAMWR
 * followed by 16x16 = 256 nonzero RGB565 pixels (0xF800 / 0x07E0 / 0x001F).
 * Output:
 *   r0 = 0xCAFE0062 on completion
 *   r1 = pixels_sent (256)
 *   Check runner stdout for st7789_pixels_written, st7789_nonzero_pixels, st7789_frame_ready.
 */
#include "stm32f407_min.h"

#define SPI_SR_RXNE (1u << 0)
#define SPI_SR_TXE  (1u << 1)
#define SPI_SR_BSY  (1u << 7)
#define SPI_CR1_MSTR (1u << 2)
#define SPI_CR1_SPE  (1u << 6)
#define SPI_CR1_SSI  (1u << 8)
#define SPI_CR1_SSM  (1u << 9)

#define PIN_DC (1u << 3) /* PA3 */
#define PIN_CS (1u << 4) /* PA4 */

static inline void cs_low(void)  { GPIOA_BSRR = (PIN_CS << 16); }
static inline void cs_high(void) { GPIOA_BSRR = PIN_CS; }
static inline void dc_cmd(void)  { GPIOA_BSRR = (PIN_DC << 16); }
static inline void dc_data(void) { GPIOA_BSRR = PIN_DC; }

static inline void spi_tx(uint8_t b) {
    while ((SPI1_SR & SPI_SR_TXE) == 0u) {}
    SPI1_DR = b;
    while ((SPI1_SR & SPI_SR_RXNE) == 0u) {}
    (void)SPI1_DR;
}

static inline void st7789_cmd(uint8_t c) {
    cs_low();
    dc_cmd();
    spi_tx(c);
    while (SPI1_SR & SPI_SR_BSY) {}
    cs_high();
}

static inline void st7789_data(uint8_t d) {
    cs_low();
    dc_data();
    spi_tx(d);
    while (SPI1_SR & SPI_SR_BSY) {}
    cs_high();
}

void Reset_Handler(void) {
    startup_init();

    RCC_AHB1ENR |= (1u << 0);  /* GPIOAEN */
    RCC_APB2ENR |= (1u << 12); /* SPI1EN */

    /* PA3 (DC), PA4 (CS) as outputs */
    GPIOA_MODER = (GPIOA_MODER & ~((3u << 6) | (3u << 8))) | (1u << 6) | (1u << 8);
    cs_high();
    dc_data();

    /* SPI1 Master, /2 prescaler (fastest), software NSS */
    SPI1_CR1 = SPI_CR1_MSTR | SPI_CR1_SSM | SPI_CR1_SSI | SPI_CR1_SPE;

    st7789_cmd(0x01u); /* SWRESET */
    st7789_cmd(0x11u); /* SLPOUT */
    st7789_cmd(0x3Au); st7789_data(0x55u); /* COLMOD: 16-bit RGB565 */

    /* CASET: 0..15 */
    st7789_cmd(0x2Au);
    cs_low(); dc_data();
    spi_tx(0x00u); spi_tx(0x00u); spi_tx(0x00u); spi_tx(0x0Fu);
    while (SPI1_SR & SPI_SR_BSY) {}
    cs_high();

    /* RASET: 0..15 */
    st7789_cmd(0x2Bu);
    cs_low(); dc_data();
    spi_tx(0x00u); spi_tx(0x00u); spi_tx(0x00u); spi_tx(0x0Fu);
    while (SPI1_SR & SPI_SR_BSY) {}
    cs_high();

    st7789_cmd(0x29u); /* DISPON */

    /* RAMWR: 16x16 = 256 pixels */
    st7789_cmd(0x2Cu);
    cs_low(); dc_data();
    uint32_t pixels = 0;
    for (uint32_t i = 0; i < 256; i++) {
        uint16_t color = (i & 1u) ? 0xF800u : 0x07E0u;
        spi_tx((uint8_t)(color >> 8));
        spi_tx((uint8_t)(color & 0xFFu));
        pixels++;
    }
    while (SPI1_SR & SPI_SR_BSY) {}
    cs_high();

    halt_regs(0xCAFE0062u, pixels, 0, 0);
}

void Default_Handler(void) { halt_regs(0xDEAD0062u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
};
