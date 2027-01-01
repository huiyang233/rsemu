/* Test 12: GPIOA pin 0 external edge injection automatically triggers EXTI0 IRQ and wakes WFI.
 * Run with: --gpio-pulse GPIOA:0:1
 * Output:
 *   r0 = 0xCAFE0012 on PASS, else 0xBAD00000 | fail
 *   r1 = exti_cnt (expected 1)
 */
#include "stm32f407_min.h"

static volatile uint32_t g_exti_cnt = 0;

void EXTI0_IRQHandler(void) {
    if (EXTI_PR & (1u << 0)) {
        EXTI_PR = (1u << 0); /* W1C */
        g_exti_cnt++;
    }
}

void Reset_Handler(void) {
    startup_init();
    RCC_AHB1ENR |= (1u << 0);  /* GPIOAEN */
    EXTI_IMR |= (1u << 0);
    EXTI_RTSR |= (1u << 0);
    nvic_enable_irq(6u); /* EXTI0 */

    uint32_t guard = 0;
    while (g_exti_cnt == 0u && guard < 1000u) {
        __asm__ volatile("wfi");
        guard++;
    }

    uint32_t fail = (g_exti_cnt == 1u) ? 0u : 1u;
    uint32_t r0 = (fail == 0u) ? 0xCAFE0012u : (0xBAD00000u | fail);
    halt_regs(r0, g_exti_cnt, GPIOA_IDR & 1u, 0);
}

void Default_Handler(void) { halt_regs(0xDEAD0012u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16 + 16] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
    [16 ... 31] = Default_Handler,
    [16 + 6] = EXTI0_IRQHandler,
};
