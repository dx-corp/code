//! Sanitize and bound streaming text as it reaches the log.
use super::{DeltaFilter, Event, ModelChunk, StreamStep};

/// Preserve sanitized fragment boundaries and never cross another event.
/// Count input chunks even when the sanitizer withholds their entire text.
#[derive(Default)]
pub(super) struct TextBatch {
    rows: Vec<Event>,
    chunks: usize,
    bytes: usize,
}

impl TextBatch {
    pub(super) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub(super) fn accepts(&mut self, step: &StreamStep) -> bool {
        let StreamStep::Chunk(Ok(ModelChunk::Text(delta))) = step else {
            return false;
        };
        if self.chunks >= 16 || self.bytes.saturating_add(delta.len()) > 4096 {
            return false;
        }
        self.chunks += 1;
        self.bytes += delta.len();
        true
    }

    pub(super) fn push(&mut self, text: String) {
        if self.is_empty() {
            self.chunks = 1;
            self.bytes = text.len();
        }
        self.rows.push(Event::TextDelta { text });
    }

    pub(super) fn take(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.rows)
    }
}

/// Most thinking summary one attempt shows; the rest is dropped.
const MAX_THINKING_BYTES: usize = 16 * 1024;
/// Held thinking is written once it reaches this size (the first piece is
/// written at once, so progress appears as soon as the model starts).
const THINKING_FLUSH_BYTES: usize = 240;

/// One attempt's thinking summary on its way to the log: sanitized like
/// answer text, written in bounded pieces, and never after the answer began.
pub(super) struct Thinking<F> {
    filter: F,
    held: String,
    written: usize,
}

impl<F: DeltaFilter> Thinking<F> {
    pub(super) fn new(filter: F) -> Self {
        Self {
            filter,
            held: String::new(),
            written: 0,
        }
    }

    /// Takes a thinking delta; returns a piece to write now, if any.
    pub(super) fn push(&mut self, delta: &str, answering: bool) -> Option<String> {
        if answering || self.written + self.held.len() >= MAX_THINKING_BYTES {
            return None;
        }
        self.held.push_str(&self.filter.push(delta));
        if self.written == 0 || self.held.len() >= THINKING_FLUSH_BYTES {
            return self.flush();
        }
        None
    }

    /// Whatever is held, bounded, once.
    pub(super) fn flush(&mut self) -> Option<String> {
        if self.held.is_empty() {
            return None;
        }
        let room = MAX_THINKING_BYTES.saturating_sub(self.written);
        let mut piece = std::mem::take(&mut self.held);
        if piece.len() > room {
            let mut end = room;
            while !piece.is_char_boundary(end) {
                end -= 1;
            }
            piece.truncate(end);
        }
        self.written += piece.len();
        (!piece.is_empty()).then_some(piece)
    }
}
