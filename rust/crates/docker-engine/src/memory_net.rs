//! The connections of the fake Docker in the tests. They stay in memory, because thousands of
//! cases each start their own daemon, and Windows runs out of ports for them.

use std::collections::BTreeMap;
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::DuplexStream;
use tokio::sync::mpsc;

const SUFFIX: &str = ".memory.localhost";
/// What one direction holds until the other side reads, about as much as a socket.
const BUFFER: usize = 64 << 10;

static NEXT: AtomicUsize = AtomicUsize::new(0);
static LISTENERS: Mutex<BTreeMap<String, mpsc::UnboundedSender<DuplexStream>>> =
    Mutex::new(BTreeMap::new());

/// Takes connections to its own host name until it is dropped, as a socket does.
pub struct MemoryListener {
    host: String,
    incoming: mpsc::UnboundedReceiver<DuplexStream>,
}

impl MemoryListener {
    pub fn bind() -> Self {
        let host = format!("d{}{SUFFIX}", NEXT.fetch_add(1, Ordering::Relaxed));
        let (sender, incoming) = mpsc::unbounded_channel();
        LISTENERS.lock().unwrap().insert(host.clone(), sender);
        Self { host, incoming }
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// Another name for the same daemon, as a second address.
    pub fn second_name(host: &str) -> String {
        let second = format!("again-{host}");
        let mut all = LISTENERS.lock().unwrap();
        let sender = all[host].clone();
        all.insert(second.clone(), sender);
        second
    }

    pub async fn accept(&mut self) -> DuplexStream {
        self.incoming.recv().await.expect("the sender is kept")
    }
}

impl Drop for MemoryListener {
    fn drop(&mut self) {
        LISTENERS.lock().unwrap().remove(&self.host);
    }
}

/// A connection to `host`, or `None` when it is not a name of this module.
pub fn dial(host: &str) -> Option<io::Result<DuplexStream>> {
    if !host.ends_with(SUFFIX) {
        return None;
    }
    let (ours, theirs) = tokio::io::duplex(BUFFER);
    let taken = (LISTENERS.lock().unwrap().get(host)).is_some_and(|l| l.send(theirs).is_ok());
    Some(if taken {
        Ok(ours)
    } else {
        Err(io::ErrorKind::ConnectionRefused.into())
    })
}

#[tokio::test]
async fn a_daemon_that_is_gone_refuses_and_closes_its_connections() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    assert!(dial("127.0.0.1").is_none());
    let (mut one, other) = (MemoryListener::bind(), MemoryListener::bind());
    assert_ne!(one.host(), other.host());
    let host = one.host().to_owned();
    let mut client = dial(&host).unwrap().unwrap();
    let mut server = one.accept().await;
    client.write_all(b"ping").await.unwrap();
    let mut got = [0; 4];
    server.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"ping");
    drop(server);
    assert_eq!(client.read(&mut got).await.unwrap(), 0);
    assert!(client.write_all(b"ping").await.is_err());
    let mut waiting = dial(&host).unwrap().unwrap();
    drop(one);
    assert_eq!(waiting.read(&mut got).await.unwrap(), 0);
    let refused = dial(&host).unwrap().unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::ConnectionRefused);
}
