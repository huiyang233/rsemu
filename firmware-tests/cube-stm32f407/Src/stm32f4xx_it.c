#include "stm32f4xx_hal.h"
#include "FreeRTOS.h"
#include "task.h"

extern volatile uint32_t g_tim2_irqs;
extern volatile uint32_t g_exti0_irqs;
extern volatile uint32_t g_usart1_rx_irqs;
extern volatile uint32_t g_usart1_tx_irqs;
extern volatile uint8_t  g_usart1_irq_rx_byte;
extern volatile uint32_t g_dma2_s0_ht_irqs;
extern volatile uint32_t g_dma2_s0_tc_irqs;
extern volatile uint32_t g_dma2_s7_ht_irqs;
extern volatile uint32_t g_dma2_s7_tc_irqs;

extern void xPortSysTickHandler(void);

static void fault_write_mailbox(uint32_t code)
{
    volatile uint32_t *mb = (volatile uint32_t *)0x2001FF00U;
    mb[0] = code;
    mb[1] = SCB->CFSR;
    mb[2] = SCB->HFSR;
    mb[3] = SCB->MMFAR;
}

void NMI_Handler(void)
{
    fault_write_mailbox(0xDEADFA00U);
    for (;;) { __WFI(); }
}

void HardFault_Handler(void)
{
    fault_write_mailbox(0xDEADFA01U);
    for (;;) { __WFI(); }
}

void MemManage_Handler(void)
{
    fault_write_mailbox(0xDEADFA02U);
    for (;;) { __WFI(); }
}

void BusFault_Handler(void)
{
    fault_write_mailbox(0xDEADFA03U);
    for (;;) { __WFI(); }
}

void UsageFault_Handler(void)
{
    fault_write_mailbox(0xDEADFA04U);
    for (;;) { __WFI(); }
}

void DebugMon_Handler(void)
{
}

void SysTick_Handler(void)
{
    HAL_IncTick();
    if (xTaskGetSchedulerState() != taskSCHEDULER_NOT_STARTED) {
        xPortSysTickHandler();
    }
}

void EXTI0_IRQHandler(void)
{
    if (EXTI->PR & EXTI_PR_PR0) {
        EXTI->PR = EXTI_PR_PR0; /* W1C */
        g_exti0_irqs++;
    }
}

void TIM2_IRQHandler(void)
{
    if (TIM2->SR & TIM_SR_UIF) {
        TIM2->SR = ~TIM_SR_UIF; /* rc_w0 */
        g_tim2_irqs++;
    }
}

void USART1_IRQHandler(void)
{
    uint32_t sr = USART1->SR;
    if ((sr & USART_SR_RXNE) && (USART1->CR1 & USART_CR1_RXNEIE)) {
        g_usart1_irq_rx_byte = (uint8_t)(USART1->DR & 0xFFU);
        g_usart1_rx_irqs++;
    }
    if ((sr & USART_SR_TXE) && (USART1->CR1 & USART_CR1_TXEIE)) {
        USART1->CR1 &= ~USART_CR1_TXEIE;
        g_usart1_tx_irqs++;
    }
}

void DMA2_Stream0_IRQHandler(void)
{
    uint32_t lisr = DMA2->LISR;
    uint32_t clr = 0;
    if (lisr & (1U << 4)) {
        g_dma2_s0_ht_irqs++;
        clr |= (1U << 4);
    }
    if (lisr & (1U << 5)) {
        g_dma2_s0_tc_irqs++;
        clr |= (1U << 5);
    }
    if (clr) {
        DMA2->LIFCR = clr;
    }
}

void DMA2_Stream7_IRQHandler(void)
{
    uint32_t hisr = DMA2->HISR;
    uint32_t clr = 0;
    if (hisr & (1U << 26)) {
        g_dma2_s7_ht_irqs++;
        clr |= (1U << 26);
    }
    if (hisr & (1U << 27)) {
        g_dma2_s7_tc_irqs++;
        clr |= (1U << 27);
    }
    if (clr) {
        DMA2->HIFCR = clr;
    }
}
