//! Host 是访问目标，不代表对端地址。网卡监听时还要核对 TCP 最后一跳。

use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};

use tokio_util::sync::CancellationToken;

use super::Direct;

#[derive(Clone)]
pub(crate) struct Route {
    pub origin: String,
    pub secure: bool,
    pub stop: CancellationToken,
    pub(super) lan: bool,
}

fn private(ip: Ipv4Addr) -> bool {
    ip.is_private() || matches!(ip.octets(), [100, 64..=127, _, _])
}

impl Direct {
    pub(in crate::remote) fn route(&self, peer: IpAddr, host: &str, secure: bool) -> Option<Route> {
        if !self.config.enabled || self.stop.is_cancelled() {
            return None;
        }
        let lan = !peer.is_loopback();
        if lan {
            let IpAddr::V4(ip) = peer else { return None };
            let trusted = if secure {
                self.config.proxy == Some(ip)
            } else {
                private(ip)
            };
            if !self.config.lan || !self.listening_lan || !trusted {
                return None;
            }
        }
        let scheme = if secure { "https" } else { "http" };
        let origin = format!("{scheme}://{host}");
        let configured = self.config.manual && self.config.address.as_deref() == Some(&origin);
        if !configured {
            if secure {
                return None;
            }
            let address = if self.port == 80 {
                SocketAddrV4::new(host.parse().ok()?, 80)
            } else {
                host.parse::<SocketAddrV4>().ok()?
            };
            if address.port() != self.port || !private(*address.ip()) {
                return None;
            }
        }
        Some(Route {
            origin,
            secure,
            lan,
            stop: if lan { &self.lan_stop } else { &self.stop }.clone(),
        })
    }
}
