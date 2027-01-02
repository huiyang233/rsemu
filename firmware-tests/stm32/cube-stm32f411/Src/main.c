#include "stm32f4xx_hal.h"
#include "FreeRTOS.h"
#include "task.h"
#include "queue.h"
#include "semphr.h"
#include "timers.h"

#include <stdint.h>
#include <stdio.h>
#include <string.h>

/* Result mailbox at top 256 bytes of 128 KB SRAM (0x2001FF00..0x20020000).
 * STM32F411CE has NO CCMRAM. */
#define MAILBOX_ADDR      ((volatile uint32_t *)0x2001FF00UL)
#define PASS_MAGIC        0xCAFE411CUL
#define FAULT_MAGIC       0xDEADFA01UL

/* Stage mask bits */
#define STAGE0_BIT        (1UL << 0)
#define STAGE1_BIT        (1UL << 1)
#define STAGE2_BIT        (1UL << 2)
#define STAGE3_BIT        (1UL << 3)

/* Fail mask bits */
#define FAIL_DATA_BSS     (1UL << 0)
#define FAIL_BITBAND      (1UL << 1)
#define FAIL_FPU          (1UL << 2)
#define FAIL_CLOCK        (1UL << 3)
#define FAIL_SYSTICK      (1UL << 4)
#define FAIL_GPIO         (1UL << 5)
#define FAIL_EXTI_SW      (1UL << 6)
#define FAIL_USART_RX     (1UL << 7)
#define FAIL_SPI          (1UL << 8)
#define FAIL_I2C          (1UL << 9)
#define FAIL_RTOS_FPU     (1UL << 10)
#define FAIL_RTOS_PREEMPT (1UL << 11)
#define FAIL_RTOS_QUEUE   (1UL << 12)
#define FAIL_RTOS_SYNC    (1UL << 13)
#define FAIL_RTOS_TIMER   (1UL << 14)
#define FAIL_RTOS_DELAY   (1UL << 15)
#define FAIL_TIM2         (1UL << 16)
#define FAIL_DMA_M2M      (1UL << 17)
#define FAIL_DMA_M2P      (1UL << 18)
#define FAIL_ADC          (1UL << 19)
#define FAIL_RTOS_ASSERT  (1UL << 20)

/* HAL peripheral handles (shared with stm32f4xx_it.c) */
UART_HandleTypeDef huart1;
SPI_HandleTypeDef  hspi1;
I2C_HandleTypeDef  hi2c1;
TIM_HandleTypeDef  htim2;
DMA_HandleTypeDef  hdma_m2m;
DMA_HandleTypeDef  hdma_usart1_tx;
ADC_HandleTypeDef  hadc1;

/* Globals for boot .data/.bss checks */
static volatile uint32_t g_data_check = 0x12345678UL;
static volatile uint32_t g_bss_check;
static volatile uint32_t g_bitband_word = 0UL;

/* Telemetry counters */
volatile uint32_t g_tim2_irqs     = 0UL;
volatile uint32_t g_exti0_irqs    = 0UL;
volatile uint32_t g_rtos_switches = 0UL;
static volatile uint32_t g_adc_raw        = 0UL;
static volatile uint32_t g_stage_mask     = 0UL;
static volatile uint32_t g_fail_mask      = 0UL;
static volatile uint32_t g_uart_rx_done   = 0UL;
static volatile uint32_t g_uart_tx_dma_ok = 0UL;
static volatile uint32_t g_dma_m2m_done   = 0UL;
static volatile uint32_t g_dma_m2m_err    = 0UL;
static uint8_t g_uart_rx_buf[2];

/* FreeRTOS test state */
static QueueHandle_t     g_queue;
static SemaphoreHandle_t g_bin_sem;
static SemaphoreHandle_t g_mutex;
static SemaphoreHandle_t g_done_sem;
static TimerHandle_t     g_sw_timer;
static volatile uint32_t g_fpu_a_ok       = 0UL;
static volatile uint32_t g_fpu_b_ok       = 0UL;
static volatile uint32_t g_fpu_a_done     = 0UL;
static volatile uint32_t g_fpu_b_done     = 0UL;
static volatile uint32_t g_preempt_count  = 0UL;
static volatile uint32_t g_preempt_ok     = 0UL;
static volatile uint32_t g_queue_ok       = 0UL;
static volatile uint32_t g_queue_done     = 0UL;
static volatile uint32_t g_crit_counter   = 0UL;
static volatile uint32_t g_sw_timer_hits  = 0UL;
static volatile uint32_t g_delay_ticks    = 0UL;
static volatile uint32_t g_exti_sw_cnt    = 0UL;

/* DMA buffers */
static const uint32_t g_dma_src[8] = {
    0x11223344UL, 0x55667788UL, 0x99AABBCCUL, 0xDDEEFF00UL,
    0xCAFEBABEUL, 0x0F1E2D3CUL, 0xA5A55A5AUL, 0x13579BDFUL
};
static uint32_t g_dma_dst[8];
static uint8_t  g_dma_uart_msg[] = "DMA_OK:";

void write_mailbox(uint32_t magic, uint32_t info, uint32_t ext0, uint32_t ext1) {
    MAILBOX_ADDR[0] = magic;
    MAILBOX_ADDR[1] = info;
    MAILBOX_ADDR[2] = ext0;
    MAILBOX_ADDR[3] = ext1;
}

static void update_live_mailbox(void) {
    uint32_t fail = g_fail_mask;
    uint32_t magic = (fail == 0UL) ? PASS_MAGIC : (0xDEAD0000UL | (fail & 0xFFFFUL));
    uint32_t info  = (fail == 0UL) ? g_stage_mask : fail;
    uint32_t ext0  = (g_tim2_irqs & 0xFFFFUL) | ((g_rtos_switches & 0xFFFFUL) << 16);
    uint32_t ext1  = (g_adc_raw & 0xFFFFUL) | ((g_exti0_irqs & 0xFFFFUL) << 16);
    write_mailbox(magic, info, ext0, ext1);
}

void rtos_assert_fail(const char *file, int line) {
    (void)file;
    g_fail_mask |= FAIL_RTOS_ASSERT;
    write_mailbox(0xDEAD0000UL | (FAIL_RTOS_ASSERT & 0xFFFFUL), (uint32_t)line, g_rtos_switches, g_tim2_irqs);
    taskDISABLE_INTERRUPTS();
    for (;;) {
        __WFI();
    }
}

void vApplicationIdleHook(void) {
    __WFI();
}

static void uart_puts(const char *s) {
    HAL_UART_Transmit(&huart1, (const uint8_t *)s, (uint16_t)strlen(s), 100);
}

static float fpu_sqrtf(float x) {
    float r;
    __asm volatile("vsqrt.f32 %0, %1" : "=t"(r) : "t"(x));
    return r;
}

static uint32_t float_close(float a, float b, float eps) {
    float d = (a > b) ? (a - b) : (b - a);
    return (d < eps) ? 1UL : 0UL;
}

static uint32_t test_sram_bitband(void) {
    g_bitband_word = 0x00000000UL;
    uint32_t addr = (uint32_t)&g_bitband_word;
    if (addr < 0x20000000UL || addr >= 0x20100000UL) {
        return 0UL;
    }
    uint32_t byte_off = addr - 0x20000000UL;
    volatile uint32_t *alias_bit5  = (volatile uint32_t *)(0x22000000UL + (byte_off * 32UL) + (5UL * 4UL));
    volatile uint32_t *alias_bit17 = (volatile uint32_t *)(0x22000000UL + (byte_off * 32UL) + (17UL * 4UL));
    *alias_bit5 = 1UL;
    *alias_bit17 = 1UL;
    if (g_bitband_word != ((1UL << 5) | (1UL << 17))) {
        return 0UL;
    }
    *alias_bit5 = 0UL;
    return (g_bitband_word == (1UL << 17)) ? 1UL : 0UL;
}

static uint32_t test_fpu_basic(void) {
    if (((SCB->CPACR >> 20) & 0xFUL) != 0xFUL) {
        return 0UL;
    }
    volatile float a = 3.5f;
    volatile float b = 2.25f;
    volatile float c = 1.125f;
    volatile float d = 0.5f;
    volatile float e = 16.0f;
    float res = ((a * b) + c) / d + fpu_sqrtf(e); /* ((7.875)+1.125)/0.5 + 4 = 22.0 */
    return float_close(res, 22.0f, 1.0e-5f);
}

/* HSE 8 MHz -> PLL 100 MHz (PLLM=4, PLLN=200, PLLP=4, PLLQ=8)
 * HCLK = 100 MHz, APB1 = 50 MHz (TIM2CLK = 100 MHz), APB2 = 100 MHz */
static void SystemClock_Config(void) {
    RCC_OscInitTypeDef osc = {0};
    RCC_ClkInitTypeDef clk = {0};

    __HAL_RCC_PWR_CLK_ENABLE();
    __HAL_PWR_VOLTAGESCALING_CONFIG(PWR_REGULATOR_VOLTAGE_SCALE1);

    osc.OscillatorType = RCC_OSCILLATORTYPE_HSE;
    osc.HSEState       = RCC_HSE_ON;
    osc.PLL.PLLState   = RCC_PLL_ON;
    osc.PLL.PLLSource  = RCC_PLLSOURCE_HSE;
    osc.PLL.PLLM       = 4;
    osc.PLL.PLLN       = 200;
    osc.PLL.PLLP       = RCC_PLLP_DIV4;
    osc.PLL.PLLQ       = 8;
    if (HAL_RCC_OscConfig(&osc) != HAL_OK) {
        g_fail_mask |= FAIL_CLOCK;
    }

    clk.ClockType      = RCC_CLOCKTYPE_SYSCLK | RCC_CLOCKTYPE_HCLK |
                         RCC_CLOCKTYPE_PCLK1  | RCC_CLOCKTYPE_PCLK2;
    clk.SYSCLKSource   = RCC_SYSCLKSOURCE_PLLCLK;
    clk.AHBCLKDivider  = RCC_SYSCLK_DIV1;
    clk.APB1CLKDivider = RCC_HCLK_DIV2;
    clk.APB2CLKDivider = RCC_HCLK_DIV1;
    if (HAL_RCC_ClockConfig(&clk, FLASH_LATENCY_3) != HAL_OK) {
        g_fail_mask |= FAIL_CLOCK;
    }

    SystemCoreClockUpdate();
    HAL_SYSTICK_Config(HAL_RCC_GetHCLKFreq() / 1000UL);
    HAL_SYSTICK_CLKSourceConfig(SYSTICK_CLKSOURCE_HCLK);
}

static void MX_USART1_Init(void) {
    __HAL_RCC_GPIOA_CLK_ENABLE();
    __HAL_RCC_USART1_CLK_ENABLE();

    GPIO_InitTypeDef gpio = {0};
    gpio.Pin       = GPIO_PIN_9 | GPIO_PIN_10;
    gpio.Mode      = GPIO_MODE_AF_PP;
    gpio.Pull      = GPIO_PULLUP;
    gpio.Speed     = GPIO_SPEED_FREQ_VERY_HIGH;
    gpio.Alternate = GPIO_AF7_USART1;
    HAL_GPIO_Init(GPIOA, &gpio);

    huart1.Instance          = USART1;
    huart1.Init.BaudRate     = 115200;
    huart1.Init.WordLength   = UART_WORDLENGTH_8B;
    huart1.Init.StopBits     = UART_STOPBITS_1;
    huart1.Init.Parity       = UART_PARITY_NONE;
    huart1.Init.Mode         = UART_MODE_TX_RX;
    huart1.Init.HwFlowCtl    = UART_HWCONTROL_NONE;
    huart1.Init.OverSampling = UART_OVERSAMPLING_16;
    if (HAL_UART_Init(&huart1) != HAL_OK) {
        g_fail_mask |= FAIL_USART_RX;
    }

    HAL_NVIC_SetPriority(USART1_IRQn, 6, 0);
    HAL_NVIC_EnableIRQ(USART1_IRQn);
}

static void MX_SPI1_Init(void) {
    __HAL_RCC_GPIOA_CLK_ENABLE();
    __HAL_RCC_SPI1_CLK_ENABLE();

    GPIO_InitTypeDef gpio = {0};
    gpio.Pin       = GPIO_PIN_5 | GPIO_PIN_6 | GPIO_PIN_7;
    gpio.Mode      = GPIO_MODE_AF_PP;
    gpio.Pull      = GPIO_NOPULL;
    gpio.Speed     = GPIO_SPEED_FREQ_VERY_HIGH;
    gpio.Alternate = GPIO_AF5_SPI1;
    HAL_GPIO_Init(GPIOA, &gpio);

    hspi1.Instance               = SPI1;
    hspi1.Init.Mode              = SPI_MODE_MASTER;
    hspi1.Init.Direction         = SPI_DIRECTION_2LINES;
    hspi1.Init.DataSize          = SPI_DATASIZE_8BIT;
    hspi1.Init.CLKPolarity       = SPI_POLARITY_LOW;
    hspi1.Init.CLKPhase          = SPI_PHASE_1EDGE;
    hspi1.Init.NSS               = SPI_NSS_SOFT;
    hspi1.Init.BaudRatePrescaler = SPI_BAUDRATEPRESCALER_32;
    hspi1.Init.FirstBit          = SPI_FIRSTBIT_MSB;
    hspi1.Init.TIMode            = SPI_TIMODE_DISABLE;
    hspi1.Init.CRCCalculation    = SPI_CRCCALCULATION_DISABLE;
    hspi1.Init.CRCPolynomial     = 10;
    if (HAL_SPI_Init(&hspi1) != HAL_OK) {
        g_fail_mask |= FAIL_SPI;
    }
}

static void MX_I2C1_Init(void) {
    __HAL_RCC_GPIOB_CLK_ENABLE();
    __HAL_RCC_I2C1_CLK_ENABLE();

    GPIO_InitTypeDef gpio = {0};
    gpio.Pin       = GPIO_PIN_6 | GPIO_PIN_7;
    gpio.Mode      = GPIO_MODE_AF_OD;
    gpio.Pull      = GPIO_PULLUP;
    gpio.Speed     = GPIO_SPEED_FREQ_VERY_HIGH;
    gpio.Alternate = GPIO_AF4_I2C1;
    HAL_GPIO_Init(GPIOB, &gpio);

    hi2c1.Instance             = I2C1;
    hi2c1.Init.ClockSpeed      = 100000;
    hi2c1.Init.DutyCycle       = I2C_DUTYCYCLE_2;
    hi2c1.Init.OwnAddress1     = 0;
    hi2c1.Init.AddressingMode  = I2C_ADDRESSINGMODE_7BIT;
    hi2c1.Init.DualAddressMode = I2C_DUALADDRESS_DISABLE;
    hi2c1.Init.OwnAddress2     = 0;
    hi2c1.Init.GeneralCallMode = I2C_GENERALCALL_DISABLE;
    hi2c1.Init.NoStretchMode   = I2C_NOSTRETCH_DISABLE;
    if (HAL_I2C_Init(&hi2c1) != HAL_OK) {
        g_fail_mask |= FAIL_I2C;
    }
}

static void run_stage0(void) {
    uint32_t start_fail = g_fail_mask;

    if (g_data_check != 0x12345678UL || g_bss_check != 0UL) {
        g_fail_mask |= FAIL_DATA_BSS;
    }
    if (!test_sram_bitband()) {
        g_fail_mask |= FAIL_BITBAND;
    }
    if (!test_fpu_basic()) {
        g_fail_mask |= FAIL_FPU;
    }
    if (HAL_RCC_GetSysClockFreq() != 100000000UL) {
        g_fail_mask |= FAIL_CLOCK;
    }

    uint32_t t0 = HAL_GetTick();
    HAL_Delay(1);
    uint32_t dt = HAL_GetTick() - t0;
    if (dt < 1UL || dt > 3UL) {
        g_fail_mask |= FAIL_SYSTICK;
    }

    if ((g_fail_mask & (FAIL_DATA_BSS | FAIL_BITBAND | FAIL_FPU | FAIL_CLOCK | FAIL_SYSTICK)) == 0UL &&
        g_fail_mask == start_fail) {
        g_stage_mask |= STAGE0_BIT;
    }
}

static void run_stage1(void) {
    uint32_t stage1_mask = FAIL_GPIO | FAIL_EXTI_SW | FAIL_USART_RX | FAIL_SPI | FAIL_I2C;

    __HAL_RCC_GPIOA_CLK_ENABLE();
    __HAL_RCC_SYSCFG_CLK_ENABLE();

    /* GPIO PA1 output (BSRR/ODR) + PA2 input (expected high via --gpio-in GPIOA:2:1) */
    GPIO_InitTypeDef gpio = {0};
    gpio.Pin   = GPIO_PIN_1;
    gpio.Mode  = GPIO_MODE_OUTPUT_PP;
    gpio.Pull  = GPIO_NOPULL;
    gpio.Speed = GPIO_SPEED_FREQ_LOW;
    HAL_GPIO_Init(GPIOA, &gpio);

    HAL_GPIO_WritePin(GPIOA, GPIO_PIN_1, GPIO_PIN_SET);
    HAL_GPIO_WritePin(GPIOA, GPIO_PIN_1, GPIO_PIN_RESET);
    HAL_GPIO_WritePin(GPIOA, GPIO_PIN_1, GPIO_PIN_SET);

    gpio.Pin  = GPIO_PIN_2;
    gpio.Mode = GPIO_MODE_INPUT;
    gpio.Pull = GPIO_NOPULL;
    HAL_GPIO_Init(GPIOA, &gpio);
    if (HAL_GPIO_ReadPin(GPIOA, GPIO_PIN_2) != GPIO_PIN_SET) {
        g_fail_mask |= FAIL_GPIO;
    }

    /* EXTI0 on PA0 rising edge: SWIER trigger inside main flow, keep armed for post-run --exti 0:rising */
    gpio.Pin  = GPIO_PIN_0;
    gpio.Mode = GPIO_MODE_IT_RISING;
    gpio.Pull = GPIO_NOPULL;
    HAL_GPIO_Init(GPIOA, &gpio);
    HAL_NVIC_SetPriority(EXTI0_IRQn, 6, 0);
    HAL_NVIC_EnableIRQ(EXTI0_IRQn);

    EXTI->SWIER = EXTI_SWIER_SWIER0;
    __DSB();
    __ISB();
    for (uint32_t i = 0; i < 64UL && g_exti0_irqs == 0UL; i++) {
        __NOP();
    }
    g_exti_sw_cnt = g_exti0_irqs;
    if (g_exti_sw_cnt < 1UL) {
        g_fail_mask |= FAIL_EXTI_SW;
    }

    /* USART1 115200 TX + RX IRQ ("OK") */
    MX_USART1_Init();
    memset(g_uart_rx_buf, 0, sizeof(g_uart_rx_buf));
    g_uart_rx_done = 0UL;
    HAL_UART_Receive_IT(&huart1, g_uart_rx_buf, 2);
    uart_puts("CUBE_F411:");

    for (uint32_t tries = 0; tries < 200000UL && g_uart_rx_done == 0UL; tries++) {
        __NOP();
    }
    if (g_uart_rx_done == 0UL || g_uart_rx_buf[0] != 'O' || g_uart_rx_buf[1] != 'K') {
        g_fail_mask |= FAIL_USART_RX;
    }

    /* SPI1 loopback XOR 0xFF */
    MX_SPI1_Init();
    const uint8_t tx_buf[4] = {0xA5, 0x5A, 0x12, 0x34};
    uint8_t rx_buf[4] = {0};
    if (HAL_SPI_TransmitReceive(&hspi1, (uint8_t *)tx_buf, rx_buf, 4, 100) != HAL_OK ||
        rx_buf[0] != 0x5A || rx_buf[1] != 0xA5 || rx_buf[2] != 0xED || rx_buf[3] != 0xCB) {
        g_fail_mask |= FAIL_SPI;
    }

    /* I2C1 SSD1306 @ 0x3C */
    MX_I2C1_Init();
    uint8_t ssd_cmd[2]  = {0x00, 0xAF};
    uint8_t ssd_data[4] = {0x40, 0xAA, 0x55, 0xFF};
    if (HAL_I2C_Master_Transmit(&hi2c1, (uint16_t)(0x3C << 1), ssd_cmd, sizeof(ssd_cmd), 100) != HAL_OK ||
        HAL_I2C_Master_Transmit(&hi2c1, (uint16_t)(0x3C << 1), ssd_data, sizeof(ssd_data), 100) != HAL_OK) {
        g_fail_mask |= FAIL_I2C;
    }

    if ((g_fail_mask & stage1_mask) == 0UL) {
        g_stage_mask |= STAGE1_BIT;
    }
}

void HAL_UART_RxCpltCallback(UART_HandleTypeDef *huart) {
    if (huart->Instance == USART1) {
        g_uart_rx_done = 1UL;
    }
}

void HAL_UART_TxCpltCallback(UART_HandleTypeDef *huart) {
    if (huart->Instance == USART1) {
        g_uart_tx_dma_ok = 1UL;
    }
}

void HAL_TIM_PeriodElapsedCallback(TIM_HandleTypeDef *htim) {
    if (htim->Instance == TIM2) {
        g_tim2_irqs++;
    }
}

static void dma_m2m_cplt(DMA_HandleTypeDef *hdma) {
    (void)hdma;
    g_dma_m2m_done = 1UL;
}

static void dma_m2m_err(DMA_HandleTypeDef *hdma) {
    (void)hdma;
    g_dma_m2m_err = 1UL;
}

static void run_stage3(void) {
    uint32_t stage3_mask = FAIL_TIM2 | FAIL_DMA_M2M | FAIL_DMA_M2P | FAIL_ADC;

    /* 1. TIM2 1 ms periodic update IRQ (APB1=50 MHz, /2 prescaler => TIM2CLK=100 MHz) */
    __HAL_RCC_TIM2_CLK_ENABLE();
    htim2.Instance               = TIM2;
    htim2.Init.Prescaler         = 99;   /* 100 MHz / 100 = 1 MHz (1 us) */
    htim2.Init.CounterMode       = TIM_COUNTERMODE_UP;
    htim2.Init.Period            = 999;  /* 1 kHz (1 ms) */
    htim2.Init.ClockDivision     = TIM_CLOCKDIVISION_DIV1;
    htim2.Init.AutoReloadPreload = TIM_AUTORELOAD_PRELOAD_DISABLE;
    HAL_NVIC_SetPriority(TIM2_IRQn, 6, 0);
    HAL_NVIC_EnableIRQ(TIM2_IRQn);
    if (HAL_TIM_Base_Init(&htim2) != HAL_OK || HAL_TIM_Base_Start_IT(&htim2) != HAL_OK) {
        g_fail_mask |= FAIL_TIM2;
    } else {
        for (uint32_t i = 0; i < 20UL && g_tim2_irqs < 3UL; i++) {
            vTaskDelay(pdMS_TO_TICKS(1));
        }
        if (g_tim2_irqs < 3UL) {
            g_fail_mask |= FAIL_TIM2;
        }
    }

    /* 2. DMA2 Stream 0 M2M (8 words) with TC interrupt */
    __HAL_RCC_DMA2_CLK_ENABLE();
    memset(g_dma_dst, 0, sizeof(g_dma_dst));
    g_dma_m2m_done = 0UL;
    g_dma_m2m_err  = 0UL;

    hdma_m2m.Instance                 = DMA2_Stream0;
    hdma_m2m.Init.Channel             = DMA_CHANNEL_0;
    hdma_m2m.Init.Direction           = DMA_MEMORY_TO_MEMORY;
    hdma_m2m.Init.PeriphInc           = DMA_PINC_ENABLE;
    hdma_m2m.Init.MemInc              = DMA_MINC_ENABLE;
    hdma_m2m.Init.PeriphDataAlignment = DMA_PDATAALIGN_WORD;
    hdma_m2m.Init.MemDataAlignment    = DMA_MDATAALIGN_WORD;
    hdma_m2m.Init.Mode                = DMA_NORMAL;
    hdma_m2m.Init.Priority            = DMA_PRIORITY_HIGH;
    hdma_m2m.Init.FIFOMode            = DMA_FIFOMODE_DISABLE;

    if (HAL_DMA_Init(&hdma_m2m) != HAL_OK) {
        g_fail_mask |= FAIL_DMA_M2M;
    } else {
        HAL_DMA_RegisterCallback(&hdma_m2m, HAL_DMA_XFER_CPLT_CB_ID, dma_m2m_cplt);
        HAL_DMA_RegisterCallback(&hdma_m2m, HAL_DMA_XFER_ERROR_CB_ID, dma_m2m_err);
        HAL_NVIC_SetPriority(DMA2_Stream0_IRQn, 6, 0);
        HAL_NVIC_EnableIRQ(DMA2_Stream0_IRQn);

        if (HAL_DMA_Start_IT(&hdma_m2m, (uint32_t)g_dma_src, (uint32_t)g_dma_dst, 8) != HAL_OK) {
            g_fail_mask |= FAIL_DMA_M2M;
        } else {
            for (uint32_t i = 0; i < 100000UL && g_dma_m2m_done == 0UL && g_dma_m2m_err == 0UL; i++) {
                __NOP();
            }
            if (g_dma_m2m_done == 0UL || g_dma_m2m_err != 0UL ||
                memcmp(g_dma_src, g_dma_dst, sizeof(g_dma_src)) != 0) {
                g_fail_mask |= FAIL_DMA_M2M;
            }
        }
    }

    /* 3. DMA2 Stream 7 Channel 4 M2P to USART1_TX */
    hdma_usart1_tx.Instance                 = DMA2_Stream7;
    hdma_usart1_tx.Init.Channel             = DMA_CHANNEL_4;
    hdma_usart1_tx.Init.Direction           = DMA_MEMORY_TO_PERIPH;
    hdma_usart1_tx.Init.PeriphInc           = DMA_PINC_DISABLE;
    hdma_usart1_tx.Init.MemInc              = DMA_MINC_ENABLE;
    hdma_usart1_tx.Init.PeriphDataAlignment = DMA_PDATAALIGN_BYTE;
    hdma_usart1_tx.Init.MemDataAlignment    = DMA_MDATAALIGN_BYTE;
    hdma_usart1_tx.Init.Mode                = DMA_NORMAL;
    hdma_usart1_tx.Init.Priority            = DMA_PRIORITY_MEDIUM;
    hdma_usart1_tx.Init.FIFOMode            = DMA_FIFOMODE_DISABLE;

    if (HAL_DMA_Init(&hdma_usart1_tx) != HAL_OK) {
        g_fail_mask |= FAIL_DMA_M2P;
    } else {
        __HAL_LINKDMA(&huart1, hdmatx, hdma_usart1_tx);
        HAL_NVIC_SetPriority(DMA2_Stream7_IRQn, 6, 0);
        HAL_NVIC_EnableIRQ(DMA2_Stream7_IRQn);
        g_uart_tx_dma_ok = 0UL;
        if (HAL_UART_Transmit_DMA(&huart1, g_dma_uart_msg, (uint16_t)(sizeof(g_dma_uart_msg) - 1U)) != HAL_OK) {
            g_fail_mask |= FAIL_DMA_M2P;
        } else {
            for (uint32_t i = 0; i < 100000UL && g_uart_tx_dma_ok == 0UL; i++) {
                __NOP();
            }
            if (g_uart_tx_dma_ok == 0UL) {
                g_fail_mask |= FAIL_DMA_M2P;
            }
        }
    }

    /* 4. ADC1 single-channel conversion (channel 1, injected 2048 via --adc-in ADC1:1:2048) */
    __HAL_RCC_ADC1_CLK_ENABLE();
    hadc1.Instance                   = ADC1;
    hadc1.Init.ClockPrescaler        = ADC_CLOCK_SYNC_PCLK_DIV4;
    hadc1.Init.Resolution            = ADC_RESOLUTION_12B;
    hadc1.Init.ScanConvMode          = DISABLE;
    hadc1.Init.ContinuousConvMode    = DISABLE;
    hadc1.Init.DiscontinuousConvMode = DISABLE;
    hadc1.Init.ExternalTrigConvEdge  = ADC_EXTERNALTRIGCONVEDGE_NONE;
    hadc1.Init.ExternalTrigConv      = ADC_SOFTWARE_START;
    hadc1.Init.DataAlign             = ADC_DATAALIGN_RIGHT;
    hadc1.Init.NbrOfConversion       = 1;
    hadc1.Init.DMAContinuousRequests = DISABLE;
    hadc1.Init.EOCSelection          = ADC_EOC_SINGLE_CONV;

    ADC_ChannelConfTypeDef sConfig = {0};
    sConfig.Channel      = ADC_CHANNEL_1;
    sConfig.Rank         = 1;
    sConfig.SamplingTime = ADC_SAMPLETIME_15CYCLES;

    if (HAL_ADC_Init(&hadc1) != HAL_OK ||
        HAL_ADC_ConfigChannel(&hadc1, &sConfig) != HAL_OK ||
        HAL_ADC_Start(&hadc1) != HAL_OK ||
        HAL_ADC_PollForConversion(&hadc1, 100) != HAL_OK) {
        g_fail_mask |= FAIL_ADC;
    } else {
        g_adc_raw = HAL_ADC_GetValue(&hadc1);
        if (g_adc_raw != 2048UL) {
            g_fail_mask |= FAIL_ADC;
        }
    }

    if ((g_fail_mask & stage3_mask) == 0UL) {
        g_stage_mask |= STAGE3_BIT;
    }
}

static void sw_timer_cb(TimerHandle_t xTimer) {
    (void)xTimer;
    g_sw_timer_hits++;
}

static void task_float_a(void *arg) {
    (void)arg;
    float acc = 1.5f;
    for (int i = 0; i < 6; i++) {
        acc = acc * 1.25f + 0.5f;
        taskYIELD();
    }
    /* Expected:
     * i0: 2.375, i1: 3.46875, i2: 4.8359375, i3: 6.544921875,
     * i4: 8.68115234375, i5: 11.3514404296875 */
    g_fpu_a_ok = float_close(acc, 11.3514404296875f, 1.0e-5f);
    if (xSemaphoreTake(g_mutex, pdMS_TO_TICKS(50)) == pdTRUE) {
        taskENTER_CRITICAL();
        g_crit_counter += 10UL;
        taskEXIT_CRITICAL();
        xSemaphoreGive(g_mutex);
    }
    g_fpu_a_done = 1UL;
    vTaskDelete(NULL);
}

static void task_float_b(void *arg) {
    (void)arg;
    float val = 100.0f;
    for (int i = 0; i < 6; i++) {
        val = val * 0.5f + fpu_sqrtf(16.0f);
        taskYIELD();
    }
    /* Expected:
     * i0: 54, i1: 31, i2: 19.5, i3: 13.75, i4: 10.875, i5: 9.4375 */
    g_fpu_b_ok = float_close(val, 9.4375f, 1.0e-5f);
    if (xSemaphoreTake(g_mutex, pdMS_TO_TICKS(50)) == pdTRUE) {
        taskENTER_CRITICAL();
        g_crit_counter += 20UL;
        taskEXIT_CRITICAL();
        xSemaphoreGive(g_mutex);
    }
    g_fpu_b_done = 1UL;
    vTaskDelete(NULL);
}

static void task_preempt_high(void *arg) {
    (void)arg;
    if (xSemaphoreTake(g_bin_sem, pdMS_TO_TICKS(50)) == pdTRUE) {
        g_preempt_count++;
    }
    vTaskDelete(NULL);
}

static void task_queue_consumer(void *arg) {
    (void)arg;
    uint32_t sum = 0UL;
    uint32_t order_ok = 1UL;
    for (uint32_t i = 1; i <= 8; i++) {
        uint32_t msg = 0UL;
        if (xQueueReceive(g_queue, &msg, pdMS_TO_TICKS(50)) != pdTRUE) {
            order_ok = 0UL;
            break;
        }
        if (msg != i * 10UL) {
            order_ok = 0UL;
        }
        sum += msg;
    }
    g_queue_ok = (order_ok != 0UL && sum == 360UL) ? 1UL : 0UL;
    g_queue_done = 1UL;
    xSemaphoreGive(g_done_sem);
    vTaskDelete(NULL);
}

static void task_coordinator(void *arg) {
    (void)arg;
    uint32_t stage2_mask = FAIL_RTOS_FPU | FAIL_RTOS_PREEMPT | FAIL_RTOS_QUEUE |
                           FAIL_RTOS_SYNC | FAIL_RTOS_TIMER | FAIL_RTOS_DELAY;

    /* 1. Priority preemption check: high task (prio 4) blocks on bin_sem */
    xSemaphoreGive(g_bin_sem);
    /* High task must have preempted us immediately before this line */
    g_preempt_ok = (g_preempt_count == 1UL) ? 1UL : 0UL;
    if (!g_preempt_ok) {
        g_fail_mask |= FAIL_RTOS_PREEMPT;
    }

    /* 2. Queue producer: 8 messages (10..80), sum = 360 */
    for (uint32_t i = 1; i <= 8; i++) {
        uint32_t msg = i * 10UL;
        if (xQueueSend(g_queue, &msg, pdMS_TO_TICKS(50)) != pdTRUE) {
            g_fail_mask |= FAIL_RTOS_QUEUE;
        }
    }

    /* 3. Start software timer (period 2 ms) */
    xTimerStart(g_sw_timer, 0);

    /* 4. vTaskDelay(5) virtual time check */
    uint32_t t0 = HAL_GetTick();
    vTaskDelay(pdMS_TO_TICKS(5));
    g_delay_ticks = HAL_GetTick() - t0;
    if (g_delay_ticks < 4UL || g_delay_ticks > 7UL) {
        g_fail_mask |= FAIL_RTOS_DELAY;
    }

    /* Wait for consumer + float tasks */
    xSemaphoreTake(g_done_sem, pdMS_TO_TICKS(50));
    for (uint32_t i = 0; i < 20UL && (!g_fpu_a_done || !g_fpu_b_done || !g_queue_done); i++) {
        vTaskDelay(pdMS_TO_TICKS(1));
    }

    if (!g_fpu_a_ok || !g_fpu_b_ok) {
        g_fail_mask |= FAIL_RTOS_FPU;
    }
    if (!g_queue_ok) {
        g_fail_mask |= FAIL_RTOS_QUEUE;
    }
    if (g_crit_counter != 30UL) {
        g_fail_mask |= FAIL_RTOS_SYNC;
    }
    if (g_sw_timer_hits < 1UL) {
        g_fail_mask |= FAIL_RTOS_TIMER;
    }

    if ((g_fail_mask & stage2_mask) == 0UL) {
        g_stage_mask |= STAGE2_BIT;
    }

    /* Stage 3: TIM2 IRQ + DMA2 M2M/M2P + ADC1 */
    run_stage3();

    /* Print final dual-channel report */
    char buf[160];
    if (g_fail_mask == 0UL && g_stage_mask == (STAGE0_BIT | STAGE1_BIT | STAGE2_BIT | STAGE3_BIT)) {
        uart_puts("STAGE0=OK:STAGE1=OK:STAGE2_RTOS=OK:STAGE3_DMA_ADC=OK:ALL_PASS\n");
    } else {
        snprintf(
            buf, sizeof(buf),
            "STAGE0=%s:STAGE1=%s:STAGE2_RTOS=%s:STAGE3_DMA_ADC=%s:FAIL=0x%06lx:TIM=%lu:SW=%lu:ADC=%lu:TICK=%lu:EXTI=%lu:TMR=%lu\n",
            (g_stage_mask & STAGE0_BIT) ? "OK" : "FAIL",
            (g_stage_mask & STAGE1_BIT) ? "OK" : "FAIL",
            (g_stage_mask & STAGE2_BIT) ? "OK" : "FAIL",
            (g_stage_mask & STAGE3_BIT) ? "OK" : "FAIL",
            (unsigned long)g_fail_mask,
            (unsigned long)g_tim2_irqs,
            (unsigned long)g_rtos_switches,
            (unsigned long)g_adc_raw,
            (unsigned long)g_delay_ticks,
            (unsigned long)g_exti_sw_cnt,
            (unsigned long)g_sw_timer_hits
        );
        uart_puts(buf);
    }

    /* Keep EXTI0 armed and continuously update live mailbox counts on WFI wakeups */
    for (;;) {
        update_live_mailbox();
        __WFI();
    }
}

int main(void) {
    HAL_Init();
    SystemClock_Config();

    run_stage0();
    run_stage1();

    /* Prepare FreeRTOS primitives and tasks */
    g_queue    = xQueueCreate(8, sizeof(uint32_t));
    g_bin_sem  = xSemaphoreCreateBinary();
    g_mutex    = xSemaphoreCreateMutex();
    g_done_sem = xSemaphoreCreateBinary();
    g_sw_timer = xTimerCreate("sw_tmr", pdMS_TO_TICKS(2), pdTRUE, NULL, sw_timer_cb);

    xTaskCreate(task_preempt_high,   "preempt", 128, NULL, 4, NULL);
    xTaskCreate(task_float_a,        "flt_a",   256, NULL, 2, NULL);
    xTaskCreate(task_float_b,        "flt_b",   256, NULL, 2, NULL);
    xTaskCreate(task_queue_consumer, "q_cons",  256, NULL, 2, NULL);
    xTaskCreate(task_coordinator,    "coord",   512, NULL, 3, NULL);

    /* Ensure scheduler starts cleanly with initial mailbox marker */
    write_mailbox(0xB007411CUL, g_stage_mask, g_fail_mask, 0UL);
    vTaskStartScheduler();

    /* Should never reach here */
    g_fail_mask |= FAIL_RTOS_ASSERT;
    update_live_mailbox();
    for (;;) {
        __WFI();
    }
}
