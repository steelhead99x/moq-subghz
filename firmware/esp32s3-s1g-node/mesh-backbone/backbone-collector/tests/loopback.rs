//! Real UDP on 127.0.0.1 (ephemeral port): the only network these tests touch.
use backbone_collector::{sntp_answer, Collector};
use hn_mesh::frame::{encode, Header, Kind, DST_COLLECTOR};
use hn_mesh::sntp;
use std::net::UdpSocket;
use std::time::Duration;

#[test]
fn telemetry_over_loopback_and_sntp_answer() {
    let srv = UdpSocket::bind("127.0.0.1:0").unwrap();
    srv.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let cli = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut b = [0u8; 256];
    let n = encode(
        &Header {
            kind: Kind::Telemetry,
            flags: 0,
            src: 3,
            dst: DST_COLLECTOR,
            seq: 1,
        },
        b"WS-LINK v1 radio=wifi metric=mesh_layer value=2 unit=layer\n",
        &mut b,
    )
    .unwrap();
    cli.send_to(&b[..n], srv.local_addr().unwrap()).unwrap();
    let mut rx = [0u8; 2048];
    let (m, _) = srv.recv_from(&mut rx).unwrap();
    let mut c = Collector::new();
    let mut lines = vec![];
    c.handle(&rx[..m], 0, |l| lines.push(l.to_string()));
    assert_eq!(
        lines,
        ["WS-LINK v1 radio=wifi metric=mesh_layer value=2 unit=layer node=3"]
    );

    let req = sntp::encode_request(1_700_000_000_000_000);
    cli.send_to(&req, srv.local_addr().unwrap()).unwrap();
    let (m, from) = srv.recv_from(&mut rx).unwrap();
    let ans = sntp_answer(&rx[..m], 3, 1_700_000_000_000_100).unwrap();
    srv.send_to(&ans, from).unwrap();
    cli.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let (m, _) = cli.recv_from(&mut rx).unwrap();
    assert!(sntp::decode_response(&rx[..m], 1_700_000_000_000_000).is_ok());
}
