/* Test 08: STM32F103 ADC1 (RM0008): CAL/RSTCAL self-clear, SWSTART bit 22, 2-ch scan.
 * Run with: --adc-in ADC1:1:1234 --adc-in ADC1:5:3456
 */
#include "common.h"

#define ADC1_BASE  0x40012400u
#define ADC1_SR    REG32(ADC1_BASE + 0x00u)
#define ADC1_CR1   REG32(ADC1_BASE + 0x04u)
#define ADC1_CR2   REG32(ADC1_BASE + 0x08u)
#define ADC1_SQR1  REG32(ADC1_BASE + 0x2Cu)
#define ADC1_SQR3  REG32(ADC1_BASE + 0x34u)
#define ADC1_DR    REG32(ADC1_BASE + 0x4Cu)

int main(void) {
    uint32_t fail = 0;
    RCC_APB2ENR |= (1u << 9); /* ADC1EN */

    /* Enable ADON + RSTCAL + CAL; calibration bits must self-clear immediately. */
    ADC1_CR2 = (1u << 0) | (1u << 3) | (1u << 2);
    if ((ADC1_CR2 & ((1u << 3) | (1u << 2))) != 0u) fail |= (1u << 0);

    /* 2-channel scan: SQ1=1, SQ2=5 */
    ADC1_SQR1 = (1u << 20);
    ADC1_SQR3 = 1u | (5u << 5);
    /* Start via SWSTART (bit 22) */
    ADC1_CR2 = (1u << 0) | (1u << 22);

    uint32_t t = 0;
    while (!(ADC1_SR & (1u << 1)) && t < 100000u) t++;
    uint32_t s0 = ADC1_DR;
    if (s0 != 1234u) fail |= (1u << 1);
    if ((ADC1_SR & (1u << 1)) != 0u) fail |= (1u << 2); /* EOC cleared by DR read */

    t = 0;
    while (!(ADC1_SR & (1u << 1)) && t < 100000u) t++;
    uint32_t s1 = ADC1_DR;
    if (s1 != 3456u) fail |= (1u << 3);

    RESULT->v0 = s0;
    RESULT->v1 = s1;
    finish(fail);
}
