//! The two halves of a `docker exec` whose input and output are both attached.
//!
//! Both carry plain bytes. To end in order: shut the input down, read the output to its end, then
//! drop both. A process that only watches its input may outlive a connection that is just dropped.

use std::io::{Error, ErrorKind, Result};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncBufRead, AsyncRead, BufReader, ReadBuf, ReadHalf, WriteHalf};

/// Docker's stream numbers.
const STDOUT: u8 = 1;
const LAST_STREAM: u8 = 2;
const HEADER: usize = 8;

pub struct ExecStream {
    /// The standard output of the command.
    pub output: ExecOutput<ReadHalf<TokioIo<Upgraded>>>,
    /// The standard input of the command. Shutting it down gives the command the end of its input.
    pub input: WriteHalf<TokioIo<Upgraded>>,
}

impl ExecStream {
    pub(crate) fn new(upgraded: Upgraded) -> Self {
        let (output, input) = tokio::io::split(TokioIo::new(upgraded));
        Self {
            output: ExecOutput::new(output),
            input,
        }
    }
}

/// Takes standard output out of Docker's stream format: an 8-byte header with the stream number
/// and the length, then that many bytes. An end inside a part is an error, not an end.
pub struct ExecOutput<R> {
    wire: BufReader<R>,
    header: [u8; HEADER],
    header_len: usize,
    part_left: usize,
}

impl<R: AsyncRead> ExecOutput<R> {
    fn new(wire: R) -> Self {
        Self {
            wire: BufReader::new(wire),
            header: [0; HEADER],
            header_len: 0,
            part_left: 0,
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for ExecOutput<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<Result<()>> {
        let this = self.get_mut();
        while buf.remaining() > 0 {
            let bytes = ready!(Pin::new(&mut this.wire).poll_fill_buf(cx))?;
            if bytes.is_empty() {
                return Poll::Ready(if this.header_len == 0 {
                    Ok(())
                } else {
                    Err(Error::new(
                        ErrorKind::UnexpectedEof,
                        "Docker's stream ended inside a part",
                    ))
                });
            }
            if this.header_len < HEADER {
                let used = bytes.len().min(HEADER - this.header_len);
                this.header[this.header_len..][..used].copy_from_slice(&bytes[..used]);
                let have = this.header_len + used;
                if have == HEADER {
                    let [stream, 0, 0, 0, length @ ..] = this.header else {
                        return Poll::Ready(Err(not_docker()));
                    };
                    if stream > LAST_STREAM {
                        return Poll::Ready(Err(not_docker()));
                    }
                    this.part_left = u32::from_be_bytes(length) as usize;
                }
                this.header_len = if have == HEADER && this.part_left == 0 {
                    0
                } else {
                    have
                };
                Pin::new(&mut this.wire).consume(used);
                continue;
            }
            let is_stdout = this.header[0] == STDOUT;
            let mut used = bytes.len().min(this.part_left);
            if is_stdout {
                used = used.min(buf.remaining());
                buf.put_slice(&bytes[..used]);
            }
            Pin::new(&mut this.wire).consume(used);
            this.part_left -= used;
            if this.part_left == 0 {
                this.header_len = 0;
            }
            if is_stdout {
                break;
            }
        }
        Poll::Ready(Ok(()))
    }
}

fn not_docker() -> Error {
    Error::new(
        ErrorKind::InvalidData,
        "the exec stream is not in Docker's stream format",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::{DockerClient, DockerError};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    fn part(stream: u8, bytes: &[u8]) -> Vec<u8> {
        let mut out = vec![stream, 0, 0, 0];
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(bytes);
        out
    }

    async fn read_all(wire: &[u8], piece: usize) -> Result<Vec<u8>> {
        let (mut theirs, ours) = tokio::io::duplex(piece);
        let wire = wire.to_vec();
        tokio::spawn(async move { theirs.write_all(&wire).await });
        let mut got = Vec::new();
        ExecOutput::new(ours).read_to_end(&mut got).await?;
        Ok(got)
    }

    #[tokio::test]
    async fn keeps_only_stdout_whatever_the_pieces() {
        let wire = [
            part(STDOUT, b"one"),
            part(STDOUT, b""),
            part(2, b"an error"),
            part(STDOUT, b"two"),
        ]
        .concat();
        for piece in 1..=wire.len() {
            assert_eq!(read_all(&wire, piece).await.unwrap(), b"onetwo");
        }
    }

    #[tokio::test]
    async fn an_end_inside_a_part_is_an_error() {
        let wire = part(STDOUT, b"one");
        for cut in 1..wire.len() {
            let err = read_all(&wire[..cut], 64).await.unwrap_err();
            assert_eq!(err.kind(), ErrorKind::UnexpectedEof, "cut at {cut}");
        }
        for foreign in [&b"HTTP/1.1 500"[..], &part(3, b"x")] {
            let err = read_all(foreign, 64).await.unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidData);
        }
    }

    /// The head of the next request, and its body.
    async fn request(stream: &mut TcpStream) -> (String, String) {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
        let head = String::from_utf8(head).unwrap().to_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .map_or(0, |n| n.parse().unwrap());
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.unwrap();
        (head, String::from_utf8(body).unwrap())
    }

    /// A Docker that creates one exec, then answers its start with `answer`.
    async fn docker(answer: &'static [u8]) -> (DockerClient, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("tcp://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (head, body) = request(&mut stream).await;
            assert!(head.starts_with("post /containers/browser/exec "), "{head}");
            let body: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(body["AttachStdin"], true);
            assert_eq!(body["Tty"], false);
            assert_eq!(body["Cmd"], serde_json::json!(["relay"]));
            assert_eq!(body["User"], "1000:1000");
            stream
                .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 13\r\n\r\n{\"Id\":\"abc\"} ")
                .await
                .unwrap();

            let (mut stream, _) = listener.accept().await.unwrap();
            let (head, _) = request(&mut stream).await;
            assert!(head.starts_with("post /exec/abc/start "), "{head}");
            assert!(head.contains("\r\nupgrade: tcp\r\n"), "{head}");
            stream.write_all(answer).await.unwrap();
            // An echo that says one more thing after the end of its input.
            let mut got = Vec::new();
            let mut buf = [0; 1000];
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                stream.write_all(&part(STDOUT, &buf[..n])).await.unwrap();
            }
            let _ = stream.write_all(&part(STDOUT, b"bye")).await;
            got
        });
        (DockerClient::from_host(&host).unwrap(), server)
    }

    #[tokio::test]
    async fn carries_bytes_both_ways_and_ends_in_order() {
        let (client, server) = docker(
            b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n\
              \x01\0\0\0\0\0\0\x05hello",
        )
        .await;
        let mut exec = client.exec_stream("browser", &["relay"]).await.unwrap();
        // Sent together with the answer to the upgrade.
        let mut hello = [0; 5];
        exec.output.read_exact(&mut hello).await.unwrap();
        assert_eq!(&hello, b"hello");

        let sent: Vec<u8> = (0..300_000).map(|n| n as u8).collect();
        let mut back = vec![0; sent.len()];
        let (write, read) = tokio::join!(
            exec.input.write_all(&sent),
            exec.output.read_exact(&mut back)
        );
        write.unwrap();
        read.unwrap();
        assert!(back == sent);

        exec.input.shutdown().await.unwrap();
        let mut rest = Vec::new();
        exec.output.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, b"bye");
        assert!(server.await.unwrap() == sent);
    }

    /// A proxy that drops the upgrade answers 200. That stream cannot take input.
    #[tokio::test]
    async fn an_answer_that_is_not_an_upgrade_is_an_error() {
        let (client, _server) = docker(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
        match client.exec_stream("browser", &["relay"]).await {
            Err(DockerError::Protocol(why)) => assert!(why.contains("two-way stream"), "{why}"),
            _ => panic!("a plain answer was taken as a stream"),
        }
        let (client, _server) =
            docker(b"HTTP/1.1 409 Conflict\r\nContent-Length: 2\r\n\r\n{}").await;
        assert!(client.exec_stream("browser", &["relay"]).await.is_err());
    }
}
