#include "stm32f4xx_hal.h"
#include "FreeRTOS.h"
#include "task.h"

extern UART_HandleTypeDef huart1;
extern TIM_HandleTypeDef htim2;
extern DMA_HandleTypeDef hdma_m2m;
extern DMA_HandleTypeDef hdma_usart1_tx;
extern volatile uint32_t g_exti0_irqs;
extern void write_mailbox(uint32_t magic, uint32_t info, uint32_t ext0, uint32_t ext1);
extern void xPortSysTickHandler(void);

#define FAULT_MAGIC 0xDEADFA01UL

static void fault_halt(uint32_t code) {
    uint32_t cfsr = SCB->CFSR;
    uint32_t hfsr = SCB->HFSR;
    write_mailbox(FAULT_MAGIC, code, cfsr, hfsr);
    for (;;) {
        __WFI();
    }
}

void NMI_Handler(void) {
    fault_halt(0xDEAD0002UL);
}

void HardFault_Handler(void) {
    fault_halt(0xDEAD0003UL);
}

void MemManage_Handler(void) {
    fault_halt(0xDEAD0004UL);
}

void BusFault_Handler(void) {
    fault_halt(0xDEAD0005UL);
}

void UsageFault_Handler(void) {
    fault_halt(0xDEAD0006UL);
}

void DebugMon_Handler(void) {
}

void SysTick_Handler(void) {
    HAL_IncTick();
    if (xTaskGetSchedulerState() != taskSCHEDULER_NOT_STARTED) {
        xPortSysTickHandler();
    }
}

void EXTI0_IRQHandler(void) {
    if ((EXTI->PR & EXTI_PR_PR0) != 0U) {
        EXTI->PR = EXTI_PR_PR0;
        g_exti0_irqs++;
    }
}

void USART1_IRQHandler(void) {
    HAL_UART_IRQHandler(&huart1);
}

void TIM2_IRQHandler(void) {
    HAL_TIM_IRQHandler(&htim2);
}

void DMA2_Stream0_IRQHandler(void) {
    HAL_DMA_IRQHandler(&hdma_m2m);
}

void DMA2_Stream7_IRQHandler(void) {
    HAL_DMA_IRQHandler(&hdma_usart1_tx);
}
