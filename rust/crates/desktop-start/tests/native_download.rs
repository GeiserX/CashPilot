//! The download of a program that runs without Docker.

use cashpilot_desktop_native::native::Downloader;
use cashpilot_desktop_start::native::Download;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A server that answers by the path, and notes what it was asked.
async fn server() -> (String, Arc<Mutex<Vec<String>>>) {
    let port = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", port.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let all = Arc::clone(&asked);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = port.accept().await {
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                match stream.read_u8().await {
                    Ok(b) => request.push(b),
                    Err(_) => break,
                }
            }
            let request = String::from_utf8_lossy(&request).into_owned();
            let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
            let next = match path.as_str() {
                "/good" => Some("/file"),
                "/end" => Some("/plain/file"),
                "/middle" => Some("/plain/on"),
                "/plain/on" => Some("/file"),
                "/round" => Some("/round"),
                _ => None,
            };
            all.lock().unwrap().push(path);
            let answer = match next {
                Some(next) => format!(
                    "HTTP/1.1 302 X\r\nLocation: {next}\r\nContent-Length: 0\r\n\
                     Connection: close\r\n\r\n"
                ),
                None => format!(
                    "HTTP/1.1 200 X\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n{}",
                    "b".repeat(1000)
                ),
            };
            let _ = stream.write_all(answer.as_bytes()).await;
        }
    });
    (base, asked)
}

/// Each address on the way is judged before it is asked, not only the last one.
#[tokio::test]
async fn a_download_asks_only_safe_addresses() {
    let (base, asked) = server().await;
    // The addresses of this server that stand for one without HTTPS.
    let download = Download::with(|url| !url.path().starts_with("/plain"));
    let get = async |path: &str, max| {
        asked.lock().unwrap().clear();
        let got = download.get(&format!("{base}{path}"), max).await;
        (got, asked.lock().unwrap().clone())
    };
    let (got, on) = get("/good", 5000).await;
    assert_eq!(got.unwrap(), (200, vec![b'b'; 1000]));
    assert_eq!(on, ["/good", "/file"]);
    for path in ["/end", "/middle"] {
        let (got, on) = get(path, 5000).await;
        assert!(got.unwrap_err().contains("without HTTPS"), "{path}");
        assert_eq!(on, [path]);
    }
    let (got, on) = get("/plain/file", 5000).await;
    assert!(got.is_err() && on.is_empty(), "{on:?}");
    let (got, on) = get("/round", 5000).await;
    assert!(got.is_err());
    assert_eq!(on.len(), 11);
    // One byte more than allowed is what the engine refuses it for.
    let (got, _) = get("/file", 10).await;
    assert_eq!(got.unwrap().1.len(), 11);

    asked.lock().unwrap().clear();
    let plain = Download::product().get(&format!("{base}/file"), 10).await;
    assert!(plain.is_err() && asked.lock().unwrap().is_empty());
}
