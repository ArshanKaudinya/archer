//! Reading the language server protocol's frames: a block of headers, of which
//! `Content-Length` says how many bytes of body follow, then the body.

use std::io::{self, BufRead, ErrorKind, Read};

/// A longer message is refused, and its body skipped without being kept.
pub(super) const MAX_CONTENT_LENGTH: usize = 16 * 1024 * 1024;

/// No header the protocol defines comes near this; a longer line is not a header.
const MAX_HEADER_LINE_BYTES: usize = 1024;

/// What one block of headers framed.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Frame {
    /// A message's body.
    Message(Vec<u8>),
    /// Headers that frame no message, and why. A body after them, if any, was not read.
    BadHeader(String),
    /// A message longer than [`MAX_CONTENT_LENGTH`], of this many bytes, whose body was
    /// skipped.
    TooLong(usize),
}

enum HeaderLine {
    Text,
    Blank,
    TooLong,
    End,
}

/// The `Content-Length` a block of headers gave.
enum Length {
    Missing,
    Given(usize),
    /// Two that differ, so where the body ends is unknown.
    Conflicting,
}

/// Reads the next frame from `input`, or `None` at the end of the input, even in the middle
/// of a message. When the headers are malformed but give one length, that many bytes of body
/// are skipped, so that the next frame is read from its start.
pub(super) fn read_frame(input: &mut impl BufRead) -> io::Result<Option<Frame>> {
    let mut length = Length::Missing;
    let mut problem: Option<String> = None;
    let mut started = false;
    let mut line = Vec::new();
    loop {
        match read_header_line(input, &mut line)? {
            HeaderLine::End => return Ok(None),
            HeaderLine::Blank if started => break,
            HeaderLine::Blank => {}
            HeaderLine::TooLong => {
                started = true;
                problem.get_or_insert_with(|| {
                    format!("a header line is longer than {MAX_HEADER_LINE_BYTES} bytes")
                });
            }
            HeaderLine::Text => {
                started = true;
                if let Err(why) = read_header(&line, &mut length) {
                    problem.get_or_insert(why);
                }
            }
        }
    }
    let length = match length {
        Length::Given(length) => length,
        Length::Missing => {
            let why = problem.unwrap_or_else(|| "the headers have no Content-Length".to_owned());
            return Ok(Some(Frame::BadHeader(why)));
        }
        Length::Conflicting => {
            let why = "the headers have two different Content-Lengths".to_owned();
            return Ok(Some(Frame::BadHeader(why)));
        }
    };
    let wanted = u64::try_from(length).unwrap_or(u64::MAX);
    if problem.is_some() || length > MAX_CONTENT_LENGTH {
        io::copy(&mut input.take(wanted), &mut io::sink())?;
        return Ok(Some(problem.map_or(Frame::TooLong(length), Frame::BadHeader)));
    }
    let mut body = Vec::new();
    input.take(wanted).read_to_end(&mut body)?;
    Ok((body.len() == length).then_some(Frame::Message(body)))
}

/// Reads `Content-Length` from one header line into `length`. Other headers, such as
/// `Content-Type`, are ignored, because the protocol allows only UTF-8 JSON anyway.
fn read_header(line: &[u8], length: &mut Length) -> Result<(), String> {
    let shown = || archer_core::escape::for_display(&String::from_utf8_lossy(line)).into_owned();
    let Some(colon) = line.iter().position(|&byte| byte == b':') else {
        return Err(format!("`{}` is not a header", shown()));
    };
    let (name, value) = (&line[..colon], &line[colon + 1..]);
    if !name.eq_ignore_ascii_case(b"content-length") {
        return Ok(());
    }
    let parsed: usize = std::str::from_utf8(value)
        .ok()
        .map(str::trim)
        .filter(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|digits| digits.parse().ok())
        .ok_or_else(|| format!("`{}` does not give a length in bytes", shown()))?;
    match *length {
        Length::Missing => {
            *length = Length::Given(parsed);
            Ok(())
        }
        Length::Given(given) if given == parsed => {
            Err("the headers have two Content-Length headers".to_owned())
        }
        Length::Given(_) | Length::Conflicting => {
            *length = Length::Conflicting;
            Ok(())
        }
    }
}

/// Reads one header line into `line`, without its line ending, `\r\n` or `\n`, reading at
/// most [`MAX_HEADER_LINE_BYTES`] of it into memory.
fn read_header_line(input: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<HeaderLine> {
    line.clear();
    let limit = u64::try_from(MAX_HEADER_LINE_BYTES + 2).unwrap_or(u64::MAX);
    if input.by_ref().take(limit).read_until(b'\n', line)? == 0 {
        return Ok(HeaderLine::End);
    }
    if line.last() != Some(&b'\n') {
        if line.len() <= MAX_HEADER_LINE_BYTES {
            return Ok(HeaderLine::End);
        }
        skip_past_line_break(input)?;
        return Ok(HeaderLine::TooLong);
    }
    line.pop();
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Ok(match line.len() {
        0 => HeaderLine::Blank,
        length if length > MAX_HEADER_LINE_BYTES => HeaderLine::TooLong,
        _ => HeaderLine::Text,
    })
}

fn skip_past_line_break(input: &mut impl BufRead) -> io::Result<()> {
    loop {
        let buffer = match input.fill_buf() {
            Ok(buffer) => buffer,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if buffer.is_empty() {
            return Ok(());
        }
        if let Some(end) = buffer.iter().position(|&byte| byte == b'\n') {
            input.consume(end + 1);
            return Ok(());
        }
        let read = buffer.len();
        input.consume(read);
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, BufReader, Read};

    use super::{Frame, MAX_CONTENT_LENGTH, MAX_HEADER_LINE_BYTES, read_frame};

    /// Every frame in `input`, read until its end.
    fn frames(input: &[u8]) -> Vec<Frame> {
        let mut input = input;
        std::iter::from_fn(|| read_frame(&mut input).unwrap()).collect()
    }

    /// A reader that hands out its bytes `size` at a time, as a pipe may.
    struct Trickle {
        bytes: Vec<u8>,
        at: usize,
        size: usize,
    }

    impl Read for Trickle {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let end = (self.at + self.size).min(self.bytes.len());
            let count = (end - self.at).min(buffer.len());
            buffer[..count].copy_from_slice(&self.bytes[self.at..self.at + count]);
            self.at += count;
            Ok(count)
        }
    }

    #[test]
    fn a_message_is_its_body_after_the_headers() {
        let input = b"Content-Length: 2\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n{}";

        assert_eq!(frames(input), [Frame::Message(b"{}".to_vec())]);
    }

    #[test]
    fn the_content_length_header_is_named_in_any_case() {
        let input = b"content-LENGTH:2\r\n\r\n{}CONTENT-LENGTH:   3  \r\n\r\n[1]";

        assert_eq!(
            frames(input),
            [Frame::Message(b"{}".to_vec()), Frame::Message(b"[1]".to_vec())]
        );
    }

    #[test]
    fn headers_without_a_length_frame_no_message_and_the_next_frame_is_read() {
        let input = b"Content-Type: x\r\n\r\nContent-Length: 2\r\n\r\n{}";

        assert_eq!(
            frames(input),
            [
                Frame::BadHeader("the headers have no Content-Length".to_owned()),
                Frame::Message(b"{}".to_vec())
            ]
        );
    }

    #[test]
    fn a_length_that_is_not_a_number_of_bytes_frames_no_message() {
        for header in
            ["Content-Length: -1", "Content-Length: 2x", "Content-Length:", "Content-Length: +2"]
        {
            let input = format!("{header}\r\n\r\n");

            let read = frames(input.as_bytes());

            assert!(
                matches!(&read[..], [Frame::BadHeader(why)] if why.contains("length in bytes")),
                "{header}: {read:?}"
            );
        }
    }

    #[test]
    fn a_line_that_is_not_a_header_frames_no_message() {
        let read = frames(b"hello\x1b[2J\r\nContent-Length: 2\r\n\r\n");

        assert_eq!(read, [Frame::BadHeader(r"`hello\u{001B}[2J` is not a header".to_owned())]);
    }

    #[test]
    fn two_different_lengths_frame_no_message_and_nothing_after_them_is_skipped() {
        let read =
            frames(b"Content-Length: 2\r\nContent-Length: 3\r\n\r\nContent-Length: 2\r\n\r\n{}");

        assert_eq!(
            read,
            [
                Frame::BadHeader("the headers have two different Content-Lengths".to_owned()),
                Frame::Message(b"{}".to_vec())
            ]
        );
    }

    #[test]
    fn a_bad_header_beside_one_valid_length_skips_that_body_and_the_next_frame_is_read() {
        let mut long = b"X-Padding: ".to_vec();
        long.resize(MAX_HEADER_LINE_BYTES * 4, b'x');
        let long = String::from_utf8(long).unwrap();
        for bad in ["hello", long.as_str(), "Content-Length: 2"] {
            let input =
                format!("Content-Length: 2\r\n{bad}\r\n\r\n{{}}Content-Length: 4\r\n\r\nnull");

            let read = frames(input.as_bytes());

            assert_eq!(read.len(), 2, "{read:?}");
            assert!(matches!(read[0], Frame::BadHeader(_)), "{read:?}");
            assert_eq!(read[1], Frame::Message(b"null".to_vec()), "{bad}");
        }
    }

    #[test]
    fn an_oversize_message_is_skipped_without_being_kept_and_the_next_is_read() {
        let mut input = format!("Content-Length: {}\r\n\r\n", MAX_CONTENT_LENGTH + 1).into_bytes();
        input.resize(input.len() + MAX_CONTENT_LENGTH + 1, b' ');
        input.extend_from_slice(b"Content-Length: 2\r\n\r\n{}");

        assert_eq!(
            frames(&input),
            [Frame::TooLong(MAX_CONTENT_LENGTH + 1), Frame::Message(b"{}".to_vec())]
        );
    }

    #[test]
    fn a_message_of_exactly_the_maximum_length_is_read() {
        let mut input = format!("Content-Length: {MAX_CONTENT_LENGTH}\r\n\r\n").into_bytes();
        input.resize(input.len() + MAX_CONTENT_LENGTH, b' ');

        let read = frames(&input);

        assert!(matches!(&read[..], [Frame::Message(body)] if body.len() == MAX_CONTENT_LENGTH));
    }

    #[test]
    fn an_over_long_header_line_frames_no_message_without_being_kept() {
        let mut input = b"X-Padding: ".to_vec();
        input.resize(MAX_HEADER_LINE_BYTES * 4, b'x');
        input.extend_from_slice(b"\r\n\r\nContent-Length: 2\r\n\r\n[]");

        let read = frames(&input);

        assert_eq!(
            read,
            [
                Frame::BadHeader(format!(
                    "a header line is longer than {MAX_HEADER_LINE_BYTES} bytes"
                )),
                Frame::Message(b"[]".to_vec())
            ]
        );
    }

    #[test]
    fn a_body_split_across_reads_is_read_whole() {
        let bytes = b"Content-Length: 27\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":1234}".to_vec();
        let mut input = BufReader::with_capacity(4, Trickle { bytes, at: 0, size: 3 });

        let frame = read_frame(&mut input).unwrap();

        assert_eq!(frame, Some(Frame::Message(b"{\"jsonrpc\":\"2.0\",\"id\":1234}".to_vec())));
        assert_eq!(read_frame(&mut input).unwrap(), None);
    }

    #[test]
    fn two_messages_in_one_read_are_both_read() {
        let bytes = b"Content-Length: 2\r\n\r\n{}Content-Length: 4\r\n\r\nnull".to_vec();
        let size = bytes.len();
        let mut input = BufReader::new(Trickle { bytes, at: 0, size });

        assert_eq!(read_frame(&mut input).unwrap(), Some(Frame::Message(b"{}".to_vec())));
        assert_eq!(read_frame(&mut input).unwrap(), Some(Frame::Message(b"null".to_vec())));
        assert_eq!(read_frame(&mut input).unwrap(), None);
    }

    #[test]
    fn blank_lines_between_messages_and_bare_line_feeds_are_tolerated() {
        let input = b"\r\n\nContent-Length: 2\n\n{}";

        assert_eq!(frames(input), [Frame::Message(b"{}".to_vec())]);
    }

    #[test]
    fn input_that_ends_inside_a_message_ends_the_frames() {
        assert_eq!(frames(b""), []);
        assert_eq!(frames(b"Content-Length: 5\r\n"), []);
        assert_eq!(frames(b"Content-Length: 5\r\n\r\n{}"), []);
    }
}
