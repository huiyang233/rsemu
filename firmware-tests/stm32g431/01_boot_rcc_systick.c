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
    uint32_t a0;
    __asm__ volatile("ldr %0, [%1, #0]"
                     : "=r"(a0)
                     : "r"(0u)
                     : "memory");
    RESULT->v0 = f0;
    RESULT->v1 = a0;
    if (f0 != a0 || f0 != 0x20008000u) {
        fail |= (1u << 0);
    }

    /* 2. SRAM read/write check */
    volatile uint32_t *scratch = (volatile uint32_t *)0x20006000u;
    *scratch = 0xCAFEBABEu;
    if (*scratch != 0xCAFEBABEu) {
        fail |= (1u << 1);
    }

    /* 3. Initial RCC state: HSI16 ready (bit 10) and SWS=1 (HSI16) */
    RESULT->v2 = RCC_CR;
    RESULT->v3 = RCC_CFGR;
    if ((RCC_CR & (1u << 10)) == 0u) {
        fail |= (1u << 2);
    }

    /* 4. Switch to PLL 170MHz (HSI16/4*85/2), APB1=85MHz, APB2=170MHz */
    int rc = rcc_g4_init_170mhz();
    RESULT->v4 = (uint32_t)rc;
    RESULT->v5 = RCC_PLLCFGR;
    RESULT->v6 = RCC_CFGR;
    if (rc != 0 || ((RCC_CFGR >> 2) & 0x3u) != 3u) {
        fail |= (1u << 3);
    }

    /* 5. SysTick 1ms @ 170MHz -> LOAD = 169999 */
    SYST_RVR = 169999u;
    SYST_CVR = 0u;
    SYST_CSR = 0x7u;
    while (g_ticks < 10u) {
        __asm__ volatile("wfi");
    }
    RESULT->v7 = g_ticks;
    RESULT->v8 = SYST_CVR;
    SYST_CSR = 0u;
    if (g_ticks < 10u) {
        fail |= (1u << 4);
    }

    finish(fail);
}
