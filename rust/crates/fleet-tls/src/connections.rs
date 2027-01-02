//! Open connections that somebody else can end: a removed worker's connections and viewers.

use std::{
    collections::HashMap,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Waker},
};

use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::watch,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Shared {
    closed: AtomicBool,
    /// One place for the reading task and one for the writing task: a split stream has two.
    wakers: Mutex<[Option<Waker>; 2]>,
}

impl Shared {
    fn poll_closed(&self, side: usize, cx: &Context<'_>) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return true;
        }
        lock(&self.wakers)[side] = Some(cx.waker().clone());
        // Closed between the first look and the registration: nobody would wake this task.
        self.closed.load(Ordering::Acquire)
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        for waker in lock(&self.wakers).iter_mut().filter_map(Option::take) {
            waker.wake();
        }
    }
}

/// Ends one [`Closable`] stream from outside.
#[derive(Clone)]
pub struct Closer {
    shared: Arc<Shared>,
    /// Sees the stream go away when its sender is dropped.
    gone: watch::Receiver<()>,
}

impl Closer {
    /// End the stream now: reads report the end, writes fail.
    pub fn close(&self) {
        self.shared.close();
    }

    /// Wait until the stream was dropped.
    pub async fn gone(&mut self) {
        while self.gone.changed().await.is_ok() {}
    }
}

/// A stream that a [`Closer`] can end, also after an upgrade moved it into another task.
pub struct Closable<S> {
    inner: S,
    shared: Arc<Shared>,
    _alive: watch::Sender<()>,
    /// Holds whatever must live as long as the stream.
    _keep: Option<Box<dyn Send + Sync>>,
}

impl<S> Closable<S> {
    pub fn new(inner: S) -> (Self, Closer) {
        let shared = Arc::new(Shared::default());
        let (alive, gone) = watch::channel(());
        (
            Self {
                inner,
                shared: shared.clone(),
                _alive: alive,
                _keep: None,
            },
            Closer { shared, gone },
        )
    }

    /// Keep `guard` until this stream is dropped.
    #[must_use]
    pub fn keeping(mut self, guard: impl Send + Sync + 'static) -> Self {
        self._keep = Some(Box::new(guard));
        self
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Closable<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.shared.poll_closed(0, cx) {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> Closable<S> {
    fn poll_open(&self, cx: &Context<'_>) -> io::Result<()> {
        if self.shared.poll_closed(1, cx) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(())
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Closable<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_open(cx)?;
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.poll_open(cx)?;
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_open(cx)?;
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.shared.poll_closed(1, cx) {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[derive(Default)]
struct Registry {
    next: u64,
    open: HashMap<u64, (String, watch::Sender<bool>)>,
}

/// Open connections by owner. Cloning shares the same list.
#[derive(Clone, Default)]
pub struct Connections(Arc<Mutex<Registry>>);

impl Connections {
    /// List a connection of `owner` until the returned entry is dropped.
    pub fn register(&self, owner: impl Into<String>) -> Registered {
        let (tx, rx) = watch::channel(false);
        let mut registry = lock(&self.0);
        let id = registry.next;
        registry.next += 1;
        registry.open.insert(id, (owner.into(), tx));
        Registered {
            list: self.clone(),
            id,
            closed: rx,
        }
    }

    /// End every open connection of `owner`, and return how many there were.
    pub fn close(&self, owner: &str) -> usize {
        self.close_where(|_, o| o == owner)
    }

    /// End every open connection of `owner` but `keep`.
    pub fn close_others(&self, owner: &str, keep: &Registered) -> usize {
        self.close_where(|id, o| o == owner && id != keep.id)
    }

    pub fn close_all(&self) -> usize {
        self.close_where(|_, _| true)
    }

    fn close_where(&self, matches: impl Fn(u64, &str) -> bool) -> usize {
        lock(&self.0)
            .open
            .iter()
            .filter(|(id, (owner, _))| matches(**id, owner))
            .inspect(|(_, (_, tx))| {
                tx.send_replace(true);
            })
            .count()
    }

    pub fn open(&self, owner: &str) -> usize {
        lock(&self.0)
            .open
            .values()
            .filter(|(o, _)| o == owner)
            .count()
    }
}

/// One listed connection.
pub struct Registered {
    list: Connections,
    id: u64,
    closed: watch::Receiver<bool>,
}

impl Registered {
    /// List this connection under another owner: a fleet connection has none until its first
    /// request says which worker it belongs to.
    pub fn set_owner(&self, owner: impl Into<String>) {
        if let Some(entry) = lock(&self.list.0).open.get_mut(&self.id) {
            entry.0 = owner.into();
        }
    }

    /// The list this connection is in.
    pub fn list(&self) -> Connections {
        self.list.clone()
    }

    /// A receiver that [`Registered::wait`] can use without borrowing this entry.
    pub fn watch(&self) -> watch::Receiver<bool> {
        self.closed.clone()
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Resolve once the connection must end; never when it just goes away.
    pub async fn wait(mut closed: watch::Receiver<bool>) {
        if closed.wait_for(|&c| c).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        lock(&self.list.0).open.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const SOON: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn closing_wakes_a_reader_and_a_writer_in_two_tasks() {
        let (near, _far) = tokio::io::duplex(16);
        let (stream, mut closer) = Closable::new(near);
        let (mut read, mut write) = tokio::io::split(stream);
        let reader = tokio::spawn(async move { read.read(&mut [0; 8]).await });
        // The far end never reads, so this fills the pipe and then waits.
        let writer = tokio::spawn(async move { write.write_all(&[0; 64]).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!reader.is_finished() && !writer.is_finished());

        closer.close();
        let read = tokio::time::timeout(SOON, reader)
            .await
            .expect("reader woke");
        assert_eq!(read.unwrap().unwrap(), 0);
        let wrote = tokio::time::timeout(SOON, writer)
            .await
            .expect("writer woke");
        assert_eq!(
            wrote.unwrap().unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        tokio::time::timeout(SOON, closer.gone())
            .await
            .expect("both halves are dropped");
    }

    #[tokio::test]
    async fn closing_an_owner_leaves_the_others_open() {
        let list = Connections::default();
        let a1 = list.register("a");
        let a2 = list.register("a");
        let b = list.register("b");
        assert_eq!(list.close("a"), 2);
        for entry in [&a1, &a2] {
            tokio::time::timeout(SOON, Registered::wait(entry.watch()))
                .await
                .expect("closed");
        }
        assert!(!b.is_closed());
        drop((a1, a2));
        // A connection that finds its owner later ends with that owner, except the one kept.
        let (late, kept) = (list.register(""), list.register("a"));
        late.set_owner("a");
        assert_eq!(list.close_others("a", &kept), 1);
        assert!(late.is_closed() && !kept.is_closed());
        drop((late, kept));
        assert_eq!((list.open("a"), list.open("b")), (0, 1));
        // Gone is not closed: nobody asked for the end of this one.
        let watch = b.watch();
        drop(b);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), Registered::wait(watch))
                .await
                .is_err()
        );
    }
}
