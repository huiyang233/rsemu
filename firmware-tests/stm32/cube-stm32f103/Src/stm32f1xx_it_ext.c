#include "stm32f1xx_hal.h"

extern UART_HandleTypeDef huart1;
extern SPI_HandleTypeDef  hspi1;
extern TIM_HandleTypeDef  htim2;
extern ADC_HandleTypeDef  hadc1;
extern DMA_HandleTypeDef  hdma_usart1_rx;
extern DMA_HandleTypeDef  hdma_circ;
extern DMA_HandleTypeDef  hdma_spi1_rx;
extern DMA_HandleTypeDef  hdma_spi1_tx;
extern DMA_HandleTypeDef  hdma_adc1;

extern volatile uint32_t g_exti0_count;
extern void fault_record_mailbox(uint32_t magic, uint32_t info);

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

void USART1_IRQHandler(void)
{
    HAL_UART_IRQHandler(&huart1);
}

void SPI1_IRQHandler(void)
{
    HAL_SPI_IRQHandler(&hspi1);
}

void ADC1_2_IRQHandler(void)
{
    HAL_ADC_IRQHandler(&hadc1);
}

void DMA1_Channel1_IRQHandler(void)
{
    HAL_DMA_IRQHandler(&hdma_adc1);
}

void DMA1_Channel2_IRQHandler(void)
{
    HAL_DMA_IRQHandler(&hdma_spi1_rx);
}

void DMA1_Channel3_IRQHandler(void)
{
    HAL_DMA_IRQHandler(&hdma_spi1_tx);
}

void DMA1_Channel5_IRQHandler(void)
{
    HAL_DMA_IRQHandler(&hdma_usart1_rx);
}

void DMA1_Channel6_IRQHandler(void)
{
    HAL_DMA_IRQHandler(&hdma_circ);
}
