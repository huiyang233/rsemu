#include "common.h"

static volatile uint32_t g_ticks = 0;

void SysTick_Handler(void) {
    g_ticks++;
}

int main(void) {
    uint32_t fail = 0;

    /* 1. Flash alias check: 0x00000000 mirrors 0x08000000
     * Use inline asm so GCC does not optimize NULL dereference into UDF. */
    uint32_t f0 = REG32(0x08000000u);
    uint32_t f1 = REG32(0x08000004u);
    uint32_t a0, a1;
    __asm__ volatile("ldr %0, [%2, #0]\n\tldr %1, [%2, #4]"
                     : "=&r"(a0), "=&r"(a1)
                     : "r"(0u)
                     : "memory");
    RESULT->v0 = f0;
    RESULT->v1 = a0;
    RESULT->v2 = f1;
    RESULT->v3 = a1;
    if (f0 != a0 || f1 != a1 || f0 != 0x20005000u) {
        fail |= (1u << 0);
    }

    /* 2. SRAM 32/16/8-bit read/write check */
    volatile uint32_t *scratch = (volatile uint32_t *)0x20003800u;
    *scratch = 0x12345678u;
    uint32_t r32 = *scratch;
    volatile uint16_t *s16 = (volatile uint16_t *)0x20003800u;
    s16[1] = 0xABCDu;
    volatile uint8_t *s8 = (volatile uint8_t *)0x20003800u;
    s8[1] = 0xEFu;
    uint32_t r_mixed = *scratch;
    RESULT->v4 = r32;
    RESULT->v5 = r_mixed;
    if (r32 != 0x12345678u || r_mixed != 0xABCDEF78u) {
        fail |= (1u << 1);
    }

    /* 3. Verify reset RCC_CR HSIRDY=1 and SWS=0 (HSI 8MHz) */
    RESULT->v6 = RCC_CR;
    RESULT->v7 = RCC_CFGR;
    if ((RCC_CR & (1u << 1)) == 0u || ((RCC_CFGR >> 2) & 0x3u) != 0u) {
        fail |= (1u << 2);
    }

    /* 4. Switch RCC to HSE 8MHz * PLL 9 = 72MHz, APB1=36MHz, APB2=72MHz */
    int rc = rcc_f1_init_72mhz();
    RESULT->v8 = (uint32_t)rc;
    RESULT->v9 = RCC_CFGR;
    if (rc != 0 || ((RCC_CFGR >> 2) & 0x3u) != 2u) {
        fail |= (1u << 3);
    }

    /* 5. SysTick 1ms @ 72MHz -> LOAD = 71999 */
    SYST_RVR = 71999u;
    SYST_CVR = 0u;
    SYST_CSR = 0x7u; /* CLKSOURCE=CPU, TICKINT=1, ENABLE=1 */
    uint32_t cvr_before = SYST_CVR;
    while (g_ticks < 10u) {
        __asm__ volatile("wfi");
    }
    uint32_t cvr_after = SYST_CVR;
    RESULT->v10 = g_ticks;
    RESULT->v11 = cvr_before;
    RESULT->v12 = cvr_after;
    if (g_ticks < 10u) {
        fail |= (1u << 4);
    }

    /* Stop SysTick and wait forever */
    SYST_CSR = 0u;
    finish(fail);
}
