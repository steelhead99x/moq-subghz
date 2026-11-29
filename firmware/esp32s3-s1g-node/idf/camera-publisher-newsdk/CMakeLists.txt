# Out-of-tree ESP-IDF app whose application code is the Rust staticlib. Needs S1G_SDK_ROOT (clone of
# the board vendor mm-iot-esp32 SDK), IDF_PATH and HN_APP_LIB in the environment; build.sh sets them all.
cmake_minimum_required(VERSION 3.16)

if(NOT DEFINED ENV{S1G_SDK_ROOT})
    message(FATAL_ERROR "S1G_SDK_ROOT must point at the root of the board vendor mm-iot-esp32 clone")
endif()

# Fixed on purpose: the owner operates in the US; not overridable from outside.
add_compile_definitions(COUNTRY_CODE="US")
# Lets mmipal use the lwIP link callback (same workaround the SDK examples use).
add_compile_definitions(LWIP_NETIF_LINK_CALLBACK=1)
add_compile_options(-fdiagnostics-color=always)

set(EXTRA_COMPONENT_DIRS "${CMAKE_CURRENT_LIST_DIR}/../../components")

include($ENV{IDF_PATH}/tools/cmake/project.cmake)
project(hn_rs_camera_publisher_newsdk)
