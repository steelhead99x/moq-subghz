idf_component_register(SRCS "camera_publisher.c" INCLUDE_DIRS "."
                       PRIV_REQUIRES hn_common esp_timer driver lwip espressif__esp32-camera)
