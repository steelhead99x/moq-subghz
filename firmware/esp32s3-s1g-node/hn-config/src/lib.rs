//! Node configuration for the 802.11ah Rust apps.
//!
//! Values come from a gitignored TOML file (`HN_LOCAL_CONFIG`, see `local/node.example.toml`) read
//! by `build.rs` and baked in as consts. The sealing key is baked in only for the publisher and
//! subscriber builds (`HN_APP`): the relay image never contains it. All strings are printable
//! ASCII and validated at build time, so the firmware does not re-validate them.
#![cfg_attr(not(test), no_std)]

pub mod parse;
#[cfg(test)]
mod radio_use;

include!(concat!(env!("OUT_DIR"), "/config.rs"));

/// Refuse an image built with another application's radio configuration.
pub const fn assert_role(expected: &str) {
    let actual = CONFIGURED_ROLE.as_bytes();
    let expected = expected.as_bytes();
    assert!(actual.len() == expected.len(), "HN_APP does not match the firmware role");
    let mut index = 0;
    while index < actual.len() {
        assert!(actual[index] == expected[index], "HN_APP does not match the firmware role");
        index += 1;
    }
}

/// True when the example (placeholder) file was used; the xtensa build refuses this.
pub const IS_EXAMPLE: bool = CONFIG_IS_EXAMPLE;

/// Security type for the STA join.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Security {
    Open = 0,
    Owe = 1,
    Sae = 2,
}

/// Camera frame size (esp32-camera `framesize_t`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameSize {
    Qqvga,
    Qvga,
    Cif,
    Vga,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_is_sane() {
        assert!(IS_EXAMPLE);
        assert!(!R915_UART_OUT && !R915_UART_IN);
        assert_eq!(
            (R915_UART_TX, R915_UART_RX, R915_UART_BAUD),
            (43, 44, 115_200)
        );
        assert_eq!(COUNTRY, "US");
        assert!(NETWORK_NAME.len() <= 32);
        assert!(FPS >= 1);
        assert!(FEC_K <= 15);
        assert!(SUBSCRIBER_COUNT >= 1);
    }

    #[test]
    fn banner_state_matches_the_key() {
        // Host test builds have no HN_APP and the example key is a placeholder. The old
        // generator then emitted SEAL = true with SEAL_KEY = None: a publisher would have sent
        // plaintext under a "sealed" banner.
        assert_eq!(SEAL, SEAL_KEY.is_some());
    }
}
