#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "driver/gpio.h"
#include "driver/gptimer.h"
#include "driver/spi_master.h"
#include "driver/uart.h"
#include "esp_mac.h"
#include "esp_random.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/queue.h"
#include "freertos/semphr.h"
#include "freertos/task.h"

#define MAILBOX_BASE ((volatile uint32_t *)0x600FFF00U)
#define PASS_CODE    0xCAFE1D53U
#define SMP_ROUNDS   16
#define SMP_ITERS    200

static volatile uint32_t s_gptimer_ticks = 0;

static portMUX_TYPE s_counter_mux = portMUX_INITIALIZER_UNLOCKED;
static volatile uint32_t s_shared_counter = 0;

typedef struct {
    QueueHandle_t q_0to1;
    QueueHandle_t q_1to0;
    SemaphoreHandle_t done0;
    SemaphoreHandle_t done1;
    int core0_id;
    int core1_id;
    uint32_t pingpong_ok;
    volatile uint32_t unpinned_core_mask;
    volatile uint32_t unpinned_done;
} smp_ctx_t;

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

static void smp_core0_worker(void *arg)
{
    smp_ctx_t *ctx = (smp_ctx_t *)arg;
    ctx->core0_id = xPortGetCoreID();

    /* Ping-pong 16 rounds: Core 0 -> Core 1 -> Core 0 */
    uint32_t ok = 0;
    for (uint32_t i = 1; i <= SMP_ROUNDS; i++) {
        uint32_t reply = 0;
        xQueueSend(ctx->q_0to1, &i, pdMS_TO_TICKS(100));
        if (xQueueReceive(ctx->q_1to0, &reply, pdMS_TO_TICKS(100)) == pdTRUE &&
            reply == i + 100U) {
            ok++;
        }
    }
    ctx->pingpong_ok = ok;

    /* Spinlock-protected shared counter stress */
    for (uint32_t i = 0; i < SMP_ITERS; i++) {
        portENTER_CRITICAL(&s_counter_mux);
        s_shared_counter++;
        portEXIT_CRITICAL(&s_counter_mux);
    }

    xSemaphoreGive(ctx->done0);
    vTaskDelete(NULL);
}

static void smp_core1_worker(void *arg)
{
    smp_ctx_t *ctx = (smp_ctx_t *)arg;
    ctx->core1_id = xPortGetCoreID();

    for (uint32_t i = 1; i <= SMP_ROUNDS; i++) {
        uint32_t val = 0;
        if (xQueueReceive(ctx->q_0to1, &val, pdMS_TO_TICKS(100)) == pdTRUE) {
            uint32_t reply = val + 100U;
            xQueueSend(ctx->q_1to0, &reply, pdMS_TO_TICKS(100));
        }
    }

    for (uint32_t i = 0; i < SMP_ITERS; i++) {
        portENTER_CRITICAL(&s_counter_mux);
        s_shared_counter++;
        portEXIT_CRITICAL(&s_counter_mux);
    }

    xSemaphoreGive(ctx->done1);
    vTaskDelete(NULL);
}

static void smp_unpinned_worker(void *arg)
{
    smp_ctx_t *ctx = (smp_ctx_t *)arg;
    int cid = xPortGetCoreID();
    portENTER_CRITICAL(&s_counter_mux);
    ctx->unpinned_core_mask |= (1U << (cid & 3));
    ctx->unpinned_done++;
    portEXIT_CRITICAL(&s_counter_mux);
    vTaskDelay(pdMS_TO_TICKS(1));
    vTaskDelete(NULL);
}

void app_main(void)
{
    uint32_t fail = 0;
    uint32_t stages = 0;
    MAILBOX_BASE[0] = 0xB0070053U;
    mailbox_stage(0);

    printf("IDF_S3:BOOT\n");
    fflush(stdout);

    /* Stage 0: heap + timer + vTaskDelay */
    uint8_t *buf = (uint8_t *)malloc(256);
    if (buf == NULL) {
        fail |= (1U << 0);
    } else {
        memset(buf, 0x33, 256);
        for (int i = 0; i < 256; i++) {
            if (buf[i] != 0x33) {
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
    printf("IDF_S3:STAGE0:US=%lld\n", (long long)elapsed_us);
    fflush(stdout);

    /* Stage 1a: GPIO output toggle + input read */
    gpio_config_t io_out = {
        .pin_bit_mask = (1ULL << GPIO_NUM_8),
        .mode = GPIO_MODE_OUTPUT,
        .intr_type = GPIO_INTR_DISABLE,
    };
    gpio_config_t io_in = {
        .pin_bit_mask = (1ULL << GPIO_NUM_3),
        .mode = GPIO_MODE_INPUT,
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
    const char *tx_msg = "IDF_S3:UART_REQ\n";
    uart_write_bytes(UART_NUM_0, tx_msg, strlen(tx_msg));
    uint8_t rx_buf[2] = {0};
    int rx_n = uart_read_bytes(UART_NUM_0, rx_buf, sizeof(rx_buf), pdMS_TO_TICKS(50));
    if (rx_n != 2 || rx_buf[0] != 'O' || rx_buf[1] != 'K') {
        fail |= (1U << 3);
    }

    /* Stage 1c: SPI2 polling loopback (XOR 0xFF) */
    spi_bus_config_t buscfg = {
        .mosi_io_num = 11,
        .miso_io_num = 13,
        .sclk_io_num = 12,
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
    stages |= (1U << 1);
    mailbox_stage(stages);
    printf("IDF_S3:STAGE1:FAIL=0x%lx\n", (unsigned long)fail);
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
        fail |= (1U << 5);
    }

    /* Stage 2b: Dual-Core FreeRTOS SMP Scheduling */
    s_shared_counter = 0;
    smp_ctx_t sctx = {
        .q_0to1 = xQueueCreate(8, sizeof(uint32_t)),
        .q_1to0 = xQueueCreate(8, sizeof(uint32_t)),
        .done0 = xSemaphoreCreateBinary(),
        .done1 = xSemaphoreCreateBinary(),
        .core0_id = -1,
        .core1_id = -1,
        .pingpong_ok = 0,
        .unpinned_core_mask = 0,
        .unpinned_done = 0,
    };
    if (sctx.q_0to1 == NULL || sctx.q_1to0 == NULL ||
        sctx.done0 == NULL || sctx.done1 == NULL) {
        fail |= (1U << 6);
    } else {
        xTaskCreatePinnedToCore(smp_core0_worker, "smp_c0", 3072, &sctx, 5, NULL, 0);
        xTaskCreatePinnedToCore(smp_core1_worker, "smp_c1", 3072, &sctx, 5, NULL, 1);
        xTaskCreatePinnedToCore(smp_unpinned_worker, "smp_any0", 2048, &sctx, 4, NULL, tskNO_AFFINITY);
        xTaskCreatePinnedToCore(smp_unpinned_worker, "smp_any1", 2048, &sctx, 4, NULL, tskNO_AFFINITY);

        bool got0 = (xSemaphoreTake(sctx.done0, pdMS_TO_TICKS(500)) == pdTRUE);
        bool got1 = (xSemaphoreTake(sctx.done1, pdMS_TO_TICKS(500)) == pdTRUE);
        vTaskDelay(pdMS_TO_TICKS(10));

        if (!got0 || !got1 ||
            sctx.core0_id != 0 || sctx.core1_id != 1 ||
            sctx.pingpong_ok != SMP_ROUNDS ||
            s_shared_counter != (SMP_ITERS * 2) ||
            sctx.unpinned_done != 2) {
            fail |= (1U << 6);
            printf("IDF_S3:SMP_SCHED:C0_ID=%d:C1_ID=%d:PINGPONG=%lu:COUNTER=%lu:ANY=%lu(0x%lx):FAIL\n",
                   sctx.core0_id, sctx.core1_id,
                   (unsigned long)sctx.pingpong_ok,
                   (unsigned long)s_shared_counter,
                   (unsigned long)sctx.unpinned_done,
                   (unsigned long)sctx.unpinned_core_mask);
        } else {
            printf("IDF_S3:SMP_SCHED:C0_ID=0:C1_ID=1:PINGPONG=%lu:COUNTER=%lu:ANY=%lu(0x%lx):PASS\n",
                   (unsigned long)sctx.pingpong_ok,
                   (unsigned long)s_shared_counter,
                   (unsigned long)sctx.unpinned_done,
                   (unsigned long)sctx.unpinned_core_mask);
        }
        vQueueDelete(sctx.q_0to1);
        vQueueDelete(sctx.q_1to0);
        vSemaphoreDelete(sctx.done0);
        vSemaphoreDelete(sctx.done1);
    }
    stages |= (1U << 2);
    mailbox_stage(stages);
    fflush(stdout);

    /* Stage 3: RNG + eFuse MAC */
    uint32_t r0 = esp_random();
    uint32_t r1 = esp_random();
    if (r0 == 0 || r1 == 0 || r0 == r1) {
        fail |= (1U << 7);
    }
    uint8_t mac[6] = {0};
    if (esp_efuse_mac_get_default(mac) != ESP_OK ||
        (mac[0] | mac[1] | mac[2] | mac[3] | mac[4] | mac[5]) == 0) {
        fail |= (1U << 8);
    }
    stages |= (1U << 3);
    mailbox_stage(stages);

    if (fail == 0) {
        printf("IDF_S3:MAC=%02x:%02x:%02x:%02x:%02x:%02x:GPT=%lu:ALL_PASS\n",
               mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
               (unsigned long)s_gptimer_ticks);
    } else {
        printf("IDF_S3:FAIL=0x%lx:GPT=%lu:R0=0x%lx:R1=0x%lx\n",
               (unsigned long)fail, (unsigned long)s_gptimer_ticks,
               (unsigned long)r0, (unsigned long)r1);
    }
    fflush(stdout);
    mailbox_finish(fail);

    for (;;) {
        vTaskDelay(pdMS_TO_TICKS(1000));
    }
}
