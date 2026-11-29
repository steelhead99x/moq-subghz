/* Compile-time checks of the Rust host bus layer, hn-platform/src/s1gbus.rs (assertions only, no code).
 * Compiled only when HN_RUST_HAL=1. A mismatch breaks the build instead of the radio. */
#include <stddef.h>
#include "sdkconfig.h"
#include "freertos/FreeRTOS.h"
#include "driver/gpio.h"
#include "driver/spi_master.h"

/* Pin numbers: hn-platform/src/pins.rs must equal the sdkconfig values the vendor shim would use. */
_Static_assert(CONFIG_MM_RESET_N == 1, "S1G_RESET in pins.rs");
_Static_assert(CONFIG_MM_WAKE == 2, "S1G_WAKE in pins.rs");
_Static_assert(CONFIG_MM_SPI_IRQ == 3, "S1G_IRQ in pins.rs");
_Static_assert(CONFIG_MM_SPI_CS == 4, "S1G_CS in pins.rs");
_Static_assert(CONFIG_MM_BUSY == 5, "S1G_BUSY in pins.rs");
_Static_assert(CONFIG_MM_SPI_SCK == 7, "S1G_SCK in pins.rs");
_Static_assert(CONFIG_MM_SPI_MISO == 8, "S1G_MISO in pins.rs");
_Static_assert(CONFIG_MM_SPI_MOSI == 9, "S1G_MOSI in pins.rs");

/* TICK_HZ in s1gbus.rs. */
_Static_assert(CONFIG_FREERTOS_HZ == 1000, "TICK_HZ");
_Static_assert(sizeof(TickType_t) == 4, "TickType_t is u32");

/* gpio_config_t mirror GpioCfg and the enum values used. */
_Static_assert(sizeof(gpio_config_t) == 24, "gpio_config_t size");
_Static_assert(offsetof(gpio_config_t, pin_bit_mask) == 0, "pin_bit_mask");
_Static_assert(offsetof(gpio_config_t, mode) == 8, "mode");
_Static_assert(offsetof(gpio_config_t, pull_up_en) == 12, "pull_up_en");
_Static_assert(offsetof(gpio_config_t, pull_down_en) == 16, "pull_down_en");
_Static_assert(offsetof(gpio_config_t, intr_type) == 20, "intr_type");
_Static_assert(sizeof(gpio_mode_t) == 4 && sizeof(gpio_int_type_t) == 4, "enum sizes");
_Static_assert(GPIO_MODE_INPUT == 1 && GPIO_MODE_OUTPUT == 2, "gpio modes");
_Static_assert(GPIO_INTR_DISABLE == 0 && GPIO_INTR_POSEDGE == 1 && GPIO_INTR_LOW_LEVEL == 4, "gpio interrupt types");
_Static_assert(GPIO_PULLUP_DISABLE == 0 && GPIO_PULLDOWN_ENABLE == 1, "pull values");

/* spi_bus_config_t mirror BusCfg. */
_Static_assert(sizeof(spi_bus_config_t) == 52, "spi_bus_config_t size");
_Static_assert(offsetof(spi_bus_config_t, mosi_io_num) == 0, "mosi");
_Static_assert(offsetof(spi_bus_config_t, miso_io_num) == 4, "miso");
_Static_assert(offsetof(spi_bus_config_t, sclk_io_num) == 8, "sclk");
_Static_assert(offsetof(spi_bus_config_t, quadwp_io_num) == 12, "quadwp");
_Static_assert(offsetof(spi_bus_config_t, quadhd_io_num) == 16, "quadhd");
_Static_assert(offsetof(spi_bus_config_t, max_transfer_sz) == 36, "max_transfer_sz");
_Static_assert(offsetof(spi_bus_config_t, flags) == 40, "flags");
_Static_assert(offsetof(spi_bus_config_t, intr_flags) == 48, "intr_flags");
_Static_assert(SPICOMMON_BUSFLAG_MASTER == 1, "SPICOMMON_BUSFLAG_MASTER");
_Static_assert(SPI_DMA_CH_AUTO == 3, "SPI_DMA_CH_AUTO");
_Static_assert(SPI_MASTER_FREQ_40M == 40000000, "SPI_MASTER_FREQ_40M");
_Static_assert(SPI2_HOST == 1, "SPI2_HOST");

/* spi_device_interface_config_t mirror DeviceCfg. */
_Static_assert(sizeof(spi_device_interface_config_t) == 44, "spi_device_interface_config_t size");
_Static_assert(offsetof(spi_device_interface_config_t, mode) == 3, "mode");
_Static_assert(offsetof(spi_device_interface_config_t, clock_source) == 4, "clock_source");
_Static_assert(offsetof(spi_device_interface_config_t, clock_speed_hz) == 16, "clock_speed_hz");
_Static_assert(offsetof(spi_device_interface_config_t, spics_io_num) == 24, "spics_io_num");
_Static_assert(offsetof(spi_device_interface_config_t, flags) == 28, "flags");
_Static_assert(offsetof(spi_device_interface_config_t, queue_size) == 32, "queue_size");
_Static_assert(offsetof(spi_device_interface_config_t, post_cb) == 40, "post_cb");

/* spi_transaction_t mirror Transaction. */
_Static_assert(offsetof(spi_transaction_t, cmd) == 4, "cmd");
_Static_assert(offsetof(spi_transaction_t, addr) == 8, "addr");
_Static_assert(offsetof(spi_transaction_t, length) == 16, "length");
_Static_assert(offsetof(spi_transaction_t, rxlength) == 20, "rxlength");
_Static_assert(offsetof(spi_transaction_t, user) == 24, "user");
_Static_assert(offsetof(spi_transaction_t, tx_buffer) == 28, "tx_buffer");
_Static_assert(offsetof(spi_transaction_t, rx_buffer) == 32, "rx_buffer");
_Static_assert(sizeof(spi_transaction_t) == 40, "spi_transaction_t size");
