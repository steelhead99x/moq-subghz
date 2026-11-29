/* UART1 between the HaLow board and the SX1262 board (hn_core::slink).
 * Not UART0: that is the 115200 console. The console the owner reads is native USB, and GPIO43/44
 * stay free for this link. 8N1, no flow control. The ROM may pulse GPIO43 once at boot; the framing
 * resyncs on its magic and CRC, so this file does not try to silence that pulse.
 */
#include <stddef.h>
#include <stdint.h>
#include "driver/uart.h"
#include "freertos/FreeRTOS.h"

int hn_uart_link_start(int tx_gpio, int rx_gpio, int baud)
{
    uart_config_t c = {
        .baud_rate = baud,
        .data_bits = UART_DATA_8_BITS,
        .parity = UART_PARITY_DISABLE,
        .stop_bits = UART_STOP_BITS_1,
        .flow_ctrl = UART_HW_FLOWCTRL_DISABLE,
        .source_clk = UART_SCLK_DEFAULT,
    };
    /* RX ring must be larger than the driver's minimum. TX ring holds a picture so the writer
     * copies in and returns; the bytes leave on the wire after that. */
    /* RX ring holds one sealed picture (~1.5 KB of frames) while a transmit blocks the reader. */
    if (uart_driver_install(UART_NUM_1, 4096, 4096, 0, NULL, 0) != ESP_OK) {
        return 1;
    }
    if (uart_param_config(UART_NUM_1, &c) != ESP_OK) {
        return 2;
    }
    if (uart_set_pin(UART_NUM_1, tx_gpio, rx_gpio, UART_PIN_NO_CHANGE, UART_PIN_NO_CHANGE) != ESP_OK) {
        return 3;
    }
    return 0;
}

int hn_uart_link_write(const uint8_t *buf, int len)
{
    if (buf == NULL || len <= 0) {
        return -1;
    }
    return uart_write_bytes(UART_NUM_1, (const char *)buf, (size_t)len);
}

int hn_uart_link_read(uint8_t *buf, int cap, int timeout_ms)
{
    if (buf == NULL || cap <= 0) {
        return -1;
    }
    return uart_read_bytes(UART_NUM_1, buf, cap, pdMS_TO_TICKS(timeout_ms));
}
