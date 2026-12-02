//! [`OutputLog`]: what a command printed on one host, as lines to show (SNIP-05). Plain data,
//! tested without gpui.
//!
//! Output arrives in chunks that can split a line, or a UTF-8 character, anywhere. Each stream
//! keeps its unfinished line until its line break comes. Lines are cleaned for showing as plain
//! text: colour codes and other escape sequences are dropped, and a carriage return keeps only
//! what came after it, as a progress bar redrawing itself would leave on a terminal. Only the
//! newest [`MAX_LINES`] lines are kept.

use std::collections::VecDeque;

/// The most lines kept per host. Older ones are dropped and counted.
pub const MAX_LINES: usize = 2000;

/// Which stream a line came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    /// Standard output.
    Out,
    /// Standard error.
    Err,
}

/// One line of output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputLine {
    /// Where it came from.
    pub stream: Stream,
    /// The text, cleaned.
    pub text: String,
}

/// One host's output so far.
#[derive(Clone, Debug, Default)]
pub struct OutputLog {
    lines: VecDeque<OutputLine>,
    /// Each stream's unfinished line, as raw bytes: it may end inside a UTF-8 character.
    partial_out: Vec<u8>,
    partial_err: Vec<u8>,
    dropped: usize,
}

impl OutputLog {
    /// Adds a chunk of `stream`.
    pub fn push(&mut self, stream: Stream, bytes: &[u8]) {
        let mut partial = std::mem::take(self.partial(stream));
        partial.extend_from_slice(bytes);
        let mut rest = partial.as_slice();
        while let Some(end) = rest.iter().position(|&b| b == b'\n') {
            let (line, after) = rest.split_at(end);
            self.add(stream, line);
            rest = after.get(1..).unwrap_or_default();
        }
        *self.partial(stream) = rest.to_vec();
    }

    /// Ends both streams' unfinished lines, once the command has ended.
    pub fn finish(&mut self) {
        for stream in [Stream::Out, Stream::Err] {
            let partial = std::mem::take(self.partial(stream));
            if !partial.is_empty() {
                self.add(stream, &partial);
            }
        }
    }

    /// The finished lines, oldest first, then the unfinished ones (output first).
    pub fn lines(&self) -> impl Iterator<Item = OutputLine> + '_ {
        let unfinished = [
            (Stream::Out, &self.partial_out),
            (Stream::Err, &self.partial_err),
        ]
        .into_iter()
        .filter(|(_, bytes)| !bytes.is_empty())
        .map(|(stream, bytes)| OutputLine {
            stream,
            text: clean(bytes),
        });
        self.lines.iter().cloned().chain(unfinished)
    }

    /// How many lines there are to show.
    pub fn len(&self) -> usize {
        self.lines.len()
            + usize::from(!self.partial_out.is_empty())
            + usize::from(!self.partial_err.is_empty())
    }

    /// Whether nothing has been printed.
    pub fn is_empty(&self) -> bool {
        self.len() == 0 && self.dropped == 0
    }

    /// How many old lines were dropped to stay under [`MAX_LINES`].
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    fn partial(&mut self, stream: Stream) -> &mut Vec<u8> {
        match stream {
            Stream::Out => &mut self.partial_out,
            Stream::Err => &mut self.partial_err,
        }
    }

    fn add(&mut self, stream: Stream, line: &[u8]) {
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
            self.dropped += 1;
        }
        self.lines.push_back(OutputLine {
            stream,
            text: clean(line),
        });
    }
}

/// `line` as plain text: escape sequences and control characters dropped (tabs kept), and only
/// what follows the last carriage return that has text after it.
pub fn clean(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(line);
    let text = text.trim_end_matches('\r');
    let text = text.rsplit('\r').next().unwrap_or(text);
    let mut cleaned = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => skip_escape(&mut chars),
            '\t' => cleaned.push(c),
            c if c.is_control() => {}
            c => cleaned.push(c),
        }
    }
    cleaned
}

/// Skips the rest of an escape sequence whose ESC has just been read: CSI (`ESC [ … final`),
/// OSC (`ESC ] … BEL` or `ESC ] … ESC \`), or a two-character one.
fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.next() {
        Some('[') => {
            for c in chars.by_ref() {
                if ('\x40'..='\x7e').contains(&c) {
                    return;
                }
            }
        }
        Some(']') => {
            while let Some(c) = chars.next() {
                if c == '\x07' {
                    return;
                }
                if c == '\x1b' && chars.peek() == Some(&'\\') {
                    chars.next();
                    return;
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn texts(log: &OutputLog) -> Vec<(Stream, String)> {
        log.lines().map(|l| (l.stream, l.text)).collect()
    }

    #[test]
    fn chunks_join_into_lines_per_stream() {
        let mut log = OutputLog::default();
        assert!(log.is_empty());
        log.push(Stream::Out, b"hel");
        log.push(Stream::Err, b"oops\nwar");
        log.push(Stream::Out, b"lo\nwor");
        assert_eq!(
            texts(&log),
            [
                (Stream::Err, "oops".to_owned()),
                (Stream::Out, "hello".to_owned()),
                (Stream::Out, "wor".to_owned()),
                (Stream::Err, "war".to_owned()),
            ]
        );
        assert_eq!(log.len(), 4);
        log.push(Stream::Out, b"ld\n");
        log.finish();
        assert_eq!(
            texts(&log),
            [
                (Stream::Err, "oops".to_owned()),
                (Stream::Out, "hello".to_owned()),
                (Stream::Out, "world".to_owned()),
                (Stream::Err, "war".to_owned()),
            ]
        );
    }

    #[test]
    fn a_character_split_across_chunks_survives() {
        let mut log = OutputLog::default();
        let bytes = "é\n".as_bytes();
        let (first, second) = bytes.split_at(1);
        log.push(Stream::Out, first);
        log.push(Stream::Out, second);
        assert_eq!(texts(&log), [(Stream::Out, "é".to_owned())]);
    }

    #[test]
    fn lines_are_cleaned_for_showing() {
        let cases: &[(&[u8], &str)] = &[
            (b"plain", "plain"),
            (b"windows line\r", "windows line"),
            (b"\x1b[1;31mred\x1b[0m text", "red text"),
            (b"\x1b]0;title\x07after", "after"),
            (b"\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\", "link"),
            (b"10%\r50%\r100%", "100%"),
            (b"a\tb\x08c", "a\tbc"),
            (b"bad \xff byte", "bad \u{fffd} byte"),
        ];
        for (raw, expected) in cases {
            assert_eq!(clean(raw), *expected, "{raw:?}");
        }
    }

    #[test]
    fn only_the_newest_lines_are_kept() {
        let mut log = OutputLog::default();
        for n in 0..MAX_LINES + 5 {
            log.push(Stream::Out, format!("{n}\n").as_bytes());
        }
        assert_eq!(log.len(), MAX_LINES);
        assert_eq!(log.dropped(), 5);
        assert_eq!(log.lines().next().map(|l| l.text), Some("5".to_owned()));
    }
}
