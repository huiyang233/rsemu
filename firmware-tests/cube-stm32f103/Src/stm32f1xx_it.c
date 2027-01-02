#include "stm32f1xx_hal.h"
#include "FreeRTOS.h"
#include "task.h"

extern void xPortSysTickHandler(void);
extern void fault_record_mailbox(uint32_t magic, uint32_t info);

extern TIM_HandleTypeDef htim2;
extern DMA_HandleTypeDef hdma_m2m;
extern DMA_HandleTypeDef hdma_usart1_tx;
extern UART_HandleTypeDef huart1;

extern volatile uint32_t g_exti0_count;
extern volatile uint32_t g_tim2_count;

void NMI_Handler(void)
{
    fault_record_mailbox(0xDEADFA03U, SCB->ICSR);
    for (;;) { __WFI(); }
}

void HardFault_Handler(void)
{
    fault_record_mailbox(0xDEADFA01U, SCB->CFSR);
    for (;;) { __WFI(); }
}

void MemManage_Handler(void)
{
    fault_record_mailbox(0xDEADFA04U, SCB->MMFAR);
    for (;;) { __WFI(); }
}

void BusFault_Handler(void)
{
    fault_record_mailbox(0xDEADFA05U, SCB->BFAR);
    for (;;) { __WFI(); }
}

void UsageFault_Handler(void)
{
    fault_record_mailbox(0xDEADFA06U, SCB->CFSR);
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
    if (__HAL_GPIO_EXTI_GET_IT(GPIO_PIN_0) != RESET) {
        __HAL_GPIO_EXTI_CLEAR_IT(GPIO_PIN_0);
        g_exti0_count++;
    }
}

void TIM2_IRQHandler(void)
{
    HAL_TIM_IRQHandler(&htim2);
}

void DMA1_Channel1_IRQHandler(void)
{
    HAL_DMA_IRQHandler(&hdma_m2m);
}

void DMA1_Channel4_IRQHandler(void)
{
    HAL_DMA_IRQHandler(&hdma_usart1_tx);
}

void USART1_IRQHandler(void)
{
    HAL_UART_IRQHandler(&huart1);
}
