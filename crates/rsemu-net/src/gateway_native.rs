//! Native host networking (TCP/UDP NAT, dynamic port forwards, DNS resolution) for `Gateway`.

use std::io::{ErrorKind, Read, Write};
use std::net::{
    Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream, ToSocketAddrs, UdpSocket,
};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use smoltcp::iface::{Interface, SocketHandle, SocketSet};
use smoltcp::socket::tcp;
use smoltcp::wire::{IpAddress, IpListenEndpoint};

use crate::PortForward;
use crate::telemetry::ActiveTcpSession;

const TCP_BUF_SIZE: usize = 16_384;

enum HostConn {
    Connecting(Receiver<Result<TcpStream, String>>),
    Connected(TcpStream),
    Closed,
}

pub struct TcpProxyConn {
    pub id: u64,
    pub inbound: bool,
    pub local: String,
    pub remote: String,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub key: Option<(Ipv4Addr, u16, Ipv4Addr, u16)>,
    pub handle: SocketHandle,
    host: HostConn,
    to_host: Vec<u8>,
    to_mcu: Vec<u8>,
    host_eof: bool,
    host_shutdown_sent: bool,
}

impl TcpProxyConn {
    pub fn new_outbound(
        id: u64,
        handle: SocketHandle,
        key: (Ipv4Addr, u16, Ipv4Addr, u16),
        dst_ip: Ipv4Addr,
        dst_port: u16,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let target = SocketAddrV4::new(dst_ip, dst_port);
        thread::spawn(move || {
            let res = TcpStream::connect(target)
                .and_then(|s| s.set_nonblocking(true).map(|()| s))
                .map_err(|e| format!("{target}: {e}"));
            let _ = tx.send(res);
        });
        Self {
            id,
            inbound: false,
            local: format!("{}:{}", key.0, key.1),
            remote: format!("{dst_ip}:{dst_port}"),
            tx_bytes: 0,
            rx_bytes: 0,
            key: Some(key),
            handle,
            host: HostConn::Connecting(rx),
            to_host: Vec::new(),
            to_mcu: Vec::new(),
            host_eof: false,
            host_shutdown_sent: false,
        }
    }

    pub fn new_inbound(
        id: u64,
        handle: SocketHandle,
        stream: TcpStream,
        local: String,
        remote: String,
    ) -> Self {
        Self {
            id,
            inbound: true,
            local,
            remote,
            tx_bytes: 0,
            rx_bytes: 0,
            key: None,
            handle,
            host: HostConn::Connected(stream),
            to_host: Vec::new(),
            to_mcu: Vec::new(),
            host_eof: false,
            host_shutdown_sent: false,
        }
    }

    pub fn snapshot(&self, sockets: &SocketSet<'_>) -> ActiveTcpSession {
        let state = format!("{:?}", sockets.get::<tcp::Socket<'_>>(self.handle).state());
        ActiveTcpSession {
            id: self.id,
            inbound: self.inbound,
            local: self.local.clone(),
            remote: self.remote.clone(),
            state,
            tx_bytes: self.tx_bytes,
            rx_bytes: self.rx_bytes,
        }
    }

    pub fn pump(&mut self, sockets: &mut SocketSet<'_>) -> bool {
        let sock = sockets.get_mut::<tcp::Socket<'_>>(self.handle);
        if let HostConn::Connecting(rx) = &self.host {
            match rx.try_recv() {
                Ok(Ok(stream)) => self.host = HostConn::Connected(stream),
                Ok(Err(err)) => {
                    tracing::debug!("TCP NAT connect failed: {err}");
                    sock.abort();
                    self.host = HostConn::Closed;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    sock.abort();
                    self.host = HostConn::Closed;
                }
            }
        }
        if let HostConn::Connected(stream) = &mut self.host {
            if sock.can_recv() && self.to_host.len() < TCP_BUF_SIZE {
                let mut tmp = [0u8; 4096];
                if let Ok(n) = sock.recv_slice(&mut tmp)
                    && n > 0
                {
                    self.to_host.extend_from_slice(&tmp[..n]);
                    self.tx_bytes += n as u64;
                }
            }
            if !self.to_host.is_empty() {
                match stream.write(&self.to_host) {
                    Ok(0) => self.host = HostConn::Closed,
                    Ok(n) => {
                        self.to_host.drain(..n);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(e) => {
                        tracing::debug!("TCP proxy write error: {e}");
                        sock.abort();
                        self.host = HostConn::Closed;
                    }
                }
            }
            if self.to_host.is_empty()
                && sock.recv_queue() == 0
                && !self.host_shutdown_sent
                && matches!(
                    sock.state(),
                    tcp::State::CloseWait
                        | tcp::State::Closing
                        | tcp::State::LastAck
                        | tcp::State::Closed
                )
                && let HostConn::Connected(s) = &self.host
            {
                let _ = s.shutdown(Shutdown::Write);
                self.host_shutdown_sent = true;
            }
        }
        if let HostConn::Connected(stream) = &mut self.host {
            if !self.host_eof && self.to_mcu.len() < TCP_BUF_SIZE {
                let mut tmp = [0u8; 4096];
                match stream.read(&mut tmp) {
                    Ok(0) => self.host_eof = true,
                    Ok(n) => {
                        self.to_mcu.extend_from_slice(&tmp[..n]);
                        self.rx_bytes += n as u64;
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(e) => {
                        tracing::debug!("TCP proxy read error: {e}");
                        self.host_eof = true;
                        sock.abort();
                        self.host = HostConn::Closed;
                    }
                }
            }
            if !self.to_mcu.is_empty()
                && sock.can_send()
                && let Ok(n) = sock.send_slice(&self.to_mcu)
                && n > 0
            {
                self.to_mcu.drain(..n);
            }
            if self.host_eof && self.to_mcu.is_empty() && sock.may_send() {
                sock.close();
            }
        }
        matches!(self.host, HostConn::Closed)
            || (sock.state() == tcp::State::Closed && self.to_host.is_empty())
    }
}

pub struct ForwardListener {
    pub listener: TcpListener,
    pub local_port: u16,
    pub mcu_port: u16,
}

impl ForwardListener {
    pub fn bind(fwd: PortForward) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", fwd.host_port)).map_err(|e| {
            format!(
                "failed to bind port forward 127.0.0.1:{}: {e}",
                fwd.host_port
            )
        })?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("failed to set forward listener non-blocking: {e}"))?;
        let local_port = listener
            .local_addr()
            .map_err(|e| format!("failed to read forward listener local addr: {e}"))?
            .port();
        tracing::info!(
            host_port = local_port,
            mcu_port = fwd.mcu_port,
            "bound TCP port forward"
        );
        Ok(Self {
            listener,
            local_port,
            mcu_port: fwd.mcu_port,
        })
    }
}

pub fn make_tcp_socket() -> tcp::Socket<'static> {
    let mut sock = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
        tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
    );
    sock.set_ack_delay(None);
    sock
}

pub fn listen_any_ip(
    sockets: &mut SocketSet<'_>,
    dst_ip: Ipv4Addr,
    dst_port: u16,
) -> Option<SocketHandle> {
    let mut sock = make_tcp_socket();
    let ep = IpListenEndpoint {
        addr: Some(IpAddress::from(dst_ip)),
        port: dst_port,
    };
    if let Err(e) = sock.listen(ep) {
        tracing::warn!("outbound NAT socket listen failed on {dst_ip}:{dst_port}: {e:?}");
        return None;
    }
    Some(sockets.add(sock))
}

pub fn accept_forwards(
    forwards: &[ForwardListener],
    mcu_ip: Ipv4Addr,
    iface: &mut Interface,
    sockets: &mut SocketSet<'_>,
    ephemeral_port: &mut u16,
    next_id: &mut u64,
    conns: &mut Vec<TcpProxyConn>,
) {
    for fwd in forwards {
        while let Ok((stream, _)) = fwd.listener.accept() {
            if stream.set_nonblocking(true).is_err() {
                continue;
            }
            let src_port = *ephemeral_port;
            *ephemeral_port = if *ephemeral_port >= 60_000 {
                40_000
            } else {
                *ephemeral_port + 1
            };
            let mut sock = make_tcp_socket();
            if let Err(e) = sock.connect(
                iface.context(),
                (IpAddress::from(mcu_ip), fwd.mcu_port),
                src_port,
            ) {
                tracing::warn!(
                    "port forward connect to {mcu_ip}:{} failed: {e:?}",
                    fwd.mcu_port
                );
                continue;
            }
            let id = *next_id;
            *next_id += 1;
            conns.push(TcpProxyConn::new_inbound(
                id,
                sockets.add(sock),
                stream,
                format!("127.0.0.1:{}", fwd.local_port),
                format!("{mcu_ip}:{}", fwd.mcu_port),
            ));
        }
    }
}

pub struct UdpNatEntry {
    pub socket: UdpSocket,
    pub mcu_mac: [u8; 6],
    pub mcu_ip: Ipv4Addr,
    pub mcu_port: u16,
    pub dst_ip: Ipv4Addr,
    pub dst_port: u16,
}

pub fn resolve_ipv4_host(name: &str) -> Option<Ipv4Addr> {
    (name, 0u16)
        .to_socket_addrs()
        .ok()?
        .find_map(|addr| match addr {
            SocketAddr::V4(v4) => Some(*v4.ip()),
            SocketAddr::V6(_) => None,
        })
}
