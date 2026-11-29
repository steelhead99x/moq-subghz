# 915 MHz only relay: an ESP-IDF app whose application code is the Rust staticlib. No 802.11ah sub-GHz Wi-Fi SDK
# components are used or linked (no S1G_SDK_ROOT needed). HN_APP_LIB comes from the xtask.
cmake_minimum_required(VERSION 3.16)
add_compile_options(-fdiagnostics-color=always)
set(EXTRA_COMPONENT_DIRS "${CMAKE_CURRENT_LIST_DIR}/../../components-r915")

include($ENV{IDF_PATH}/tools/cmake/project.cmake)
project(hn_rs_relay915)
