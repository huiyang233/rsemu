#include "common.h"

int main(void) {
    uint32_t fail = 0;

    /* Enable GPIOA, GPIOB clocks on AHB2 (bits 0, 1) */
    RCC_AHB2ENR |= (1u << 0) | (1u << 1);

    /* Configure PA0, PA1, PA5 as output (MODER=01); PA2, PA3 as input (MODER=00) */
    GPIO_MODER(GPIOA_BASE) = (1u << 0) | (1u << 2) | (1u << 10);
    GPIO_OTYPER(GPIOA_BASE) = (1u << 5);
    GPIO_OSPEEDR(GPIOA_BASE) = (3u << 0);
    GPIO_PUPDR(GPIOA_BASE) = (1u << 4); /* PA2 pull-up */

    RESULT->v0 = GPIO_MODER(GPIOA_BASE);
    RESULT->v1 = GPIO_OTYPER(GPIOA_BASE);
    RESULT->v2 = GPIO_OSPEEDR(GPIOA_BASE);
    RESULT->v3 = GPIO_PUPDR(GPIOA_BASE);
    if (RESULT->v0 != ((1u << 0) | (1u << 2) | (1u << 10))) {
        fail |= (1u << 0);
    }

    /* ODR write */
    GPIO_ODR(GPIOA_BASE) = (1u << 0) | (1u << 5);
    if (GPIO_ODR(GPIOA_BASE) != ((1u << 0) | (1u << 5))) {
        fail |= (1u << 1);
    }

    /* BSRR set PA1, reset PA0 */
    GPIO_BSRR(GPIOA_BASE) = (1u << 1) | (1u << (16u + 0u));
    RESULT->v4 = GPIO_ODR(GPIOA_BASE);
    if (RESULT->v4 != ((1u << 1) | (1u << 5))) {
        fail |= (1u << 2);
    }

    /* BRR reset PA5 */
    GPIO_BRR(GPIOA_BASE) = (1u << 5);
    RESULT->v5 = GPIO_ODR(GPIOA_BASE);
    if (RESULT->v5 != (1u << 1)) {
        fail |= (1u << 3);
    }

    /* IDR input read: --gpio-in GPIOA:2:1 --gpio-in GPIOA:3:0 --gpio-in GPIOB:5:1 */
    uint32_t idr_a = GPIO_IDR(GPIOA_BASE);
    uint32_t idr_b = GPIO_IDR(GPIOB_BASE);
    RESULT->v6 = idr_a;
    RESULT->v7 = idr_b;
    if (((idr_a >> 2) & 1u) != 1u || ((idr_a >> 3) & 1u) != 0u) {
        fail |= (1u << 4);
    }
    if (((idr_b >> 5) & 1u) != 1u) {
        fail |= (1u << 5);
    }

    finish(fail);
}
