# Shared bring-up, UDP helpers and report lines for the three 802.11ah sub-GHz Wi-Fi node apps.
# Needs two environment variables (build.sh sets them):
#   HN_LOCAL_CONFIG  path of the untracked local config (see local/node.example.cmake)
#   HN_CORE_LIB      path of libs1g_node_core.a built for xtensa-esp32s3-none-elf
if(NOT DEFINED ENV{HN_LOCAL_CONFIG} OR NOT EXISTS "$ENV{HN_LOCAL_CONFIG}")
    message(FATAL_ERROR "HN_LOCAL_CONFIG must name an existing local config file (copy local/node.example.cmake)")
endif()
if(NOT DEFINED ENV{HN_CORE_LIB} OR NOT EXISTS "$ENV{HN_CORE_LIB}")
    message(FATAL_ERROR "HN_CORE_LIB must name libs1g_node_core.a (build.sh builds it)")
endif()

# Defaults, then the local file overrides them.
set(HN_SSID "") 
set(HN_PASSPHRASE "")
set(HN_SECURITY "SAE")
set(HN_USE_DHCP 0)
set(HN_IP "")
set(HN_NETMASK "255.255.255.0")
set(HN_GATEWAY "")
set(HN_RELAY_IP "")
set(HN_RELAY_PORT 5700)
set(HN_PUBLISHER_IP "")
set(HN_SUBSCRIBERS "")
set(HN_LISTEN_PORT 5701)
set(HN_SEAL 1)
set(HN_KEY_HEX "")
set(HN_FRAMESIZE "QVGA")
set(HN_JPEG_QUALITY 12)
set(HN_FPS 2)
set(HN_FEC_K 8)
set(HN_GOP 5)
set(HN_BURST 8)
set(HN_REPORT_S 5)
include($ENV{HN_LOCAL_CONFIG})
if(DEFINED ENV{HN_IP_OVERRIDE} AND NOT "$ENV{HN_IP_OVERRIDE}" STREQUAL "")
    set(HN_IP "$ENV{HN_IP_OVERRIDE}")
endif()

# The relay never gets the sealing key (end-to-end sealing, pass-through relay).
if("$ENV{HN_APP}" STREQUAL "relay")
    set(HN_KEY_HEX "")
endif()

# Strings go into C literals: refuse characters that would break them.
foreach(v HN_SSID HN_PASSPHRASE HN_IP HN_NETMASK HN_GATEWAY HN_RELAY_IP HN_PUBLISHER_IP HN_SUBSCRIBERS HN_KEY_HEX HN_FRAMESIZE HN_SECURITY)
    if("${${v}}" MATCHES "[\"\\\\\n]")
        message(FATAL_ERROR "${v} contains a quote, backslash or newline; not supported")
    endif()
    if("${${v}}" MATCHES "REPLACE_ME")
        message(FATAL_ERROR "${v} still holds the REPLACE_ME placeholder in the local config")
    endif()
endforeach()
if(NOT HN_SECURITY MATCHES "^(SAE|OWE|OPEN)$")
    message(FATAL_ERROR "HN_SECURITY must be SAE, OWE or OPEN")
endif()

set(gen_dir "${CMAKE_BINARY_DIR}/hn_gen")
configure_file("${CMAKE_CURRENT_LIST_DIR}/hn_local_config.h.in" "${gen_dir}/hn_local_config.h" @ONLY)

idf_component_register(
    SRCS "src/hn_net.c" "src/hn_util.c"
    INCLUDE_DIRS "include" "${gen_dir}" "${CMAKE_CURRENT_LIST_DIR}/../../../../crates/s1g-node-core/include"
    PRIV_REQUIRES morselib mm_shims mmipal lwip esp_timer esp_hw_support)

add_prebuilt_library(hn_core "$ENV{HN_CORE_LIB}")
target_link_libraries(${COMPONENT_LIB} PUBLIC hn_core)
