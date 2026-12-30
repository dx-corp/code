//! Byte framing shared by providers whose SSE transport arrives in arbitrary HTTP chunks.

use std::collections::VecDeque;
use std::io;

use futures::stream::{self, BoxStream, Stream, StreamExt};

/// Decode only after the entire event arrives so split UTF-8 never becomes replacement text.
pub(crate) fn take_frame(buffer: &mut Vec<u8>) -> Result<Option<String>, std::str::Utf8Error> {
    let lf = buffer.windows(2).position(|window| window == b"\n\n");
    let crlf = buffer.windows(4).position(|window| window == b"\r\n\r\n");
    let (end, delimiter_len) = match (lf, crlf) {
        (Some(lf), Some(crlf)) if lf < crlf => (lf, 2),
        (Some(_), Some(crlf)) => (crlf, 4),
        (Some(lf), None) => (lf, 2),
        (None, Some(crlf)) => (crlf, 4),
        (None, None) => return Ok(None),
    };
    let event = std::str::from_utf8(&buffer[..end])?.to_owned();
    buffer.drain(..end + delimiter_len);
    Ok(Some(event))
}

/// The `data` of each event in a `text/event-stream` body, in order.
///
/// Follows the HTML standard's line rules: a line ends with LF, CRLF or CR, one leading
/// byte order mark is ignored, an event ends at a blank line, its `data` lines are joined
/// with LF, and an event without a `data` line or cut off by the end of the body is dropped. Text
/// that is not UTF-8 is an error and ends the stream.
pub fn event_data<S, B, E>(body: S) -> BoxStream<'static, io::Result<String>>
where
    S: Stream<Item = Result<B, E>> + Send + 'static,
    B: AsRef<[u8]> + 'static,
    E: Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
{
    let start = (Some(body.boxed()), DataParser::default());
    stream::unfold(start, |(mut body, mut parser)| async move {
        loop {
            if let Some(data) = parser.ready.pop_front() {
                return Some((Ok(data), (body, parser)));
            }
            if let Some(error) = parser.failed.take() {
                return Some((Err(error), (None, parser)));
            }
            let parsed = match body.as_mut()?.next().await {
                Some(Ok(chunk)) => parser.push(chunk.as_ref()),
                Some(Err(error)) => return Some((Err(io::Error::other(error)), (body, parser))),
                None => {
                    body = None;
                    parser.finish()
                }
            };
            parser.failed = parsed.err();
        }
    })
    .boxed()
}

#[derive(Default)]
struct DataParser {
    /// Bytes of the line still arriving.
    line: Vec<u8>,
    /// The line before ended with CR, so a LF that comes next belongs to it.
    after_cr: bool,
    /// A first line was read, so a byte order mark is text from here on.
    started: bool,
    data: Option<String>,
    ready: VecDeque<String>,
    failed: Option<io::Error>,
}

impl DataParser {
    fn push(&mut self, mut chunk: &[u8]) -> io::Result<()> {
        while !chunk.is_empty() {
            if std::mem::take(&mut self.after_cr) && chunk[0] == b'\n' {
                chunk = &chunk[1..];
                continue;
            }
            let Some(end) = chunk.iter().position(|byte| matches!(byte, b'\n' | b'\r')) else {
                self.line.extend_from_slice(chunk);
                return Ok(());
            };
            self.line.extend_from_slice(&chunk[..end]);
            self.after_cr = chunk[end] == b'\r';
            chunk = &chunk[end + 1..];
            self.end_line()?;
        }
        Ok(())
    }

    fn end_line(&mut self) -> io::Result<()> {
        let bytes = std::mem::take(&mut self.line);
        let mut line = utf8(&bytes)?;
        if !std::mem::replace(&mut self.started, true) {
            line = line.strip_prefix('\u{feff}').unwrap_or(line);
        }
        if line.is_empty() {
            self.ready.extend(self.data.take());
            return Ok(());
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        if field == "data" {
            let value = value.strip_prefix(' ').unwrap_or(value);
            match &mut self.data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => self.data = Some(value.to_owned()),
            }
        }
        Ok(())
    }

    /// The unfinished event is dropped, but a body cut inside a character is an error.
    fn finish(&mut self) -> io::Result<()> {
        utf8(&std::mem::take(&mut self.line)).map(drop)
    }
}

fn utf8(bytes: &[u8]) -> io::Result<&str> {
    std::str::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests {
    use super::{event_data, take_frame};
    use futures::StreamExt;

    async fn events(chunks: &[&[u8]]) -> Vec<Result<String, String>> {
        let chunks: Vec<_> = chunks
            .iter()
            .map(|chunk| Ok::<_, std::io::Error>(chunk.to_vec()))
            .collect();
        event_data(futures::stream::iter(chunks))
            .map(|event| event.map_err(|error| error.kind().to_string()))
            .collect()
            .await
    }

    fn data(values: &[&str]) -> Vec<Result<String, String>> {
        values.iter().map(|value| Ok((*value).to_owned())).collect()
    }

    #[tokio::test]
    async fn a_leading_byte_order_mark_is_ignored_even_when_split() {
        let wire = "\u{feff}data: one\n\ndata: \u{feff}two\n\n".as_bytes();
        for split in 0..=wire.len() {
            let (first, second) = wire.split_at(split);
            assert_eq!(
                events(&[first, second]).await,
                data(&["one", "\u{feff}two"])
            );
        }
    }

    #[tokio::test]
    async fn every_line_ending_and_chunk_boundary_gives_the_same_events() {
        for ending in ["\n", "\r\n", "\r"] {
            let wire = [
                ": keep-alive",
                "",
                "event: update",
                "id: 7",
                "data: caf\u{e9} \u{1f30a}",
                "data:second line",
                "",
                "event: empty",
                "",
                "data",
                "",
                "data:  two spaces",
                "",
                "data: cut off",
            ]
            .join(ending);
            let expected = data(&["caf\u{e9} \u{1f30a}\nsecond line", "", " two spaces"]);
            for split in 0..=wire.len() {
                let (first, second) = wire.as_bytes().split_at(split);
                assert_eq!(
                    events(&[first, second]).await,
                    expected,
                    "{ending:?} {split}"
                );
            }
            let bytes: Vec<_> = wire.as_bytes().chunks(1).collect();
            assert_eq!(events(&bytes).await, expected);
        }
    }

    #[tokio::test]
    async fn invalid_text_is_an_error_after_the_events_before_it() {
        let failed = Err(std::io::ErrorKind::InvalidData.to_string());
        let mut expected = data(&["ok"]);
        expected.push(failed);
        assert_eq!(
            events(&[b"data: ok\n\ndata: \xff\n\ndata: late\n\n"]).await,
            expected
        );
        assert_eq!(events(&[b"data: ok\n\ndata: \xf0\x9f"]).await, expected);
    }

    #[tokio::test]
    async fn a_transport_error_is_reported_once_the_events_before_it_are_read() {
        let body = futures::stream::iter([
            Ok(b"data: ok\n\ndata: lost".to_vec()),
            Err(std::io::Error::other("connection reset")),
        ]);
        let events: Vec<_> = event_data(body)
            .map(|event| event.map_err(|error| error.to_string()))
            .collect()
            .await;
        assert_eq!(
            events,
            [Ok("ok".to_owned()), Err("connection reset".to_owned())]
        );
    }

    #[test]
    fn unicode_frames_survive_every_two_chunk_boundary() {
        for delimiter in ["\n\n", "\r\n\r\n"] {
            let frame = format!("data: {{\"text\":\"café 🌊 東京\"}}{delimiter}");
            for split in 0..=frame.len() {
                let mut buffer = Vec::new();
                buffer.extend_from_slice(&frame.as_bytes()[..split]);
                let first = take_frame(&mut buffer).expect("valid partial frame");
                buffer.extend_from_slice(&frame.as_bytes()[split..]);
                let second = take_frame(&mut buffer).expect("valid complete frame");
                assert_eq!(
                    first.into_iter().chain(second).collect::<Vec<_>>(),
                    [frame.trim_end_matches(['\r', '\n'])]
                );
                assert!(buffer.is_empty());
            }
        }
    }

    #[test]
    fn seeded_chunk_partitions_preserve_adjacent_events() {
        let first = "event:update\r\ndata:{\"text\":\"é 🌊\"}\r\n\r\n";
        let second = "data:{\"text\":\"東京\"}\n\n";
        let wire = format!("{first}{second}");
        for seed in 0..512_u64 {
            let mut random = seed + 1;
            let mut cursor = 0;
            let mut buffer = Vec::new();
            let mut frames = Vec::new();
            while cursor < wire.len() {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let end = (cursor + 1 + (random as usize % 9)).min(wire.len());
                buffer.extend_from_slice(&wire.as_bytes()[cursor..end]);
                while let Some(frame) = take_frame(&mut buffer).expect("valid UTF-8 frame") {
                    frames.push(frame);
                }
                cursor = end;
            }
            assert_eq!(frames, [first.trim_end(), second.trim_end()]);
            assert!(buffer.is_empty());
        }
    }

    #[test]
    fn invalid_utf8_is_an_error_instead_of_replacement_text() {
        let mut buffer = b"data: {\"text\":\"\xff\"}\n\n".to_vec();
        assert!(take_frame(&mut buffer).is_err());
    }
}
