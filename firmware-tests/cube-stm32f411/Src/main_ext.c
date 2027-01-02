#include "stm32f4xx_hal.h"
#include <stdint.h>
#include <stdio.h>
#include <string.h>

/* Fixed SRAM result mailbox at top 256 bytes of 128 KB SRAM (0x2001FF00..0x20020000) */
#define MAILBOX_ADDR       ((volatile uint32_t *)0x2001FF00U)
#define MAILBOX_PASS_MAGIC 0xCAFE0411U

/* Per-stage failure bits */
#define FAIL_UART_DMA_RX   (1U << 0)
#define FAIL_DMA_CIRC      (1U << 1)
#define FAIL_SPI16_DMA     (1U << 2)
#define FAIL_I2C_MEM       (1U << 3)
#define FAIL_I2C_NACK      (1U << 4)
#define FAIL_TIM_PWM       (1U << 5)
#define FAIL_ADC_CONT_DMA  (1U << 6)
#define FAIL_PWR_SLEEP     (1U << 7)
#define FAIL_BITBAND       (1U << 8)

/* HAL handles (extern'd by stm32f4xx_it_ext.c) */
UART_HandleTypeDef huart1;
SPI_HandleTypeDef  hspi1;
I2C_HandleTypeDef  hi2c2;
TIM_HandleTypeDef  htim2;
ADC_HandleTypeDef  hadc1;
DMA_HandleTypeDef  hdma_usart1_rx;
DMA_HandleTypeDef  hdma_circ;
DMA_HandleTypeDef  hdma_spi1_rx;
DMA_HandleTypeDef  hdma_spi1_tx;
DMA_HandleTypeDef  hdma_adc1;

/* Shared IRQ & diagnostic state */
volatile uint32_t g_exti0_count = 0U;
static volatile uint32_t s_tim2_count = 0U;
static volatile uint32_t s_uart_rx_dma_done = 0U;
static volatile uint32_t s_circ_ht_count = 0U;
static volatile uint32_t s_circ_tc_count = 0U;
static volatile uint32_t s_circ_err = 0U;
static volatile uint32_t s_spi_dma_done = 0U;
static volatile uint32_t s_spi_dma_err = 0U;
static volatile uint32_t s_adc_dma_ht = 0U;
static volatile uint32_t s_adc_dma_tc = 0U;
static volatile uint32_t s_adc_dma_err = 0U;
static volatile uint32_t s_bb_word = 0U;

static volatile uint32_t s_fail_mask = 0U;
static volatile uint32_t s_ccr1_val = 0U;
static volatile uint32_t s_adc_sample = 0U;
static volatile uint32_t s_wake_delta = 0U;
static HAL_StatusTypeDef s_i2c_mem_st = HAL_ERROR;
static HAL_StatusTypeDef s_i2c_nack_st = HAL_ERROR;
static uint8_t s_uart_rx_buf[4];
static uint8_t s_i2c_mem_buf[4];
static uint16_t s_spi_tx_poll[2] = {0x1234U, 0xA55AU};
static uint16_t s_spi_rx_poll[2];
static uint16_t s_spi_tx_dma[2] = {0x1234U, 0xA55AU};
static uint16_t s_spi_rx_dma[2];

/* DMA circular test buffers (8 words) */
static const uint32_t s_circ_src[8] = {
    0x11110001U, 0x22220002U, 0x33330003U, 0x44440004U,
    0x55550005U, 0x66660006U, 0x77770007U, 0x88880008U
};
static uint32_t s_circ_dst[8];

/* ADC1 DMA buffer (4 samples, word-aligned for HAL_ADC_Start_DMA API) */
static uint32_t s_adc_buf[4];

void fault_record_mailbox(uint32_t magic, uint32_t info)
{
    MAILBOX_ADDR[0] = magic;
    MAILBOX_ADDR[1] = info;
    MAILBOX_ADDR[2] = (s_tim2_count << 16) | (g_exti0_count & 0xFFFFU);
    MAILBOX_ADDR[3] = (s_adc_sample << 16) | ((s_circ_tc_count & 0xFFU) << 8) | (s_circ_ht_count & 0xFFU);
}

static void update_mailbox(void)
{
    uint32_t fail = s_fail_mask;
    uint32_t magic = (fail == 0U) ? MAILBOX_PASS_MAGIC : (0xDEAD0000U | (fail & 0xFFFFU));
    MAILBOX_ADDR[0] = magic;
    MAILBOX_ADDR[1] = fail;
    MAILBOX_ADDR[2] = (s_tim2_count << 16) | (g_exti0_count & 0xFFFFU);
    MAILBOX_ADDR[3] = (s_adc_sample << 16) | ((s_circ_tc_count & 0xFFU) << 8) | (s_circ_ht_count & 0xFFU);
}

static void uart_puts(const char *s)
{
    HAL_UART_Transmit(&huart1, (const uint8_t *)s, (uint16_t)strlen(s), 200U);
}

/* HAL callbacks */
void HAL_UART_RxCpltCallback(UART_HandleTypeDef *huart)
{
    if (huart->Instance == USART1) {
        s_uart_rx_dma_done = 1U;
    }
}

void HAL_SPI_TxRxCpltCallback(SPI_HandleTypeDef *hspi)
{
    if (hspi->Instance == SPI1) {
        s_spi_dma_done = 1U;
    }
}

void HAL_SPI_ErrorCallback(SPI_HandleTypeDef *hspi)
{
    if (hspi->Instance == SPI1) {
        s_spi_dma_err = 1U;
    }
}

void HAL_TIM_PeriodElapsedCallback(TIM_HandleTypeDef *htim)
{
    if (htim->Instance == TIM2) {
        s_tim2_count++;
    }
}

void HAL_ADC_ConvHalfCpltCallback(ADC_HandleTypeDef *hadc)
{
    if (hadc->Instance == ADC1) {
        s_adc_dma_ht++;
        if (s_adc_dma_ht >= 4U && hadc->DMA_Handle != NULL) {
            (void)HAL_DMA_Abort_IT(hadc->DMA_Handle);
        }
    }
}

void HAL_ADC_ConvCpltCallback(ADC_HandleTypeDef *hadc)
{
    if (hadc->Instance == ADC1) {
        s_adc_dma_tc++;
        if (hadc->DMA_Handle != NULL) {
            (void)HAL_DMA_Abort_IT(hadc->DMA_Handle);
        }
    }
}

void HAL_ADC_ErrorCallback(ADC_HandleTypeDef *hadc)
{
    if (hadc->Instance == ADC1) {
        s_adc_dma_err = 1U;
    }
}

static void dma_circ_half(DMA_HandleTypeDef *hdma)
{
    s_circ_ht_count++;
    if (s_circ_ht_count >= 4U) {
        (void)HAL_DMA_Abort_IT(hdma);
    }
}

static void dma_circ_cplt(DMA_HandleTypeDef *hdma)
{
    s_circ_tc_count++;
    if (s_circ_tc_count >= 2U) {
        (void)HAL_DMA_Abort_IT(hdma);
    }
}

static void dma_circ_error(DMA_HandleTypeDef *hdma)
{
    (void)hdma;
    s_circ_err = 1U;
}

/* HSE 8 MHz -> PLL: PLLM=4, PLLN=200, PLLP=4, PLLQ=8 -> SYSCLK=100 MHz */
static void system_clock_config_100mhz(void)
{
    RCC_OscInitTypeDef osc = {0};
    RCC_ClkInitTypeDef clk = {0};

    __HAL_RCC_PWR_CLK_ENABLE();
    __HAL_PWR_VOLTAGESCALING_CONFIG(PWR_REGULATOR_VOLTAGE_SCALE1);

    osc.OscillatorType = RCC_OSCILLATORTYPE_HSE;
    osc.HSEState = RCC_HSE_ON;
    osc.PLL.PLLState = RCC_PLL_ON;
    osc.PLL.PLLSource = RCC_PLLSOURCE_HSE;
    osc.PLL.PLLM = 4;
    osc.PLL.PLLN = 200;
    osc.PLL.PLLP = RCC_PLLP_DIV4;
    osc.PLL.PLLQ = 8;
    (void)HAL_RCC_OscConfig(&osc);

    clk.ClockType = RCC_CLOCKTYPE_SYSCLK | RCC_CLOCKTYPE_HCLK |
                    RCC_CLOCKTYPE_PCLK1  | RCC_CLOCKTYPE_PCLK2;
    clk.SYSCLKSource = RCC_SYSCLKSOURCE_PLLCLK;
    clk.AHBCLKDivider = RCC_SYSCLK_DIV1;  /* 100 MHz */
    clk.APB1CLKDivider = RCC_HCLK_DIV2;   /* 50 MHz (TIM2CLK = 100 MHz) */
    clk.APB2CLKDivider = RCC_HCLK_DIV1;   /* 100 MHz */
    (void)HAL_RCC_ClockConfig(&clk, FLASH_LATENCY_3);

    SystemCoreClockUpdate();
    HAL_InitTick(TICK_INT_PRIORITY);
}

static void init_gpio(void)
{
    __HAL_RCC_SYSCFG_CLK_ENABLE();
    __HAL_RCC_GPIOA_CLK_ENABLE();
    __HAL_RCC_GPIOB_CLK_ENABLE();

    GPIO_InitTypeDef gpio = {0};

    /* USART1: PA9 TX, PA10 RX (AF7) */
    gpio.Pin = GPIO_PIN_9 | GPIO_PIN_10;
    gpio.Mode = GPIO_MODE_AF_PP;
    gpio.Pull = GPIO_PULLUP;
    gpio.Speed = GPIO_SPEED_FREQ_VERY_HIGH;
    gpio.Alternate = GPIO_AF7_USART1;
    HAL_GPIO_Init(GPIOA, &gpio);

    /* SPI1: PA5 SCK, PA6 MISO, PA7 MOSI (AF5) */
    gpio.Pin = GPIO_PIN_5 | GPIO_PIN_6 | GPIO_PIN_7;
    gpio.Mode = GPIO_MODE_AF_PP;
    gpio.Pull = GPIO_NOPULL;
    gpio.Speed = GPIO_SPEED_FREQ_VERY_HIGH;
    gpio.Alternate = GPIO_AF5_SPI1;
    HAL_GPIO_Init(GPIOA, &gpio);

    /* I2C2: PB10 SCL (AF4), PB3 SDA (AF9) — STM32F411CE UFQFPN48 datasheet Table 9 */
    gpio.Pin = GPIO_PIN_10;
    gpio.Mode = GPIO_MODE_AF_OD;
    gpio.Pull = GPIO_PULLUP;
    gpio.Speed = GPIO_SPEED_FREQ_VERY_HIGH;
    gpio.Alternate = GPIO_AF4_I2C2;
    HAL_GPIO_Init(GPIOB, &gpio);

    gpio.Pin = GPIO_PIN_3;
    gpio.Mode = GPIO_MODE_AF_OD;
    gpio.Pull = GPIO_PULLUP;
    gpio.Speed = GPIO_SPEED_FREQ_VERY_HIGH;
    gpio.Alternate = GPIO_AF9_I2C2;
    HAL_GPIO_Init(GPIOB, &gpio);

    /* PA0: EXTI0 rising-edge interrupt (leave armed for PWR wake & post-run --exti 0:rising) */
    gpio.Pin = GPIO_PIN_0;
    gpio.Mode = GPIO_MODE_IT_RISING;
    gpio.Pull = GPIO_NOPULL;
    gpio.Alternate = 0;
    HAL_GPIO_Init(GPIOA, &gpio);
    HAL_NVIC_SetPriority(EXTI0_IRQn, 5U, 0U);
    HAL_NVIC_EnableIRQ(EXTI0_IRQn);
}

static void init_usart1_and_dma(void)
{
    __HAL_RCC_USART1_CLK_ENABLE();
    __HAL_RCC_DMA2_CLK_ENABLE();

    huart1.Instance = USART1;
    huart1.Init.BaudRate = 115200U;
    huart1.Init.WordLength = UART_WORDLENGTH_8B;
    huart1.Init.StopBits = UART_STOPBITS_1;
    huart1.Init.Parity = UART_PARITY_NONE;
    huart1.Init.Mode = UART_MODE_TX_RX;
    huart1.Init.HwFlowCtl = UART_HWCONTROL_NONE;
    huart1.Init.OverSampling = UART_OVERSAMPLING_16;
    (void)HAL_UART_Init(&huart1);

    /* USART1_RX -> DMA2 Stream 2 Channel 4 (RM0383 Table 28) */
    hdma_usart1_rx.Instance = DMA2_Stream2;
    hdma_usart1_rx.Init.Channel = DMA_CHANNEL_4;
    hdma_usart1_rx.Init.Direction = DMA_PERIPH_TO_MEMORY;
    hdma_usart1_rx.Init.PeriphInc = DMA_PINC_DISABLE;
    hdma_usart1_rx.Init.MemInc = DMA_MINC_ENABLE;
    hdma_usart1_rx.Init.PeriphDataAlignment = DMA_PDATAALIGN_BYTE;
    hdma_usart1_rx.Init.MemDataAlignment = DMA_MDATAALIGN_BYTE;
    hdma_usart1_rx.Init.Mode = DMA_NORMAL;
    hdma_usart1_rx.Init.Priority = DMA_PRIORITY_HIGH;
    hdma_usart1_rx.Init.FIFOMode = DMA_FIFOMODE_DISABLE;
    (void)HAL_DMA_Init(&hdma_usart1_rx);
    __HAL_LINKDMA(&huart1, hdmarx, hdma_usart1_rx);

    HAL_NVIC_SetPriority(DMA2_Stream2_IRQn, 5U, 0U);
    HAL_NVIC_EnableIRQ(DMA2_Stream2_IRQn);
    HAL_NVIC_SetPriority(USART1_IRQn, 5U, 0U);
    HAL_NVIC_EnableIRQ(USART1_IRQn);
}

static uint32_t test_sram_bitband(void)
{
    // ARMv7-M ARM §B2.2 / RM0383 §2.2.5: SRAM bit-band alias formula
    // bit_word_addr = 0x22000000 + (byte_offset * 32) + (bit_number * 4)
    s_bb_word = 0U;
    uint32_t addr = (uint32_t)(uintptr_t)&s_bb_word;
    if (addr < 0x20000000U || addr >= 0x20100000U) {
        return FAIL_BITBAND;
    }
    uint32_t byte_off = addr - 0x20000000U;
    volatile uint32_t *alias_bit5  = (volatile uint32_t *)(0x22000000U + (byte_off * 32U) + (5U * 4U));
    volatile uint32_t *alias_bit17 = (volatile uint32_t *)(0x22000000U + (byte_off * 32U) + (17U * 4U));
    *alias_bit5 = 1U;
    *alias_bit17 = 1U;
    if (s_bb_word != ((1U << 5) | (1U << 17))) {
        return FAIL_BITBAND;
    }
    *alias_bit5 = 0U;
    if (s_bb_word != (1U << 17) || *alias_bit17 != 1U || *alias_bit5 != 0U) {
        return FAIL_BITBAND;
    }
    return 0U;
}

static uint32_t test_uart_dma_rx(void)
{
    memset(s_uart_rx_buf, 0, sizeof(s_uart_rx_buf));
    s_uart_rx_dma_done = 0U;

    if (HAL_UART_Receive_DMA(&huart1, s_uart_rx_buf, 4U) != HAL_OK) {
        return FAIL_UART_DMA_RX;
    }
    uint32_t t0 = HAL_GetTick();
    while (!s_uart_rx_dma_done && (HAL_GetTick() - t0) < 50U) {
        __NOP();
    }
    if (!s_uart_rx_dma_done || memcmp(s_uart_rx_buf, "ABCD", 4U) != 0) {
        return FAIL_UART_DMA_RX;
    }
    return 0U;
}

/* Note: STM32F4 HAL_DMA_Init does not reject M2M + DMA_CIRCULAR when USE_FULL_ASSERT
 * is disabled, though RM0383 §9.3.10 notes circular mode is disallowed with M2M on
 * real silicon. We verify whether DMA2 Stream 1 generates HT+TC interrupts and wraps. */
static uint32_t test_dma_circular(void)
{
    memset(s_circ_dst, 0, sizeof(s_circ_dst));
    s_circ_ht_count = 0U;
    s_circ_tc_count = 0U;
    s_circ_err = 0U;

    hdma_circ.Instance = DMA2_Stream1;
    hdma_circ.Init.Channel = DMA_CHANNEL_0;
    hdma_circ.Init.Direction = DMA_MEMORY_TO_MEMORY;
    hdma_circ.Init.PeriphInc = DMA_PINC_ENABLE;
    hdma_circ.Init.MemInc = DMA_MINC_ENABLE;
    hdma_circ.Init.PeriphDataAlignment = DMA_PDATAALIGN_WORD;
    hdma_circ.Init.MemDataAlignment = DMA_MDATAALIGN_WORD;
    hdma_circ.Init.Mode = DMA_CIRCULAR;
    hdma_circ.Init.Priority = DMA_PRIORITY_HIGH;
    hdma_circ.Init.FIFOMode = DMA_FIFOMODE_DISABLE;
    hdma_circ.XferHalfCpltCallback = dma_circ_half;
    hdma_circ.XferCpltCallback = dma_circ_cplt;
    hdma_circ.XferErrorCallback = dma_circ_error;

    if (HAL_DMA_Init(&hdma_circ) != HAL_OK) {
        return FAIL_DMA_CIRC;
    }
    HAL_NVIC_SetPriority(DMA2_Stream1_IRQn, 5U, 0U);
    HAL_NVIC_EnableIRQ(DMA2_Stream1_IRQn);

    if (HAL_DMA_Start_IT(&hdma_circ, (uint32_t)(uintptr_t)s_circ_src,
                         (uint32_t)(uintptr_t)s_circ_dst, 8U) != HAL_OK) {
        return FAIL_DMA_CIRC;
    }

    uint32_t t0 = HAL_GetTick();
    while (s_circ_tc_count < 2U && !s_circ_err && (HAL_GetTick() - t0) < 20U) {
        __NOP();
    }
    (void)HAL_DMA_Abort(&hdma_circ);

    if (s_circ_err || s_circ_ht_count < 1U || s_circ_tc_count < 2U ||
        memcmp(s_circ_src, s_circ_dst, sizeof(s_circ_src)) != 0) {
        return FAIL_DMA_CIRC;
    }
    return 0U;
}

static uint32_t test_spi16_dma(void)
{
    __HAL_RCC_SPI1_CLK_ENABLE();

    hspi1.Instance = SPI1;
    hspi1.Init.Mode = SPI_MODE_MASTER;
    hspi1.Init.Direction = SPI_DIRECTION_2LINES;
    hspi1.Init.DataSize = SPI_DATASIZE_16BIT;
    hspi1.Init.CLKPolarity = SPI_POLARITY_LOW;
    hspi1.Init.CLKPhase = SPI_PHASE_1EDGE;
    hspi1.Init.NSS = SPI_NSS_SOFT;
    hspi1.Init.BaudRatePrescaler = SPI_BAUDRATEPRESCALER_16;
    hspi1.Init.FirstBit = SPI_FIRSTBIT_MSB;
    hspi1.Init.TIMode = SPI_TIMODE_DISABLE;
    hspi1.Init.CRCCalculation = SPI_CRCCALCULATION_DISABLE;
    hspi1.Init.CRCPolynomial = 10U;
    if (HAL_SPI_Init(&hspi1) != HAL_OK) {
        return FAIL_SPI16_DMA;
    }

    /* 1. Polling 16-bit full-duplex loopback (XOR 0xFF per byte) */
    memset(s_spi_rx_poll, 0, sizeof(s_spi_rx_poll));
    if (HAL_SPI_TransmitReceive(&hspi1, (uint8_t *)s_spi_tx_poll,
                                (uint8_t *)s_spi_rx_poll, 2U, 100U) != HAL_OK ||
        s_spi_rx_poll[0] != 0xEDCBU || s_spi_rx_poll[1] != 0x5AA5U) {
        return FAIL_SPI16_DMA;
    }

    /* 2. DMA 16-bit full-duplex loopback: SPI1_RX=DMA2_S0_C3, SPI1_TX=DMA2_S3_C3 (RM0383 Table 28) */
    hdma_spi1_rx.Instance = DMA2_Stream0;
    hdma_spi1_rx.Init.Channel = DMA_CHANNEL_3;
    hdma_spi1_rx.Init.Direction = DMA_PERIPH_TO_MEMORY;
    hdma_spi1_rx.Init.PeriphInc = DMA_PINC_DISABLE;
    hdma_spi1_rx.Init.MemInc = DMA_MINC_ENABLE;
    hdma_spi1_rx.Init.PeriphDataAlignment = DMA_PDATAALIGN_HALFWORD;
    hdma_spi1_rx.Init.MemDataAlignment = DMA_MDATAALIGN_HALFWORD;
    hdma_spi1_rx.Init.Mode = DMA_NORMAL;
    hdma_spi1_rx.Init.Priority = DMA_PRIORITY_HIGH;
    hdma_spi1_rx.Init.FIFOMode = DMA_FIFOMODE_DISABLE;
    if (HAL_DMA_Init(&hdma_spi1_rx) != HAL_OK) {
        return FAIL_SPI16_DMA;
    }
    __HAL_LINKDMA(&hspi1, hdmarx, hdma_spi1_rx);

    hdma_spi1_tx.Instance = DMA2_Stream3;
    hdma_spi1_tx.Init.Channel = DMA_CHANNEL_3;
    hdma_spi1_tx.Init.Direction = DMA_MEMORY_TO_PERIPH;
    hdma_spi1_tx.Init.PeriphInc = DMA_PINC_DISABLE;
    hdma_spi1_tx.Init.MemInc = DMA_MINC_ENABLE;
    hdma_spi1_tx.Init.PeriphDataAlignment = DMA_PDATAALIGN_HALFWORD;
    hdma_spi1_tx.Init.MemDataAlignment = DMA_MDATAALIGN_HALFWORD;
    hdma_spi1_tx.Init.Mode = DMA_NORMAL;
    hdma_spi1_tx.Init.Priority = DMA_PRIORITY_MEDIUM;
    hdma_spi1_tx.Init.FIFOMode = DMA_FIFOMODE_DISABLE;
    if (HAL_DMA_Init(&hdma_spi1_tx) != HAL_OK) {
        return FAIL_SPI16_DMA;
    }
    __HAL_LINKDMA(&hspi1, hdmatx, hdma_spi1_tx);

    HAL_NVIC_SetPriority(DMA2_Stream0_IRQn, 5U, 0U);
    HAL_NVIC_EnableIRQ(DMA2_Stream0_IRQn);
    HAL_NVIC_SetPriority(DMA2_Stream3_IRQn, 5U, 0U);
    HAL_NVIC_EnableIRQ(DMA2_Stream3_IRQn);
    HAL_NVIC_SetPriority(SPI1_IRQn, 5U, 0U);
    HAL_NVIC_EnableIRQ(SPI1_IRQn);

    memset(s_spi_rx_dma, 0, sizeof(s_spi_rx_dma));
    s_spi_dma_done = 0U;
    s_spi_dma_err = 0U;
    if (HAL_SPI_TransmitReceive_DMA(&hspi1, (uint8_t *)s_spi_tx_dma,
                                    (uint8_t *)s_spi_rx_dma, 2U) != HAL_OK) {
        return FAIL_SPI16_DMA;
    }
    uint32_t t0 = HAL_GetTick();
    while (!s_spi_dma_done && !s_spi_dma_err && (HAL_GetTick() - t0) < 50U) {
        __NOP();
    }
    if (!s_spi_dma_done || s_spi_dma_err ||
        s_spi_rx_dma[0] != 0xEDCBU || s_spi_rx_dma[1] != 0x5AA5U) {
        return FAIL_SPI16_DMA;
    }
    return 0U;
}

static uint32_t test_i2c2_mem_and_nack(void)
{
    uint32_t fail = 0U;
    __HAL_RCC_I2C2_CLK_ENABLE();

    hi2c2.Instance = I2C2;
    hi2c2.Init.ClockSpeed = 100000U;
    hi2c2.Init.DutyCycle = I2C_DUTYCYCLE_2;
    hi2c2.Init.OwnAddress1 = 0U;
    hi2c2.Init.AddressingMode = I2C_ADDRESSINGMODE_7BIT;
    hi2c2.Init.DualAddressMode = I2C_DUALADDRESS_DISABLE;
    hi2c2.Init.OwnAddress2 = 0U;
    hi2c2.Init.GeneralCallMode = I2C_GENERALCALL_DISABLE;
    hi2c2.Init.NoStretchMode = I2C_NOSTRETCH_DISABLE;
    if (HAL_I2C_Init(&hi2c2) != HAL_OK) {
        return FAIL_I2C_MEM | FAIL_I2C_NACK;
    }

    memset(s_i2c_mem_buf, 0, sizeof(s_i2c_mem_buf));
    s_i2c_mem_st = HAL_I2C_Mem_Read(&hi2c2, (0x50U << 1), 0x00U,
                                    I2C_MEMADD_SIZE_8BIT, s_i2c_mem_buf, 4U, 50U);
    if (s_i2c_mem_st != HAL_OK ||
        s_i2c_mem_buf[0] != 0x11U || s_i2c_mem_buf[1] != 0x22U ||
        s_i2c_mem_buf[2] != 0x33U || s_i2c_mem_buf[3] != 0x44U) {
        fail |= FAIL_I2C_MEM;
    }

    s_i2c_nack_st = HAL_I2C_IsDeviceReady(&hi2c2, (0x55U << 1), 1U, 20U);
    if (s_i2c_nack_st == HAL_OK) {
        fail |= FAIL_I2C_NACK;
    }
    return fail;
}

static uint32_t test_tim2_pwm(void)
{
    __HAL_RCC_TIM2_CLK_ENABLE();

    htim2.Instance = TIM2;
    htim2.Init.Prescaler = 99U;   /* TIM2CLK = 100 MHz -> 1 MHz */
    htim2.Init.CounterMode = TIM_COUNTERMODE_UP;
    htim2.Init.Period = 999U;     /* 1 ms period (1 kHz PWM) */
    htim2.Init.ClockDivision = TIM_CLOCKDIVISION_DIV1;
    htim2.Init.AutoReloadPreload = TIM_AUTORELOAD_PRELOAD_DISABLE;
    if (HAL_TIM_PWM_Init(&htim2) != HAL_OK) {
        return FAIL_TIM_PWM;
    }

    TIM_OC_InitTypeDef oc = {0};
    oc.OCMode = TIM_OCMODE_PWM1;
    oc.Pulse = (htim2.Init.Period + 1U) / 2U; /* 50% duty = 500 */
    oc.OCPolarity = TIM_OCPOLARITY_HIGH;
    oc.OCFastMode = TIM_OCFAST_DISABLE;
    if (HAL_TIM_PWM_ConfigChannel(&htim2, &oc, TIM_CHANNEL_1) != HAL_OK) {
        return FAIL_TIM_PWM;
    }

    s_tim2_count = 0U;
    HAL_NVIC_SetPriority(TIM2_IRQn, 5U, 0U);
    HAL_NVIC_EnableIRQ(TIM2_IRQn);

    if (HAL_TIM_PWM_Start(&htim2, TIM_CHANNEL_1) != HAL_OK ||
        HAL_TIM_Base_Start_IT(&htim2) != HAL_OK) {
        return FAIL_TIM_PWM;
    }

    s_ccr1_val = __HAL_TIM_GET_COMPARE(&htim2, TIM_CHANNEL_1);
    uint32_t t0 = HAL_GetTick();
    while (s_tim2_count < 2U && (HAL_GetTick() - t0) < 25U) {
        __NOP();
    }
    if (s_ccr1_val != 500U || s_tim2_count < 2U) {
        return FAIL_TIM_PWM;
    }
    return 0U;
}

static uint32_t test_adc_cont_dma(void)
{
    __HAL_RCC_ADC1_CLK_ENABLE();
    memset(s_adc_buf, 0, sizeof(s_adc_buf));
    s_adc_dma_tc = 0U;
    s_adc_dma_err = 0U;
    s_adc_sample = 0U;

    /* ADC1 -> DMA2 Stream 4 Channel 0 (RM0383 Table 28) */
    hdma_adc1.Instance = DMA2_Stream4;
    hdma_adc1.Init.Channel = DMA_CHANNEL_0;
    hdma_adc1.Init.Direction = DMA_PERIPH_TO_MEMORY;
    hdma_adc1.Init.PeriphInc = DMA_PINC_DISABLE;
    hdma_adc1.Init.MemInc = DMA_MINC_ENABLE;
    hdma_adc1.Init.PeriphDataAlignment = DMA_PDATAALIGN_WORD;
    hdma_adc1.Init.MemDataAlignment = DMA_MDATAALIGN_WORD;
    hdma_adc1.Init.Mode = DMA_CIRCULAR;
    hdma_adc1.Init.Priority = DMA_PRIORITY_HIGH;
    hdma_adc1.Init.FIFOMode = DMA_FIFOMODE_DISABLE;
    if (HAL_DMA_Init(&hdma_adc1) != HAL_OK) {
        return FAIL_ADC_CONT_DMA;
    }
    __HAL_LINKDMA(&hadc1, DMA_Handle, hdma_adc1);
    HAL_NVIC_SetPriority(DMA2_Stream4_IRQn, 5U, 0U);
    HAL_NVIC_EnableIRQ(DMA2_Stream4_IRQn);
    HAL_NVIC_SetPriority(ADC_IRQn, 5U, 0U);
    HAL_NVIC_EnableIRQ(ADC_IRQn);

    hadc1.Instance = ADC1;
    hadc1.Init.ClockPrescaler = ADC_CLOCK_SYNC_PCLK_DIV4;
    hadc1.Init.Resolution = ADC_RESOLUTION_12B;
    hadc1.Init.ScanConvMode = DISABLE;
    hadc1.Init.ContinuousConvMode = ENABLE;
    hadc1.Init.DiscontinuousConvMode = DISABLE;
    hadc1.Init.ExternalTrigConvEdge = ADC_EXTERNALTRIGCONVEDGE_NONE;
    hadc1.Init.ExternalTrigConv = ADC_SOFTWARE_START;
    hadc1.Init.DataAlign = ADC_DATAALIGN_RIGHT;
    hadc1.Init.NbrOfConversion = 1U;
    hadc1.Init.DMAContinuousRequests = ENABLE;
    hadc1.Init.EOCSelection = ADC_EOC_SINGLE_CONV;
    if (HAL_ADC_Init(&hadc1) != HAL_OK) {
        return FAIL_ADC_CONT_DMA;
    }

    ADC_ChannelConfTypeDef ch = {0};
    ch.Channel = ADC_CHANNEL_1;
    ch.Rank = 1U;
    ch.SamplingTime = ADC_SAMPLETIME_15CYCLES;
    if (HAL_ADC_ConfigChannel(&hadc1, &ch) != HAL_OK) {
        return FAIL_ADC_CONT_DMA;
    }

    if (HAL_ADC_Start_DMA(&hadc1, s_adc_buf, 4U) != HAL_OK) {
        return FAIL_ADC_CONT_DMA;
    }

    uint32_t t0 = HAL_GetTick();
    while (s_adc_dma_tc < 1U && !s_adc_dma_err && (HAL_GetTick() - t0) < 30U) {
        __NOP();
    }
    (void)HAL_ADC_Stop_DMA(&hadc1);

    s_adc_sample = s_adc_buf[0] & 0xFFFFU;
    if (s_adc_dma_err || s_adc_dma_tc < 1U) {
        return FAIL_ADC_CONT_DMA;
    }
    for (uint32_t i = 0U; i < 4U; i++) {
        if ((s_adc_buf[i] & 0xFFFFU) != 2048U) {
            return FAIL_ADC_CONT_DMA;
        }
    }
    return 0U;
}

static uint32_t test_pwr_sleep(void)
{
    uint32_t before = s_tim2_count;
    HAL_SuspendTick();
    HAL_PWR_EnterSLEEPMode(PWR_MAINREGULATOR_ON, PWR_SLEEPENTRY_WFI);
    HAL_ResumeTick();
    s_wake_delta = s_tim2_count - before;
    if (s_wake_delta < 1U) {
        return FAIL_PWR_SLEEP;
    }
    return 0U;
}

int main(void)
{
    HAL_Init();
    system_clock_config_100mhz();
    init_gpio();
    init_usart1_and_dma();

    uint32_t fail = 0U;
    fail |= test_sram_bitband();
    fail |= test_uart_dma_rx();
    fail |= test_dma_circular();
    fail |= test_spi16_dma();
    fail |= test_i2c2_mem_and_nack();
    fail |= test_tim2_pwm();
    fail |= test_adc_cont_dma();
    fail |= test_pwr_sleep();

    s_fail_mask = fail;
    update_mailbox();

    char buf[240];
    if (fail == 0U) {
        snprintf(buf, sizeof(buf),
                 "CUBE_F411_EXT:UART_DMARX=OK:DMA_CIRC=OK:SPI16_DMA=OK:"
                 "I2C_MEM=OK:I2C_NACK=OK:TIM_PWM=OK:ADC_CDMA=OK:PWR_SLEEP=OK:BITBAND=OK:"
                 "TIM=%lu:CCR=%lu:ADC=%lu:WAKE=%lu:ALL_PASS\n",
                 (unsigned long)s_tim2_count,
                 (unsigned long)s_ccr1_val,
                 (unsigned long)s_adc_sample,
                 (unsigned long)s_wake_delta);
    } else {
        snprintf(buf, sizeof(buf),
                 "CUBE_F411_EXT:URX=%lu:CHT=%lu,CTC=%lu,CE=%lu:"
                 "SP=%04X/%04X:SD=%04X/%04X,SDONE=%lu,SERR=%lu:"
                 "I2CM=%d(%02X%02X%02X%02X):I2CN=%d:"
                 "CCR=%lu,TIM=%lu:ADC=%lu,ATC=%lu,AE=%lu:WAKE=%lu:FAIL=0x%04lX\n",
                 (unsigned long)s_uart_rx_dma_done,
                 (unsigned long)s_circ_ht_count,
                 (unsigned long)s_circ_tc_count,
                 (unsigned long)s_circ_err,
                 (unsigned int)s_spi_rx_poll[0], (unsigned int)s_spi_rx_poll[1],
                 (unsigned int)s_spi_rx_dma[0], (unsigned int)s_spi_rx_dma[1],
                 (unsigned long)s_spi_dma_done, (unsigned long)s_spi_dma_err,
                 (int)s_i2c_mem_st,
                 s_i2c_mem_buf[0], s_i2c_mem_buf[1], s_i2c_mem_buf[2], s_i2c_mem_buf[3],
                 (int)s_i2c_nack_st,
                 (unsigned long)s_ccr1_val,
                 (unsigned long)s_tim2_count,
                 (unsigned long)s_adc_sample,
                 (unsigned long)s_adc_dma_tc,
                 (unsigned long)s_adc_dma_err,
                 (unsigned long)s_wake_delta,
                 (unsigned long)fail);
    }
    uart_puts(buf);

    /* Park in WFI with EXTI0 armed for post-run --exti 0:rising */
    for (;;) {
        update_mailbox();
        __WFI();
    }
}
