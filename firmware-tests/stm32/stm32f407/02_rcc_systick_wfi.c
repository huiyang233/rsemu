/* Test 02: RCC F4 PLL switch (8MHz HSE -> 168MHz SYSCLK, APB1=42MHz, APB2=84MHz),
 * SysTick 1ms exact virtual time (LOAD=167999), and WFI sleep fast-forward.
 * Run with: --run-ms 5
 * Output:
 *   r0 = 0xCAFE0002 on PASS (pll ready + sws==2 + 4..6 systick irqs), else 0xBAD00000 | fail
 *   r1 = systick_count (expected 5 for --run-ms 5)
 *   r2 = RCC_CFGR readback (expected SWS=2 [3:2]=0b10, PPRE1=5 [12:10]=/4, PPRE2=4 [15:13]=/2)
 *   r3 = RCC_CR readback (expected HSERDY|PLLRDY)
 */
#include "stm32f407_min.h"

static volatile uint32_t g_systick_cnt = 0;

void SysTick_Handler(void) {
    g_systick_cnt++;
}

void Reset_Handler(void) {
    startup_init();
    uint32_t fail = 0;

    /* 1. Flash wait states for 168MHz (5 WS) */
    FLASH_ACR = 5u;

    /* 2. Enable HSE (bit 16) and wait for HSERDY (bit 17) */
    RCC_CR |= (1u << 16);
    uint32_t timeout = 100000u;
    while (((RCC_CR & (1u << 17)) == 0u) && --timeout) {}
    if ((RCC_CR & (1u << 17)) == 0u) fail |= (1u << 0);

    /* 3. Configure PLL: HSE source (bit 22=1), PLLM=8, PLLN=336, PLLP=2 (bits[17:16]=00), PLLQ=7 */
    RCC_PLLCFGR = (8u << 0) | (336u << 6) | (0u << 16) | (1u << 22) | (7u << 24);

    /* 4. Enable PLL (bit 24) and wait for PLLRDY (bit 25) */
    RCC_CR |= (1u << 24);
    timeout = 100000u;
    while (((RCC_CR & (1u << 25)) == 0u) && --timeout) {}
    if ((RCC_CR & (1u << 25)) == 0u) fail |= (1u << 1);

    /* 5. Prescalers: HPRE=/1 (0), PPRE1=/4 (5), PPRE2=/2 (4) and switch SW=PLL (2) */
    RCC_CFGR = (0u << 4) | (5u << 10) | (4u << 13) | (2u << 0);
    timeout = 100000u;
    while ((((RCC_CFGR >> 2) & 0x3u) != 2u) && --timeout) {}
    if (((RCC_CFGR >> 2) & 0x3u) != 2u) fail |= (1u << 2);

    uint32_t cfgr = RCC_CFGR;
    uint32_t cr   = RCC_CR;

    /* 6. SysTick 1ms at 168MHz: LOAD = 167999, CLKSOURCE=1 | TICKINT=1 | ENABLE=1 */
    SYST_RVR = 167999u;
    SYST_CVR = 0u;
    SYST_CSR = 0x7u;

    /* Store status in SRAM as well, and update r0..r3 in loop around WFI */
    for (;;) {
        uint32_t cnt = g_systick_cnt;
        uint32_t f = fail;
        uint32_t status = (f == 0 && cnt == 5u) ? 0xCAFE0002u :
                          (f != 0 ? (0xBAD00000u | f) : (0xAAAA0000u | cnt));
        REG32(0x20001000u) = status;
        REG32(0x20001004u) = cnt;
        REG32(0x20001008u) = cfgr;
        REG32(0x2000100Cu) = cr;
        register uint32_t _r0 __asm__("r0") = status;
        register uint32_t _r1 __asm__("r1") = cnt;
        register uint32_t _r2 __asm__("r2") = cfgr;
        register uint32_t _r3 __asm__("r3") = cr;
        __asm__ volatile("wfi" :: "r"(_r0), "r"(_r1), "r"(_r2), "r"(_r3) : "memory");
    }
}

void Default_Handler(void) { halt_regs(0xDEAD0002u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, SysTick_Handler,
};
