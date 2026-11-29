# Copy to firmware/esp32s3-s1g-node-c/local/node.local.cmake (untracked) and edit. Every value below is a FAKE
# placeholder. Real SSID, passphrase, addresses and keys are the owner's and are never committed.
# build.sh refuses to build while a value still says REPLACE_ME.

# --- 802.11ah network (the AP is the owner's; STA mode only, country code is fixed to US in the apps)
set(HN_SSID          "REPLACE_ME_SSID")
set(HN_PASSPHRASE    "REPLACE_ME_PASSPHRASE")   # SAE passphrase
set(HN_SECURITY      "SAE")                     # SAE | OWE | OPEN
# DHCP = 1 asks the AP for an address; 0 uses the static values below (per node, see ADDRESSES)
set(HN_USE_DHCP      0)
set(HN_NETMASK       "255.255.255.0")
set(HN_GATEWAY       "192.0.2.1")

# --- ADDRESSES (RFC 5737 documentation range as placeholders)
# Per-node static IP: build.sh passes it as HN_IP via `--ip`, or set it here for one node.
set(HN_IP            "192.0.2.10")
set(HN_RELAY_IP      "192.0.2.20")              # relay node
set(HN_RELAY_PORT    5700)                      # UDP port the relay listens on
set(HN_PUBLISHER_IP  "192.0.2.10")              # relay accepts frames only from this source
# Subscribers the relay fans out to: "ip:port,ip:port" (max 8)
set(HN_SUBSCRIBERS   "192.0.2.30:5701")
set(HN_LISTEN_PORT   5701)                      # subscriber's own UDP port

# --- Sealing (ChaCha20-Poly1305 per object, moq-subghz-wire seal format)
set(HN_SEAL          1)                         # 0 = send objects in the clear
set(HN_KEY_HEX       "REPLACE_ME_64_HEX_CHARS") # publisher -> subscriber key, end to end (32 bytes as 64 hex chars); the relay never gets it

# --- Camera publisher
set(HN_FRAMESIZE     "QVGA")                    # QQVGA | QVGA | CIF | VGA ...
set(HN_JPEG_QUALITY  12)                        # 0..63, lower = better quality, bigger frames
set(HN_FPS           2)
set(HN_FEC_K         8)                         # XOR parity: 1 parity frame per K data frames, 0 = off
set(HN_GOP           5)                         # objects per group
set(HN_BURST         8)                         # frames sent per 1 ms yield (soft pacing)
set(HN_REPORT_S      5)                         # seconds between WS-RELAY / WS-LINK lines
