//! Preserve Ratatui's normal Crossterm output while routing input queries to
//! the application-owned event source whenever Uncurses is active.

use std::fs::File;
use std::io::{self, Write};

use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};

use super::events::TerminalProbe;

/// Output backend for the inline terminal. Crossterm remains the fallback
/// input owner when the protocol-aware reader is unavailable or disabled.
pub struct TerminalBackend {
    inner: CrosstermBackend<File>,
    probe: Option<TerminalProbe>,
}

impl TerminalBackend {
    /// Construct a backend without a protocol-aware input source (fallback or
    /// noninteractive tests).
    pub fn new(file: File) -> Self {
        Self::with_probe(file, None)
    }

    pub(super) fn with_probe(file: File, probe: Option<TerminalProbe>) -> Self {
        Self {
            inner: CrosstermBackend::new(file),
            probe,
        }
    }

    pub(super) fn probe(&self) -> Option<TerminalProbe> {
        self.probe.clone()
    }
}

impl Write for TerminalBackend {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Write::flush(&mut self.inner)
    }
}

impl Backend for TerminalBackend {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.inner.draw(content)
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.inner.append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        if let Some(probe) = &self.probe {
            probe.cursor_position(&mut self.inner)
        } else {
            self.inner.get_cursor_position()
        }
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.inner.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        self.inner.size()
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.inner)
    }
}
