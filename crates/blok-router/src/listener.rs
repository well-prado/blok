//! Binding a listener that a second process can share (CLOUD-49): an upgrade starts the new
//! edge on the same ports while the old one drains.

use std::io;
use std::net::SocketAddr;

use tokio::net::{TcpListener, TcpSocket};

/// Backlog of every edge listener.
const BACKLOG: u32 = 1024;

/// Binds `addr` with `SO_REUSEADDR` and, on Unix, `SO_REUSEPORT`: another process (the next
/// version of the edge) can bind the same address while this one still serves, and the kernel
/// spreads new connections between them until this one closes its listener. On Linux,
/// `net.ipv4.tcp_migrate_req=1` also moves connections still half-open on a listener that
/// closes to the one that stays, instead of resetting them.
pub fn bind_reuseport(addr: SocketAddr) -> io::Result<TcpListener> {
    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    socket.set_reuseaddr(true)?;
    #[cfg(all(
        unix,
        not(target_os = "solaris"),
        not(target_os = "illumos"),
        not(target_os = "cygwin"),
        not(target_os = "nuttx"),
    ))]
    socket.set_reuseport(true)?;
    socket.set_nodelay(true)?;
    socket.bind(addr)?;
    socket.listen(BACKLOG)
}
