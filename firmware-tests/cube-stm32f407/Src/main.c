#include <stdio.h>
#include <stdint.h>
#include <string.h>
#include <math.h>

#include "stm32f4xx_hal.h"
#include "FreeRTOS.h"
#include "task.h"
#include "queue.h"
#include "semphr.h"
#include "timers.h"

/* Result mailbox in top 256 bytes of SRAM (reserved out of RAM in linker.ld) */
#define MAILBOX_BASE      ((volatile uint32_t *)0x2001FF00U)
#define BB_TEST_WORD_ADDR 0x2001FF80U
#define SRAM_BASE_ADDR    0x20000000U
#define SRAM_BB_BASE_ADDR 0x22000000U
#define CCMRAM_TEST_BASE  ((volatile uint32_t *)0x10000000U)

static inline volatile uint32_t *bb_sram_alias(uint32_t byte_addr, uint32_t bit)
{
    return (volatile uint32_t *)(SRAM_BB_BASE_ADDR + (byte_addr - SRAM_BASE_ADDR) * 32U + bit * 4U);
}

/* Global initialized (.data) & zeroed (.bss) boot sanity variables */
static volatile uint32_t g_data_check = 0x5A3C96E1U;
static volatile uint32_t g_bss_check;

/* IRQ counters shared with stm32f4xx_it.c */
volatile uint32_t g_tim2_irqs = 0;
volatile uint32_t g_exti0_irqs = 0;
volatile uint32_t g_usart1_rx_irqs = 0;
volatile uint32_t g_usart1_tx_irqs = 0;
volatile uint8_t  g_usart1_irq_rx_byte = 0;
volatile uint32_t g_dma2_s0_ht_irqs = 0;
volatile uint32_t g_dma2_s0_tc_irqs = 0;
volatile uint32_t g_dma2_s7_ht_irqs = 0;
volatile uint32_t g_dma2_s7_tc_irqs = 0;

/* Stage status & diagnostic results */
static volatile uint32_t g_fail_mask = 0;
static volatile uint32_t g_stage0_err = 0;
static volatile uint32_t g_stage1_err = 0;
static volatile uint32_t g_stage2_err = 0;
static volatile uint32_t g_stage3_err = 0;
static volatile uint32_t g_adc_raw = 0;
static volatile uint32_t g_queue_sum = 0;
static volatile uint32_t g_timer_cb_count = 0;
static volatile uint32_t g_fpu_a_iters = 0;
static volatile uint32_t g_fpu_b_iters = 0;
static volatile uint32_t g_fpu_err = 0;
static volatile uint32_t g_preempt_order = 0;
static volatile uint32_t g_delay_ticks = 0;
static volatile uint32_t g_rtos_done = 0;

/* HAL handles */
static UART_HandleTypeDef huart1;
static SPI_HandleTypeDef  hspi1;
static I2C_HandleTypeDef  hi2c1;
static TIM_HandleTypeDef  htim2;
static ADC_HandleTypeDef  hadc1;

/* FreeRTOS objects */
static QueueHandle_t     xTestQueue = NULL;
static SemaphoreHandle_t xBinSem = NULL;
static SemaphoreHandle_t xPreemptSem = NULL;
static SemaphoreHandle_t xMutex = NULL;
static TimerHandle_t     xSwTimer = NULL;

static void update_mailbox(void)
{
    uint32_t fail = g_fail_mask;
    uint32_t magic = (fail == 0U) ? 0xCAFE407CU : (0xDEAD0000U | (fail & 0xFFFFU));
    MAILBOX_BASE[0] = magic;
    MAILBOX_BASE[1] = fail;
    MAILBOX_BASE[2] = (g_tim2_irqs << 16) | (g_exti0_irqs & 0xFFFFU);
    MAILBOX_BASE[3] = (g_adc_raw << 16) | ((g_fpu_a_iters + g_fpu_b_iters) & 0xFFFFU);
}

static void uart_puts(const char *s)
{
    HAL_UART_Transmit(&huart1, (const uint8_t *)s, (uint16_t)strlen(s), 200U);
}

static void uart_wait_tc(void)
{
    for (volatile uint32_t i = 0; i < 200000U; i++) {
        if (USART1->SR & USART_SR_TC) {
            break;
        }
    }
}

static void SystemClock_Config(void)
{
    RCC_OscInitTypeDef RCC_OscInitStruct = {0};
    RCC_ClkInitTypeDef RCC_ClkInitStruct = {0};

    __HAL_RCC_PWR_CLK_ENABLE();
    __HAL_PWR_VOLTAGESCALING_CONFIG(PWR_REGULATOR_VOLTAGE_SCALE1);

    /* HSE 8 MHz -> PLL: PLLM=8, PLLN=336, PLLP=2, PLLQ=7 -> SYSCLK=168 MHz */
    RCC_OscInitStruct.OscillatorType = RCC_OSCILLATORTYPE_HSE;
    RCC_OscInitStruct.HSEState = RCC_HSE_ON;
    RCC_OscInitStruct.PLL.PLLState = RCC_PLL_ON;
    RCC_OscInitStruct.PLL.PLLSource = RCC_PLLSOURCE_HSE;
    RCC_OscInitStruct.PLL.PLLM = 8;
    RCC_OscInitStruct.PLL.PLLN = 336;
    RCC_OscInitStruct.PLL.PLLP = RCC_PLLP_DIV2;
    RCC_OscInitStruct.PLL.PLLQ = 7;
    if (HAL_RCC_OscConfig(&RCC_OscInitStruct) != HAL_OK) {
        g_stage0_err |= (1U << 4);
    }

    RCC_ClkInitStruct.ClockType = RCC_CLOCKTYPE_HCLK | RCC_CLOCKTYPE_SYSCLK
                                | RCC_CLOCKTYPE_PCLK1 | RCC_CLOCKTYPE_PCLK2;
    RCC_ClkInitStruct.SYSCLKSource = RCC_SYSCLKSOURCE_PLLCLK;
    RCC_ClkInitStruct.AHBCLKDivider = RCC_SYSCLK_DIV1;  /* 168 MHz */
    RCC_ClkInitStruct.APB1CLKDivider = RCC_HCLK_DIV4;   /* 42 MHz  */
    RCC_ClkInitStruct.APB2CLKDivider = RCC_HCLK_DIV2;   /* 84 MHz  */
    if (HAL_RCC_ClockConfig(&RCC_ClkInitStruct, FLASH_LATENCY_5) != HAL_OK) {
        g_stage0_err |= (1U << 5);
    }
}

static void MX_USART1_Init(void)
{
    __HAL_RCC_GPIOA_CLK_ENABLE();
    __HAL_RCC_USART1_CLK_ENABLE();

    GPIO_InitTypeDef gpio = {0};
    gpio.Pin = GPIO_PIN_9 | GPIO_PIN_10;
    gpio.Mode = GPIO_MODE_AF_PP;
    gpio.Pull = GPIO_PULLUP;
    gpio.Speed = GPIO_SPEED_FREQ_VERY_HIGH;
    gpio.Alternate = GPIO_AF7_USART1;
    HAL_GPIO_Init(GPIOA, &gpio);

    huart1.Instance = USART1;
    huart1.Init.BaudRate = 115200;
    huart1.Init.WordLength = UART_WORDLENGTH_8B;
    huart1.Init.StopBits = UART_STOPBITS_1;
    huart1.Init.Parity = UART_PARITY_NONE;
    huart1.Init.Mode = UART_MODE_TX_RX;
    huart1.Init.HwFlowCtl = UART_HWCONTROL_NONE;
    huart1.Init.OverSampling = UART_OVERSAMPLING_16;
    if (HAL_UART_Init(&huart1) != HAL_OK) {
        g_stage1_err |= (1U << 1);
    }
}

static void MX_SPI1_Init(void)
{
    __HAL_RCC_GPIOA_CLK_ENABLE();
    __HAL_RCC_SPI1_CLK_ENABLE();

    GPIO_InitTypeDef gpio = {0};
    gpio.Pin = GPIO_PIN_5 | GPIO_PIN_6 | GPIO_PIN_7;
    gpio.Mode = GPIO_MODE_AF_PP;
    gpio.Pull = GPIO_NOPULL;
    gpio.Speed = GPIO_SPEED_FREQ_VERY_HIGH;
    gpio.Alternate = GPIO_AF5_SPI1;
    HAL_GPIO_Init(GPIOA, &gpio);

    hspi1.Instance = SPI1;
    hspi1.Init.Mode = SPI_MODE_MASTER;
    hspi1.Init.Direction = SPI_DIRECTION_2LINES;
    hspi1.Init.DataSize = SPI_DATASIZE_8BIT;
    hspi1.Init.CLKPolarity = SPI_POLARITY_LOW;
    hspi1.Init.CLKPhase = SPI_PHASE_1EDGE;
    hspi1.Init.NSS = SPI_NSS_SOFT;
    hspi1.Init.BaudRatePrescaler = SPI_BAUDRATEPRESCALER_16;
    hspi1.Init.FirstBit = SPI_FIRSTBIT_MSB;
    hspi1.Init.TIMode = SPI_TIMODE_DISABLE;
    hspi1.Init.CRCCalculation = SPI_CRCCALCULATION_DISABLE;
    hspi1.Init.CRCPolynomial = 10;
    if (HAL_SPI_Init(&hspi1) != HAL_OK) {
        g_stage1_err |= (1U << 4);
    }
}

static void MX_I2C1_Init(void)
{
    __HAL_RCC_GPIOB_CLK_ENABLE();
    __HAL_RCC_I2C1_CLK_ENABLE();

    GPIO_InitTypeDef gpio = {0};
    gpio.Pin = GPIO_PIN_6 | GPIO_PIN_7;
    gpio.Mode = GPIO_MODE_AF_OD;
    gpio.Pull = GPIO_PULLUP;
    gpio.Speed = GPIO_SPEED_FREQ_VERY_HIGH;
    gpio.Alternate = GPIO_AF4_I2C1;
    HAL_GPIO_Init(GPIOB, &gpio);

    hi2c1.Instance = I2C1;
    hi2c1.Init.ClockSpeed = 100000;
    hi2c1.Init.DutyCycle = I2C_DUTYCYCLE_2;
    hi2c1.Init.OwnAddress1 = 0;
    hi2c1.Init.AddressingMode = I2C_ADDRESSINGMODE_7BIT;
    hi2c1.Init.DualAddressMode = I2C_DUALADDRESS_DISABLE;
    hi2c1.Init.OwnAddress2 = 0;
    hi2c1.Init.GeneralCallMode = I2C_GENERALCALL_DISABLE;
    hi2c1.Init.NoStretchMode = I2C_NOSTRETCH_DISABLE;
    if (HAL_I2C_Init(&hi2c1) != HAL_OK) {
        g_stage1_err |= (1U << 5);
    }
}

static uint32_t run_stage0(void)
{
    uint32_t err = 0;

    /* .data / .bss check */
    if (g_data_check != 0x5A3C96E1U || g_bss_check != 0U) {
        err |= (1U << 0);
    }

    /* CCMRAM RW check */
    const uint32_t pats[4] = {0xA5A51234U, 0x5A5A4321U, 0xDEADBEEFU, 0x12345678U};
    for (int i = 0; i < 4; i++) {
        CCMRAM_TEST_BASE[i] = pats[i];
    }
    for (int i = 0; i < 4; i++) {
        if (CCMRAM_TEST_BASE[i] != pats[i]) {
            err |= (1U << 1);
        }
    }

    /* SRAM Bit-Band RW check */
    volatile uint32_t *bb_word = (volatile uint32_t *)BB_TEST_WORD_ADDR;
    *bb_word = 0U;
    *bb_sram_alias(BB_TEST_WORD_ADDR, 3) = 1U;
    *bb_sram_alias(BB_TEST_WORD_ADDR, 17) = 1U;
    uint32_t v1 = *bb_word;
    *bb_sram_alias(BB_TEST_WORD_ADDR, 3) = 0U;
    uint32_t v2 = *bb_word;
    if (v1 != ((1U << 3) | (1U << 17)) || v2 != (1U << 17)) {
        err |= (1U << 2);
    }

    /* FPU CPACR + single-precision arithmetic check */
    if ((SCB->CPACR & (0xFUL << 20)) != (0xFUL << 20)) {
        SCB->CPACR |= (0xFUL << 20);
        __DSB();
        __ISB();
    }
    if ((SCB->CPACR & (0xFUL << 20)) != (0xFUL << 20)) {
        err |= (1U << 3);
    } else {
        volatile float a = 3.5f, b = 4.0f, c = 2.25f;
        float mac = a * b + c;          /* 16.25 */
        float sq  = sqrtf(mac);         /* ~4.0311289 */
        float dv  = mac / a;            /* ~4.6428571 */
        if (fabsf(mac - 16.25f) > 1e-4f ||
            fabsf(sq - 4.0311289f) > 1e-4f ||
            fabsf(dv - 4.6428571f) > 1e-4f) {
            err |= (1U << 3);
        }
    }

    /* Clock sanity */
    if (HAL_RCC_GetSysClockFreq() != 168000000UL ||
        HAL_RCC_GetPCLK1Freq() != 42000000UL ||
        HAL_RCC_GetPCLK2Freq() != 84000000UL) {
        err |= (1U << 6);
    }

    /* SysTick 1 ms delay */
    uint32_t t0 = HAL_GetTick();
    HAL_Delay(1);
    if ((HAL_GetTick() - t0) < 1U) {
        err |= (1U << 7);
    }

    g_stage0_err |= err;
    return g_stage0_err;
}

static uint32_t run_stage1(void)
{
    uint32_t err = 0;

    /* GPIO PA1 output toggle via ODR/BSRR, PA2 input == 1 */
    __HAL_RCC_GPIOA_CLK_ENABLE();
    GPIO_InitTypeDef gpio = {0};
    gpio.Pin = GPIO_PIN_1;
    gpio.Mode = GPIO_MODE_OUTPUT_PP;
    gpio.Pull = GPIO_NOPULL;
    gpio.Speed = GPIO_SPEED_FREQ_LOW;
    HAL_GPIO_Init(GPIOA, &gpio);

    gpio.Pin = GPIO_PIN_2;
    gpio.Mode = GPIO_MODE_INPUT;
    gpio.Pull = GPIO_NOPULL;
    HAL_GPIO_Init(GPIOA, &gpio);

    GPIOA->BSRR = GPIO_PIN_1;
    GPIOA->BSRR = (uint32_t)GPIO_PIN_1 << 16;
    GPIOA->ODR |= GPIO_PIN_1;
    if (HAL_GPIO_ReadPin(GPIOA, GPIO_PIN_2) != GPIO_PIN_SET) {
        err |= (1U << 0);
    }

    /* USART1 TX/RX polling ("OK") */
    MX_USART1_Init();
    uart_puts("CUBE_F407:");
    uint8_t rx_buf[2] = {0, 0};
    if (HAL_UART_Receive(&huart1, rx_buf, 2, 100U) != HAL_OK ||
        rx_buf[0] != 'O' || rx_buf[1] != 'K') {
        err |= (1U << 2);
    }

    /* USART1 TXE IRQ check */
    NVIC_SetPriority(USART1_IRQn, 6);
    NVIC_EnableIRQ(USART1_IRQn);
    USART1->CR1 |= USART_CR1_TXEIE;
    for (volatile uint32_t i = 0; i < 10000U && g_usart1_tx_irqs == 0U; i++) {
        __NOP();
    }
    USART1->CR1 &= ~USART_CR1_TXEIE;
    if (g_usart1_tx_irqs == 0U) {
        err |= (1U << 3);
    }

    /* SPI1 loopback XOR 0xFF */
    MX_SPI1_Init();
    const uint8_t spi_tx[4] = {0xA5, 0x5A, 0x12, 0x34};
    uint8_t spi_rx[4] = {0};
    if (HAL_SPI_TransmitReceive(&hspi1, (uint8_t *)spi_tx, spi_rx, 4, 100U) != HAL_OK ||
        spi_rx[0] != 0x5A || spi_rx[1] != 0xA5 || spi_rx[2] != 0xED || spi_rx[3] != 0xCB) {
        err |= (1U << 4);
    }

    /* I2C1 SSD1306 @ 0x3C init + data write */
    MX_I2C1_Init();
    uint8_t ssd_cmd[2] = {0x00, 0xAF};
    uint8_t ssd_dat[4] = {0x40, 0xAA, 0x55, 0xFF};
    if (HAL_I2C_Master_Transmit(&hi2c1, (0x3CU << 1), ssd_cmd, sizeof(ssd_cmd), 100U) != HAL_OK ||
        HAL_I2C_Master_Transmit(&hi2c1, (0x3CU << 1), ssd_dat, sizeof(ssd_dat), 100U) != HAL_OK) {
        err |= (1U << 5);
    }

    /* EXTI0 SWIER check (leave armed for post-run --exti 0:rising) */
    EXTI->IMR |= EXTI_IMR_MR0;
    EXTI->RTSR |= EXTI_RTSR_TR0;
    EXTI->PR = EXTI_PR_PR0;
    NVIC_SetPriority(EXTI0_IRQn, 6);
    NVIC_EnableIRQ(EXTI0_IRQn);
    EXTI->SWIER = EXTI_SWIER_SWIER0;
    for (volatile uint32_t i = 0; i < 10000U && g_exti0_irqs == 0U; i++) {
        __NOP();
    }
    if (g_exti0_irqs == 0U || (EXTI->PR & EXTI_PR_PR0) != 0U) {
        err |= (1U << 6);
    }

    g_stage1_err |= err;
    return g_stage1_err;
}

static uint32_t run_stage3(void)
{
    uint32_t err = 0;

    /* 1. TIM2 1 ms update IRQ (>= 3 times) */
    __HAL_RCC_TIM2_CLK_ENABLE();
    htim2.Instance = TIM2;
    htim2.Init.Prescaler = 41;
    htim2.Init.CounterMode = TIM_COUNTERMODE_UP;
    htim2.Init.Period = 999;
    htim2.Init.ClockDivision = TIM_CLOCKDIVISION_DIV1;
    htim2.Init.AutoReloadPreload = TIM_AUTORELOAD_PRELOAD_DISABLE;
    HAL_TIM_Base_Init(&htim2);
    NVIC_SetPriority(TIM2_IRQn, 6);
    NVIC_EnableIRQ(TIM2_IRQn);
    __HAL_TIM_CLEAR_FLAG(&htim2, TIM_FLAG_UPDATE);
    HAL_TIM_Base_Start_IT(&htim2);

    TickType_t t0 = xTaskGetTickCount();
    while (g_tim2_irqs < 3U && (xTaskGetTickCount() - t0) < pdMS_TO_TICKS(20)) {
        vTaskDelay(1);
    }
    if (g_tim2_irqs < 3U) {
        err |= (1U << 0);
    }

    /* 2. DMA2 Stream 0 M2M copy (16 words) + HT/TC IRQ */
    __HAL_RCC_DMA2_CLK_ENABLE();
    static uint32_t src_buf[16];
    static uint32_t dst_buf[16];
    for (uint32_t i = 0; i < 16U; i++) {
        src_buf[i] = 0x20000000U + i * 0x01010101U;
        dst_buf[i] = 0U;
    }
    DMA2_Stream0->CR = 0U;
    DMA2->LIFCR = 0x3DU;
    DMA2_Stream0->PAR = (uint32_t)(uintptr_t)src_buf;
    DMA2_Stream0->M0AR = (uint32_t)(uintptr_t)dst_buf;
    DMA2_Stream0->NDTR = 16U;
    NVIC_SetPriority(DMA2_Stream0_IRQn, 6);
    NVIC_EnableIRQ(DMA2_Stream0_IRQn);
    /* DIR=2 (M2M), PINC, MINC, PSIZE=word, MSIZE=word, HTIE, TCIE, EN */
    DMA2_Stream0->CR = (2U << 6) | (1U << 9) | (1U << 10) | (2U << 11) | (2U << 13)
                     | (1U << 3) | (1U << 4) | 1U;
    for (volatile uint32_t i = 0; i < 50000U && g_dma2_s0_tc_irqs == 0U; i++) {
        __NOP();
    }
    int m2m_ok = 1;
    for (int i = 0; i < 16; i++) {
        if (dst_buf[i] != src_buf[i]) {
            m2m_ok = 0;
        }
    }
    if (!m2m_ok || g_dma2_s0_tc_irqs == 0U || DMA2_Stream0->NDTR != 0U) {
        err |= (1U << 1);
    }
    if (g_dma2_s0_ht_irqs == 0U) {
        err |= (1U << 2);
    }

    /* 3. DMA2 Stream 7 ch 4 M2P -> USART1->DR */
    uart_wait_tc();
    static const uint8_t dma_msg[4] = {'D', 'M', 'A', '!'};
    USART1->CR3 |= USART_CR3_DMAT;
    DMA2_Stream7->CR = 0U;
    DMA2->HIFCR = (0x3DU << 22);
    DMA2_Stream7->PAR = (uint32_t)(uintptr_t)&USART1->DR;
    DMA2_Stream7->M0AR = (uint32_t)(uintptr_t)dma_msg;
    DMA2_Stream7->NDTR = 4U;
    NVIC_SetPriority(DMA2_Stream7_IRQn, 6);
    NVIC_EnableIRQ(DMA2_Stream7_IRQn);
    /* CHSEL=4, DIR=1 (M2P), MINC, HTIE, TCIE, EN */
    DMA2_Stream7->CR = (4U << 25) | (1U << 6) | (1U << 10) | (1U << 3) | (1U << 4) | 1U;
    for (volatile uint32_t i = 0; i < 50000U && g_dma2_s7_tc_irqs == 0U; i++) {
        __NOP();
    }
    USART1->CR3 &= ~USART_CR3_DMAT;
    if (g_dma2_s7_tc_irqs == 0U || DMA2_Stream7->NDTR != 0U) {
        err |= (1U << 3);
    }

    /* 4. ADC1 single conversion ch 1 (--adc-in ADC1:1:2048) */
    __HAL_RCC_ADC1_CLK_ENABLE();
    hadc1.Instance = ADC1;
    hadc1.Init.ClockPrescaler = ADC_CLOCK_SYNC_PCLK_DIV4;
    hadc1.Init.Resolution = ADC_RESOLUTION_12B;
    hadc1.Init.ScanConvMode = DISABLE;
    hadc1.Init.ContinuousConvMode = DISABLE;
    hadc1.Init.DiscontinuousConvMode = DISABLE;
    hadc1.Init.ExternalTrigConvEdge = ADC_EXTERNALTRIGCONVEDGE_NONE;
    hadc1.Init.ExternalTrigConv = ADC_SOFTWARE_START;
    hadc1.Init.DataAlign = ADC_DATAALIGN_RIGHT;
    hadc1.Init.NbrOfConversion = 1;
    hadc1.Init.DMAContinuousRequests = DISABLE;
    hadc1.Init.EOCSelection = ADC_EOC_SINGLE_CONV;
    HAL_ADC_Init(&hadc1);

    ADC_ChannelConfTypeDef sConfig = {0};
    sConfig.Channel = ADC_CHANNEL_1;
    sConfig.Rank = 1;
    sConfig.SamplingTime = ADC_SAMPLETIME_15CYCLES;
    HAL_ADC_ConfigChannel(&hadc1, &sConfig);

    HAL_ADC_Start(&hadc1);
    if (HAL_ADC_PollForConversion(&hadc1, 50U) == HAL_OK) {
        g_adc_raw = HAL_ADC_GetValue(&hadc1);
    } else {
        err |= (1U << 4);
    }
    HAL_ADC_Stop(&hadc1);
    if (g_adc_raw != 2048U) {
        err |= (1U << 4);
    }

    g_stage3_err |= err;
    return g_stage3_err;
}

static void sw_timer_cb(TimerHandle_t xTimer)
{
    (void)xTimer;
    g_timer_cb_count++;
}

static void vFpuTaskA(void *pv)
{
    (void)pv;
    /* 1.25f=0x3FA00000, 2.0f=0x40000000, 0.5f=0x3F000000 */
    const uint32_t a16 = 0x3FA00000U, a17 = 0x40000000U, a18 = 0x3F000000U;
    __asm volatile(
        "vmov s16, %0\n"
        "vmov s17, %1\n"
        "vmov s18, %2\n"
        :: "r"(a16), "r"(a17), "r"(a18) : "s16", "s17", "s18"
    );
    for (int iter = 0; iter < 5; iter++) {
        uint32_t out_bits;
        __asm volatile(
            "vmul.f32 s0, s16, s17\n"
            "vadd.f32 s1, s0, s18\n"
            "vmov %0, s1\n"
            : "=r"(out_bits) :: "s0", "s1"
        );
        float val;
        memcpy(&val, &out_bits, sizeof(val));
        if (fabsf(val - 3.0f) > 1e-5f) {
            g_fpu_err |= 1U;
        }
        vTaskDelay(1);
        uint32_t s16_bits;
        __asm volatile("vmov %0, s16\n" : "=r"(s16_bits));
        float s16_val;
        memcpy(&s16_val, &s16_bits, sizeof(s16_val));
        if (fabsf(s16_val - 1.25f) > 1e-5f) {
            g_fpu_err |= 2U;
        }
        g_fpu_a_iters++;
    }
    xSemaphoreGive(xBinSem);
    vTaskDelete(NULL);
}

static void vFpuTaskB(void *pv)
{
    (void)pv;
    /* 10.5f=0x41280000, 3.0f=0x40400000, 7.25f=0x40E80000 */
    const uint32_t b16 = 0x41280000U, b17 = 0x40400000U, b18 = 0x40E80000U;
    __asm volatile(
        "vmov s16, %0\n"
        "vmov s17, %1\n"
        "vmov s18, %2\n"
        :: "r"(b16), "r"(b17), "r"(b18) : "s16", "s17", "s18"
    );
    for (int iter = 0; iter < 5; iter++) {
        uint32_t out_bits;
        __asm volatile(
            "vmul.f32 s0, s16, s17\n"
            "vadd.f32 s1, s0, s18\n"
            "vmov %0, s1\n"
            : "=r"(out_bits) :: "s0", "s1"
        );
        float val;
        memcpy(&val, &out_bits, sizeof(val));
        if (fabsf(val - 38.75f) > 1e-5f) {
            g_fpu_err |= 4U;
        }
        vTaskDelay(1);
        uint32_t s16_bits;
        __asm volatile("vmov %0, s16\n" : "=r"(s16_bits));
        float s16_val;
        memcpy(&s16_val, &s16_bits, sizeof(s16_val));
        if (fabsf(s16_val - 10.5f) > 1e-5f) {
            g_fpu_err |= 8U;
        }
        g_fpu_b_iters++;
    }
    vTaskDelete(NULL);
}

static void vHighPreemptTask(void *pv)
{
    (void)pv;
    xSemaphoreTake(xPreemptSem, portMAX_DELAY);
    /* Must preempt vCoordinatorTask immediately upon Give()! */
    g_preempt_order = (g_preempt_order * 10U) + 1U;
    xSemaphoreTake(xMutex, portMAX_DELAY);
    g_preempt_order = (g_preempt_order * 10U) + 2U;
    xSemaphoreGive(xMutex);
    vTaskDelete(NULL);
}

static void vCoordinatorTask(void *pv)
{
    (void)pv;
    uint32_t err2 = 0;

    /* Critical section (BASEPRI) check */
    taskENTER_CRITICAL();
    uint32_t bp_in = __get_BASEPRI();
    taskEXIT_CRITICAL();
    uint32_t bp_out = __get_BASEPRI();
    if (bp_in == 0U || bp_out != 0U) {
        err2 |= (1U << 0);
    }

    /* High-priority preemption check */
    g_preempt_order = 0;
    xTaskCreate(vHighPreemptTask, "HighP", 256, NULL, 5, NULL);
    vTaskDelay(1);
    xSemaphoreGive(xPreemptSem);
    /* Because HighP has higher priority (5 > 2), it must have run BEFORE next line! */
    if (g_preempt_order != 12U) {
        err2 |= (1U << 1);
    }

    /* xQueue producer-consumer (8 messages, check FIFO order and sum == 36) */
    uint32_t sum = 0;
    for (uint32_t i = 1; i <= 8U; i++) {
        if (xQueueSend(xTestQueue, &i, pdMS_TO_TICKS(10)) != pdPASS) {
            err2 |= (1U << 2);
        }
    }
    for (uint32_t expected = 1; expected <= 8U; expected++) {
        uint32_t got = 0;
        if (xQueueReceive(xTestQueue, &got, pdMS_TO_TICKS(10)) != pdPASS || got != expected) {
            err2 |= (1U << 2);
        }
        sum += got;
    }
    g_queue_sum = sum;
    if (sum != 36U) {
        err2 |= (1U << 2);
    }

    /* Software timer check */
    xTimerStart(xSwTimer, 0);

    /* Wait for concurrent FPU tasks to complete */
    if (xSemaphoreTake(xBinSem, pdMS_TO_TICKS(50)) != pdPASS) {
        err2 |= (1U << 3);
    }
    if (g_fpu_a_iters < 5U || g_fpu_b_iters < 5U || g_fpu_err != 0U) {
        err2 |= (1U << 4);
    }

    /* vTaskDelay(5) virtual time check */
    TickType_t td0 = xTaskGetTickCount();
    vTaskDelay(pdMS_TO_TICKS(5));
    g_delay_ticks = (uint32_t)(xTaskGetTickCount() - td0);
    if (g_delay_ticks < 5U) {
        err2 |= (1U << 5);
    }

    if (g_timer_cb_count < 1U) {
        err2 |= (1U << 6);
    }

    g_stage2_err |= err2;
    g_rtos_done = 1U;

    /* Run Stage 3 (TIM2 / DMA2 / ADC1) */
    uint32_t err3 = run_stage3();

    uint32_t fail = 0;
    if (g_stage0_err != 0U) fail |= (1U << 0);
    if (g_stage1_err != 0U) fail |= (1U << 1);
    if (g_stage2_err != 0U) fail |= (1U << 2);
    if (err3 != 0U)         fail |= (1U << 3);
    g_fail_mask = fail;
    update_mailbox();

    char buf[192];
    snprintf(buf, sizeof(buf),
             ":STAGE0=%s:STAGE1=%s:STAGE2_RTOS=%s:STAGE3_DMA_ADC=%s"
             ":TIM=%lu:ADC=%lu:EXTI=%lu:QSUM=%lu:TMR=%lu:FPU_ERR=%lu:DT=%lu",
             (g_stage0_err == 0U) ? "OK" : "ERR",
             (g_stage1_err == 0U) ? "OK" : "ERR",
             (g_stage2_err == 0U) ? "OK" : "ERR",
             (err3 == 0U)         ? "OK" : "ERR",
             (unsigned long)g_tim2_irqs,
             (unsigned long)g_adc_raw,
             (unsigned long)g_exti0_irqs,
             (unsigned long)g_queue_sum,
             (unsigned long)g_timer_cb_count,
             (unsigned long)g_fpu_err,
             (unsigned long)g_delay_ticks);
    uart_puts(buf);
    if (fail == 0U) {
        uart_puts(":ALL_PASS\n");
    } else {
        snprintf(buf, sizeof(buf), ":FAIL=0x%lx(s0=0x%lx,s1=0x%lx,s2=0x%lx,s3=0x%lx)\n",
                 (unsigned long)fail,
                 (unsigned long)g_stage0_err,
                 (unsigned long)g_stage1_err,
                 (unsigned long)g_stage2_err,
                 (unsigned long)err3);
        uart_puts(buf);
    }
    uart_wait_tc();

    for (;;) {
        update_mailbox();
        __WFI();
    }
}

int main(void)
{
    HAL_Init();
    SystemClock_Config();

    run_stage0();
    run_stage1();

    xTestQueue  = xQueueCreate(8, sizeof(uint32_t));
    xBinSem     = xSemaphoreCreateBinary();
    xPreemptSem = xSemaphoreCreateBinary();
    xMutex      = xSemaphoreCreateMutex();
    xSwTimer    = xTimerCreate("SwTmr", pdMS_TO_TICKS(2), pdTRUE, NULL, sw_timer_cb);

    xTaskCreate(vFpuTaskA, "FpuA", 256, NULL, 2, NULL);
    xTaskCreate(vFpuTaskB, "FpuB", 256, NULL, 2, NULL);
    xTaskCreate(vCoordinatorTask, "Coord", 512, NULL, 2, NULL);

    vTaskStartScheduler();

    /* Should never reach here */
    g_fail_mask = 0xDEADU;
    update_mailbox();
    for (;;) {
        __WFI();
    }
}
