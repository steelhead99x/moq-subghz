//! Build-time policy for the imported node images.

pub(crate) fn validate(
    operation: Option<&str>,
    hardware_target: bool,
    standalone_receiver: bool,
    raw_transmit: bool,
) -> Result<(), &'static str> {
    match operation {
        Some("conducted") => Ok(()),
        Some("part15") if raw_transmit => Err("raw 915 MHz transmit requires an RF-contained setup and [regulatory] operation = \"conducted\""),
        Some("part15") => Ok(()),
        Some("amateur") => Err("this firmware does not implement Part 97 transmit"),
        Some(_) => Err("[regulatory] operation must be \"part15\" or \"conducted\""),
        None if raw_transmit || (hardware_target && !standalone_receiver) =>
            Err("set [regulatory] operation explicitly before building a transmitting image"),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::validate;

    #[test]
    fn transmitting_board_requires_explicit_non_amateur_operation() {
        assert!(validate(None, true, false, false).is_err());
        assert!(validate(Some("amateur"), true, false, false).is_err());
        assert!(validate(Some("Part15"), true, false, false).is_err());
        assert!(validate(Some("part15"), true, false, false).is_ok());
        assert!(validate(None, false, false, false).is_ok());
    }

    #[test]
    fn raw_transmit_requires_rf_containment_in_every_role() {
        for standalone in [false, true] {
            assert!(validate(None, true, standalone, true).is_err());
            assert!(validate(Some("part15"), true, standalone, true).is_err());
            assert!(validate(Some("conducted"), true, standalone, true).is_ok());
        }
        assert!(validate(None, true, true, false).is_ok());
    }
}
