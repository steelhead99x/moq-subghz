//! Host-side counters of the 802.11ah stack (round 13): `mmwlan_get_umac_stats` of the newer SDK release (the AP
//! sink and the `--new-sdk` source). They tell where a lost or slow packet went on the host side of the radio:
//! the transmit queue was full (`txq_dropped`), the receive queue was full (`rxq_dropped`), the driver had no buffer
//! for a received page (`rx_alloc_fail`), the A-MPDU reorder buffer overflowed or timed out, the radio restarted.
//! The engines clear them when a step starts and print them when it ends, so every value belongs to one step.
use crate::lines::{ws_link, StepTags};
use alloc::string::String;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UmacStats {
    pub txq_dropped: u32,
    pub rxq_dropped: u32,
    pub txq_high_water: u8,
    pub rxq_high_water: u8,
    pub rx_alloc_fail: u32,
    pub rx_read_fail: u32,
    pub reorder_overflow: u32,
    pub reorder_timedout: u32,
    pub reorder_high_water: u8,
    pub hw_restarts: u16,
    /// The stack's "current RSSI value for AP": meaningful on a station; on the AP node the header gives no meaning.
    pub rssi_dbm: i16,
}

/// The `umac_*` lines of one step.
pub fn lines(o: &mut String, t: &StepTags, u: &UmacStats) {
    for (m, v, unit) in [
        ("umac_txq_dropped", i64::from(u.txq_dropped), "count"),
        ("umac_rxq_dropped", i64::from(u.rxq_dropped), "count"),
        ("umac_txq_hwm", i64::from(u.txq_high_water), "frames"),
        ("umac_rxq_hwm", i64::from(u.rxq_high_water), "frames"),
        ("umac_rx_alloc_fail", i64::from(u.rx_alloc_fail), "count"),
        ("umac_rx_read_fail", i64::from(u.rx_read_fail), "count"),
        ("umac_reorder_overflow", i64::from(u.reorder_overflow), "count"),
        ("umac_reorder_timedout", i64::from(u.reorder_timedout), "count"),
        ("umac_reorder_hwm", i64::from(u.reorder_high_water), "frames"),
        ("umac_hw_restarts", i64::from(u.hw_restarts), "count"),
    ] {
        ws_link(o, m, v, unit, Some(t), &[]);
    }
    if u.rssi_dbm != 0 {
        ws_link(o, "umac_rssi_dbm", i64::from(u.rssi_dbm), "dBm", Some(t), &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lines::parse_row;

    #[test]
    fn eleven_lines_with_rssi_ten_without() {
        let t = StepTags { run: 1, step: 4, mode: "plain", size: 1400, offered_bps: 1, mcs: -1 };
        let mut o = String::new();
        lines(&mut o, &t, &UmacStats { txq_dropped: 3, rssi_dbm: -40, ..Default::default() });
        let rows: alloc::vec::Vec<_> = o.lines().filter_map(parse_row).collect();
        assert_eq!(rows.len(), 11);
        assert_eq!((rows[0].metric.as_str(), rows[0].value, rows[0].step), ("umac_txq_dropped", 3, Some(4)));
        assert_eq!(rows[10].value, -40);
        let mut o = String::new();
        lines(&mut o, &t, &UmacStats::default());
        assert_eq!(o.lines().count(), 10);
    }
}
