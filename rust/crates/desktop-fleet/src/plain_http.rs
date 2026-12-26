//! Plain http only to addresses at home.
//!
//! A name such as `nas` or `worker.lan` passes the check of the written address by its spelling,
//! and DNS can still answer with a public address. The key would then cross the internet in clear
//! text. So the client for `http://` looks the name up itself and connects only to addresses that
//! pass the rule of a written one. There is no second lookup after the check. Go has no such check.

use cashpilot_desktop_app::{BoxFuture, cleartext_allowed, is_metadata_ip};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::error::Error;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::{fmt, io};

/// Why no request goes out over plain http. It names no address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refused {
    Public,
    Loopback,
    Metadata,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Public => "the name leads to a public address over plain http",
            Self::Loopback => "the name leads to loopback",
            Self::Metadata => "the name leads to a cloud metadata address",
        })
    }
}

impl Error for Refused {}

type Rule = fn(IpAddr) -> Result<(), Refused>;
type Lookup = dyn Fn(String) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> + Send + Sync;

/// The rule for a worker: at home, and not this computer.
pub(crate) fn worker_address(ip: IpAddr) -> Result<(), Refused> {
    let ip = ip.to_canonical();
    if ip.is_loopback() || ip.is_unspecified() {
        return Err(Refused::Loopback);
    }
    at_home(ip)
}

/// The rule for the server that this computer joins: at home, or this computer.
pub(crate) fn server_address(ip: IpAddr) -> Result<(), Refused> {
    at_home(ip.to_canonical())
}

fn at_home(ip: IpAddr) -> Result<(), Refused> {
    if is_metadata_ip(ip) {
        Err(Refused::Metadata)
    } else if cleartext_allowed(&ip.to_string()) {
        Ok(())
    } else {
        Err(Refused::Public)
    }
}

/// The lookup of the client for `http://`.
struct AtHome {
    rule: Rule,
    lookup: Arc<Lookup>,
}

impl Resolve for AtHome {
    fn resolve(&self, name: Name) -> Resolving {
        let (rule, answer) = (self.rule, (self.lookup)(name.as_str().to_owned()));
        Box::pin(async move {
            let kept = keep(answer.await?, rule)?;
            Ok(Box::new(kept.into_iter()) as Addrs)
        })
    }
}

/// The addresses that the request may go to. A public one is left out, so a name that also has a
/// private one works. One that must never be a target refuses the whole answer, as in the server.
fn keep(
    answer: Vec<SocketAddr>,
    rule: Rule,
) -> Result<Vec<SocketAddr>, Box<dyn Error + Send + Sync>> {
    if answer.is_empty() {
        return Err(io::Error::from(io::ErrorKind::NotFound).into());
    }
    let mut kept = Vec::new();
    for addr in answer {
        match rule(addr.ip()) {
            Ok(()) => kept.push(addr),
            Err(Refused::Public) => {}
            Err(never) => return Err(never.into()),
        }
    }
    if kept.is_empty() {
        return Err(Refused::Public.into());
    }
    Ok(kept)
}

/// Why the lookup let no request out, when that is what stopped it.
pub(crate) fn refused(err: &reqwest::Error) -> Option<Refused> {
    let mut cause = err.source();
    while let Some(c) = cause {
        if let Some(why) = c.downcast_ref::<Refused>() {
            return Some(*why);
        }
        cause = c.source();
    }
    None
}

/// One client for `https://`, where every address is right, and one for `http://`. The second
/// uses no proxy: a proxy would look the name up itself and read the key.
pub(crate) struct Clients {
    https: reqwest::Client,
    plain: reqwest::Client,
}

impl Clients {
    pub(crate) fn new(
        client: impl Fn() -> reqwest::ClientBuilder,
        rule: Rule,
    ) -> reqwest::Result<Self> {
        let lookup: Arc<Lookup> = Arc::new(|name| {
            Box::pin(async move { Ok(tokio::net::lookup_host((name, 0)).await?.collect()) })
        });
        Self::with_lookup(client, rule, lookup)
    }

    fn with_lookup(
        client: impl Fn() -> reqwest::ClientBuilder,
        rule: Rule,
        lookup: Arc<Lookup>,
    ) -> reqwest::Result<Self> {
        let at_home = Arc::new(AtHome { rule, lookup });
        Ok(Self {
            https: client().build()?,
            plain: client().no_proxy().dns_resolver(at_home).build()?,
        })
    }

    pub(crate) fn of(&self, url: &str) -> &reqwest::Client {
        if url::Url::parse(url).is_ok_and(|url| url.scheme() == "https") {
            &self.https
        } else {
            &self.plain
        }
    }
}

/// A listener on this computer that stands for another one, for the tests of both clients.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    pub(crate) const PUBLIC: &str = "8.8.8.8";

    /// In a test, `127.0.0.1` stands for a computer at home, and `127.0.0.2` and `::1` for a
    /// public one. Everything else is what it is.
    pub(crate) fn one_at_home(ip: IpAddr) -> IpAddr {
        match ip.to_string().as_str() {
            "127.0.0.1" => "192.168.1.80".parse().unwrap(),
            "127.0.0.2" | "::1" => PUBLIC.parse().unwrap(),
            _ => ip,
        }
    }

    /// Here `127.0.0.1` stands for a public computer, so every host can run the test.
    pub(crate) fn all_public(ip: IpAddr) -> IpAddr {
        if ip.is_loopback() {
            PUBLIC.parse().unwrap()
        } else {
            ip
        }
    }

    /// Clients whose lookup gives these answers in turn, and the last one from then on. Without any,
    /// the lookup never ends.
    pub(crate) fn clients(
        client: impl Fn() -> reqwest::ClientBuilder,
        rule: Rule,
        answers: &[&[&str]],
    ) -> Clients {
        let parse = |one: &&[&str]| -> Vec<SocketAddr> {
            let ips = one.iter().map(|ip| ip.parse::<IpAddr>().unwrap());
            ips.map(|ip| SocketAddr::new(ip, 0)).collect()
        };
        let left = Mutex::new(answers.iter().rev().map(parse).collect::<Vec<_>>());
        let lookup: Arc<Lookup> = Arc::new(move |_| {
            let mut left = left.lock().unwrap();
            if left.is_empty() {
                return Box::pin(std::future::pending());
            }
            let answer = if left.len() > 1 {
                left.pop().unwrap()
            } else {
                left[0].clone()
            };
            Box::pin(async move { Ok(answer) })
        });
        Clients::with_lookup(client, rule, lookup).unwrap()
    }

    /// The same with another client for `https://`.
    pub(crate) fn with_https(clients: Clients, https: reqwest::Client) -> Clients {
        Clients { https, ..clients }
    }

    /// Counts its connections, and answers each request with an error.
    pub(crate) fn count(listener: TcpListener) -> Arc<AtomicUsize> {
        let reached = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&reached);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let (mut read, mut chunk) = (Vec::new(), [0u8; 4096]);
                // The body here is short and comes with the head.
                while !read.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut chunk).await {
                        // TLS begins with this byte, and its client says no more until it is answered.
                        Ok(n) if n > 0 && read.is_empty() && chunk[0] == 0x16 => break,
                        Ok(n) if n > 0 => read.extend_from_slice(&chunk[..n]),
                        _ => break,
                    }
                }
                let answer = "HTTP/1.1 500 no\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                let _ = sock.write_all(answer.as_bytes()).await;
            }
        });
        reached
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(answer: &[&str], rule: Rule) -> Result<Vec<String>, Option<Refused>> {
        let answer = answer
            .iter()
            .map(|ip| SocketAddr::new(ip.parse().unwrap(), 0));
        match keep(answer.collect(), rule) {
            Ok(kept) => Ok(kept.iter().map(|addr| addr.ip().to_string()).collect()),
            Err(e) => Err(e.downcast_ref::<Refused>().copied()),
        }
    }

    #[test]
    fn only_the_addresses_at_home_are_kept() {
        let home = [
            "192.168.1.80",
            "100.100.1.5",
            "fd00::5",
            "fe80::5",
            "::ffff:10.0.0.5",
        ];
        assert_eq!(kept(&home, worker_address).unwrap(), home);
        let mixed = ["2001:4860:4860::8888", "192.168.1.80", "8.8.8.8"];
        assert_eq!(kept(&mixed, worker_address).unwrap(), ["192.168.1.80"]);
        for (answer, why) in [
            (&["8.8.8.8", "2001:4860:4860::8888"][..], Refused::Public),
            (&["::ffff:8.8.8.8"], Refused::Public),
            (&["127.0.0.1"], Refused::Loopback),
            (&["::ffff:127.0.0.1"], Refused::Loopback),
            (&["0.0.0.0"], Refused::Loopback),
            (&["::"], Refused::Loopback),
            (&["192.168.1.80", "::1"], Refused::Loopback),
            (&["169.254.169.254"], Refused::Metadata),
            (&["::ffff:169.254.169.254"], Refused::Metadata),
            (&["169.254.170.2"], Refused::Metadata),
            (&["192.168.1.80", "fd00:ec2::254"], Refused::Metadata),
        ] {
            assert_eq!(kept(answer, worker_address), Err(Some(why)), "{answer:?}");
        }
        // The server can run on this computer.
        for own in ["127.0.0.1", "::1", "::ffff:127.0.0.1", "192.168.1.10"] {
            assert_eq!(kept(&[own], server_address).unwrap(), [own]);
        }
        for (answer, why) in [
            ("8.8.8.8", Refused::Public),
            ("0.0.0.0", Refused::Public),
            ("169.254.169.254", Refused::Metadata),
            ("fd00:ec2::254", Refused::Metadata),
        ] {
            assert_eq!(kept(&[answer], server_address), Err(Some(why)));
        }
        // No answer is an ordinary failure of the lookup.
        assert_eq!(kept(&[], worker_address), Err(None));
    }

    /// The client gets nothing else from the lookup, so it cannot connect to anything else.
    #[tokio::test]
    async fn the_client_is_given_only_the_addresses_at_home() {
        let answer = ["2001:4860:4860::8888", "192.168.1.80", "8.8.8.8"];
        let answer = answer.map(|ip| SocketAddr::new(ip.parse().unwrap(), 0));
        let lookup: Arc<Lookup> = Arc::new(move |name| {
            assert_eq!(name, "worker.lan");
            Box::pin(async move { Ok(answer.to_vec()) })
        });
        for rule in [worker_address as Rule, server_address] {
            let lookup = Arc::clone(&lookup);
            let given = AtHome { rule, lookup }.resolve("worker.lan".parse().unwrap());
            let given: Vec<SocketAddr> = given.await.unwrap().collect();
            assert_eq!(given, [answer[1]]);
        }
    }
}
