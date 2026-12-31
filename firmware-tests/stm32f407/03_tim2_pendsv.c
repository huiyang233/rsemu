/* Test 03: TIM2 overflow IRQ (IRQ 28, SR.UIF W0C clear) + PendSV (Exception 14).
 * Uses default 16MHz HSI clock.
 * TIM2: PSC=15 (1MHz tick), ARR=999 (1ms overflow).
 * Run with: --run-ms 5
 * Output (and mirrored at 0x20001000..0x20001014):
 *   r0 = 0xCAFE0003 if tim2_cnt >= 3 && pendsv_cnt == 1 && uif_w0c_ok == 1
 *   r1 = tim2_cnt
 *   r2 = pendsv_cnt
 *   r3 = (uif_seen << 1) | uif_cleared_ok
 */
#include "stm32f407_min.h"

static volatile uint32_t g_tim2_cnt = 0;
static volatile uint32_t g_pendsv_cnt = 0;
static volatile uint32_t g_uif_seen = 0;
static volatile uint32_t g_uif_cleared = 0;

void PendSV_Handler(void) {
    g_pendsv_cnt++;
}

void TIM2_IRQHandler(void) {
    uint32_t sr = TIM2_SR;
    if (sr & 1u) {
        g_uif_seen = 1u;
        /* W0C: write 0 to bit 0 to clear UIF (RM0090 18.4.5) */
        TIM2_SR = ~1u;
        if ((TIM2_SR & 1u) == 0u) {
            g_uif_cleared = 1u;
        }
        g_tim2_cnt++;
    }
}

void Reset_Handler(void) {
    startup_init();

    /* Trigger PendSV via SCB->ICSR bit 28 (PENDSVSET) */
    SCB_ICSR = (1u << 28);
    __asm__ volatile("dsb\nisb" ::: "memory");

    /* Enable TIM2 clock on APB1 (bit 0) */
    RCC_APB1ENR |= (1u << 0);

    /* Configure TIM2 for 1ms overflow @ 16MHz */
    TIM2_PSC = 15u;
    TIM2_ARR = 999u;
    TIM2_CNT = 0u;
    TIM2_SR  = 0u;
    TIM2_DIER = 1u;     /* UIE */
    nvic_enable_irq(28u);
    TIM2_CR1 = 1u;      /* CEN */

    for (;;) {
        uint32_t tc = g_tim2_cnt;
        uint32_t pc = g_pendsv_cnt;
        uint32_t fl = (g_uif_seen << 1) | g_uif_cleared;
        uint32_t ok = (tc >= 3u && pc == 1u && g_uif_seen == 1u && g_uif_cleared == 1u);
        uint32_t st = ok ? 0xCAFE0003u : (0xAAAA0000u | (tc & 0xFFu));
        REG32(0x20001000u) = st;
        REG32(0x20001004u) = tc;
        REG32(0x20001008u) = pc;
        REG32(0x2000100Cu) = fl;
        register uint32_t _r0 __asm__("r0") = st;
        register uint32_t _r1 __asm__("r1") = tc;
        register uint32_t _r2 __asm__("r2") = pc;
        register uint32_t _r3 __asm__("r3") = fl;
        __asm__ volatile("wfi" :: "r"(_r0), "r"(_r1), "r"(_r2), "r"(_r3) : "memory");
    }
}

void Default_Handler(void) { halt_regs(0xDEAD0003u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16 + 29] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, PendSV_Handler, Default_Handler,
    /* IRQ 0..27 */
    [16 ... 43] = Default_Handler,
    /* IRQ 28 = TIM2 */
    [16 + 28] = TIM2_IRQHandler,
};
