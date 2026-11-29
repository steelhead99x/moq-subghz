/* Compile-time layout check of the Rust mirrors in hn-platform/src/r915bus.rs (assertions only, no code).
 * Compiled only when HN_RADIO915=1. */
#include <stddef.h>
#include "driver/spi_master.h"

_Static_assert(sizeof(spi_device_interface_config_t) == 44, "spi_device_interface_config_t size");
_Static_assert(offsetof(spi_device_interface_config_t, mode) == 3, "mode");
_Static_assert(offsetof(spi_device_interface_config_t, clock_source) == 4, "clock_source");
_Static_assert(sizeof(spi_clock_source_t) == 4, "spi_clock_source_t is 4 bytes");
_Static_assert(offsetof(spi_device_interface_config_t, duty_cycle_pos) == 8, "duty_cycle_pos");
_Static_assert(offsetof(spi_device_interface_config_t, cs_ena_pretrans) == 10, "cs_ena_pretrans");
_Static_assert(offsetof(spi_device_interface_config_t, cs_ena_posttrans) == 12, "cs_ena_posttrans");
_Static_assert(offsetof(spi_device_interface_config_t, clock_speed_hz) == 16, "clock_speed_hz");
_Static_assert(offsetof(spi_device_interface_config_t, input_delay_ns) == 20, "input_delay_ns");
_Static_assert(offsetof(spi_device_interface_config_t, spics_io_num) == 24, "spics_io_num");
_Static_assert(offsetof(spi_device_interface_config_t, flags) == 28, "flags");
_Static_assert(offsetof(spi_device_interface_config_t, queue_size) == 32, "queue_size");
_Static_assert(offsetof(spi_device_interface_config_t, pre_cb) == 36, "pre_cb");
_Static_assert(offsetof(spi_device_interface_config_t, post_cb) == 40, "post_cb");

_Static_assert(offsetof(spi_transaction_t, cmd) == 4, "cmd");
_Static_assert(offsetof(spi_transaction_t, addr) == 8, "addr");
_Static_assert(offsetof(spi_transaction_t, length) == 16, "length");
_Static_assert(offsetof(spi_transaction_t, rxlength) == 20, "rxlength");
_Static_assert(offsetof(spi_transaction_t, user) == 24, "user");
_Static_assert(offsetof(spi_transaction_t, tx_buffer) == 28, "tx_buffer");
_Static_assert(offsetof(spi_transaction_t, rx_buffer) == 32, "rx_buffer");
_Static_assert(sizeof(spi_transaction_t) == 40, "spi_transaction_t size");
_Static_assert(SPI2_HOST == 1, "SPI2_HOST");

/* spi_bus_config_t (feature radio915-solo creates the bus itself). */
#include "driver/spi_common.h"
_Static_assert(offsetof(spi_bus_config_t, mosi_io_num) == 0, "mosi");
_Static_assert(offsetof(spi_bus_config_t, miso_io_num) == 4, "miso");
_Static_assert(offsetof(spi_bus_config_t, sclk_io_num) == 8, "sclk");
_Static_assert(offsetof(spi_bus_config_t, quadwp_io_num) == 12, "quadwp");
_Static_assert(offsetof(spi_bus_config_t, quadhd_io_num) == 16, "quadhd");
_Static_assert(offsetof(spi_bus_config_t, data4_io_num) == 20, "data4");
_Static_assert(offsetof(spi_bus_config_t, data7_io_num) == 32, "data7");
_Static_assert(offsetof(spi_bus_config_t, max_transfer_sz) == 36, "max_transfer_sz");
_Static_assert(offsetof(spi_bus_config_t, flags) == 40, "flags");
_Static_assert(offsetof(spi_bus_config_t, isr_cpu_id) == 44, "isr_cpu_id");
_Static_assert(offsetof(spi_bus_config_t, intr_flags) == 48, "intr_flags");
_Static_assert(sizeof(spi_bus_config_t) == 52, "spi_bus_config_t size");
_Static_assert(SPICOMMON_BUSFLAG_MASTER == 1, "flags master");
_Static_assert(SPI_DMA_CH_AUTO == 3, "dma auto");
