/* Test 09: ADC1 SWSTART single conversion on channel 5 with EOC interrupt (IRQ 18).
 * Run with: --adc-in ADC1:5:2345
 * Output:
 *   r0 = 0xCAFE0009 on PASS, else 0xBAD00000 | fail
 *   r1 = adc_sample_value (expected 2345 = 0x0929)
 *   r2 = eoc_irq_cnt (expected 1)
 *   r3 = (eoc_seen << 1) | eoc_cleared_on_dr_read
 */
#include "stm32f407_min.h"

#define ADC_SR_EOC      (1u << 1)
#define ADC_CR1_EOCIE   (1u << 5)
#define ADC_CR2_ADON    (1u << 0)
#define ADC_CR2_SWSTART (1u << 30)

static volatile uint32_t g_eoc_cnt = 0;
static volatile uint32_t g_eoc_seen = 0;
static volatile uint32_t g_eoc_cleared = 0;
static volatile uint32_t g_sample = 0xFFFFu;

void ADC_IRQHandler(void) {
    if (ADC1_SR & ADC_SR_EOC) {
        g_eoc_seen = 1u;
        g_sample = ADC1_DR; /* Reading DR clears EOC per RM0090 13.13.1 */
        if ((ADC1_SR & ADC_SR_EOC) == 0u) {
            g_eoc_cleared = 1u;
        }
        g_eoc_cnt++;
    }
}

void Reset_Handler(void) {
    startup_init();
    uint32_t fail = 0;

    RCC_APB2ENR |= (1u << 8); /* ADC1EN */
    nvic_enable_irq(18u);     /* ADC */

    ADC1_SQR1 = 0u;           /* L = 0 -> 1 conversion */
    ADC1_SQR3 = 5u;           /* SQ1 = channel 5 */
    ADC1_CR1  = ADC_CR1_EOCIE;
    ADC1_CR2  = ADC_CR2_ADON;
    ADC1_CR2 |= ADC_CR2_SWSTART;

    uint32_t t = 0;
    while (g_eoc_cnt == 0u && t < 200000u) { t++; }

    if (g_eoc_cnt != 1u)    fail |= (1u << 0);
    if (!g_eoc_seen)        fail |= (1u << 1);
    if (!g_eoc_cleared)     fail |= (1u << 2);
    if (g_sample != 2345u)  fail |= (1u << 3);

    uint32_t r0 = (fail == 0) ? 0xCAFE0009u : (0xBAD00000u | fail);
    uint32_t r3 = (g_eoc_seen << 1) | g_eoc_cleared;
    halt_regs(r0, g_sample, g_eoc_cnt, r3);
}

void Default_Handler(void) { halt_regs(0xDEAD0009u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16 + 19] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
    [16 ... 33] = Default_Handler,
    [16 + 18] = ADC_IRQHandler,
};
