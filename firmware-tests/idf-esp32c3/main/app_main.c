#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "driver/gpio.h"
#include "driver/gptimer.h"
#include "driver/i2c_master.h"
#include "driver/spi_master.h"
#include "driver/uart.h"
#include "esp_mac.h"
#include "esp_random.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/queue.h"
#include "freertos/semphr.h"
#include "freertos/task.h"

#define MAILBOX_BASE ((volatile uint32_t *)0x50001F00U)
#define PASS_CODE    0xCAFE1D03U

static volatile uint32_t s_gptimer_ticks = 0;

static void mailbox_stage(uint32_t mask)
{
    MAILBOX_BASE[1] = mask;
}

static void mailbox_finish(uint32_t fail_mask)
{
    MAILBOX_BASE[0] = (fail_mask == 0) ? PASS_CODE : (0xDEAD0000U | (fail_mask & 0xFFFFU));
    MAILBOX_BASE[2] = fail_mask;
}

static bool IRAM_ATTR gptimer_on_alarm(
    gptimer_handle_t timer,
    const gptimer_alarm_event_data_t *edata,
    void *user_ctx)
{
    (void)timer;
    (void)edata;
    (void)user_ctx;
    s_gptimer_ticks++;
    return false;
}

typedef struct {
    QueueHandle_t q;
    SemaphoreHandle_t done;
    uint32_t rx_sum;
    uint32_t rx_count;
} queue_ctx_t;

static void consumer_task(void *arg)
{
    queue_ctx_t *ctx = (queue_ctx_t *)arg;
    for (int i = 0; i < 8; i++) {
        uint32_t v = 0;
        if (xQueueReceive(ctx->q, &v, pdMS_TO_TICKS(100)) == pdTRUE) {
            ctx->rx_sum += v;
            ctx->rx_count++;
        }
    }
    xSemaphoreGive(ctx->done);
    vTaskDelete(NULL);
}

void app_main(void)
{
    uint32_t fail = 0;
    uint32_t stages = 0;
    MAILBOX_BASE[0] = 0xB00700C3U;
    mailbox_stage(0);

    printf("IDF_C3:BOOT\n");
    fflush(stdout);

    /* Stage 0: heap + timer + vTaskDelay */
    uint8_t *buf = (uint8_t *)malloc(256);
    if (buf == NULL) {
        fail |= (1U << 0);
    } else {
        memset(buf, 0x5A, 256);
        for (int i = 0; i < 256; i++) {
            if (buf[i] != 0x5A) {
                fail |= (1U << 0);
                break;
            }
        }
        free(buf);
    }
    int64_t t0 = esp_timer_get_time();
    vTaskDelay(pdMS_TO_TICKS(5));
    int64_t elapsed_us = esp_timer_get_time() - t0;
    if (elapsed_us < 1000) {
        fail |= (1U << 1);
    }
    stages |= (1U << 0);
    mailbox_stage(stages);
    printf("IDF_C3:STAGE0:US=%lld\n", (long long)elapsed_us);
    fflush(stdout);

    /* Stage 1a: GPIO output toggle + input read */
    gpio_config_t io_out = {
        .pin_bit_mask = (1ULL << GPIO_NUM_8),
        .mode = GPIO_MODE_OUTPUT,
        .pull_up_en = GPIO_PULLUP_DISABLE,
        .pull_down_en = GPIO_PULLDOWN_DISABLE,
        .intr_type = GPIO_INTR_DISABLE,
    };
    gpio_config_t io_in = {
        .pin_bit_mask = (1ULL << GPIO_NUM_3),
        .mode = GPIO_MODE_INPUT,
        .pull_up_en = GPIO_PULLUP_DISABLE,
        .pull_down_en = GPIO_PULLDOWN_DISABLE,
        .intr_type = GPIO_INTR_DISABLE,
    };
    gpio_config(&io_out);
    gpio_config(&io_in);
    gpio_set_level(GPIO_NUM_8, 1);
    gpio_set_level(GPIO_NUM_8, 0);
    gpio_set_level(GPIO_NUM_8, 1);
    if (gpio_get_level(GPIO_NUM_3) != 1) {
        fail |= (1U << 2);
    }

    /* Stage 1b: UART0 RX */
    if (!uart_is_driver_installed(UART_NUM_0)) {
        uart_driver_install(UART_NUM_0, 256, 0, 0, NULL, 0);
    }
    const char *tx_msg = "IDF_C3:UART_REQ\n";
    uart_write_bytes(UART_NUM_0, tx_msg, strlen(tx_msg));
    uint8_t rx_buf[2] = {0};
    int rx_n = uart_read_bytes(UART_NUM_0, rx_buf, sizeof(rx_buf), pdMS_TO_TICKS(50));
    if (rx_n != 2 || rx_buf[0] != 'O' || rx_buf[1] != 'K') {
        fail |= (1U << 3);
    }

    /* Stage 1c: SPI2 polling loopback (XOR 0xFF) */
    spi_bus_config_t buscfg = {
        .mosi_io_num = 7,
        .miso_io_num = 2,
        .sclk_io_num = 6,
        .quadwp_io_num = -1,
        .quadhd_io_num = -1,
        .max_transfer_sz = 32,
    };
    spi_device_interface_config_t devcfg = {
        .clock_speed_hz = 4 * 1000 * 1000,
        .mode = 0,
        .spics_io_num = 10,
        .queue_size = 1,
    };
    spi_device_handle_t spi = NULL;
    esp_err_t err = spi_bus_initialize(SPI2_HOST, &buscfg, SPI_DMA_DISABLED);
    if (err == ESP_OK) {
        err = spi_bus_add_device(SPI2_HOST, &devcfg, &spi);
    }
    if (err == ESP_OK) {
        uint8_t tx_data[4] = {0xA5, 0x5A, 0x12, 0x34};
        uint8_t rx_data[4] = {0};
        spi_transaction_t trans = {
            .length = sizeof(tx_data) * 8,
            .tx_buffer = tx_data,
            .rx_buffer = rx_data,
        };
        err = spi_device_polling_transmit(spi, &trans);
        if (err != ESP_OK ||
            rx_data[0] != 0x5A || rx_data[1] != 0xA5 ||
            rx_data[2] != 0xED || rx_data[3] != 0xCB) {
            fail |= (1U << 4);
        }
        spi_bus_remove_device(spi);
        spi_bus_free(SPI2_HOST);
    } else {
        fail |= (1U << 4);
    }

    /* Stage 1d: I2C0 write to SSD1306 @ 0x3C */
    i2c_master_bus_config_t i2c_cfg = {
        .clk_source = I2C_CLK_SRC_DEFAULT,
        .i2c_port = I2C_NUM_0,
        .scl_io_num = 5,
        .sda_io_num = 4,
        .glitch_ignore_cnt = 7,
        .flags.enable_internal_pullup = true,
    };
    i2c_master_bus_handle_t i2c_bus = NULL;
    i2c_master_dev_handle_t i2c_dev = NULL;
    err = i2c_new_master_bus(&i2c_cfg, &i2c_bus);
    if (err == ESP_OK) {
        i2c_device_config_t dev_cfg = {
            .dev_addr_length = I2C_ADDR_BIT_LEN_7,
            .device_address = 0x3C,
            .scl_speed_hz = 100000,
        };
        err = i2c_master_bus_add_device(i2c_bus, &dev_cfg, &i2c_dev);
    }
    if (err == ESP_OK) {
        uint8_t cmd[2] = {0x00, 0xAF};
        uint8_t dat[4] = {0x40, 0xAA, 0x55, 0xFF};
        if (i2c_master_transmit(i2c_dev, cmd, sizeof(cmd), 50) != ESP_OK ||
            i2c_master_transmit(i2c_dev, dat, sizeof(dat), 50) != ESP_OK) {
            fail |= (1U << 5);
        }
        i2c_master_bus_rm_device(i2c_dev);
        i2c_del_master_bus(i2c_bus);
    } else {
        fail |= (1U << 5);
    }
    stages |= (1U << 1);
    mailbox_stage(stages);
    printf("IDF_C3:STAGE1:FAIL=0x%lx\n", (unsigned long)fail);
    fflush(stdout);

    /* Stage 2a: GPTimer 1ms periodic alarm IRQ */
    gptimer_handle_t gpt = NULL;
    gptimer_config_t tcfg = {
        .clk_src = GPTIMER_CLK_SRC_DEFAULT,
        .direction = GPTIMER_COUNT_UP,
        .resolution_hz = 1000000,
    };
    err = gptimer_new_timer(&tcfg, &gpt);
    if (err == ESP_OK) {
        gptimer_event_callbacks_t cbs = {.on_alarm = gptimer_on_alarm};
        gptimer_alarm_config_t acfg = {
            .reload_count = 0,
            .alarm_count = 1000,
            .flags.auto_reload_on_alarm = true,
        };
        gptimer_register_event_callbacks(gpt, &cbs, NULL);
        gptimer_set_alarm_action(gpt, &acfg);
        gptimer_enable(gpt);
        gptimer_start(gpt);
        vTaskDelay(pdMS_TO_TICKS(10));
        gptimer_stop(gpt);
        gptimer_disable(gpt);
        gptimer_del_timer(gpt);
    }
    if (s_gptimer_ticks < 3) {
        fail |= (1U << 6);
    }

    /* Stage 2b: FreeRTOS task + Queue + Semaphore */
    queue_ctx_t qctx = {
        .q = xQueueCreate(8, sizeof(uint32_t)),
        .done = xSemaphoreCreateBinary(),
        .rx_sum = 0,
        .rx_count = 0,
    };
    if (qctx.q == NULL || qctx.done == NULL) {
        fail |= (1U << 7);
    } else {
        xTaskCreate(consumer_task, "consumer", 2048, &qctx, 5, NULL);
        for (uint32_t i = 1; i <= 8; i++) {
            xQueueSend(qctx.q, &i, pdMS_TO_TICKS(50));
        }
        if (xSemaphoreTake(qctx.done, pdMS_TO_TICKS(200)) != pdTRUE ||
            qctx.rx_count != 8 || qctx.rx_sum != 36) {
            fail |= (1U << 7);
        }
        vQueueDelete(qctx.q);
        vSemaphoreDelete(qctx.done);
    }
    stages |= (1U << 2);
    mailbox_stage(stages);
    printf("IDF_C3:STAGE2:GPT=%lu:QSUM=%lu\n",
           (unsigned long)s_gptimer_ticks, (unsigned long)qctx.rx_sum);
    fflush(stdout);

    /* Stage 3: RNG + eFuse MAC */
    uint32_t r0 = esp_random();
    uint32_t r1 = esp_random();
    if (r0 == 0 || r1 == 0 || r0 == r1) {
        fail |= (1U << 8);
    }
    uint8_t mac[6] = {0};
    if (esp_efuse_mac_get_default(mac) != ESP_OK ||
        (mac[0] | mac[1] | mac[2] | mac[3] | mac[4] | mac[5]) == 0) {
        fail |= (1U << 9);
    }
    stages |= (1U << 3);
    mailbox_stage(stages);

    if (fail == 0) {
        printf("IDF_C3:MAC=%02x:%02x:%02x:%02x:%02x:%02x:ALL_PASS\n",
               mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
    } else {
        printf("IDF_C3:FAIL=0x%lx:GPT=%lu:R0=0x%lx:R1=0x%lx\n",
               (unsigned long)fail, (unsigned long)s_gptimer_ticks,
               (unsigned long)r0, (unsigned long)r1);
    }
    fflush(stdout);
    mailbox_finish(fail);

    for (;;) {
        vTaskDelay(pdMS_TO_TICKS(1000));
    }
}
