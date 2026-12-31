/* Test 01: Boot, Flash alias (0x0000_0000 == 0x0800_0000), SRAM, CCM RAM.
 * Output:
 *   r0 = 0xCAFE0001 on PASS, else 0xBAD00000 | fail_mask
 *   r1 = fail_mask (0 on PASS)
 *   r2 = alias_match_count (expected 4)
 *   r3 = ccm_readback_word (expected 0xA55A1234)
 */
#include "stm32f407_min.h"

static uint32_t data_var = 0x13572468u;
static uint32_t bss_var;

void Reset_Handler(void) {
    startup_init();
    uint32_t fail = 0;

    /* Check .data init & .bss zero */
    if (data_var != 0x13572468u) fail |= (1u << 0);
    if (bss_var != 0u)           fail |= (1u << 1);

    /* Check Flash alias: first 4 words at 0x00000000 == 0x08000000 */
    uint32_t alias_ok = 0;
    for (uint32_t i = 0; i < 4; i++) {
        if (REG32(0x00000000u + 4u * i) == REG32(0x08000000u + 4u * i)) {
            alias_ok++;
        }
    }
    if (alias_ok != 4u) fail |= (1u << 2);

    /* SRAM 32/16/8-bit read/write at 0x20001000 */
    volatile uint32_t *sram_w = (volatile uint32_t *)0x20001000u;
    volatile uint16_t *sram_h = (volatile uint16_t *)0x20001004u;
    volatile uint8_t  *sram_b = (volatile uint8_t  *)0x20001006u;
    *sram_w = 0xDEADBEEFu;
    *sram_h = 0xBEEFu;
    *sram_b = 0x42u;
    if (*sram_w != 0xDEADBEEFu) fail |= (1u << 3);
    if (*sram_h != 0xBEEFu)     fail |= (1u << 4);
    if (*sram_b != 0x42u)       fail |= (1u << 5);

    /* SRAM top end check (128KB: 0x20000000..0x2001FFFF) */
    REG32(0x2001FF00u) = 0x11223344u;
    if (REG32(0x2001FF00u) != 0x11223344u) fail |= (1u << 6);

    /* CCM RAM 32/16/8-bit read/write (64KB: 0x10000000..0x1000FFFF) */
    REG32(0x10000000u) = 0xA55A1234u;
    REG32(0x1000FFFCu) = 0x5AA5F00Du;
    REG16(0x10000100u) = 0x3C69u;
    REG8 (0x10000102u) = 0x7Eu;
    uint32_t ccm0 = REG32(0x10000000u);
    if (ccm0 != 0xA55A1234u)                fail |= (1u << 7);
    if (REG32(0x1000FFFCu) != 0x5AA5F00Du)  fail |= (1u << 8);
    if (REG16(0x10000100u) != 0x3C69u)      fail |= (1u << 9);
    if (REG8 (0x10000102u) != 0x7Eu)        fail |= (1u << 10);

    uint32_t r0 = (fail == 0) ? 0xCAFE0001u : (0xBAD00000u | fail);
    halt_regs(r0, fail, alias_ok, ccm0);
}

void Default_Handler(void) { halt_regs(0xDEAD0001u, 0, 0, 0); }

__attribute__((section(".isr_vector")))
const void *const vector_table[16] = {
    &_estack, Reset_Handler, Default_Handler, Default_Handler,
    Default_Handler, Default_Handler, Default_Handler, 0, 0, 0, 0,
    Default_Handler, Default_Handler, 0, Default_Handler, Default_Handler,
};
