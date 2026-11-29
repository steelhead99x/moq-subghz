# Minimal ESP-IDF glue of the 915 MHz only relay (no 802.11ah sub-GHz Wi-Fi components). The Rust staticlib
# (HN_APP_LIB, built by the xtask) is linked here. The only C is the layout assertions.
if(NOT DEFINED ENV{HN_APP_LIB} OR NOT EXISTS "$ENV{HN_APP_LIB}")
    message(FATAL_ERROR "HN_APP_LIB must name the app's Rust staticlib (the xtask builds it)")
endif()

idf_component_register(
    SRCS "hn_abi_check_r915_solo.c" "${CMAKE_CURRENT_LIST_DIR}/../../idf/hn_uart_link.c"
    PRIV_REQUIRES driver esp_rom freertos esp_timer esp_hw_support)

add_prebuilt_library(hn_app "$ENV{HN_APP_LIB}")
target_link_libraries(${COMPONENT_LIB} PUBLIC hn_app)
target_link_libraries(hn_app INTERFACE ${COMPONENT_LIB})
# app_main is defined in the Rust library and only referenced from ESP-IDF's main task.
target_link_libraries(${COMPONENT_LIB} INTERFACE "-Wl,-u,app_main")
