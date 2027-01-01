//! Framing between a viewer and the relay inside a browser container.
//!
//! The relay runs as a `docker exec`: its input carries the viewer's bytes in frames, its
//! output carries the display's bytes as they are. A frame is a 2-byte big-endian length and
//! that many bytes. Length 0 is a ping.
//!
//! Docker does not always close the input of an exec whose client went away, so end of input
//! alone leaves relays behind. The client therefore sends [`PING`] every [`PING_EVERY`], and
//! the relay exits when no whole frame came for [`SILENCE_LIMIT`].

use std::{
    fmt,
    time::{Duration, Instant},
};

/// Most bytes one frame carries. [`encode`] splits longer input; [`Decoder`] refuses more.
pub const MAX_PAYLOAD: usize = 16 * 1024;
/// How often the client sends [`PING`], also while it sends data.
pub const PING_EVERY: Duration = Duration::from_secs(5);
/// How long the relay waits for the next whole frame before it exits.
pub const SILENCE_LIMIT: Duration = Duration::from_secs(15);
/// A frame with no bytes: it only shows that the client is still there.
pub const PING: [u8; 2] = [0, 0];

/// Append `bytes` to `out` in as many frames as they need. No bytes give no frame, not a ping.
pub fn encode(bytes: &[u8], out: &mut Vec<u8>) {
    for chunk in bytes.chunks(MAX_PAYLOAD) {
        out.extend_from_slice(&(chunk.len() as u16).to_be_bytes());
        out.extend_from_slice(chunk);
    }
}

/// Why the input can no longer be read as frames. The connection must end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// A frame announced this many bytes, over [`MAX_PAYLOAD`].
    Oversized(usize),
    /// The input ended inside a frame.
    CutOff,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Oversized(len) => {
                write!(f, "a frame of {len} bytes is over the {MAX_PAYLOAD} limit")
            }
            Self::CutOff => f.write_str("the input ended inside a frame"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Reads frames from input that arrives in pieces of any size, and watches for silence.
#[derive(Debug)]
pub struct Decoder {
    /// The first length byte, when the second has not come yet.
    half_length: Option<u8>,
    /// Bytes still to come in the current frame.
    remaining: usize,
    last_frame: Instant,
}

impl Decoder {
    pub fn new(now: Instant) -> Self {
        Self {
            half_length: None,
            remaining: 0,
            last_frame: now,
        }
    }

    /// Append the bytes that the frames in `input` carry to `out`. Bytes of an unfinished frame
    /// are passed on at once, so nothing is held back. After an error, drop the decoder.
    pub fn push(
        &mut self,
        now: Instant,
        mut input: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), FrameError> {
        while !input.is_empty() {
            if self.remaining == 0 {
                let byte = input[0];
                input = &input[1..];
                let Some(high) = self.half_length.take() else {
                    self.half_length = Some(byte);
                    continue;
                };
                let len = usize::from(u16::from_be_bytes([high, byte]));
                if len > MAX_PAYLOAD {
                    return Err(FrameError::Oversized(len));
                }
                self.remaining = len;
            } else {
                let (bytes, rest) = input.split_at(self.remaining.min(input.len()));
                out.extend_from_slice(bytes);
                input = rest;
                self.remaining -= bytes.len();
            }
            if self.remaining == 0 {
                self.last_frame = now;
            }
        }
        Ok(())
    }

    /// Call at end of input: an error when it ended inside a frame.
    pub fn finish(&self) -> Result<(), FrameError> {
        if self.half_length.is_some() || self.remaining > 0 {
            return Err(FrameError::CutOff);
        }
        Ok(())
    }

    /// How long to wait for more input. `None` when the client was silent for
    /// [`SILENCE_LIMIT`]: only whole frames count, so a client that stops inside one is silent.
    pub fn time_left(&self, now: Instant) -> Option<Duration> {
        SILENCE_LIMIT
            .checked_sub(now.saturating_duration_since(self.last_frame))
            .filter(|left| !left.is_zero())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_survive_any_split_and_pings_carry_nothing() {
        let sent: Vec<u8> = (0..MAX_PAYLOAD + 300).map(|n| n as u8).collect();
        let mut wire = PING.to_vec();
        encode(&sent, &mut wire);
        wire.extend_from_slice(&PING);
        // Two frames and two pings, each with a 2-byte length.
        assert_eq!(wire.len(), sent.len() + 8);

        for piece in [1, 2, 3, 1000, wire.len()] {
            let now = Instant::now();
            let mut decoder = Decoder::new(now);
            let mut got = Vec::new();
            for bytes in wire.chunks(piece) {
                decoder.push(now, bytes, &mut got).unwrap();
            }
            assert!(got == sent, "pieces of {piece}");
            assert_eq!(decoder.finish(), Ok(()));
        }
    }

    #[test]
    fn wire_format_is_fixed() {
        let mut wire = Vec::new();
        encode(b"", &mut wire);
        assert!(wire.is_empty(), "no bytes must not become a ping");
        encode(b"abc", &mut wire);
        assert_eq!(wire, b"\x00\x03abc");
        wire.clear();
        encode(&[7; 258], &mut wire);
        assert_eq!(wire[..3], [1, 2, 7]);
    }

    #[test]
    fn cut_off_frame_is_an_error_at_end_of_input() {
        for cut in [&b"\x00"[..], b"\x00\x03", b"\x00\x03ab"] {
            let now = Instant::now();
            let mut decoder = Decoder::new(now);
            decoder.push(now, cut, &mut Vec::new()).unwrap();
            assert_eq!(decoder.finish(), Err(FrameError::CutOff), "{cut:?}");
        }
    }

    #[test]
    fn oversized_frame_is_refused_before_its_bytes() {
        let now = Instant::now();
        let largest = (MAX_PAYLOAD as u16).to_be_bytes();
        assert_eq!(
            Decoder::new(now).push(now, &largest, &mut Vec::new()),
            Ok(())
        );

        let mut wire = (MAX_PAYLOAD as u16 + 1).to_be_bytes().to_vec();
        wire.extend_from_slice(b"never passed on");
        let mut got = Vec::new();
        assert_eq!(
            Decoder::new(now).push(now, &wire, &mut got),
            Err(FrameError::Oversized(MAX_PAYLOAD + 1))
        );
        assert!(got.is_empty());
    }

    #[test]
    fn silent_peer_runs_out_of_time_and_only_whole_frames_reset_it() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut decoder = Decoder::new(start);
        let mut got = Vec::new();
        assert_eq!(decoder.time_left(start), Some(SILENCE_LIMIT));

        decoder.push(at(14), &PING, &mut got).unwrap();
        assert_eq!(decoder.time_left(at(28)), Some(Duration::from_secs(1)));

        // Part of a frame does not count, its last byte does.
        decoder.push(at(28), b"\x00\x02a", &mut got).unwrap();
        assert_eq!(decoder.time_left(at(29)), None);
        decoder.push(at(28), b"b", &mut got).unwrap();
        assert_eq!(decoder.time_left(at(42)), Some(Duration::from_secs(1)));
        assert_eq!(decoder.time_left(at(43)), None);
        assert_eq!(got, b"ab");

        // Two lost pings are still within the limit.
        assert!(PING_EVERY * 3 <= SILENCE_LIMIT);
    }
}
