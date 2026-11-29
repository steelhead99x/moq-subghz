//! IPv4 UDP sockets over lwIP.
use crate::sys::{self, SockAddrIn};
use core::mem::size_of;
use core::net::{Ipv4Addr, SocketAddrV4};

#[derive(Debug, PartialEq, Eq)]
pub enum NetError {
    Socket,
    Bind,
}

/// A UDP socket with a receive timeout. Closed on drop.
pub struct UdpSocket {
    fd: i32,
    /// The receive timeout could not be set: `recv_from` polls without blocking and sleeps this many ms instead.
    poll_ms: u32,
}

fn to_c(a: SocketAddrV4) -> SockAddrIn {
    SockAddrIn {
        sin_len: size_of::<SockAddrIn>() as u8,
        sin_family: sys::AF_INET,
        sin_port: a.port().to_be(),
        sin_addr: a.ip().octets(),
        sin_zero: [0; 8],
    }
}

impl UdpSocket {
    /// New socket; bound to `port` on all interfaces if given, else unbound (send only).
    /// `rx_timeout_ms` bounds every `recv_from`.
    pub fn new(port: Option<u16>, rx_timeout_ms: u32) -> Result<Self, NetError> {
        // SAFETY: plain lwIP call; arguments are constants.
        let fd = unsafe { sys::lwip_socket(2, sys::SOCK_DGRAM, sys::IPPROTO_UDP) };
        if fd < 0 {
            return Err(NetError::Socket);
        }
        let mut s = UdpSocket { fd, poll_ms: 0 }; // from here Drop closes the fd on every error path
        if let Some(p) = port {
            let a = to_c(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, p));
            // SAFETY: `a` is a valid sockaddr_in of the length passed.
            if unsafe { sys::lwip_bind(fd, &a, size_of::<SockAddrIn>() as u32) } < 0 {
                return Err(NetError::Bind);
            }
        }
        let tv = sys::TimeVal {
            tv_sec: i64::from(rx_timeout_ms / 1000),
            tv_usec: ((rx_timeout_ms % 1000) * 1000) as i32,
            _pad: 0,
        };
        // SAFETY: `tv` is a valid timeval of the size passed. On failure `recv_from` would block forever (a relay loop
        // with no traffic would never run its heartbeat or report), so fall back to non-blocking polls with a sleep.
        let r = unsafe {
            sys::lwip_setsockopt(
                fd,
                sys::SOL_SOCKET,
                sys::SO_RCVTIMEO,
                (&tv as *const sys::TimeVal).cast(),
                size_of::<sys::TimeVal>() as u32,
            )
        };
        if r != 0 {
            s.poll_ms = rx_timeout_ms.max(1);
        }
        Ok(s)
    }

    /// Send one datagram. False on error (counted by the callers, never fatal).
    pub fn send_to(&self, data: &[u8], to: SocketAddrV4) -> bool {
        let a = to_c(to);
        // SAFETY: `data` is readable for its length, `a` is a valid sockaddr_in of the length passed.
        let n = unsafe {
            sys::lwip_sendto(
                self.fd,
                data.as_ptr().cast(),
                data.len(),
                0,
                &a,
                size_of::<SockAddrIn>() as u32,
            )
        };
        n >= 0
    }

    /// Receive one datagram into `buf`. `None` on timeout or error.
    pub fn recv_from(&self, buf: &mut [u8]) -> Option<(usize, SocketAddrV4)> {
        let mut a = SockAddrIn {
            sin_len: 0,
            sin_family: 0,
            sin_port: 0,
            sin_addr: [0; 4],
            sin_zero: [0; 8],
        };
        let mut al = size_of::<SockAddrIn>() as u32;
        // SAFETY: `buf` is writable for its length; `a`/`al` are valid out-parameters sized for a sockaddr_in.
        // lwIP MSG_DONTWAIT = 0x08 (only when the timeout could not be set).
        let flags = if self.poll_ms != 0 { 0x08 } else { 0 };
        let n = unsafe {
            sys::lwip_recvfrom(
                self.fd,
                buf.as_mut_ptr().cast(),
                buf.len(),
                flags,
                &mut a,
                &mut al,
            )
        };
        if n <= 0 {
            if self.poll_ms != 0 {
                crate::os::delay_ms(self.poll_ms);
            }
            return None;
        }
        Some((
            n as usize,
            SocketAddrV4::new(Ipv4Addr::from(a.sin_addr), u16::from_be(a.sin_port)),
        ))
    }
}

impl UdpSocket {
    /// Receive one datagram only if one is queued (lwIP MSG_DONTWAIT), never waiting.
    pub fn try_recv_from(&self, buf: &mut [u8]) -> Option<(usize, SocketAddrV4)> {
        let mut a = SockAddrIn { sin_len: 0, sin_family: 0, sin_port: 0, sin_addr: [0; 4], sin_zero: [0; 8] };
        let mut al = size_of::<SockAddrIn>() as u32;
        // SAFETY: as in `recv_from`; MSG_DONTWAIT = 0x08 makes lwIP return at once when nothing is queued.
        let n = unsafe { sys::lwip_recvfrom(self.fd, buf.as_mut_ptr().cast(), buf.len(), 0x08, &mut a, &mut al) };
        (n > 0).then(|| (n as usize, SocketAddrV4::new(Ipv4Addr::from(a.sin_addr), u16::from_be(a.sin_port))))
    }

    /// True when the receive timeout was set (normal); false = polling fallback.
    pub fn timeout_ok(&self) -> bool {
        self.poll_ms == 0
    }
}

impl Drop for UdpSocket {
    fn drop(&mut self) {
        // SAFETY: `fd` was returned by lwip_socket and is closed exactly once, here.
        unsafe { sys::lwip_close(self.fd) };
    }
}
