#include "stm32f1xx_hal.h"
#include "FreeRTOS.h"
#include "task.h"
#include "queue.h"
#include "semphr.h"
#include "timers.h"
#include <stdio.h>
#include <string.h>

/* Fixed SRAM result mailbox at top 256 bytes of 20 KB SRAM (0x20004F00..0x20005000) */
#define MAILBOX_ADDR      ((volatile uint32_t *)0x20004F00U)
#define MAILBOX_PASS_TAG  0xCAFE0103U

/* Stage bits */
#define STAGE0_BIT (1U << 0)
#define STAGE1_BIT (1U << 1)
#define STAGE2_BIT (1U << 2)
#define STAGE3_BIT (1U << 3)

/* Failure mask bits */
#define FAIL_DATA_BSS       (1U << 0)
#define FAIL_BITBAND        (1U << 1)
#define FAIL_CLOCK          (1U << 2)
#define FAIL_SYSTICK_HAL    (1U << 3)
#define FAIL_GPIO           (1U << 4)
#define FAIL_EXTI_SWIER     (1U << 5)
#define FAIL_UART_RX        (1U << 6)
#define FAIL_UART_IT        (1U << 7)
#define FAIL_SPI            (1U << 8)
#define FAIL_I2C            (1U << 9)
#define FAIL_RTOS_OBJ       (1U << 10)
#define FAIL_RTOS_QUEUE     (1U << 11)
#define FAIL_RTOS_SEM_TIMER (1U << 12)
#define FAIL_TIM2           (1U << 13)
#define FAIL_DMA_M2M        (1U << 14)
#define FAIL_DMA_UART_ADC   (1U << 15)

/* Peripheral handles (extern'd by stm32f1xx_it.c) */
UART_HandleTypeDef huart1;
SPI_HandleTypeDef  hspi1;
I2C_HandleTypeDef  hi2c1;
TIM_HandleTypeDef  htim2;
ADC_HandleTypeDef  hadc1;
DMA_HandleTypeDef  hdma_m2m;
DMA_HandleTypeDef  hdma_usart1_tx;

/* Check .data and .bss initialization */
static uint32_t s_data_sentinel = 0x5A3C1234U;
static uint32_t s_bss_zero;
static uint32_t s_bb_word;

/* Shared IRQ / diagnostic state */
volatile uint32_t g_exti0_count = 0U;
volatile uint32_t g_tim2_count = 0U;
static volatile uint32_t s_uart_tx_it_done = 0U;
static volatile uint32_t s_uart_dma_tx_done = 0U;
static volatile uint32_t s_dma_m2m_tc = 0U;
static volatile uint32_t s_dma_m2m_ht = 0U;
static volatile uint32_t s_dma_m2m_err = 0U;
static volatile uint32_t s_dma_uart_ht = 0U;

/* FreeRTOS test state */
static QueueHandle_t     s_queue = NULL;
static SemaphoreHandle_t s_bin_sem = NULL;
static SemaphoreHandle_t s_preempt_sem = NULL;
static SemaphoreHandle_t s_mutex = NULL;
static TimerHandle_t     s_timer = NULL;
static TaskHandle_t      s_low_handle = NULL;
static TaskHandle_t      s_high_handle = NULL;

static volatile uint32_t s_timer_cb_count = 0U;
static volatile uint32_t s_preempt_order = 0U;
static volatile uint32_t s_preempt_ok = 0U;
static volatile uint32_t s_low_done = 0U;
static volatile uint32_t s_low_delay_ok = 0U;
static volatile uint32_t s_low_crit_ok = 0U;
static volatile uint32_t s_rtos_switches = 0U;

/* Result aggregation */
static volatile uint32_t s_stage_mask = 0U;
static volatile uint32_t s_fail_mask = 0U;
static volatile uint32_t s_adc_raw = 0U;
static volatile uint32_t s_final_magic = 0U;
static volatile uint32_t s_dma_m2p_ok = 0U;
static volatile uint32_t s_dma_m2m_ok = 0U;

/* Small static DMA buffers (keep SRAM footprint tiny) */
static const uint32_t s_dma_src[8] = {
    0x11223344U, 0x55667788U, 0x99AABBCCU, 0xDDEEFF00U,
    0xCAFEBABEU, 0x01234567U, 0x89ABCDEFU, 0xA55A3CC3U
};
static uint32_t s_dma_dst[8];
static const uint8_t s_uart_dma_msg[] = "DMA_TX:";

void fault_record_mailbox(uint32_t magic, uint32_t info)
{
    MAILBOX_ADDR[0] = magic;
    MAILBOX_ADDR[1] = info;
    MAILBOX_ADDR[2] = (s_rtos_switches << 16) | (g_tim2_count & 0xFFFFU);
    MAILBOX_ADDR[3] = (g_exti0_count << 16) | (s_adc_raw & 0xFFFFU);
}

static void update_mailbox(void)
{
    MAILBOX_ADDR[0] = s_final_magic;
    MAILBOX_ADDR[1] = (s_stage_mask << 16) | (s_fail_mask & 0xFFFFU);
    MAILBOX_ADDR[2] = (s_rtos_switches << 16) | (g_tim2_count & 0xFFFFU);
    MAILBOX_ADDR[3] = (g_exti0_count << 16) | (s_adc_raw & 0xFFFFU);
}

static void uart_puts(const char *s)
{
    HAL_UART_Transmit(&huart1, (const uint8_t *)s, (uint16_t)strlen(s), 100U);
}

static void dma_m2m_cplt(DMA_HandleTypeDef *hdma)
{
    (void)hdma;
    s_dma_m2m_tc = 1U;
}

static void dma_m2m_half(DMA_HandleTypeDef *hdma)
{
    (void)hdma;
    s_dma_m2m_ht = 1U;
}

static void dma_m2m_error(DMA_HandleTypeDef *hdma)
{
    (void)hdma;
    s_dma_m2m_err = 1U;
}

void HAL_TIM_PeriodElapsedCallback(TIM_HandleTypeDef *htim)
{
    if (htim->Instance == TIM2) {
        g_tim2_count++;
    }
}

void HAL_UART_TxCpltCallback(UART_HandleTypeDef *huart)
{
    if (huart->Instance == USART1) {
        if (huart->hdmatx != NULL && huart->hdmatx->State == HAL_DMA_STATE_READY) {
            s_uart_dma_tx_done = 1U;
        }
        s_uart_tx_it_done = 1U;
    }
}

void HAL_UART_TxHalfCpltCallback(UART_HandleTypeDef *huart)
{
    if (huart->Instance == USART1) {
        s_dma_uart_ht = 1U;
    }
}

/* Stage 0: HSE 8 MHz -> PLL x9 = 72 MHz, APB1 = 36 MHz, APB2 = 72 MHz */
static uint32_t system_clock_config_72mhz(void)
{
    RCC_OscInitTypeDef osc = {0};
    RCC_ClkInitTypeDef clk = {0};
    RCC_PeriphCLKInitTypeDef periph = {0};

    osc.OscillatorType = RCC_OSCILLATORTYPE_HSE;
    osc.HSEState = RCC_HSE_ON;
    osc.HSEPredivValue = RCC_HSE_PREDIV_DIV1;
    osc.HSIState = RCC_HSI_ON;
    osc.PLL.PLLState = RCC_PLL_ON;
    osc.PLL.PLLSource = RCC_PLLSOURCE_HSE;
    osc.PLL.PLLMUL = RCC_PLL_MUL9;
    if (HAL_RCC_OscConfig(&osc) != HAL_OK) {
        return 0U;
    }

    clk.ClockType = RCC_CLOCKTYPE_HCLK | RCC_CLOCKTYPE_SYSCLK |
                      RCC_CLOCKTYPE_PCLK1 | RCC_CLOCKTYPE_PCLK2;
    clk.SYSCLKSource = RCC_SYSCLKSOURCE_PLLCLK;
    clk.AHBCLKDivider = RCC_SYSCLK_DIV1;
    clk.APB1CLKDivider = RCC_HCLK_DIV2;
    clk.APB2CLKDivider = RCC_HCLK_DIV1;
    if (HAL_RCC_ClockConfig(&clk, FLASH_LATENCY_2) != HAL_OK) {
        return 0U;
    }

    periph.PeriphClockSelection = RCC_PERIPHCLK_ADC;
    periph.AdcClockSelection = RCC_ADCPCLK2_DIV6; /* 72 / 6 = 12 MHz */
    if (HAL_RCCEx_PeriphCLKConfig(&periph) != HAL_OK) {
        return 0U;
    }

    return 1U;
}

static void init_gpio_and_exti(void)
{
    __HAL_RCC_AFIO_CLK_ENABLE();
    __HAL_RCC_GPIOA_CLK_ENABLE();
    __HAL_RCC_GPIOB_CLK_ENABLE();

    GPIO_InitTypeDef gpio = {0};

    /* PA1: push-pull output */
    gpio.Pin = GPIO_PIN_1;
    gpio.Mode = GPIO_MODE_OUTPUT_PP;
    gpio.Speed = GPIO_SPEED_FREQ_HIGH;
    HAL_GPIO_Init(GPIOA, &gpio);

    /* PA2: input (driven high via --gpio-in GPIOA:2:1) */
    gpio.Pin = GPIO_PIN_2;
    gpio.Mode = GPIO_MODE_INPUT;
    gpio.Pull = GPIO_NOPULL;
    HAL_GPIO_Init(GPIOA, &gpio);

    /* PA0: EXTI0 rising-edge interrupt */
    gpio.Pin = GPIO_PIN_0;
    gpio.Mode = GPIO_MODE_IT_RISING;
    gpio.Pull = GPIO_NOPULL;
    HAL_GPIO_Init(GPIOA, &gpio);

    /* USART1: PA9 TX (AF PP), PA10 RX (input floating) */
    gpio.Pin = GPIO_PIN_9;
    gpio.Mode = GPIO_MODE_AF_PP;
    gpio.Speed = GPIO_SPEED_FREQ_HIGH;
    HAL_GPIO_Init(GPIOA, &gpio);

    gpio.Pin = GPIO_PIN_10;
    gpio.Mode = GPIO_MODE_INPUT;
    gpio.Pull = GPIO_NOPULL;
    HAL_GPIO_Init(GPIOA, &gpio);

    /* SPI1: PA5 SCK, PA7 MOSI (AF PP), PA6 MISO (input floating) */
    gpio.Pin = GPIO_PIN_5 | GPIO_PIN_7;
    gpio.Mode = GPIO_MODE_AF_PP;
    gpio.Speed = GPIO_SPEED_FREQ_HIGH;
    HAL_GPIO_Init(GPIOA, &gpio);

    gpio.Pin = GPIO_PIN_6;
    gpio.Mode = GPIO_MODE_INPUT;
    gpio.Pull = GPIO_NOPULL;
    HAL_GPIO_Init(GPIOA, &gpio);

    /* I2C1: PB6 SCL, PB7 SDA (AF OD) */
    gpio.Pin = GPIO_PIN_6 | GPIO_PIN_7;
    gpio.Mode = GPIO_MODE_AF_OD;
    gpio.Speed = GPIO_SPEED_FREQ_HIGH;
    HAL_GPIO_Init(GPIOB, &gpio);

    /* Keep EXTI0 priority FreeRTOS-safe (>= configLIBRARY_MAX_SYSCALL_INTERRUPT_PRIORITY=5) */
    HAL_NVIC_SetPriority(EXTI0_IRQn, 6U, 0U);
    HAL_NVIC_EnableIRQ(EXTI0_IRQn);
}

static uint32_t init_usart1(void)
{
    __HAL_RCC_USART1_CLK_ENABLE();
    huart1.Instance = USART1;
    huart1.Init.BaudRate = 115200U;
    huart1.Init.WordLength = UART_WORDLENGTH_8B;
    huart1.Init.StopBits = UART_STOPBITS_1;
    huart1.Init.Parity = UART_PARITY_NONE;
    huart1.Init.Mode = UART_MODE_TX_RX;
    huart1.Init.HwFlowCtl = UART_HWCONTROL_NONE;
    huart1.Init.OverSampling = UART_OVERSAMPLING_16;
    if (HAL_UART_Init(&huart1) != HAL_OK) {
        return 0U;
    }
    HAL_NVIC_SetPriority(USART1_IRQn, 6U, 0U);
    HAL_NVIC_EnableIRQ(USART1_IRQn);
    return 1U;
}

static uint32_t init_spi1(void)
{
    __HAL_RCC_SPI1_CLK_ENABLE();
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
    hspi1.Init.CRCPolynomial = 7U;
    return (HAL_SPI_Init(&hspi1) == HAL_OK) ? 1U : 0U;
}

static uint32_t init_i2c1(void)
{
    __HAL_RCC_I2C1_CLK_ENABLE();
    hi2c1.Instance = I2C1;
    hi2c1.Init.ClockSpeed = 100000U;
    hi2c1.Init.DutyCycle = I2C_DUTYCYCLE_2;
    hi2c1.Init.OwnAddress1 = 0U;
    hi2c1.Init.AddressingMode = I2C_ADDRESSINGMODE_7BIT;
    hi2c1.Init.DualAddressMode = I2C_DUALADDRESS_DISABLE;
    hi2c1.Init.OwnAddress2 = 0U;
    hi2c1.Init.GeneralCallMode = I2C_GENERALCALL_DISABLE;
    hi2c1.Init.NoStretchMode = I2C_NOSTRETCH_DISABLE;
    return (HAL_I2C_Init(&hi2c1) == HAL_OK) ? 1U : 0U;
}

static void run_stage0(void)
{
    uint32_t fail = 0U;

    if (s_data_sentinel != 0x5A3C1234U || s_bss_zero != 0U) {
        fail |= FAIL_DATA_BSS;
    }

    /* SRAM Bit-Band test on s_bb_word (bit 5) */
    s_bb_word = 0U;
    uint32_t bb_addr = (uint32_t)(uintptr_t)&s_bb_word;
    volatile uint32_t *bb_alias = (volatile uint32_t *)(0x22000000U + ((bb_addr - 0x20000000U) * 32U) + (5U * 4U));
    *bb_alias = 1U;
    if (s_bb_word != (1U << 5)) {
        fail |= FAIL_BITBAND;
    }
    *bb_alias = 0U;
    if (s_bb_word != 0U) {
        fail |= FAIL_BITBAND;
    }

    if (!system_clock_config_72mhz()) {
        fail |= FAIL_CLOCK;
    } else {
        if (HAL_RCC_GetSysClockFreq() != 72000000U ||
            HAL_RCC_GetHCLKFreq() != 72000000U ||
            HAL_RCC_GetPCLK1Freq() != 36000000U ||
            HAL_RCC_GetPCLK2Freq() != 72000000U) {
            fail |= FAIL_CLOCK;
        }
    }

    /* Re-sync SysTick to 72 MHz via HAL_InitTick */
    HAL_InitTick(TICK_INT_PRIORITY);

    uint32_t t0 = HAL_GetTick();
    HAL_Delay(1U);
    if ((HAL_GetTick() - t0) < 1U) {
        fail |= FAIL_SYSTICK_HAL;
    }

    s_fail_mask |= fail;
    if (fail == 0U) {
        s_stage_mask |= STAGE0_BIT;
    }
}

static void run_stage1(void)
{
    uint32_t fail = 0U;

    init_gpio_and_exti();

    /* GPIO output toggle & input read */
    HAL_GPIO_WritePin(GPIOA, GPIO_PIN_1, GPIO_PIN_SET);
    HAL_GPIO_WritePin(GPIOA, GPIO_PIN_1, GPIO_PIN_RESET);
    HAL_GPIO_WritePin(GPIOA, GPIO_PIN_1, GPIO_PIN_SET);
    if (HAL_GPIO_ReadPin(GPIOA, GPIO_PIN_2) != GPIO_PIN_SET) {
        fail |= FAIL_GPIO;
    }

    /* EXTI0 software trigger check (leave EXTI0 armed for post-run --exti 0:rising) */
    g_exti0_count = 0U;
    EXTI->SWIER |= EXTI_SWIER_SWIER0;
    __DSB();
    __ISB();
    if (g_exti0_count < 1U || (EXTI->PR & EXTI_PR_PR0) != 0U) {
        fail |= FAIL_EXTI_SWIER;
    }

    /* USART1 polling TX/RX ("OK") + IRQ TX */
    if (!init_usart1()) {
        fail |= FAIL_UART_RX | FAIL_UART_IT;
    } else {
        uart_puts("CUBE_F103:");
        uint8_t rx[2] = {0, 0};
        if (HAL_UART_Receive(&huart1, rx, 2U, 100U) != HAL_OK || rx[0] != 'O' || rx[1] != 'K') {
            fail |= FAIL_UART_RX;
        }
        s_uart_tx_it_done = 0U;
        if (HAL_UART_Transmit_IT(&huart1, (uint8_t *)"IT_TX:", 6U) != HAL_OK) {
            fail |= FAIL_UART_IT;
        } else {
            uint32_t start = HAL_GetTick();
            while (!s_uart_tx_it_done && (HAL_GetTick() - start) < 50U) {
                __NOP();
            }
            if (!s_uart_tx_it_done) {
                fail |= FAIL_UART_IT;
            }
        }
    }

    /* SPI1 loopback XOR 0xFF */
    if (!init_spi1()) {
        fail |= FAIL_SPI;
    } else {
        uint8_t spi_tx[4] = {0xA5U, 0x5AU, 0x12U, 0x34U};
        uint8_t spi_rx[4] = {0};
        if (HAL_SPI_TransmitReceive(&hspi1, spi_tx, spi_rx, 4U, 100U) != HAL_OK ||
            spi_rx[0] != 0x5AU || spi_rx[1] != 0xA5U ||
            spi_rx[2] != 0xEDU || spi_rx[3] != 0xCBU) {
            fail |= FAIL_SPI;
        }
    }

    /* I2C1 SSD1306 @ 0x3C (7-bit shifted left by 1) */
    if (!init_i2c1()) {
        fail |= FAIL_I2C;
    } else {
        uint8_t cmd[2] = {0x00U, 0xAFU};
        uint8_t data[4] = {0x40U, 0xAAU, 0x55U, 0xFFU};
        if (HAL_I2C_Master_Transmit(&hi2c1, (0x3CU << 1), cmd, 2U, 100U) != HAL_OK) {
            fail |= FAIL_I2C;
        }
        if (HAL_I2C_Master_Transmit(&hi2c1, (0x3CU << 1), data, 4U, 100U) != HAL_OK) {
            fail |= FAIL_I2C;
        }
    }

    s_fail_mask |= fail;
    if (fail == 0U) {
        s_stage_mask |= STAGE1_BIT;
    }
}

static void run_stage3_tim_dma_adc(void)
{
    uint32_t fail = 0U;

    /* 1. TIM2 periodic 1 ms update IRQ (>= 3 times) */
    __HAL_RCC_TIM2_CLK_ENABLE();
    htim2.Instance = TIM2;
    htim2.Init.Prescaler = 71U;   /* TIM2CLK = 72 MHz (2 * PCLK1) -> 1 MHz */
    htim2.Init.CounterMode = TIM_COUNTERMODE_UP;
    htim2.Init.Period = 999U;     /* 1 ms update period */
    htim2.Init.ClockDivision = TIM_CLOCKDIVISION_DIV1;
    htim2.Init.AutoReloadPreload = TIM_AUTORELOAD_PRELOAD_DISABLE;
    g_tim2_count = 0U;
    if (HAL_TIM_Base_Init(&htim2) != HAL_OK) {
        fail |= FAIL_TIM2;
    } else {
        HAL_NVIC_SetPriority(TIM2_IRQn, 6U, 0U);
        HAL_NVIC_EnableIRQ(TIM2_IRQn);
        if (HAL_TIM_Base_Start_IT(&htim2) != HAL_OK) {
            fail |= FAIL_TIM2;
        } else {
            TickType_t start = xTaskGetTickCount();
            while (g_tim2_count < 3U && (xTaskGetTickCount() - start) < 25U) {
                vTaskDelay(1U);
            }
            HAL_TIM_Base_Stop_IT(&htim2);
            if (g_tim2_count < 3U) {
                fail |= FAIL_TIM2;
            }
        }
    }

    /* 2. DMA1 Channel1 M2M copy with HT/TC IRQ */
    __HAL_RCC_DMA1_CLK_ENABLE();
    memset(s_dma_dst, 0, sizeof(s_dma_dst));
    s_dma_m2m_tc = 0U;
    s_dma_m2m_ht = 0U;
    s_dma_m2m_err = 0U;

    hdma_m2m.Instance = DMA1_Channel1;
    hdma_m2m.Init.Direction = DMA_MEMORY_TO_MEMORY;
    hdma_m2m.Init.PeriphInc = DMA_PINC_ENABLE;
    hdma_m2m.Init.MemInc = DMA_MINC_ENABLE;
    hdma_m2m.Init.PeriphDataAlignment = DMA_PDATAALIGN_WORD;
    hdma_m2m.Init.MemDataAlignment = DMA_MDATAALIGN_WORD;
    hdma_m2m.Init.Mode = DMA_NORMAL;
    hdma_m2m.Init.Priority = DMA_PRIORITY_HIGH;
    hdma_m2m.XferCpltCallback = dma_m2m_cplt;
    hdma_m2m.XferHalfCpltCallback = dma_m2m_half;
    hdma_m2m.XferErrorCallback = dma_m2m_error;

    if (HAL_DMA_Init(&hdma_m2m) != HAL_OK) {
        fail |= FAIL_DMA_M2M;
    } else {
        HAL_NVIC_SetPriority(DMA1_Channel1_IRQn, 6U, 0U);
        HAL_NVIC_EnableIRQ(DMA1_Channel1_IRQn);
        if (HAL_DMA_Start_IT(&hdma_m2m, (uint32_t)(uintptr_t)s_dma_src,
                             (uint32_t)(uintptr_t)s_dma_dst, 8U) != HAL_OK) {
            fail |= FAIL_DMA_M2M;
        } else {
            TickType_t start = xTaskGetTickCount();
            while (!s_dma_m2m_tc && !s_dma_m2m_err && (xTaskGetTickCount() - start) < 20U) {
                vTaskDelay(1U);
            }
            if (!s_dma_m2m_tc || s_dma_m2m_err ||
                memcmp(s_dma_src, s_dma_dst, sizeof(s_dma_src)) != 0) {
                fail |= FAIL_DMA_M2M;
            } else {
                s_dma_m2m_ok = 1U;
            }
        }
    }

    /* 3. DMA1 Channel4 M2P to USART1_TX */
    s_uart_dma_tx_done = 0U;
    s_dma_uart_ht = 0U;
    hdma_usart1_tx.Instance = DMA1_Channel4;
    hdma_usart1_tx.Init.Direction = DMA_MEMORY_TO_PERIPH;
    hdma_usart1_tx.Init.PeriphInc = DMA_PINC_DISABLE;
    hdma_usart1_tx.Init.MemInc = DMA_MINC_ENABLE;
    hdma_usart1_tx.Init.PeriphDataAlignment = DMA_PDATAALIGN_BYTE;
    hdma_usart1_tx.Init.MemDataAlignment = DMA_MDATAALIGN_BYTE;
    hdma_usart1_tx.Init.Mode = DMA_NORMAL;
    hdma_usart1_tx.Init.Priority = DMA_PRIORITY_MEDIUM;
    if (HAL_DMA_Init(&hdma_usart1_tx) != HAL_OK) {
        fail |= FAIL_DMA_UART_ADC;
    } else {
        __HAL_LINKDMA(&huart1, hdmatx, hdma_usart1_tx);
        HAL_NVIC_SetPriority(DMA1_Channel4_IRQn, 6U, 0U);
        HAL_NVIC_EnableIRQ(DMA1_Channel4_IRQn);
        if (HAL_UART_Transmit_DMA(&huart1, (uint8_t *)s_uart_dma_msg,
                                  (uint16_t)(sizeof(s_uart_dma_msg) - 1U)) != HAL_OK) {
            fail |= FAIL_DMA_UART_ADC;
        } else {
            TickType_t start = xTaskGetTickCount();
            while (!s_uart_dma_tx_done && (xTaskGetTickCount() - start) < 25U) {
                vTaskDelay(1U);
            }
            if (!s_uart_dma_tx_done) {
                fail |= FAIL_DMA_UART_ADC;
            } else {
                s_dma_m2p_ok = 1U;
            }
        }
    }

    /* 4. ADC1 calibration (RSTCAL + CAL self-clear) + single conversion CH1 */
    __HAL_RCC_ADC1_CLK_ENABLE();
    hadc1.Instance = ADC1;
    hadc1.Init.ScanConvMode = ADC_SCAN_DISABLE;
    hadc1.Init.ContinuousConvMode = DISABLE;
    hadc1.Init.DiscontinuousConvMode = DISABLE;
    hadc1.Init.ExternalTrigConv = ADC_SOFTWARE_START;
    hadc1.Init.DataAlign = ADC_DATAALIGN_RIGHT;
    hadc1.Init.NbrOfConversion = 1U;
    if (HAL_ADC_Init(&hadc1) != HAL_OK) {
        fail |= FAIL_DMA_UART_ADC;
    } else {
        ADC_ChannelConfTypeDef ch = {0};
        ch.Channel = ADC_CHANNEL_1;
        ch.Rank = ADC_REGULAR_RANK_1;
        ch.SamplingTime = ADC_SAMPLETIME_55CYCLES_5;
        if (HAL_ADC_ConfigChannel(&hadc1, &ch) != HAL_OK) {
            fail |= FAIL_DMA_UART_ADC;
        } else if (HAL_ADCEx_Calibration_Start(&hadc1) != HAL_OK) {
            fail |= FAIL_DMA_UART_ADC;
        } else if (HAL_ADC_Start(&hadc1) != HAL_OK) {
            fail |= FAIL_DMA_UART_ADC;
        } else if (HAL_ADC_PollForConversion(&hadc1, 50U) != HAL_OK) {
            fail |= FAIL_DMA_UART_ADC;
        } else {
            s_adc_raw = HAL_ADC_GetValue(&hadc1);
            if (s_adc_raw != 2048U) {
                fail |= FAIL_DMA_UART_ADC;
            }
        }
        HAL_ADC_Stop(&hadc1);
    }

    s_fail_mask |= fail;
    if (fail == 0U) {
        s_stage_mask |= STAGE3_BIT;
    }
}

static void sw_timer_cb(TimerHandle_t xTimer)
{
    (void)xTimer;
    s_timer_cb_count++;
}

static void low_task(void *arg)
{
    (void)arg;

    /* Test critical section nesting */
    taskENTER_CRITICAL();
    uint32_t crit_val = 0x1234U;
    taskENTER_CRITICAL();
    crit_val ^= 0x0F0FU;
    taskEXIT_CRITICAL();
    s_low_crit_ok = (crit_val == (0x1234U ^ 0x0F0FU)) ? 1U : 0U;
    taskEXIT_CRITICAL();

    /* Trigger high-priority preemption via binary semaphore */
    s_preempt_order = 0U;
    xSemaphoreGive(s_preempt_sem);
    /* HighTask (prio 3) must have run BEFORE we reach the next line */
    s_preempt_ok = (s_preempt_order == 1U) ? 1U : 0U;
    s_rtos_switches++;

    /* Producer: push 8 ordered messages (10..17, sum = 108) */
    for (uint32_t i = 0U; i < 8U; i++) {
        uint32_t msg = 10U + i;
        xQueueSend(s_queue, &msg, pdMS_TO_TICKS(10U));
    }
    xSemaphoreGive(s_bin_sem);

    /* Test vTaskDelay(5) tick accuracy */
    TickType_t t0 = xTaskGetTickCount();
    vTaskDelay(pdMS_TO_TICKS(5U));
    TickType_t dt = xTaskGetTickCount() - t0;
    s_low_delay_ok = (dt >= 5U) ? 1U : 0U;
    s_rtos_switches++;

    if (xSemaphoreTake(s_mutex, pdMS_TO_TICKS(20U)) == pdTRUE) {
        s_rtos_switches++;
        xSemaphoreGive(s_mutex);
    }

    s_low_done = 1U;
    vTaskSuspend(NULL);
}

static void high_task(void *arg)
{
    (void)arg;
    uint32_t fail = 0U;

    /* Block until LowTask gives s_preempt_sem; verify immediate preemption */
    if (xSemaphoreTake(s_preempt_sem, pdMS_TO_TICKS(50U)) == pdTRUE) {
        s_preempt_order = 1U;
        s_rtos_switches++;
    } else {
        fail |= FAIL_RTOS_SEM_TIMER;
    }

    /* Wait for producer signal */
    if (xSemaphoreTake(s_bin_sem, pdMS_TO_TICKS(50U)) != pdTRUE) {
        fail |= FAIL_RTOS_SEM_TIMER;
    }
    s_rtos_switches++;

    /* Consumer: verify 8 messages in exact order and sum == 108 */
    uint32_t sum = 0U;
    uint32_t order_ok = 1U;
    for (uint32_t i = 0U; i < 8U; i++) {
        uint32_t msg = 0U;
        if (xQueueReceive(s_queue, &msg, pdMS_TO_TICKS(20U)) != pdTRUE) {
            order_ok = 0U;
            break;
        }
        if (msg != (10U + i)) {
            order_ok = 0U;
        }
        sum += msg;
    }
    if (!order_ok || sum != 108U) {
        fail |= FAIL_RTOS_QUEUE;
    }

    /* Mutex acquire/release */
    if (xSemaphoreTake(s_mutex, pdMS_TO_TICKS(20U)) == pdTRUE) {
        s_rtos_switches++;
        xSemaphoreGive(s_mutex);
    } else {
        fail |= FAIL_RTOS_SEM_TIMER;
    }

    /* Wait for software timer callback and LowTask completion */
    TickType_t start = xTaskGetTickCount();
    while ((!s_low_done || s_timer_cb_count < 1U) && (xTaskGetTickCount() - start) < 40U) {
        vTaskDelay(1U);
    }
    if (!s_preempt_ok || !s_low_crit_ok || !s_low_delay_ok || s_timer_cb_count < 1U) {
        fail |= FAIL_RTOS_SEM_TIMER;
    }

    s_fail_mask |= fail;
    if (fail == 0U) {
        s_stage_mask |= STAGE2_BIT;
    }

    /* Execute Stage 3: TIM2 + DMA1 (M2M + M2P) + ADC1 */
    run_stage3_tim_dma_adc();

    /* Final dual-channel report */
    s_final_magic = (s_fail_mask == 0U)
        ? MAILBOX_PASS_TAG
        : (0xDEAD0000U | (s_fail_mask & 0xFFFFU));

    char buf[160];
    if (s_fail_mask == 0U) {
        snprintf(buf, sizeof(buf),
                 "STAGE0=OK:STAGE1=OK:STAGE2_RTOS=OK:STAGE3_DMA_ADC=OK:TIM=%lu:ADC=%lu:EXTI=%lu:ALL_PASS\n",
                 (unsigned long)g_tim2_count,
                 (unsigned long)s_adc_raw,
                 (unsigned long)g_exti0_count);
    } else {
        snprintf(buf, sizeof(buf),
                 "STAGE=0x%lX:FAIL=0x%lX:TIM=%lu:M2M=%lu:M2P=%lu:ADC=%lu:EXTI=%lu:TMR=%lu\n",
                 (unsigned long)s_stage_mask,
                 (unsigned long)s_fail_mask,
                 (unsigned long)g_tim2_count,
                 (unsigned long)s_dma_m2m_ok,
                 (unsigned long)s_dma_m2p_ok,
                 (unsigned long)s_adc_raw,
                 (unsigned long)g_exti0_count,
                 (unsigned long)s_timer_cb_count);
    }
    uart_puts(buf);

    /* Update mailbox and park in WFI with EXTI0 armed for post-run --exti 0:rising */
    for (;;) {
        update_mailbox();
        __WFI();
    }
}

int main(void)
{
    HAL_Init();

    run_stage0();
    run_stage1();

    /* Stage 2: Create FreeRTOS primitives & tasks, then start scheduler */
    s_queue = xQueueCreate(10U, sizeof(uint32_t));
    s_bin_sem = xSemaphoreCreateBinary();
    s_preempt_sem = xSemaphoreCreateBinary();
    s_mutex = xSemaphoreCreateMutex();
    s_timer = xTimerCreate("tmr", pdMS_TO_TICKS(2U), pdFALSE, NULL, sw_timer_cb);

    if (!s_queue || !s_bin_sem || !s_preempt_sem || !s_mutex || !s_timer) {
        s_fail_mask |= FAIL_RTOS_OBJ;
    } else {
        xTimerStart(s_timer, 0U);
        BaseType_t ok_low = xTaskCreate(low_task, "low", 160U, NULL, 2U, &s_low_handle);
        BaseType_t ok_high = xTaskCreate(high_task, "high", 224U, NULL, 3U, &s_high_handle);
        if (ok_low != pdPASS || ok_high != pdPASS) {
            s_fail_mask |= FAIL_RTOS_OBJ;
        } else {
            vTaskStartScheduler();
        }
    }

    /* Reached only if FreeRTOS failed to start */
    s_final_magic = 0xDEAD0000U | (s_fail_mask & 0xFFFFU);
    char buf[96];
    snprintf(buf, sizeof(buf), "STAGE=0x%lX:FAIL=0x%lX:SCHED_ERR\n",
             (unsigned long)s_stage_mask, (unsigned long)s_fail_mask);
    uart_puts(buf);
    for (;;) {
        update_mailbox();
        __WFI();
    }
}
