//! The payment service on the phone's fips address, port [`PAY_PORT`]:
//! the buyers' TCP connections, taken off the mesh by the bridge
//! ([`super::claim`]) and ended in a user-space stack (`ipstack`), each
//! answered by the service as a connection from the address fips vouches
//! for. The phone cannot listen with a socket of its own: while apps are
//! routed into the mesh, the app's own traffic is left out of its tunnel
//! (`meshhttp`'s module notes).

use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use fips_exit_payd::Service;
use ipstack::{IpStack, IpStackConfig, IpStackStream};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::PAY_PORT;

/// The packets the stack writes: one whole IPv6 packet each, to the mesh.
pub type Egress = Box<dyn Fn(Vec<u8>) + Send + Sync>;

/// A stack's "device": the packets taken for it, in; the stack's, out.
pub(super) struct Device {
    inbound: tokio::sync::mpsc::Receiver<Vec<u8>>,
    egress: Egress,
}

impl Device {
    pub(super) fn new(inbound: tokio::sync::mpsc::Receiver<Vec<u8>>, egress: Egress) -> Device {
        Device { inbound, egress }
    }
}

impl AsyncRead for Device {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        loop {
            match self.inbound.poll_recv(cx) {
                // The stack reads a packet at a time into a buffer of its
                // MTU: one that does not fit is no packet of its.
                Poll::Ready(Some(packet)) if packet.len() > buf.remaining() => continue,
                Poll::Ready(Some(packet)) => {
                    buf.put_slice(&packet);
                    return Poll::Ready(Ok(()));
                }
                // Selling stopped: ending the read ends the stack.
                Poll::Ready(None) => return Poll::Ready(Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed"))),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl AsyncWrite for Device {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        (self.egress)(buf.to_vec());
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// The IPv6 packets' size on the mesh: what every IPv6 link carries.
const MTU: u16 = 1280;

/// Answer every connection to `ours`, port [`PAY_PORT`], that arrives on
/// `inbound`, till it closes. Run on a multi-threaded runtime: `ipstack`
/// waits for a connection's task when it is dropped, which only such a
/// runtime allows (`forward.rs`, `AppTcp`).
pub async fn serve(inbound: tokio::sync::mpsc::Receiver<Vec<u8>>, egress: Egress, service: Arc<Service>, ours: Ipv6Addr) {
    let device = Device::new(inbound, egress);
    let mut config = IpStackConfig::default();
    config.mtu_unchecked(MTU);
    config.packet_information(false);
    let mut stack = IpStack::new(config, device);
    let here = SocketAddr::from((ours, PAY_PORT));
    loop {
        match stack.accept().await {
            // `peer_addr` is where it was sent; `local_addr`, who sent it.
            Ok(IpStackStream::Tcp(tcp)) if tcp.peer_addr() == here => {
                let IpAddr::V6(buyer) = tcp.local_addr().ip() else { continue };
                service.connection(tcp, IpAddr::V6(buyer)).await;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
}
