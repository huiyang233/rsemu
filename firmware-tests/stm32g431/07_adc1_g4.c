/* Test 07: STM32G431 ADC1 (RM0440 ADCv3): ADCAL, ADEN/ADRDY, ADSTART, SQR1, DR@0x40, EOS W1C.
 * Run with: --adc-in ADC1:1:1111 --adc-in ADC1:3:2222
 */
#include "common.h"

#define ADC1_BASE  0x50000000u
#define ADC1_ISR   REG32(ADC1_BASE + 0x00u)
#define ADC1_IER   REG32(ADC1_BASE + 0x04u)
#define ADC1_CR    REG32(ADC1_BASE + 0x08u)
#define ADC1_CFGR  REG32(ADC1_BASE + 0x0Cu)
#define ADC1_SQR1  REG32(ADC1_BASE + 0x30u)
#define ADC1_DR    REG32(ADC1_BASE + 0x40u)

int main(void) {
    uint32_t fail = 0;
    RCC_AHB2ENR |= (1u << 13); /* ADC12EN */

    /* ADCAL (bit 31) self-clears immediately. */
    ADC1_CR = (1u << 31);
    if ((ADC1_CR & (1u << 31)) != 0u) fail |= (1u << 0);

    /* ADEN (bit 0) asserts ADRDY (bit 0). */
    ADC1_CR = (1u << 0);
    if ((ADC1_ISR & (1u << 0)) == 0u) fail |= (1u << 1);

    /* 2-channel scan: L=1 (bits 3:0), SQ1=1 (bits 10:6), SQ2=3 (bits 16:12). */
    ADC1_SQR1 = 1u | (1u << 6) | (3u << 12);
    ADC1_CR = (1u << 0) | (1u << 2); /* ADEN | ADSTART */

    uint32_t t = 0;
    while (!(ADC1_ISR & (1u << 2)) && t < 100000u) t++;
    uint32_t s0 = ADC1_DR;
    if (s0 != 1111u) fail |= (1u << 2);
    if ((ADC1_ISR & (1u << 2)) != 0u) fail |= (1u << 3);

    t = 0;
    while (!(ADC1_ISR & (1u << 2)) && t < 100000u) t++;
    if ((ADC1_ISR & (1u << 3)) == 0u) fail |= (1u << 4); /* EOS */
    uint32_t s1 = ADC1_DR;
    if (s1 != 2222u) fail |= (1u << 5);

    /* Clear EOS via W1C. */
    ADC1_ISR = (1u << 3);
    if ((ADC1_ISR & (1u << 3)) != 0u) fail |= (1u << 6);

    RESULT->v0 = s0;
    RESULT->v1 = s1;
    finish(fail);
}
