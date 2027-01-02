/* Test 04: GPIO v2 (MODER/ODR/BSRR/IDR) + EXTI software & external trigger (IRQ 6).
 * Note: STM32F407 RM0090 has NO BRR register (offset 0x28 is reserved); atomic reset
 * uses BSRR[31:16]. We test ODR write, BSRR set, BSRR reset, IDR input reading,
 * EXTI0 SWIER software trigger (PR W1C), and leave EXTI0 armed for --exti 0:rising.
 * Run with: --gpio-watch GPIOA --gpio-in GPIOB:7:1 --exti 0:rising
 * Output (mirrored at 0x20001000..0x2000100C):
 *   r0 = 0xCAFE0004 if no local fail && exti_cnt == 2 (1 SWIER + 1 external), else 0xBAD0xxxx/0xAAAAxxxx
 *   r1 = fail_mask
 *   r2 = exti_cnt
 *   r3 = (gpiob_idr_bit7 << 4) | (pr_cleared_ok << 3) | (odr_reset_ok << 2) | (odr_set_ok << 1) | odr_ok
 */
#include "stm32f407_min.h"

static volatile uint32_t g_exti0_cnt = 0;
static volatile uint32_t g_pr_cleared = 0;

void EXTI0_IRQHandler(void) {
    if (EXTI_PR & 1u) {
        EXTI_PR = 1u; /* W1C */
        if ((EXTI_PR & 1u) == 0u) {
            g_pr_cleared = 1u;
        }
        g_exti0_cnt++;
    }
}

void Reset_Handler(void) {
    startup_init();
    uint32_t fail = 0;

    /* Enable GPIOA (bit 0) and GPIOB (bit 1) clocks */
    RCC_AHB1ENR |= (1u << 0) | (1u << 1);

    /* Configure PA5 as output (MODER[11:10] = 01) */
    GPIOA_MODER = (GPIOA_MODER & ~(3u << 10)) | (1u << 10);

    /* Test ODR direct write */
    GPIOA_ODR = (1u << 5);
    uint32_t odr_ok = ((GPIOA_ODR & (1u << 5)) != 0u) ? 1u : 0u;
    if (!odr_ok) fail |= (1u << 0);

    /* Test BSRR atomic reset PA5 (bit 16+5=21) */
    GPIOA_BSRR = (1u << 21);
    uint32_t odr_reset_ok = ((GPIOA_ODR & (1u << 5)) == 0u) ? 1u : 0u;
    if (!odr_reset_ok) fail |= (1u << 1);

    /* Test BSRR atomic set PA5 (bit 5) and PA6 output */
    GPIOA_MODER |= (1u << 12);
    GPIOA_BSRR = (1u << 5) | (1u << 6);
    uint32_t odr_set_ok = ((GPIOA_ODR & ((1u << 5) | (1u << 6))) == ((1u << 5) | (1u << 6))) ? 1u : 0u;
    if (!odr_set_ok) fail |= (1u << 2);

    /* Test BSRR reset PA6 */
    GPIOA_BSRR = (1u << 22);

    /* Test GPIOB PB7 external input reading via IDR */
    GPIOB_MODER &= ~(3u << 14);
    uint32_t pb7 = (GPIOB_IDR >> 7) & 1u;
    if (pb7 != 1u) fail |= (1u << 3);

    /* Configure EXTI0: unmask IMR[0], rising edge RTSR[0], enable NVIC IRQ 6 */
    EXTI_IMR  |= 1u;
    EXTI_RTSR |= 1u;
    nvic_enable_irq(6u);

    /* Software trigger EXTI0 via SWIER */
    EXTI_SWIER = 1u;
    __asm__ volatile("dsb\nisb" ::: "memory");
    if (g_exti0_cnt != 1u) fail |= (1u << 4);
    if (g_pr_cleared != 1u) fail |= (1u << 5);

    /* Wait for external --exti 0:rising trigger */
    for (;;) {
        uint32_t cnt = g_exti0_cnt;
        uint32_t info = (pb7 << 4) | (g_pr_cleared << 3) | (odr_reset_ok << 2) | (odr_set_ok << 1) | odr_ok;
        uint32_t st = (fail != 0) ? (0xBAD00000u | fail) :
                      (cnt == 2u ? 0xCAFE0004u : (0xAAAA0000u | cnt));
        REG32(0x20001000u) = st;
        REG32(0x20001004u) = fail;
        REG32(0x20001008u) = cnt;
        REG32(0x2000100Cu) = info;
        register uint32_t _r0 __asm__("r0") = st;
        register uint32_t _r1 __asm__("r1") = fail;
        register uint32_t _r2 __asm__("r2") = cnt;
        register uint32_t _r3 __asm__("r3") = info;
        __asm__ volatile("wfi" :: "r"(_r0), "r"(_r1), "r"(_r2), "r"(_r3) : "memory");
    }
}

void Default_Handler(void) { halt_regs(0xDEAD0004u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16 + 7] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
    [16 ... 21] = Default_Handler,
    [16 + 6] = EXTI0_IRQHandler,
};
