#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <math.h>

#include "stm32g4xx_hal.h"
#include "FreeRTOS.h"
#include "task.h"
#include "queue.h"
#include "semphr.h"
#include "timers.h"

/* Result mailbox in top 256 bytes of SRAM1 (outside linker RAM region) */
#define MAILBOX_ADDR        ((volatile uint32_t *)0x20007F00UL)
#define MAGIC_PASS          0xCAFE0431UL
#define MAGIC_FAIL_PREFIX   0xDEAD0000UL
#define MAGIC_RTOS_FAULT    0xDEADBAD0UL

/* Failure bit definitions */
#define FAIL_DATA_BSS       (1UL << 0)
#define FAIL_FPU_STAGE0     (1UL << 1)
#define FAIL_CLOCK          (1UL << 2)
#define FAIL_SYSTICK        (1UL << 3)
#define FAIL_GPIO           (1UL << 4)
#define FAIL_EXTI0          (1UL << 5)
#define FAIL_UART_RX_IRQ    (1UL << 6)
#define FAIL_SPI1           (1UL << 7)
#define FAIL_I2C1_SSD1306   (1UL << 8)
#define FAIL_RTOS_SYNC      (1UL << 9)
#define FAIL_RTOS_PREEMPT   (1UL << 10)
#define FAIL_RTOS_QUEUE     (1UL << 11)
#define FAIL_RTOS_FPU       (1UL << 12)
#define FAIL_RTOS_TIMER     (1UL << 13)
#define FAIL_RTOS_DELAY     (1UL << 14)
#define FAIL_TIM2_IRQ       (1UL << 15)
#define FAIL_DMA_M2M        (1UL << 16)
#define FAIL_DMA_M2P        (1UL << 17)
#define FAIL_ADC1           (1UL << 18)

/* Global HAL handles */
UART_HandleTypeDef huart1;
SPI_HandleTypeDef hspi1;
I2C_HandleTypeDef hi2c1;
TIM_HandleTypeDef htim2;
DMA_HandleTypeDef hdma_m2m;
DMA_HandleTypeDef hdma_usart1_tx;
ADC_HandleTypeDef hadc1;

/* Boot .data / .bss verification globals */
static uint32_t g_data_check = 0x12345678UL;
static uint32_t g_bss_check;

/* Shared diagnostic counters */
volatile uint32_t g_fail_mask = 0;
volatile uint32_t g_stage_mask = 0;
volatile uint32_t g_exti0_cnt = 0;
volatile uint32_t g_tim2_cnt = 0;
volatile uint32_t g_switch_cnt = 0;
volatile uint32_t g_adc_val = 0;

/* UART IRQ RX state */
static uint8_t g_uart_rx_buf[2] = {0, 0};
static volatile uint32_t g_uart_rx_done = 0;
static volatile uint32_t g_uart_tx_dma_done = 0;

/* DMA M2M state */
static uint32_t g_dma_src[16];
static uint32_t g_dma_dst[16];
static volatile uint32_t g_dma_m2m_tc = 0;
static volatile uint32_t g_dma_m2m_ht = 0;
static volatile uint32_t g_dma_m2m_err = 0;

/* FreeRTOS primitives & test state */
static QueueHandle_t g_queue = NULL;
static SemaphoreHandle_t g_bin_sem = NULL;
static SemaphoreHandle_t g_mutex = NULL;
static TimerHandle_t g_sw_timer = NULL;

static volatile uint32_t g_sw_timer_cnt = 0;
static volatile uint32_t g_preempt_order = 0;
static volatile uint32_t g_high_done = 0;
static volatile uint32_t g_norm_done = 0;
static volatile uint32_t g_high_fpu_ok = 0;
static volatile uint32_t g_norm_fpu_ok = 0;
static volatile uint32_t g_queue_ok = 0;
static volatile uint32_t g_queue_sum = 0;
static volatile uint32_t g_crit_cnt = 0;
static volatile uint32_t g_mutex_cnt = 0;
static volatile uint32_t g_delay_elapsed_ms = 0;
static volatile uint32_t g_stage2_done = 0;

static void update_mailbox(void)
{
    uint32_t fail = g_fail_mask;
    uint32_t magic = (fail == 0U) ? MAGIC_PASS : (MAGIC_FAIL_PREFIX | (fail & 0xFFFFU));
    MAILBOX_ADDR[0] = magic;
    MAILBOX_ADDR[1] = fail;
    MAILBOX_ADDR[2] = ((g_tim2_cnt & 0xFFFFU) << 16) | (g_switch_cnt & 0xFFFFU);
    MAILBOX_ADDR[3] = ((g_exti0_cnt & 0xFFFFU) << 16) | (g_adc_val & 0xFFFFU);
}

void app_write_mailbox_fault(uint32_t fault_code)
{
    MAILBOX_ADDR[0] = fault_code;
    MAILBOX_ADDR[1] = g_fail_mask;
    MAILBOX_ADDR[2] = ((g_tim2_cnt & 0xFFFFU) << 16) | (g_switch_cnt & 0xFFFFU);
    MAILBOX_ADDR[3] = ((g_exti0_cnt & 0xFFFFU) << 16) | (g_adc_val & 0xFFFFU);
}

void app_trace_task_switch(void)
{
    g_switch_cnt++;
}

void vApplicationStackOverflowHook(TaskHandle_t xTask, char *pcTaskName)
{
    (void)xTask;
    (void)pcTaskName;
    app_write_mailbox_fault(MAGIC_RTOS_FAULT);
    taskDISABLE_INTERRUPTS();
    for (;;) {
        __WFI();
    }
}

void vApplicationMallocFailedHook(void)
{
    app_write_mailbox_fault(MAGIC_RTOS_FAULT);
    taskDISABLE_INTERRUPTS();
    for (;;) {
        __WFI();
    }
}

static void uart_puts(const char *s)
{
    HAL_UART_Transmit(&huart1, (const uint8_t *)s, (uint16_t)strlen(s), 50);
}

static void system_clock_config(void)
{
    RCC_OscInitTypeDef osc = {0};
    RCC_ClkInitTypeDef clk = {0};

    __HAL_RCC_PWR_CLK_ENABLE();
    if (HAL_PWREx_ControlVoltageScaling(PWR_REGULATOR_VOLTAGE_SCALE1_BOOST) != HAL_OK) {
        g_fail_mask |= FAIL_CLOCK;
    }

    osc.OscillatorType = RCC_OSCILLATORTYPE_HSI;
    osc.HSIState = RCC_HSI_ON;
    osc.HSICalibrationValue = RCC_HSICALIBRATION_DEFAULT;
    osc.PLL.PLLState = RCC_PLL_ON;
    osc.PLL.PLLSource = RCC_PLLSOURCE_HSI;
    osc.PLL.PLLM = RCC_PLLM_DIV4;
    osc.PLL.PLLN = 85;
    osc.PLL.PLLP = RCC_PLLP_DIV2;
    osc.PLL.PLLQ = RCC_PLLQ_DIV2;
    osc.PLL.PLLR = RCC_PLLR_DIV2;
    if (HAL_RCC_OscConfig(&osc) != HAL_OK) {
        g_fail_mask |= FAIL_CLOCK;
    }

    clk.ClockType = RCC_CLOCKTYPE_HCLK | RCC_CLOCKTYPE_SYSCLK |
                    RCC_CLOCKTYPE_PCLK1 | RCC_CLOCKTYPE_PCLK2;
    clk.SYSCLKSource = RCC_SYSCLKSOURCE_PLLCLK;
    clk.AHBCLKDivider = RCC_SYSCLK_DIV1;
    clk.APB1CLKDivider = RCC_HCLK_DIV1;
    clk.APB2CLKDivider = RCC_HCLK_DIV1;
    if (HAL_RCC_ClockConfig(&clk, FLASH_LATENCY_4) != HAL_OK) {
        g_fail_mask |= FAIL_CLOCK;
    }
}

static void init_stage1_peripherals(void)
{
    __HAL_RCC_GPIOA_CLK_ENABLE();
    __HAL_RCC_GPIOB_CLK_ENABLE();
    __HAL_RCC_USART1_CLK_ENABLE();
    __HAL_RCC_SPI1_CLK_ENABLE();
    __HAL_RCC_I2C1_CLK_ENABLE();

    GPIO_InitTypeDef gpio = {0};

    /* GPIO PA1 output push-pull, PA2 input */
    gpio.Pin = GPIO_PIN_1;
    gpio.Mode = GPIO_MODE_OUTPUT_PP;
    gpio.Pull = GPIO_NOPULL;
    gpio.Speed = GPIO_SPEED_FREQ_HIGH;
    HAL_GPIO_Init(GPIOA, &gpio);

    gpio.Pin = GPIO_PIN_2;
    gpio.Mode = GPIO_MODE_INPUT;
    gpio.Pull = GPIO_NOPULL;
    HAL_GPIO_Init(GPIOA, &gpio);

    HAL_GPIO_WritePin(GPIOA, GPIO_PIN_1, GPIO_PIN_SET);
    HAL_GPIO_WritePin(GPIOA, GPIO_PIN_1, GPIO_PIN_RESET);
    HAL_GPIO_WritePin(GPIOA, GPIO_PIN_1, GPIO_PIN_SET);
    if (HAL_GPIO_ReadPin(GPIOA, GPIO_PIN_2) != GPIO_PIN_SET) {
        g_fail_mask |= FAIL_GPIO;
    }

    /* EXTI0 on PA0 rising edge */
    gpio.Pin = GPIO_PIN_0;
    gpio.Mode = GPIO_MODE_IT_RISING;
    gpio.Pull = GPIO_NOPULL;
    HAL_GPIO_Init(GPIOA, &gpio);
    HAL_NVIC_SetPriority(EXTI0_IRQn, 6, 0);
    HAL_NVIC_EnableIRQ(EXTI0_IRQn);

    /* Software-trigger EXTI0 once */
    EXTI->SWIER1 = EXTI_SWIER1_SWI0;
    for (volatile uint32_t i = 0; i < 200U && g_exti0_cnt == 0U; i++) {
        __NOP();
    }
    if (g_exti0_cnt == 0U) {
        g_fail_mask |= FAIL_EXTI0;
    }

    /* USART1 PA9 TX / PA10 RX AF7 @ 115200 */
    gpio.Pin = GPIO_PIN_9 | GPIO_PIN_10;
    gpio.Mode = GPIO_MODE_AF_PP;
    gpio.Pull = GPIO_NOPULL;
    gpio.Speed = GPIO_SPEED_FREQ_HIGH;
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
    huart1.Init.OneBitSampling = UART_ONE_BIT_SAMPLE_DISABLE;
    huart1.Init.ClockPrescaler = UART_PRESCALER_DIV1;
    huart1.AdvancedInit.AdvFeatureInit = UART_ADVFEATURE_NO_INIT;
    if (HAL_UART_Init(&huart1) != HAL_OK) {
        g_fail_mask |= FAIL_UART_RX_IRQ;
    }

    HAL_NVIC_SetPriority(USART1_IRQn, 6, 0);
    HAL_NVIC_EnableIRQ(USART1_IRQn);

    /* Receive "OK" via USART1 RX interrupt */
    g_uart_rx_done = 0;
    if (HAL_UART_Receive_IT(&huart1, g_uart_rx_buf, 2) != HAL_OK) {
        g_fail_mask |= FAIL_UART_RX_IRQ;
    } else {
        uint32_t t0 = HAL_GetTick();
        while (!g_uart_rx_done && (HAL_GetTick() - t0) < 20U) {
            __NOP();
        }
        if (!g_uart_rx_done || g_uart_rx_buf[0] != 'O' || g_uart_rx_buf[1] != 'K') {
            g_fail_mask |= FAIL_UART_RX_IRQ;
        }
    }

    /* SPI1 PA5 SCK / PA6 MISO / PA7 MOSI AF5, 8-bit loopback XOR 0xFF */
    gpio.Pin = GPIO_PIN_5 | GPIO_PIN_6 | GPIO_PIN_7;
    gpio.Mode = GPIO_MODE_AF_PP;
    gpio.Pull = GPIO_NOPULL;
    gpio.Speed = GPIO_SPEED_FREQ_HIGH;
    gpio.Alternate = GPIO_AF5_SPI1;
    HAL_GPIO_Init(GPIOA, &gpio);

    hspi1.Instance = SPI1;
    hspi1.Init.Mode = SPI_MODE_MASTER;
    hspi1.Init.Direction = SPI_DIRECTION_2LINES;
    hspi1.Init.DataSize = SPI_DATASIZE_8BIT;
    hspi1.Init.CLKPolarity = SPI_POLARITY_LOW;
    hspi1.Init.CLKPhase = SPI_PHASE_1EDGE;
    hspi1.Init.NSS = SPI_NSS_SOFT;
    hspi1.Init.BaudRatePrescaler = SPI_BAUDRATEPRESCALER_32;
    hspi1.Init.FirstBit = SPI_FIRSTBIT_MSB;
    hspi1.Init.TIMode = SPI_TIMODE_DISABLE;
    hspi1.Init.CRCCalculation = SPI_CRCCALCULATION_DISABLE;
    hspi1.Init.CRCPolynomial = 7;
    hspi1.Init.CRCLength = SPI_CRC_LENGTH_DATASIZE;
    hspi1.Init.NSSPMode = SPI_NSS_PULSE_DISABLE;
    if (HAL_SPI_Init(&hspi1) != HAL_OK) {
        g_fail_mask |= FAIL_SPI1;
    } else {
        uint8_t tx_buf[4] = {0xA5, 0x5A, 0x12, 0x34};
        uint8_t rx_buf[4] = {0};
        uint8_t expected[4] = {0x5A, 0xA5, 0xED, 0xCB};
        if (HAL_SPI_TransmitReceive(&hspi1, tx_buf, rx_buf, 4, 20) != HAL_OK ||
            memcmp(rx_buf, expected, 4) != 0) {
            g_fail_mask |= FAIL_SPI1;
        }
    }

    /* I2C1 PB8 SCL / PB7 SDA AF4 open-drain, SSD1306 @ 0x3C */
    gpio.Pin = GPIO_PIN_7 | GPIO_PIN_8;
    gpio.Mode = GPIO_MODE_AF_OD;
    gpio.Pull = GPIO_PULLUP;
    gpio.Speed = GPIO_SPEED_FREQ_HIGH;
    gpio.Alternate = GPIO_AF4_I2C1;
    HAL_GPIO_Init(GPIOB, &gpio);

    hi2c1.Instance = I2C1;
    hi2c1.Init.Timing = 0x30A0A7FBUL; /* ~100 kHz at 170 MHz */
    hi2c1.Init.OwnAddress1 = 0;
    hi2c1.Init.AddressingMode = I2C_ADDRESSINGMODE_7BIT;
    hi2c1.Init.DualAddressMode = I2C_DUALADDRESS_DISABLE;
    hi2c1.Init.OwnAddress2 = 0;
    hi2c1.Init.OwnAddress2Masks = I2C_OA2_NOMASK;
    hi2c1.Init.GeneralCallMode = I2C_GENERALCALL_DISABLE;
    hi2c1.Init.NoStretchMode = I2C_NOSTRETCH_DISABLE;
    if (HAL_I2C_Init(&hi2c1) != HAL_OK) {
        g_fail_mask |= FAIL_I2C1_SSD1306;
    } else {
        uint8_t ssd_cmd[] = {0x00, 0xAE, 0x20, 0x00, 0x8D, 0x14, 0xAF};
        uint8_t ssd_data[] = {0x40, 0xAA, 0x55, 0xFF, 0x0F, 0xF0, 0xCC, 0x33, 0xFF};
        if (HAL_I2C_Master_Transmit(&hi2c1, (0x3CU << 1), ssd_cmd, sizeof(ssd_cmd), 20) != HAL_OK ||
            HAL_I2C_Master_Transmit(&hi2c1, (0x3CU << 1), ssd_data, sizeof(ssd_data), 20) != HAL_OK) {
            g_fail_mask |= FAIL_I2C1_SSD1306;
        }
    }

    g_stage_mask |= (1UL << 1);
}

static void run_stage3_tim_dma_adc(void)
{
    /* TIM2 1 ms update IRQ (>= 3 times) */
    __HAL_RCC_TIM2_CLK_ENABLE();
    htim2.Instance = TIM2;
    htim2.Init.Prescaler = 169U; /* 170 MHz / 170 = 1 MHz */
    htim2.Init.CounterMode = TIM_COUNTERMODE_UP;
    htim2.Init.Period = 999U;    /* 1 MHz / 1000 = 1 kHz (1 ms) */
    htim2.Init.ClockDivision = TIM_CLOCKDIVISION_DIV1;
    htim2.Init.AutoReloadPreload = TIM_AUTORELOAD_PRELOAD_DISABLE;
    g_tim2_cnt = 0;
    if (HAL_TIM_Base_Init(&htim2) != HAL_OK) {
        g_fail_mask |= FAIL_TIM2_IRQ;
    } else {
        HAL_NVIC_SetPriority(TIM2_IRQn, 6, 0);
        HAL_NVIC_EnableIRQ(TIM2_IRQn);
        if (HAL_TIM_Base_Start_IT(&htim2) != HAL_OK) {
            g_fail_mask |= FAIL_TIM2_IRQ;
        } else {
            TickType_t t0 = xTaskGetTickCount();
            while (g_tim2_cnt < 3U && (xTaskGetTickCount() - t0) < pdMS_TO_TICKS(20)) {
                vTaskDelay(pdMS_TO_TICKS(1));
            }
            if (g_tim2_cnt < 3U) {
                g_fail_mask |= FAIL_TIM2_IRQ;
            }
        }
    }

    /* DMA1 + DMAMUX1 clock enable */
    __HAL_RCC_DMAMUX1_CLK_ENABLE();
    __HAL_RCC_DMA1_CLK_ENABLE();

    /* DMA1 Channel 1: M2M transfer of 16 words + HT/TC callbacks */
    for (uint32_t i = 0; i < 16U; i++) {
        g_dma_src[i] = 0xA5000000UL | (i * 0x1111UL);
        g_dma_dst[i] = 0U;
    }
    g_dma_m2m_tc = 0;
    g_dma_m2m_ht = 0;
    g_dma_m2m_err = 0;

    hdma_m2m.Instance = DMA1_Channel1;
    hdma_m2m.Init.Request = DMA_REQUEST_MEM2MEM;
    hdma_m2m.Init.Direction = DMA_MEMORY_TO_MEMORY;
    hdma_m2m.Init.PeriphInc = DMA_PINC_ENABLE;
    hdma_m2m.Init.MemInc = DMA_MINC_ENABLE;
    hdma_m2m.Init.PeriphDataAlignment = DMA_PDATAALIGN_WORD;
    hdma_m2m.Init.MemDataAlignment = DMA_MDATAALIGN_WORD;
    hdma_m2m.Init.Mode = DMA_NORMAL;
    hdma_m2m.Init.Priority = DMA_PRIORITY_HIGH;
    if (HAL_DMA_Init(&hdma_m2m) != HAL_OK) {
        g_fail_mask |= FAIL_DMA_M2M;
    } else {
        hdma_m2m.XferCpltCallback = NULL;
        hdma_m2m.XferHalfCpltCallback = NULL;
        hdma_m2m.XferErrorCallback = NULL;
        HAL_NVIC_SetPriority(DMA1_Channel1_IRQn, 6, 0);
        HAL_NVIC_EnableIRQ(DMA1_Channel1_IRQn);

        if (HAL_DMA_Start_IT(&hdma_m2m, (uint32_t)g_dma_src, (uint32_t)g_dma_dst, 16) != HAL_OK) {
            g_fail_mask |= FAIL_DMA_M2M;
        } else {
            uint32_t tries = 100000U;
            while (tries-- > 0U) {
                if ((DMA1->ISR & DMA_ISR_HTIF1) != 0U) {
                    g_dma_m2m_ht = 1;
                }
                if ((DMA1->ISR & DMA_ISR_TCIF1) != 0U ||
                    HAL_DMA_GetState(&hdma_m2m) == HAL_DMA_STATE_READY) {
                    g_dma_m2m_tc = 1;
                    break;
                }
            }
            int eq = (memcmp(g_dma_src, g_dma_dst, sizeof(g_dma_src)) == 0);
            if (!eq || !g_dma_m2m_tc || g_dma_m2m_err) {
                g_fail_mask |= FAIL_DMA_M2M;
            }
        }
    }

    /* DMA1 Channel 2: M2P transfer to USART1 TX */
    hdma_usart1_tx.Instance = DMA1_Channel2;
    hdma_usart1_tx.Init.Request = DMA_REQUEST_USART1_TX;
    hdma_usart1_tx.Init.Direction = DMA_MEMORY_TO_PERIPH;
    hdma_usart1_tx.Init.PeriphInc = DMA_PINC_DISABLE;
    hdma_usart1_tx.Init.MemInc = DMA_MINC_ENABLE;
    hdma_usart1_tx.Init.PeriphDataAlignment = DMA_PDATAALIGN_BYTE;
    hdma_usart1_tx.Init.MemDataAlignment = DMA_MDATAALIGN_BYTE;
    hdma_usart1_tx.Init.Mode = DMA_NORMAL;
    hdma_usart1_tx.Init.Priority = DMA_PRIORITY_MEDIUM;
    if (HAL_DMA_Init(&hdma_usart1_tx) != HAL_OK) {
        g_fail_mask |= FAIL_DMA_M2P;
    } else {
        __HAL_LINKDMA(&huart1, hdmatx, hdma_usart1_tx);
        HAL_NVIC_SetPriority(DMA1_Channel2_IRQn, 6, 0);
        HAL_NVIC_EnableIRQ(DMA1_Channel2_IRQn);

        static uint8_t dma_msg[] = ":DMATX";
        g_uart_tx_dma_done = 0;
        if (HAL_UART_Transmit_DMA(&huart1, dma_msg, 6) != HAL_OK) {
            g_fail_mask |= FAIL_DMA_M2P;
        } else {
            TickType_t t0 = xTaskGetTickCount();
            while (!g_uart_tx_dma_done && (xTaskGetTickCount() - t0) < pdMS_TO_TICKS(20)) {
                vTaskDelay(pdMS_TO_TICKS(1));
            }
            if (!g_uart_tx_dma_done) {
                g_fail_mask |= FAIL_DMA_M2P;
            }
        }
    }

    /* ADC1 (G4 v3): calibration + single conversion on CH1 (expected 2048) */
    __HAL_RCC_ADC12_CLK_ENABLE();
    RCC_PeriphCLKInitTypeDef pclk = {0};
    pclk.PeriphClockSelection = RCC_PERIPHCLK_ADC12;
    pclk.Adc12ClockSelection = RCC_ADC12CLKSOURCE_SYSCLK;
    (void)HAL_RCCEx_PeriphCLKConfig(&pclk);

    hadc1.Instance = ADC1;
    hadc1.Init.ClockPrescaler = ADC_CLOCK_SYNC_PCLK_DIV4;
    hadc1.Init.Resolution = ADC_RESOLUTION_12B;
    hadc1.Init.DataAlign = ADC_DATAALIGN_RIGHT;
    hadc1.Init.GainCompensation = 0;
    hadc1.Init.ScanConvMode = ADC_SCAN_DISABLE;
    hadc1.Init.EOCSelection = ADC_EOC_SINGLE_CONV;
    hadc1.Init.LowPowerAutoWait = DISABLE;
    hadc1.Init.ContinuousConvMode = DISABLE;
    hadc1.Init.NbrOfConversion = 1;
    hadc1.Init.DiscontinuousConvMode = DISABLE;
    hadc1.Init.ExternalTrigConv = ADC_SOFTWARE_START;
    hadc1.Init.ExternalTrigConvEdge = ADC_EXTERNALTRIGCONVEDGE_NONE;
    hadc1.Init.DMAContinuousRequests = DISABLE;
    hadc1.Init.Overrun = ADC_OVR_DATA_OVERWRITTEN;
    hadc1.Init.OversamplingMode = DISABLE;
    if (HAL_ADC_Init(&hadc1) != HAL_OK) {
        g_fail_mask |= FAIL_ADC1;
    } else {
        if (HAL_ADCEx_Calibration_Start(&hadc1, ADC_SINGLE_ENDED) != HAL_OK) {
            g_fail_mask |= FAIL_ADC1;
        }
        ADC_ChannelConfTypeDef ch = {0};
        ch.Channel = ADC_CHANNEL_1;
        ch.Rank = ADC_REGULAR_RANK_1;
        ch.SamplingTime = ADC_SAMPLETIME_47CYCLES_5;
        ch.SingleDiff = ADC_SINGLE_ENDED;
        ch.OffsetNumber = ADC_OFFSET_NONE;
        ch.Offset = 0;
        if (HAL_ADC_ConfigChannel(&hadc1, &ch) != HAL_OK ||
            HAL_ADC_Start(&hadc1) != HAL_OK ||
            HAL_ADC_PollForConversion(&hadc1, 20) != HAL_OK) {
            g_fail_mask |= FAIL_ADC1;
        } else {
            g_adc_val = HAL_ADC_GetValue(&hadc1);
            if (g_adc_val != 2048U) {
                g_fail_mask |= FAIL_ADC1;
            }
        }
    }

    /* Re-ensure EXTI0 stays armed before final __WFI() loop */
    EXTI->IMR1 |= EXTI_IMR1_IM0;
    EXTI->RTSR1 |= EXTI_RTSR1_RT0;
    HAL_NVIC_EnableIRQ(EXTI0_IRQn);

    g_stage_mask |= (1UL << 3);
}

/* HAL callbacks */
void HAL_UART_RxCpltCallback(UART_HandleTypeDef *huart)
{
    if (huart->Instance == USART1) {
        g_uart_rx_done = 1;
    }
}

void HAL_UART_TxCpltCallback(UART_HandleTypeDef *huart)
{
    if (huart->Instance == USART1) {
        g_uart_tx_dma_done = 1;
    }
}

void HAL_TIM_PeriodElapsedCallback(TIM_HandleTypeDef *htim)
{
    if (htim->Instance == TIM2) {
        g_tim2_cnt++;
    }
}

/* FreeRTOS software timer callback */
static void sw_timer_cb(TimerHandle_t xTimer)
{
    (void)xTimer;
    g_sw_timer_cnt++;
}

/* High-priority task (prio 3): verifies preemption, binary sem, queue, mutex, FPU */
static void task_high(void *arg)
{
    (void)arg;
    volatile float f_acc = 1.5f;
    volatile float f_step = 2.25f;

    /* Wait for binary semaphore given by task_norm */
    if (xSemaphoreTake(g_bin_sem, pdMS_TO_TICKS(30)) == pdTRUE) {
        /* Because task_high has higher priority, it MUST preempt task_norm immediately */
        if (g_norm_done == 0U && g_preempt_order == 0U) {
            g_preempt_order = 1U;
        }
    } else {
        g_fail_mask |= FAIL_RTOS_SYNC;
    }

    /* Receive 8 messages from queue, check order & sum, interleave FPU math with yields */
    uint32_t sum = 0;
    int order_ok = 1;
    for (uint32_t expected = 1; expected <= 8; expected++) {
        uint32_t msg = 0;
        if (xQueueReceive(g_queue, &msg, pdMS_TO_TICKS(20)) != pdTRUE) {
            order_ok = 0;
            break;
        }
        if (msg != expected) {
            order_ok = 0;
        }
        sum += msg;

        /* Compute in FPU across a delay so task_norm runs with different float values */
        f_acc = f_acc + f_step * (float)msg;
        vTaskDelay(pdMS_TO_TICKS(1));
    }
    g_queue_sum = sum;
    if (order_ok && sum == 36U) {
        g_queue_ok = 1U;
    }

    if (xSemaphoreTake(g_mutex, pdMS_TO_TICKS(20)) == pdTRUE) {
        g_mutex_cnt++;
        xSemaphoreGive(g_mutex);
    }

    /* Expected: 1.5 + 2.25 * 36 = 82.5 */
    if (fabsf(f_acc - 82.5f) < 0.001f) {
        g_high_fpu_ok = 1U;
    }

    g_high_done = 1U;
    vTaskDelete(NULL);
}

/* Normal-priority task (prio 2): sends queue msgs, gives sem (preempt!), critical section, FPU, vTaskDelay(5) */
static void task_norm(void *arg)
{
    (void)arg;
    volatile float f_val = 100.0f;
    volatile float f_mul = 0.5f;

    /* Pre-fill queue with 1..8 */
    for (uint32_t i = 1; i <= 8; i++) {
        if (xQueueSend(g_queue, &i, pdMS_TO_TICKS(10)) != pdTRUE) {
            g_fail_mask |= FAIL_RTOS_QUEUE;
        }
    }

    /* Give semaphore -> task_high (prio 3) must immediately preempt here */
    xSemaphoreGive(g_bin_sem);

    /* Critical section check */
    taskENTER_CRITICAL();
    g_crit_cnt += 7U;
    taskEXIT_CRITICAL();

    /* Competing FPU math across yields */
    for (int i = 0; i < 4; i++) {
        f_val = f_val * f_mul + 12.0f;
        taskYIELD();
    }
    /* 100 -> 62 -> 43 -> 33.5 -> 28.75 */
    if (fabsf(f_val - 28.75f) < 0.001f) {
        g_norm_fpu_ok = 1U;
    }

    if (xSemaphoreTake(g_mutex, pdMS_TO_TICKS(20)) == pdTRUE) {
        g_mutex_cnt++;
        xSemaphoreGive(g_mutex);
    }

    /* vTaskDelay(5) virtual time check */
    TickType_t t0 = xTaskGetTickCount();
    vTaskDelay(pdMS_TO_TICKS(5));
    g_delay_elapsed_ms = (uint32_t)(xTaskGetTickCount() - t0);

    g_norm_done = 1U;
    vTaskDelete(NULL);
}

/* Coordinator task (prio 1): validates Stage 2, runs Stage 3, reports, and parks in __WFI() */
static void task_coord(void *arg)
{
    (void)arg;

    if (g_sw_timer != NULL) {
        xTimerStart(g_sw_timer, 0);
    }

    TickType_t start = xTaskGetTickCount();
    while ((!g_high_done || !g_norm_done || g_sw_timer_cnt < 2U) &&
           (xTaskGetTickCount() - start) < pdMS_TO_TICKS(40)) {
        vTaskDelay(pdMS_TO_TICKS(1));
    }

    if (g_preempt_order != 1U) {
        g_fail_mask |= FAIL_RTOS_PREEMPT;
    }
    if (!g_queue_ok) {
        g_fail_mask |= FAIL_RTOS_QUEUE;
    }
    if (!g_high_fpu_ok || !g_norm_fpu_ok) {
        g_fail_mask |= FAIL_RTOS_FPU;
    }
    if (g_sw_timer_cnt < 2U) {
        g_fail_mask |= FAIL_RTOS_TIMER;
    }
    if (g_delay_elapsed_ms < 5U || g_mutex_cnt != 2U || g_crit_cnt != 7U) {
        g_fail_mask |= FAIL_RTOS_SYNC;
    }
    if (g_delay_elapsed_ms < 4U || g_delay_elapsed_ms > 8U) {
        g_fail_mask |= FAIL_RTOS_DELAY;
    }
    g_stage2_done = 1U;
    g_stage_mask |= (1UL << 2);

    /* Run Stage 3: TIM2 IRQ + DMA1 M2M + DMA1 M2P + ADC1 v3 */
    run_stage3_tim_dma_adc();

    /* Print structured report */
    char buf[160];
    uint32_t s0_ok = ((g_fail_mask & (FAIL_DATA_BSS | FAIL_FPU_STAGE0 | FAIL_CLOCK | FAIL_SYSTICK)) == 0U);
    uint32_t s1_ok = ((g_fail_mask & (FAIL_GPIO | FAIL_EXTI0 | FAIL_UART_RX_IRQ | FAIL_SPI1 | FAIL_I2C1_SSD1306)) == 0U);
    uint32_t s2_ok = ((g_fail_mask & (FAIL_RTOS_SYNC | FAIL_RTOS_PREEMPT | FAIL_RTOS_QUEUE | FAIL_RTOS_FPU | FAIL_RTOS_TIMER | FAIL_RTOS_DELAY)) == 0U);
    uint32_t s3_ok = ((g_fail_mask & (FAIL_TIM2_IRQ | FAIL_DMA_M2M | FAIL_DMA_M2P | FAIL_ADC1)) == 0U);

    if (g_fail_mask == 0U) {
        snprintf(buf, sizeof(buf),
                 "CUBE_G431:STAGE0=OK:STAGE1=OK:STAGE2_RTOS=OK:STAGE3_DMA_ADC=OK:TIM=%lu:EXTI=%lu:ADC=%lu:SW=%lu:ALL_PASS\n",
                 (unsigned long)g_tim2_cnt,
                 (unsigned long)g_exti0_cnt,
                 (unsigned long)g_adc_val,
                 (unsigned long)g_switch_cnt);
    } else {
        snprintf(buf, sizeof(buf),
                 "CUBE_G431:S0=%s:S1=%s:S2=%s:S3=%s:TIM=%lu:EXTI=%lu:ADC=%lu:SW=%lu:TMR=%lu:DLY=%lu:QSUM=%lu:FAIL=0x%06lx\n",
                 s0_ok ? "OK" : "ERR",
                 s1_ok ? "OK" : "ERR",
                 s2_ok ? "OK" : "ERR",
                 s3_ok ? "OK" : "ERR",
                 (unsigned long)g_tim2_cnt,
                 (unsigned long)g_exti0_cnt,
                 (unsigned long)g_adc_val,
                 (unsigned long)g_switch_cnt,
                 (unsigned long)g_sw_timer_cnt,
                 (unsigned long)g_delay_elapsed_ms,
                 (unsigned long)g_queue_sum,
                 (unsigned long)g_fail_mask);
    }
    uart_puts(buf);

    for (;;) {
        update_mailbox();
        __WFI();
    }
}

int main(void)
{
    /* Stage 0: Boot/.data/.bss, FPU, Clock 170 MHz Boost Range 1, SysTick 1 ms */
    HAL_Init();

    if (g_data_check != 0x12345678UL || g_bss_check != 0UL) {
        g_fail_mask |= FAIL_DATA_BSS;
    }

    volatile float a = 3.0f, b = 4.0f;
    float sum_sq = a * a + b * b;
    float c_hw;
    __asm__ volatile("vsqrt.f32 %0, %1" : "=t"(c_hw) : "t"(sum_sq));
    volatile float c = c_hw;
    volatile float d = (a * 1.5f + b) / 2.0f;
    if (fabsf(c - 5.0f) > 0.001f || fabsf(d - 4.25f) > 0.001f) {
        g_fail_mask |= FAIL_FPU_STAGE0;
    }

    system_clock_config();

    uint32_t t0 = HAL_GetTick();
    HAL_Delay(1);
    if ((HAL_GetTick() - t0) < 1U) {
        g_fail_mask |= FAIL_SYSTICK;
    }

    g_stage_mask |= (1UL << 0);

    /* Stage 1: GPIO, EXTI0, USART1 RX IRQ, SPI1 loopback, I2C1 SSD1306 */
    init_stage1_peripherals();

    /* Stage 2: Create FreeRTOS objects & tasks, start scheduler */
    g_queue = xQueueCreate(8, sizeof(uint32_t));
    g_bin_sem = xSemaphoreCreateBinary();
    g_mutex = xSemaphoreCreateMutex();
    g_sw_timer = xTimerCreate("swtmr", pdMS_TO_TICKS(2), pdTRUE, NULL, sw_timer_cb);

    if (g_queue == NULL || g_bin_sem == NULL || g_mutex == NULL || g_sw_timer == NULL) {
        g_fail_mask |= FAIL_RTOS_SYNC;
    }

    if (xTaskCreate(task_high, "high", 256, NULL, 3, NULL) != pdPASS ||
        xTaskCreate(task_norm, "norm", 256, NULL, 2, NULL) != pdPASS ||
        xTaskCreate(task_coord, "coord", 384, NULL, 1, NULL) != pdPASS) {
        g_fail_mask |= FAIL_RTOS_SYNC;
    }

    update_mailbox();
    vTaskStartScheduler();

    /* Should never reach here */
    g_fail_mask |= FAIL_RTOS_SYNC;
    for (;;) {
        update_mailbox();
        __WFI();
    }
}
