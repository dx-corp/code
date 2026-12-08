//! Dex's mark for the launch surfaces: the pixel sprite from `maestro_ui::pixel_art`,
//! the same Dex the device sign-in pages draw, in the same colors.

use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};

use maestro_ui::pixel_art::{
    ColorDepth, DEX_SPRITE, DEX_SPRITE_SMALL, MIN_ART_WIDTH, PixelCanvas, PixelPalette, Surface,
    Tone,
};

use crate::shimmer::{
    DEIXIC_LOGO_BASE, DEIXIC_LOGO_HILITE, DEIXIC_MUTED, DEIXIC_TEXT, shimmer_spans,
};

/// Product title used by the launch and onboarding surfaces.
pub const PRODUCT_TITLE: &str = "Dex Code";
/// Empty-composer hint shared by the welcome and status surfaces.
pub const COMPOSER_HINT: &str = "Type a message or press ? for commands.";

/// Minimum area height for the four-row mark.
pub const COMPACT_MIN_HEIGHT: u16 = 10;
/// Minimum area height for the eight-row mark.
pub const FULL_MIN_HEIGHT: u16 = 14;

/// The mark tier the startup summary reserves: the eight-row sprite when the
/// pane is tall, else the four-row one.
#[must_use]
pub const fn welcome_logo_height(area_height: u16) -> u16 {
    if area_height >= FULL_MIN_HEIGHT {
        FULL_MIN_HEIGHT
    } else {
        COMPACT_MIN_HEIGHT
    }
}

/// The first row below the mark and its breathing room.
#[must_use]
pub fn welcome_prompt_row(area: Rect) -> u16 {
    area.y + logo_line_count(welcome_logo_height(area.height)).max(4) + 2
}

/// Whether a pane this wide shows the mark; narrower ones show text only.
/// It reads no environment, so tests and previews draw the same thing in any
/// shell; command output checks `TERM=dumb` in
/// [`maestro_ui::pixel_art::art_depth`].
#[must_use]
pub const fn shows_mark(area_width: u16) -> bool {
    area_width >= MIN_ART_WIDTH
}

fn mark(area_height: u16) -> Option<PixelCanvas> {
    let bitmap = if area_height >= FULL_MIN_HEIGHT {
        DEX_SPRITE
    } else if area_height >= COMPACT_MIN_HEIGHT {
        DEX_SPRITE_SMALL
    } else {
        return None;
    };
    Some(PixelCanvas::sprite(
        bitmap,
        1,
        Tone::Ink,
        Some(Tone::Signal),
    ))
}

/// Rows of the mark chosen for `area_height` (0 when the pane is too short).
#[must_use]
pub fn logo_line_count(area_height: u16) -> u16 {
    mark(area_height).map_or(0, |canvas| canvas.rows() as u16)
}

/// Columns of the mark chosen for `area_height`.
#[must_use]
pub fn logo_visual_width(area_height: u16) -> u16 {
    mark(area_height).map_or(0, |canvas| canvas.columns() as u16)
}

/// The shared sprite colors for a theme: ink in the theme's text color, the
/// signal in the screen violet for the theme's side. With no theme the ink is
/// the terminal's own foreground.
#[must_use]
pub fn pixel_palette(theme: Option<maestro_ui::UiTheme>, depth: ColorDepth) -> PixelPalette {
    let surface = theme
        .and_then(|theme| Surface::of(theme.surface))
        .unwrap_or(Surface::Dark);
    PixelPalette::new(surface, depth).ink(theme.map_or(Color::Reset, |theme| theme.text))
}

/// Color depth of this terminal, read once.
#[must_use]
pub fn terminal_depth() -> ColorDepth {
    static DEPTH: std::sync::OnceLock<ColorDepth> = std::sync::OnceLock::new();
    *DEPTH.get_or_init(|| ColorDepth::from_env(|name| std::env::var(name).ok()))
}

/// The mark with no theme: ink in the terminal's own foreground.
#[must_use]
pub fn static_logo_lines(area_height: u16) -> Vec<Line<'static>> {
    dex_mark_lines(area_height, None)
}

/// Dex for a pane `area_height` rows tall, in the shared sprite colors.
#[must_use]
pub fn dex_mark_lines(area_height: u16, theme: Option<maestro_ui::UiTheme>) -> Vec<Line<'static>> {
    mark(area_height).map_or_else(Vec::new, |canvas| {
        canvas.lines(&pixel_palette(theme, terminal_depth()))
    })
}

/// Canonical product title line.
#[must_use]
pub fn product_title_line(animate: bool) -> Line<'static> {
    if animate {
        Line::from(shimmer_spans(PRODUCT_TITLE)).alignment(Alignment::Center)
    } else {
        Line::from(Span::styled(
            PRODUCT_TITLE,
            Style::default()
                .fg(Color::Rgb(DEIXIC_TEXT.0, DEIXIC_TEXT.1, DEIXIC_TEXT.2))
                .add_modifier(Modifier::BOLD),
        ))
        .alignment(Alignment::Center)
    }
}

/// Hint line under the brand block.
#[must_use]
pub fn hint_line() -> Line<'static> {
    Line::from(Span::styled(
        COMPOSER_HINT,
        Style::default().fg(Color::Rgb(DEIXIC_MUTED.0, DEIXIC_MUTED.1, DEIXIC_MUTED.2)),
    ))
    .alignment(Alignment::Center)
}

/// Quiet session metadata that anchors the brand block without adding chrome.
#[must_use]
pub fn session_meta_line(session_id: &str, ready: bool) -> Line<'static> {
    let status = if ready { "• ready" } else { "• working" };
    Line::from(vec![
        Span::styled(
            status,
            Style::default().fg(Color::Rgb(
                DEIXIC_LOGO_HILITE.0,
                DEIXIC_LOGO_HILITE.1,
                DEIXIC_LOGO_HILITE.2,
            )),
        ),
        Span::styled(
            maestro_ui::localization::format("  ·  session {0}", &[(session_id).to_string()]),
            Style::default()
                .fg(Color::Rgb(
                    DEIXIC_LOGO_BASE.0,
                    DEIXIC_LOGO_BASE.1,
                    DEIXIC_LOGO_BASE.2,
                ))
                .add_modifier(Modifier::DIM),
        ),
    ])
    .alignment(Alignment::Center)
}

/// Full welcome content: logo + product title + hint.
///
/// `area_height` drives logo tier. `animate` permits sheen while working.
#[must_use]
pub fn welcome_content_lines(area_height: u16, animate: bool) -> Vec<Line<'static>> {
    welcome_content_lines_with_metadata(area_height, animate, None, !animate)
}

/// Build welcome content with session metadata from the live application state.
///
/// A missing session id intentionally omits the metadata row rather than
/// presenting a fabricated session label.
#[must_use]
pub fn welcome_content_lines_with_metadata(
    area_height: u16,
    animate: bool,
    session_id: Option<&str>,
    ready: bool,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    // Motion is a sheen on the title while work runs; the mark itself is still.
    let should_animate = animate && !ready;
    let logo = static_logo_lines(area_height);
    if !logo.is_empty() {
        // Center the sprite as one block; its rows are all the same width.
        lines.extend(
            logo.into_iter()
                .map(|line| line.alignment(Alignment::Center)),
        );
        lines.push(Line::from(""));
    }

    lines.push(product_title_line(should_animate));
    lines.push(hint_line());
    if area_height >= COMPACT_MIN_HEIGHT {
        let Some(session_id) = session_id else {
            return lines;
        };
        lines.push(Line::from(""));
        lines.push(session_meta_line(session_id, ready));
    }
    lines
}

/// Render the Deixic Code welcome block into `area` (centered vertically).
pub fn render_welcome(area: Rect, buf: &mut Buffer, animate: bool) {
    render_welcome_with_metadata(area, buf, animate, None, !animate);
}

/// Render a compact startup summary beside the mark, above the conversation.
pub fn render_welcome_with_metadata(
    area: Rect,
    buf: &mut Buffer,
    animate: bool,
    session_id: Option<&str>,
    ready: bool,
) {
    render_welcome_with_summary(area, buf, animate, session_id, ready, None);
}

/// Render startup facts supplied by the live chat state beside the compact mark.
pub fn render_welcome_with_summary(
    area: Rect,
    buf: &mut Buffer,
    animate: bool,
    session_id: Option<&str>,
    ready: bool,
    facts: Option<(&str, &str)>,
) {
    render_welcome_with_theme(area, buf, animate, session_id, ready, facts, None);
}

/// Render the same welcome layout using an explicitly supplied application palette.
pub fn render_welcome_with_theme(
    area: Rect,
    buf: &mut Buffer,
    animate: bool,
    session_id: Option<&str>,
    ready: bool,
    facts: Option<(&str, &str)>,
    theme: Option<maestro_ui::UiTheme>,
) {
    if area.is_empty() {
        return;
    }
    if area.width >= 44 && area.height >= 5 {
        let logo_height = welcome_logo_height(area.height);
        // Under the art width the summary stands alone, as plain text.
        let logo = if shows_mark(area.width) {
            dex_mark_lines(logo_height, theme)
        } else {
            Vec::new()
        };
        let mut summary = [
            product_title_line(false).alignment(Alignment::Left),
            facts.map_or_else(
                || hint_line().alignment(Alignment::Left),
                |(runtime, _)| {
                    Line::styled(
                        runtime.to_string(),
                        Style::default().fg(Color::Rgb(
                            DEIXIC_MUTED.0,
                            DEIXIC_MUTED.1,
                            DEIXIC_MUTED.2,
                        )),
                    )
                },
            ),
            facts.map_or_else(
                || {
                    if let Some(id) = session_id {
                        return session_meta_line(id, ready).alignment(Alignment::Left);
                    }
                    Line::styled(
                        if ready {
                            maestro_ui::localization::tr("Ready when you are.")
                        } else {
                            maestro_ui::localization::tr("Getting ready…")
                        },
                        Style::default().fg(Color::Rgb(
                            DEIXIC_MUTED.0,
                            DEIXIC_MUTED.1,
                            DEIXIC_MUTED.2,
                        )),
                    )
                },
                |(_, location)| {
                    Line::styled(
                        location.to_string(),
                        Style::default().fg(Color::Rgb(
                            DEIXIC_MUTED.0,
                            DEIXIC_MUTED.1,
                            DEIXIC_MUTED.2,
                        )),
                    )
                },
            ),
        ];
        if let Some(theme) = theme {
            for (row, line) in summary.iter_mut().enumerate() {
                let color = if row == 0 { theme.text } else { theme.muted };
                line.style = line.style.fg(color);
                for span in &mut line.spans {
                    span.style = span.style.fg(color);
                }
            }
        }
        if ready && facts.is_some() && welcome_prompt_row(area) < area.bottom() {
            Paragraph::new(maestro_ui::localization::tr("Objective?"))
                .style(Style::default().fg(theme.map_or(
                    Color::Rgb(DEIXIC_MUTED.0, DEIXIC_MUTED.1, DEIXIC_MUTED.2),
                    |theme| theme.muted,
                )))
                .render(
                    Rect::new(
                        area.x + 3,
                        welcome_prompt_row(area),
                        area.width.saturating_sub(3),
                        1,
                    ),
                    buf,
                );
        }
        let logo_width = if logo.is_empty() {
            0
        } else {
            logo_visual_width(logo_height) + 3
        };
        for (row, line) in logo.into_iter().enumerate() {
            Paragraph::new(line).render(
                Rect::new(area.x + 1, area.y + 1 + row as u16, logo_width, 1),
                buf,
            );
        }
        for (row, line) in summary.into_iter().enumerate() {
            Paragraph::new(line).render(
                Rect::new(
                    area.x + logo_width + 1,
                    area.y + 1 + row as u16,
                    area.width.saturating_sub(logo_width + 2),
                    1,
                ),
                buf,
            );
        }
        return;
    }
    // This narrow column is under the art width: title and hint only.
    let mut content = welcome_content_lines_with_metadata(0, animate, session_id, ready);
    if let Some(theme) = theme {
        for line in &mut content {
            line.style = line.style.fg(theme.text);
            for span in &mut line.spans {
                span.style = span.style.fg(theme.text);
            }
        }
    }
    let content_height = content.len() as u16;
    let y_offset = if area.height > content_height {
        (area.height - content_height) / 2
    } else {
        0
    };
    let content_area = Rect::new(
        area.x,
        area.y + y_offset,
        area.width,
        content_height.min(area.height),
    );
    Paragraph::new(content)
        .alignment(Alignment::Center)
        .render(content_area, buf);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(Line::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn row(buf: &Buffer, y: u16, from: u16, to: u16) -> String {
        (from..to).map(|x| buf[(x, y)].symbol()).collect()
    }

    #[test]
    fn welcome_geometry_keeps_art_and_prompt_clear_of_summary_and_input() {
        for width in [MIN_ART_WIDTH, 80, 100] {
            for height in 5..=30 {
                let area = Rect::new(2, 3, width, height);
                let mut buf = Buffer::empty(Rect::new(0, 0, 110, 40));
                render_welcome_with_summary(
                    area,
                    &mut buf,
                    false,
                    None,
                    true,
                    Some(("runtime", "workspace")),
                );
                let mark = crate::dex_delight::welcome_portrait_area(area).unwrap();
                assert!(mark.right() < area.right());
                assert!(mark.bottom() <= area.bottom());
                assert_eq!(mark.height, if height >= FULL_MIN_HEIGHT { 8 } else { 4 });
                let summary_row = row(&buf, area.y + 1, mark.right(), area.right());
                assert!(summary_row.contains(PRODUCT_TITLE));
                for y in area.bottom()..40 {
                    assert!((0..110).all(|x| buf[(x, y)].symbol() == " "));
                }
                let prompt_y = welcome_prompt_row(area);
                assert!(prompt_y > mark.bottom());
                if prompt_y < area.bottom() {
                    assert!(row(&buf, prompt_y, area.x, area.right()).contains("Objective?"));
                }
            }
        }
    }

    #[test]
    fn under_the_art_width_the_summary_stands_alone_as_text() {
        for width in [44, MIN_ART_WIDTH - 1] {
            let area = Rect::new(0, 0, width, 20);
            let mut buf = Buffer::empty(area);
            render_welcome_with_summary(
                area,
                &mut buf,
                false,
                None,
                true,
                Some(("runtime", "workspace")),
            );
            assert!(crate::dex_delight::welcome_portrait_area(area).is_none());
            assert!(row(&buf, 1, 0, width).starts_with(&format!(" {PRODUCT_TITLE}")));
            assert!(row(&buf, 2, 0, width).starts_with(" runtime"));
            let all: String = buf.content.iter().map(|cell| cell.symbol()).collect();
            assert!(!all.contains(['▀', '▄', '█']));
            assert!(all.contains("Objective?"));
        }
        // The centered column for very narrow panes is text only as well.
        let area = Rect::new(0, 0, 30, 20);
        let mut buf = Buffer::empty(area);
        render_welcome(area, &mut buf, false);
        let all: String = buf.content.iter().map(|cell| cell.symbol()).collect();
        assert!(all.contains(PRODUCT_TITLE));
        assert!(!all.contains(['▀', '▄', '█']));
    }

    #[test]
    fn welcome_summary_sits_beside_the_sprite_at_top() {
        let area = Rect::new(0, 0, 100, 30);
        let mut buffer = Buffer::empty(area);
        render_welcome_with_metadata(area, &mut buffer, false, Some("session-1"), true);
        let row = |y| row(&buffer, y, 0, area.width);
        assert!(row(1).contains(PRODUCT_TITLE));
        assert!(row(3).contains("session session-1"));
        let crown = static_logo_lines(FULL_MIN_HEIGHT)[0].to_string();
        assert!(row(1).find(crown.trim()).unwrap() < row(1).find(PRODUCT_TITLE).unwrap());
        assert!(row(15).trim().is_empty());
    }

    #[test]
    fn mark_tiers_by_height() {
        assert_eq!(logo_line_count(COMPACT_MIN_HEIGHT - 1), 0);
        assert_eq!(logo_line_count(COMPACT_MIN_HEIGHT), 4);
        assert_eq!(logo_visual_width(COMPACT_MIN_HEIGHT), 10);
        assert_eq!(logo_line_count(FULL_MIN_HEIGHT), 8);
        assert_eq!(logo_visual_width(FULL_MIN_HEIGHT), 16);
        for height in [COMPACT_MIN_HEIGHT, FULL_MIN_HEIGHT] {
            let lines = static_logo_lines(height);
            assert_eq!(lines.len() as u16, logo_line_count(height));
            assert!(
                lines
                    .iter()
                    .all(|line| line.width() as u16 == logo_visual_width(height))
            );
        }
    }

    #[test]
    fn the_mark_is_the_shared_sprite_in_the_shared_colors() {
        let theme = |surface| maestro_ui::UiTheme {
            surface,
            text: Color::Rgb(1, 2, 3),
            ..Default::default()
        };
        let dark = pixel_palette(
            Some(theme(Color::Rgb(0x17, 0x16, 0x24))),
            ColorDepth::TrueColor,
        );
        assert_eq!(dark.color(Tone::Ink), Some(Color::Rgb(1, 2, 3)));
        assert_eq!(dark.color(Tone::Signal), Some(Color::Rgb(0x8f, 0x83, 0xff)));
        let light = pixel_palette(
            Some(theme(Color::Rgb(255, 255, 255))),
            ColorDepth::TrueColor,
        );
        assert_eq!(
            light.color(Tone::Signal),
            Some(Color::Rgb(0x68, 0x57, 0xfe))
        );
        // No theme: the terminal's own foreground, so it reads on any background.
        assert_eq!(
            pixel_palette(None, ColorDepth::TrueColor).color(Tone::Ink),
            Some(Color::Reset)
        );
        assert_eq!(
            PixelCanvas::sprite(DEX_SPRITE, 1, Tone::Ink, Some(Tone::Signal)).rows() as u16,
            logo_line_count(FULL_MIN_HEIGHT)
        );
    }

    #[test]
    fn welcome_content_uses_dex_code_title_and_hint() {
        let text = text(&welcome_content_lines(24, false));
        assert!(text.contains("Dex Code"));
        assert!(!text.contains("Maestro"));
        assert!(text.contains(COMPOSER_HINT));
    }

    #[test]
    fn full_welcome_includes_quiet_session_metadata() {
        let text = text(&welcome_content_lines_with_metadata(
            FULL_MIN_HEIGHT,
            false,
            Some("restore-42"),
            true,
        ));
        assert!(text.contains("ready"));
        assert!(text.contains("session restore-42"));
        assert!(!text.contains("session 01"));
    }

    #[test]
    fn the_mark_stays_still_while_the_status_reports_work() {
        let idle =
            welcome_content_lines_with_metadata(FULL_MIN_HEIGHT, true, Some("restore-42"), true);
        let working =
            welcome_content_lines_with_metadata(FULL_MIN_HEIGHT, true, Some("restore-42"), false);
        assert_eq!(idle[..8], working[..8]);
        assert!(text(&idle).contains("• ready"));
        assert!(text(&working).contains("• working"));
    }

    #[test]
    fn welcome_without_session_hides_session_metadata() {
        let text = text(&welcome_content_lines(FULL_MIN_HEIGHT, false));
        assert!(!text.contains("ready"));
        assert!(!text.contains("session "));
    }

    #[test]
    fn welcome_short_height_hides_the_mark_and_keeps_the_title() {
        let lines = welcome_content_lines(COMPACT_MIN_HEIGHT - 1, false);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].to_string(), PRODUCT_TITLE);
        assert_eq!(lines[1].to_string(), COMPOSER_HINT);
    }
}
