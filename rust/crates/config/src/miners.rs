//! Target grammar from app/miner_read.py. Name resolution belongs to the
//! reader and must recheck every returned address before connecting.
use crate::addresses::dns_name;
use std::net::{IpAddr, Ipv6Addr};

pub struct Miner {
    pub protocol: &'static str,
    pub host: String,
    pub port: u16,
    pub url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinerError {
    TooMany,
    Malformed(usize),
    AddressNotAllowed(usize),
}

#[derive(Default)]
pub struct Miners {
    pub targets: Vec<Miner>,
    pub errors: Vec<MinerError>,
}

impl Miners {
    pub(crate) fn parse(raw: &str) -> Self {
        let mut result = Self::default();
        if raw.trim().is_empty() {
            return result;
        }
        if raw.split(',').nth(64).is_some() {
            result.errors.push(MinerError::TooMany);
            return result;
        }
        for (i, entry) in raw.split(',').enumerate() {
            match target(entry.trim(), i + 1) {
                Err(error) => result.errors.push(error),
                Ok(t) => {
                    if !result
                        .targets
                        .iter()
                        .any(|m| m.protocol == t.protocol && m.host == t.host && m.port == t.port)
                    {
                        result.targets.push(t);
                    }
                }
            }
        }
        result
    }
}

fn target(raw: &str, index: usize) -> Result<Miner, MinerError> {
    let bad = MinerError::Malformed(index);
    if raw.len() > 200 || !raw.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(bad);
    }
    let (scheme, authority) = raw.split_once("://").ok_or(bad)?;
    let (protocol, default_port) = match scheme.to_ascii_lowercase().as_str() {
        "axeos" => ("axeos", 80),
        "cgminer" => ("cgminer", 4028),
        _ => return Err(bad),
    };
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest.split_once(']').ok_or(bad)?;
        if host.contains('%') || host.parse::<Ipv6Addr>().is_err() {
            return Err(bad);
        }
        (
            host,
            if tail.is_empty() {
                None
            } else {
                Some(tail.strip_prefix(':').ok_or(bad)?)
            },
        )
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, None), |(h, p)| (h, Some(p)));
        if !dns_name(host) {
            return Err(bad);
        }
        (host, port)
    };
    let explicit = port
        .map(|s| {
            if s.len() > 5 || !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad);
            }
            s.parse::<u16>().ok().filter(|&n| n > 0).ok_or(bad)
        })
        .transpose()?;
    let host = match host.parse::<IpAddr>() {
        Ok(ip) => {
            let ip = ip.to_canonical();
            let allowed = match ip {
                IpAddr::V4(addr) => addr.is_private(),
                IpAddr::V6(addr) => {
                    addr.is_unique_local()
                        && addr != Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254)
                }
            };
            if !allowed {
                return Err(MinerError::AddressNotAllowed(index));
            }
            ip.to_string()
        }
        Err(_) => host.to_ascii_lowercase(),
    };
    let authority = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let mut url = format!("{protocol}://{authority}");
    if let Some(port) = explicit {
        url.push_str(&format!(":{port}"));
    }
    Ok(Miner {
        protocol,
        host,
        port: explicit.unwrap_or(default_port),
        url,
    })
}
