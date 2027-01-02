#include "stm32g4xx_hal.h"
#include "FreeRTOS.h"
#include "task.h"

extern UART_HandleTypeDef huart1;
extern TIM_HandleTypeDef htim2;
extern DMA_HandleTypeDef hdma_m2m;
extern DMA_HandleTypeDef hdma_usart1_tx;
extern volatile uint32_t g_exti0_cnt;
extern void xPortSysTickHandler(void);
extern void app_write_mailbox_fault(uint32_t fault_code);

void NMI_Handler(void)
{
    app_write_mailbox_fault(0xDEADFA01UL);
    for (;;) {
        __WFI();
    }
}

void HardFault_Handler(void)
{
    app_write_mailbox_fault(0xDEADFA01UL);
    for (;;) {
        __WFI();
    }
}

void MemManage_Handler(void)
{
    app_write_mailbox_fault(0xDEADFA02UL);
    for (;;) {
        __WFI();
    }
}

void BusFault_Handler(void)
{
    app_write_mailbox_fault(0xDEADFA03UL);
    for (;;) {
        __WFI();
    }
}

void UsageFault_Handler(void)
{
    app_write_mailbox_fault(0xDEADFA04UL);
    for (;;) {
        __WFI();
    }
}

void DebugMon_Handler(void)
{
}

void SysTick_Handler(void)
{
    HAL_IncTick();
#if (INCLUDE_xTaskGetSchedulerState == 1)
    if (xTaskGetSchedulerState() != taskSCHEDULER_NOT_STARTED) {
        xPortSysTickHandler();
    }
#endif
}

void EXTI0_IRQHandler(void)
{
    if ((EXTI->PR1 & EXTI_PR1_PIF0) != 0U) {
        EXTI->PR1 = EXTI_PR1_PIF0;
        g_exti0_cnt++;
    }
}

void USART1_IRQHandler(void)
{
    HAL_UART_IRQHandler(&huart1);
}

void TIM2_IRQHandler(void)
{
    HAL_TIM_IRQHandler(&htim2);
}

void DMA1_Channel1_IRQHandler(void)
{
    HAL_DMA_IRQHandler(&hdma_m2m);
}

void DMA1_Channel2_IRQHandler(void)
{
    HAL_DMA_IRQHandler(&hdma_usart1_tx);
}
