#include <stdint.h>

extern uint32_t _estack;
extern uint32_t _sidata, _sdata, _edata, _sbss, _ebss;

int main(void);

void Default_Handler(void) {
    while (1) {
    }
}

void SysTick_Handler(void)   __attribute__((weak, alias("Default_Handler")));
void DMA1_Ch1_Handler(void)  __attribute__((weak, alias("Default_Handler")));
void TIM2_Handler(void)      __attribute__((weak, alias("Default_Handler")));
void I2C1_EV_Handler(void)   __attribute__((weak, alias("Default_Handler")));
void SPI1_Handler(void)      __attribute__((weak, alias("Default_Handler")));
void USART1_Handler(void)    __attribute__((weak, alias("Default_Handler")));

void Reset_Handler(void) {
    uint32_t *src = &_sidata;
    uint32_t *dst = &_sdata;
    while (dst < &_edata) {
        *dst++ = *src++;
    }
    dst = &_sbss;
    while (dst < &_ebss) {
        *dst++ = 0;
    }
    /* Clear result mailbox (64 bytes at 0x20004000) */
    volatile uint32_t *res = (volatile uint32_t *)0x20004000u;
    for (int i = 0; i < 16; i++) {
        res[i] = 0;
    }
    (void)main();
    while (1) {
    }
}

__attribute__((section(".isr_vector")))
const uint32_t vector_table[64] = {
    [0]  = (uint32_t)&_estack,
    [1]  = (uint32_t)Reset_Handler,
    [2]  = (uint32_t)Default_Handler, /* NMI */
    [3]  = (uint32_t)Default_Handler, /* HardFault */
    [4]  = (uint32_t)Default_Handler, /* MemManage */
    [5]  = (uint32_t)Default_Handler, /* BusFault */
    [6]  = (uint32_t)Default_Handler, /* UsageFault */
    [11] = (uint32_t)Default_Handler, /* SVCall */
    [14] = (uint32_t)Default_Handler, /* PendSV */
    [15] = (uint32_t)SysTick_Handler, /* SysTick */
    /* External IRQs start at index 16 */
    [16 + 11] = (uint32_t)DMA1_Ch1_Handler,
    [16 + 28] = (uint32_t)TIM2_Handler,
    [16 + 31] = (uint32_t)I2C1_EV_Handler,
    [16 + 35] = (uint32_t)SPI1_Handler,
    [16 + 37] = (uint32_t)USART1_Handler,
};
