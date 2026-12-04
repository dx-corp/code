//! First-launch identity. Artwork is presentation only; no progress is inferred from time.
use maestro_presentation::components::deixic_logo::shows_mark;
use maestro_ui::UiTheme;
use maestro_ui::pixel_art::{DexScene, PixelCanvas, Tone};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
    widgets::{Block, Clear, Paragraph},
};

/// Dex, drawn from the shared sprite: doubled when the slot holds 16 rows.
/// `tick` is one step per 80 ms and only blinks the signal dot; `None` is still.
/// Terminals under the art width get no sprite.
pub fn render_dex(frame: &mut Frame, area: Rect, theme: UiTheme, tick: Option<u64>) {
    let terminal_width = frame.area().width;
    let scale = if area.width >= 32 && area.height >= 16 {
        2
    } else if area.width >= 16 && area.height >= 8 {
        1
    } else {
        return;
    };
    if !shows_mark(terminal_width) {
        return;
    }
    // Lit almost always; the dot goes dark for half a second every four.
    let scene = if tick.is_some_and(|tick| tick / 6 % 8 == 1) {
        DexScene::Blink
    } else {
        DexScene::Idle
    };
    let canvas = scene.canvas(scale);
    let (width, height) = (canvas.columns() as u16, canvas.rows() as u16);
    frame.render_widget(
        Paragraph::new(canvas.lines(&palette(theme))),
        Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        ),
    );
}

fn palette(theme: UiTheme) -> maestro_ui::pixel_art::PixelPalette {
    maestro_presentation::components::deixic_logo::pixel_palette(
        Some(theme),
        maestro_presentation::components::deixic_logo::terminal_depth(),
    )
}

const WORDMARK: &str = "DEIXIC";

/// Paint the first-run preparation screen without claiming account or model readiness.
pub fn render_startup(frame: &mut Frame, area: Rect, theme: UiTheme, tick: Option<u64>) {
    frame.render_widget(Clear, area);
    frame.render_widget(Block::default().style(theme.text_style()), area);
    let width = area.width.min(64);
    let x = area.x + (area.width - width) / 2;
    let top = area.y + area.height.saturating_sub(26) / 2;
    let mut lines = vec![
        Line::styled(
            "D E I X I C",
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        ),
        Line::from(""),
        Line::styled(
            maestro_ui::localization::tr("Preparing workspace search"),
            Style::default().fg(theme.muted),
        ),
        Line::from(""),
        Line::styled(
            maestro_ui::localization::tr("Enter / Esc  continue    Ctrl+C  quit"),
            Style::default().fg(theme.muted),
        ),
    ];
    let label_y = if area.height >= 22 && shows_mark(area.width) {
        let art_height = if area.height >= 28 { 16 } else { 8 };
        render_dex(frame, Rect::new(x, top, width, art_height), theme, tick);
        // The wordmark in the sprite's own letters replaces the text one.
        let wordmark = PixelCanvas::caption(WORDMARK, Tone::Ink);
        let (mark_width, mark_height) = (wordmark.columns() as u16, wordmark.rows() as u16);
        frame.render_widget(
            Paragraph::new(wordmark.lines(&palette(theme))),
            Rect::new(
                area.x + (area.width - mark_width) / 2,
                top + art_height + 2,
                mark_width,
                mark_height,
            ),
        );
        lines.drain(..2);
        top + art_height + 2 + mark_height + 1
    } else {
        lines.remove(1);
        area.y
    };
    frame.render_widget(
        Paragraph::new(lines).centered(),
        Rect::new(x, label_y, width, area.bottom().saturating_sub(label_y)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    fn render(tick: Option<u64>, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| render_startup(f, f.area(), UiTheme::default(), tick))
            .unwrap();
        terminal.backend().buffer().clone()
    }
    fn text(buffer: &ratatui::buffer::Buffer) -> String {
        buffer.content.iter().map(|c| c.symbol()).collect()
    }

    #[test]
    fn startup_draws_dex_doubled_on_tall_terminals_and_plain_text_on_narrow_ones() {
        let rows = |buffer: &ratatui::buffer::Buffer| {
            (0..buffer.area.height)
                .filter(|y| {
                    (0..buffer.area.width).any(|x| "▀▄█".contains(buffer[(x, *y)].symbol()))
                })
                .count()
        };
        // Sixteen sprite rows and four wordmark rows; eight and four when shorter.
        assert_eq!(rows(&render(None, 80, 30)), 20);
        assert_eq!(rows(&render(None, 80, 24)), 12);
        for (width, height) in [(59, 30), (80, 21), (40, 12)] {
            let plain = render(None, width, height);
            assert_eq!(rows(&plain), 0, "{width}x{height}");
            assert!(text(&plain).contains("D E I X I C"));
            assert!(text(&plain).contains("Ctrl+C"));
        }
    }

    #[test]
    fn startup_motion_is_optional_and_never_claims_readiness() {
        assert_ne!(render(Some(0), 80, 30), render(Some(8), 80, 30));
        assert_eq!(render(None, 80, 30), render(None, 80, 30));
        let still = render(None, 80, 30);
        let text = text(&still);
        assert!(text.contains("Preparing workspace search"));
        assert!(text.contains("Ctrl+C"));
        assert!(!text.contains("Ready"));
        for (w, h) in [(1, 1), (24, 8), (60, 20), (60, 22), (120, 40)] {
            render(Some(3), w, h);
        }
    }
}
