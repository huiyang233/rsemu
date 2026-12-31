#include "common.h"

int main(void) {
    uint32_t fail = 0;

    /* Enable GPIOA and GPIOB clocks on APB2 (IOPAEN bit2, IOPBEN bit3) */
    RCC_APB2ENR |= (1u << 2) | (1u << 3);

    /* Configure PA0, PA1, PA5 as output push-pull 2MHz (0x2); PA2, PA3 as floating input (0x4) */
    GPIO_CRL(GPIOA_BASE) = 0x00204422u;
    /* Configure PA9 as output push-pull 50MHz (0x3) */
    GPIO_CRH(GPIOA_BASE) = (GPIO_CRH(GPIOA_BASE) & ~(0xFu << 4)) | (0x3u << 4);
    RESULT->v0 = GPIO_CRL(GPIOA_BASE);
    RESULT->v1 = GPIO_CRH(GPIOA_BASE);
    if (RESULT->v0 != 0x00204422u || ((RESULT->v1 >> 4) & 0xFu) != 0x3u) {
        fail |= (1u << 0);
    }

    /* ODR write */
    GPIO_ODR(GPIOA_BASE) = (1u << 0);
    if (GPIO_ODR(GPIOA_BASE) != (1u << 0)) {
        fail |= (1u << 1);
    }

    /* BSRR set PA1, reset PA0 atomically */
    GPIO_BSRR(GPIOA_BASE) = (1u << 1) | (1u << (16u + 0u));
    RESULT->v2 = GPIO_ODR(GPIOA_BASE);
    if (RESULT->v2 != (1u << 1)) {
        fail |= (1u << 2);
    }

    /* BRR reset PA1 */
    GPIO_BRR(GPIOA_BASE) = (1u << 1);
    RESULT->v3 = GPIO_ODR(GPIOA_BASE);
    if (RESULT->v3 != 0u) {
        fail |= (1u << 3);
    }

    /* Peripheral bit-band write: set PA5=1 and PA9=1 via 0x42000000 alias */
    volatile uint32_t *bb_pa5 = (volatile uint32_t *)PERIPH_BB_ALIAS(GPIOA_BASE + 0x0Cu, 5u);
    volatile uint32_t *bb_pa9 = (volatile uint32_t *)PERIPH_BB_ALIAS(GPIOA_BASE + 0x0Cu, 9u);
    *bb_pa5 = 1u;
    *bb_pa9 = 1u;
    RESULT->v4 = GPIO_ODR(GPIOA_BASE);
    RESULT->v5 = *bb_pa5;
    if (RESULT->v4 != ((1u << 5) | (1u << 9)) || RESULT->v5 != 1u) {
        fail |= (1u << 4);
    }

    /* Bit-band clear PA5=0, PA9 must stay 1 */
    *bb_pa5 = 0u;
    RESULT->v6 = GPIO_ODR(GPIOA_BASE);
    if (RESULT->v6 != (1u << 9)) {
        fail |= (1u << 5);
    }

    /* Verify IDR reads injected pins: --gpio-in GPIOA:2:1 --gpio-in GPIOA:3:0 --gpio-in GPIOB:5:1 */
    uint32_t idr_a = GPIO_IDR(GPIOA_BASE);
    uint32_t idr_b = GPIO_IDR(GPIOB_BASE);
    RESULT->v7 = idr_a;
    RESULT->v8 = idr_b;
    if (((idr_a >> 2) & 1u) != 1u || ((idr_a >> 3) & 1u) != 0u) {
        fail |= (1u << 6);
    }
    if (((idr_b >> 5) & 1u) != 1u) {
        fail |= (1u << 7);
    }

    /* Also check BSRR set+reset same pin (RM0008: set has priority over reset) */
    GPIO_ODR(GPIOA_BASE) = 0u;
    GPIO_BSRR(GPIOA_BASE) = (1u << 0) | (1u << (16u + 0u));
    RESULT->v9 = GPIO_ODR(GPIOA_BASE);
    if (RESULT->v9 != 1u) {
        fail |= (1u << 8);
    }

    finish(fail);
}
