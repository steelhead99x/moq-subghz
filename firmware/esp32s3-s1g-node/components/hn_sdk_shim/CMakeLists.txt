# C shim of the Rust 802.11ah sub-GHz Wi-Fi apps: the 802.11ah link bring-up (SDK API) and ABI checks. The Rust
# staticlib (HN_APP_LIB, built by build.sh) is linked here. Environment:
#   HN_APP_LIB  path of the app's Rust staticlib (libhn_*.a for xtensa-esp32s3-none-elf)
if(NOT DEFINED ENV{HN_APP_LIB} OR NOT EXISTS "$ENV{HN_APP_LIB}")
    message(FATAL_ERROR "HN_APP_LIB must name the app's Rust staticlib (build.sh builds it)")
endif()

# Link bring-up. Default and AP role: Rust over bindgen (hn-sdk-bindgen); only the regulatory-table
# accessor stays C for the STA SDK release (the table is static data inside a header), and the AP SDK
# release needs no C at all. HN_LINK_IMPL=c (build.sh --link c) is the factory-comparison fallback.
if("$ENV{HN_S1G_AP}" STREQUAL "1")
    set(hn_link_src "")
elseif("$ENV{HN_LINK_IMPL}" STREQUAL "c")
    set(hn_link_src "hn_s1g_link.c")
else()
    set(hn_link_src "hn_regdb.c")
endif()

# HN_MESH=1 (build.sh --mesh): also build the ESP-WIFI-MESH shim and link the Wi-Fi stack.
set(hn_extra_src "")
set(hn_extra_req "")
if("$ENV{HN_MESH}" STREQUAL "1")
    set(hn_extra_src "hn_mesh.c")
    set(hn_extra_req esp_wifi esp_netif esp_event nvs_flash)
endif()

# HN_RADIO915=1 (build.sh relay --radio915): SPI glue for the 915 MHz radio on the 802.11ah module's bus.
if("$ENV{HN_RADIO915}" STREQUAL "1")
    set(hn_extra_src ${hn_extra_src} "hn_abi_check_r915.c")
    set(hn_extra_req ${hn_extra_req} driver esp_rom)
endif()

if("$ENV{HN_S1G_AP}" STREQUAL "1")
    set(hn_extra_req ${hn_extra_req} mmregdb)
endif()

# HN_RUST_HAL=1: the module's host bus layer (mmhal_wlan_*) and the mmosal time and memory helpers come
# from Rust (hn-platform/src/s1gbus.rs) instead of the vendor SDK's C shim, via the linker's --wrap. The
# check file asserts the Rust struct mirrors, pins and tick rate. See docs/RUST-VENDOR-STACK.md.
set(hn_rust_hal_wraps "")
if("$ENV{HN_RUST_HAL}" STREQUAL "1")
    set(hn_extra_src ${hn_extra_src} "hn_abi_check_s1gbus.c")
    set(hn_extra_req ${hn_extra_req} driver)
    set(hn_rust_hal_syms
        mmhal_wlan_init mmhal_wlan_deinit mmhal_wlan_hard_reset
        mmhal_wlan_spi_rw mmhal_wlan_spi_read_buf mmhal_wlan_spi_write_buf mmhal_wlan_send_training_seq
        mmhal_wlan_register_spi_irq_handler mmhal_wlan_spi_irq_is_asserted mmhal_wlan_set_spi_irq_enabled
        mmhal_wlan_wake_assert mmhal_wlan_wake_deassert mmhal_wlan_busy_is_asserted
        mmhal_wlan_register_busy_irq_handler mmhal_wlan_set_busy_irq_enabled
        mmosal_malloc_ mmosal_malloc_dbg mmosal_free mmosal_realloc mmosal_calloc
        mmosal_task_sleep mmosal_get_time_ms mmosal_get_time_ticks mmosal_ticks_per_second)
    # With the 915 MHz bridge the chip-select pair is already wrapped by r915bus.rs (bus sharing).
    if(NOT "$ENV{HN_RADIO915}" STREQUAL "1")
        list(APPEND hn_rust_hal_syms mmhal_wlan_spi_cs_assert mmhal_wlan_spi_cs_deassert)
    endif()
    foreach(sym IN LISTS hn_rust_hal_syms)
        list(APPEND hn_rust_hal_wraps "-Wl,--wrap=${sym}")
    endforeach()
endif()

idf_component_register(
    SRCS ${hn_link_src} "hn_abi_check_net.c" "${CMAKE_CURRENT_LIST_DIR}/../../idf/hn_uart_link.c" ${hn_extra_src}
    INCLUDE_DIRS "include"
    PRIV_REQUIRES morselib mm_shims mmipal lwip freertos esp_timer esp_hw_support driver ${hn_extra_req})

add_prebuilt_library(hn_app "$ENV{HN_APP_LIB}")
target_link_libraries(${COMPONENT_LIB} PUBLIC hn_app)
# The Rust library calls back into this component and lwIP. CMake orders a library before the ones
# it depends on, so declare those edges (a cycle between static libraries is allowed: the linker
# is given the group repeatedly) or lwip_* and hn_net_up come out unresolved.
target_link_libraries(hn_app INTERFACE ${COMPONENT_LIB} idf::lwip)
# app_main is defined in the Rust library and only referenced from ESP-IDF's main task.
target_link_libraries(${COMPONENT_LIB} INTERFACE "-Wl,-u,app_main")
# The camera app's Rust code also calls esp_camera_*: keep that library after it on the link line.
idf_build_get_property(hn_build_comps BUILD_COMPONENTS)
if("espressif__esp32-camera" IN_LIST hn_build_comps)
    target_link_libraries(hn_app INTERFACE idf::espressif__esp32-camera)
endif()

if(hn_rust_hal_wraps)
    target_link_libraries(${COMPONENT_LIB} INTERFACE ${hn_rust_hal_wraps})
endif()

# Take the bus lock around the 802.11ah shim's chip-select window (the wrappers are Rust: hn-platform/src/r915bus.rs).
if("$ENV{HN_RADIO915}" STREQUAL "1")
    target_link_libraries(${COMPONENT_LIB} INTERFACE
        "-Wl,--wrap=mmhal_wlan_spi_cs_assert" "-Wl,--wrap=mmhal_wlan_spi_cs_deassert")
endif()
