//! The relay inside a browser container: framed bytes on stdin go to the display's socket, and
//! the display's bytes go to stdout as they are. It ends when either side ends, and when no
//! whole frame came for `SILENCE_LIMIT`.
//!
//! It takes no argument: the socket proxy allows exactly this command.

#[cfg(not(unix))]
fn main() {}

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    let ended = match std::os::unix::net::UnixStream::connect(relay::DISPLAY_SOCKET) {
        Ok(display) => relay::run(std::io::stdin(), std::io::stdout(), display),
        Err(error) => Err(format!("no display: {error}")),
    };
    match ended {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cashpilot-vnc-stdio: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
mod relay {
    use cashpilot_viewer_frames::Decoder;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::{Arc, Mutex, PoisonError, mpsc},
        thread,
        time::Instant,
    };

    pub const DISPLAY_SOCKET: &str = "/run/cashpilot/vnc/display.sock";
    const CHUNK: usize = 64 * 1024;

    /// Returns when one direction ended or the client went silent. A thread that is still stuck
    /// in a read or a write then ends with the process, so nothing here waits for it.
    pub fn run(
        input: impl Read + Send + 'static,
        output: impl Write + Send + 'static,
        display: UnixStream,
    ) -> Result<(), String> {
        let from_display = display.try_clone().map_err(|e| e.to_string())?;
        let frames = Arc::new(Mutex::new(Decoder::new(Instant::now())));
        let (ended, end) = mpsc::channel();

        let reader = Arc::clone(&frames);
        let done = ended.clone();
        thread::spawn(move || {
            let _ = done.send(to_display(input, display, &reader));
        });
        thread::spawn(move || {
            let _ = ended.send(to_client(from_display, output));
        });

        loop {
            let left = frames
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .time_left(Instant::now())
                .ok_or("the client went silent")?;
            match end.recv_timeout(left) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("a copy stopped".into()),
            }
        }
    }

    fn to_display(
        mut input: impl Read,
        mut display: UnixStream,
        frames: &Mutex<Decoder>,
    ) -> Result<(), String> {
        let mut chunk = vec![0; CHUNK];
        let mut bytes = Vec::new();
        loop {
            let read = input.read(&mut chunk).map_err(|e| e.to_string())?;
            {
                let mut frames = frames.lock().unwrap_or_else(PoisonError::into_inner);
                if read == 0 {
                    return frames.finish().map_err(|e| e.to_string());
                }
                bytes.clear();
                frames
                    .push(Instant::now(), &chunk[..read], &mut bytes)
                    .map_err(|e| e.to_string())?;
            }
            // Outside the lock: a display that does not read must not stop the clock.
            display.write_all(&bytes).map_err(|e| e.to_string())?;
        }
    }

    fn to_client(mut display: UnixStream, mut output: impl Write) -> Result<(), String> {
        let mut chunk = vec![0; CHUNK];
        loop {
            let read = display.read(&mut chunk).map_err(|e| e.to_string())?;
            if read == 0 {
                return Ok(());
            }
            output
                .write_all(&chunk[..read])
                .and_then(|()| output.flush())
                .map_err(|e| e.to_string())?;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use cashpilot_viewer_frames::{PING, SILENCE_LIMIT, encode};
        use std::time::Duration;

        /// The relay between a test client and a test display. The last value is how it ended.
        fn start() -> (UnixStream, UnixStream, mpsc::Receiver<Result<(), String>>) {
            let (client, stdio) = UnixStream::pair().unwrap();
            let (display, socket) = UnixStream::pair().unwrap();
            let (ended, end) = mpsc::channel();
            let input = stdio.try_clone().unwrap();
            thread::spawn(move || ended.send(run(input, stdio, socket)));
            (client, display, end)
        }

        #[test]
        fn input_is_unframed_and_output_is_raw() {
            let (mut client, mut display, end) = start();
            let mut wire = PING.to_vec();
            encode(b"key", &mut wire);
            client.write_all(&wire).unwrap();
            let mut got = [0; 3];
            display.read_exact(&mut got).unwrap();
            assert_eq!(&got, b"key");

            display.write_all(b"\x00\x00picture").unwrap();
            let mut got = [0; 9];
            client.read_exact(&mut got).unwrap();
            assert_eq!(&got, b"\x00\x00picture");

            drop(display);
            assert_eq!(end.recv_timeout(Duration::from_secs(5)).unwrap(), Ok(()));
        }

        #[test]
        fn end_of_input_ends_the_relay() {
            let (client, _display, end) = start();
            client.shutdown(std::net::Shutdown::Write).unwrap();
            assert_eq!(end.recv_timeout(Duration::from_secs(5)).unwrap(), Ok(()));
        }

        #[test]
        fn oversized_frame_ends_the_relay() {
            let (mut client, _display, end) = start();
            client.write_all(&[0xff, 0xff]).unwrap();
            assert!(end.recv_timeout(Duration::from_secs(5)).unwrap().is_err());
        }

        /// The client stays connected and the display keeps sending, as when Docker does not
        /// close the input of a viewer that went away.
        #[test]
        fn silent_client_is_dropped_at_the_limit_and_pings_keep_it() {
            let (mut quiet, mut quiet_display, quiet_end) = start();
            let (mut alive, _alive_display, alive_end) = start();
            let begun = Instant::now();
            while begun.elapsed() < SILENCE_LIMIT + Duration::from_secs(2) {
                let _ = quiet_display.write_all(b"frame");
                alive.write_all(&PING).unwrap();
                if begun.elapsed() < SILENCE_LIMIT - Duration::from_secs(1) {
                    assert!(quiet_end.try_recv().is_err(), "ended too early");
                }
                thread::sleep(Duration::from_millis(500));
            }
            let error = quiet_end
                .try_recv()
                .expect("a silent client keeps its relay");
            assert_eq!(error, Err("the client went silent".into()));
            assert!(alive_end.try_recv().is_err(), "pings must keep the relay");
            let _ = quiet.write_all(&PING);
        }
    }
}
