//! Pixel sprites for the terminal, drawn two pixels per cell with half blocks.
//!
//! The bitmaps, the caption letters and the colors are the ones the device
//! sign-in pages use (`apps/ui/src/app/brand/dex/pixel/pixel-art.ts` and
//! `pixel-dex.css` in Mono), so a person who starts sign-in in the
//! terminal and finishes it in the browser sees the same Dex in both places.
//! `tests/pixel_art_web_parity.rs` fails when either side drifts.
//!
//! Callers decide whether art may be shown at all with [`art_depth`]; it
//! answers `None` for pipes, `TERM=dumb` and terminals narrower than
//! [`MIN_ART_WIDTH`], and callers then print their ordinary text only.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// One sprite: each string is a row; `#` is a filled pixel, `o` is a pixel of
/// the signal dot, anything else is empty.
pub type Bitmap = &'static [&'static str];

/// Dex on a 16 by 16 grid: the sheet silhouette with its fold on the right,
/// the D-shaped aperture as a true cutout, and the signal dot. No hat.
pub const DEX_SPRITE: Bitmap = &[
    ".....#####......",
    "...#########....",
    "..###########...",
    ".#############..",
    ".##############.",
    "################",
    "###....########.",
    "###.....##oo###.",
    "###.....##oo###.",
    "###.....#######.",
    "###....########.",
    "###############.",
    "###############.",
    "###############.",
    "###############.",
    ".###..###..###..",
];

/// Dex on a 10 by 8 grid, for a four-row slot: the same sheet, fold,
/// aperture and dot at half size.
pub const DEX_SPRITE_SMALL: Bitmap = &[
    "..#####...",
    ".#######..",
    "#########.",
    "#...##o###",
    "#...#####.",
    "#########.",
    "#########.",
    ".##.##.##.",
];

/// The requesting device: a small terminal with a prompt.
pub const TERMINAL_SPRITE: Bitmap = &[
    ".##############.",
    "################",
    "##............##",
    "##.#..........##",
    "##..#.........##",
    "##...#........##",
    "##..#..####...##",
    "##.#..........##",
    "##............##",
    "################",
    ".##############.",
    "......####......",
    "....########....",
];

pub const PADLOCK_SPRITE: Bitmap = &[
    "..#####..",
    ".##...##.",
    ".#.....#.",
    ".#.....#.",
    "#########",
    "#########",
    "####.####",
    "####.####",
    "#########",
    "#########",
];

pub const KEY_SPRITE: Bitmap = &[
    ".###.........",
    "##.##########",
    "#...#...#.##.",
    "##.##...#.##.",
    ".###.........",
];

pub const SPARK_SPRITE: Bitmap = &[".#.", "###", ".#."];

pub const GLYPH_WIDTH: usize = 5;
pub const GLYPH_HEIGHT: usize = 7;

/// Five by seven dot-matrix capitals, digits, a dash and a question mark, for caption words only.
#[must_use]
pub fn glyph(character: char) -> Option<&'static [&'static str; GLYPH_HEIGHT]> {
    Some(match character.to_ascii_uppercase() {
        'A' => &[
            ".###.", "#...#", "#...#", "#####", "#...#", "#...#", "#...#",
        ],
        'B' => &[
            "####.", "#...#", "#...#", "####.", "#...#", "#...#", "####.",
        ],
        'C' => &[
            ".###.", "#...#", "#....", "#....", "#....", "#...#", ".###.",
        ],
        'D' => &[
            "####.", "#...#", "#...#", "#...#", "#...#", "#...#", "####.",
        ],
        'E' => &[
            "#####", "#....", "#....", "####.", "#....", "#....", "#####",
        ],
        'F' => &[
            "#####", "#....", "#....", "####.", "#....", "#....", "#....",
        ],
        'G' => &[
            ".###.", "#...#", "#....", "#.###", "#...#", "#...#", ".###.",
        ],
        'H' => &[
            "#...#", "#...#", "#...#", "#####", "#...#", "#...#", "#...#",
        ],
        'I' => &[
            "#####", "..#..", "..#..", "..#..", "..#..", "..#..", "#####",
        ],
        'J' => &[
            "..###", "...#.", "...#.", "...#.", "...#.", "#..#.", ".##..",
        ],
        'K' => &[
            "#...#", "#..#.", "#.#..", "##...", "#.#..", "#..#.", "#...#",
        ],
        'L' => &[
            "#....", "#....", "#....", "#....", "#....", "#....", "#####",
        ],
        'M' => &[
            "#...#", "##.##", "#.#.#", "#.#.#", "#...#", "#...#", "#...#",
        ],
        'N' => &[
            "#...#", "##..#", "#.#.#", "#..##", "#...#", "#...#", "#...#",
        ],
        'O' => &[
            ".###.", "#...#", "#...#", "#...#", "#...#", "#...#", ".###.",
        ],
        'P' => &[
            "####.", "#...#", "#...#", "####.", "#....", "#....", "#....",
        ],
        'Q' => &[
            ".###.", "#...#", "#...#", "#...#", "#.#.#", "#..#.", ".##.#",
        ],
        'R' => &[
            "####.", "#...#", "#...#", "####.", "#.#..", "#..#.", "#...#",
        ],
        'S' => &[
            ".####", "#....", "#....", ".###.", "....#", "....#", "####.",
        ],
        'T' => &[
            "#####", "..#..", "..#..", "..#..", "..#..", "..#..", "..#..",
        ],
        'U' => &[
            "#...#", "#...#", "#...#", "#...#", "#...#", "#...#", ".###.",
        ],
        'V' => &[
            "#...#", "#...#", "#...#", "#...#", "#...#", ".#.#.", "..#..",
        ],
        'W' => &[
            "#...#", "#...#", "#...#", "#.#.#", "#.#.#", "##.##", "#...#",
        ],
        'X' => &[
            "#...#", "#...#", ".#.#.", "..#..", ".#.#.", "#...#", "#...#",
        ],
        'Y' => &[
            "#...#", "#...#", ".#.#.", "..#..", "..#..", "..#..", "..#..",
        ],
        'Z' => &[
            "#####", "....#", "...#.", "..#..", ".#...", "#....", "#####",
        ],
        '0' => &[
            ".###.", "#...#", "#..##", "#.#.#", "##..#", "#...#", ".###.",
        ],
        '1' => &[
            "..#..", ".##..", "..#..", "..#..", "..#..", "..#..", ".###.",
        ],
        '2' => &[
            ".###.", "#...#", "....#", "...#.", "..#..", ".#...", "#####",
        ],
        '3' => &[
            "####.", "....#", "....#", ".###.", "....#", "....#", "####.",
        ],
        '4' => &[
            "...#.", "..##.", ".#.#.", "#..#.", "#####", "...#.", "...#.",
        ],
        '5' => &[
            "#####", "#....", "####.", "....#", "....#", "#...#", ".###.",
        ],
        '6' => &[
            ".###.", "#....", "#....", "####.", "#...#", "#...#", ".###.",
        ],
        '7' => &[
            "#####", "....#", "...#.", "..#..", ".#...", ".#...", ".#...",
        ],
        '8' => &[
            ".###.", "#...#", "#...#", ".###.", "#...#", "#...#", ".###.",
        ],
        '9' => &[
            ".###.", "#...#", "#...#", ".####", "....#", "....#", ".###.",
        ],
        '-' => &[
            ".....", ".....", ".....", ".###.", ".....", ".....", ".....",
        ],
        '?' => &[
            ".###.", "#...#", "....#", "...#.", "..#..", ".....", "..#..",
        ],
        _ => return None,
    })
}

/// Width in pixels of `text` set in the caption letters, one pixel between
/// letters and a four-pixel word space, as the web pages set it.
#[must_use]
pub fn text_width(text: &str) -> usize {
    let advance: usize = text
        .chars()
        .map(
            |character| {
                if character == ' ' { 4 } else { GLYPH_WIDTH + 1 }
            },
        )
        .sum();
    advance.saturating_sub(1).max(1)
}

/// An RGB triple as the stylesheet writes it.
pub type Rgb = (u8, u8, u8);

/// The colors of one screen, by the names `pixel-dex.css` gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenColors {
    /// `--pixel-screen`: what the scene sits on in the browser.
    pub screen: Rgb,
    /// `--pixel-screen-ink`: Dex, props and captions.
    pub ink: Rgb,
    /// `--pixel-signal`: the lit signal dot.
    pub signal: Rgb,
    /// `--pixel-success`: the dot and caption after approval.
    pub success: Rgb,
    /// `--pixel-spark`.
    pub spark: Rgb,
}

/// The dark screen: a monitor.
pub const DARK_SCREEN: ScreenColors = ScreenColors {
    screen: (0x05, 0x05, 0x06),
    ink: (0xf5, 0xf4, 0xf7),
    signal: (0x8f, 0x83, 0xff),
    success: (0x6f, 0xcf, 0x87),
    spark: (0xef, 0x6a, 0x2a),
};

/// The light screen: a handheld's pale violet.
pub const LIGHT_SCREEN: ScreenColors = ScreenColors {
    screen: (0xef, 0xeb, 0xff),
    ink: (0x17, 0x16, 0x24),
    signal: (0x68, 0x57, 0xfe),
    success: (0x2f, 0x8f, 0x4e),
    spark: (0xd4, 0x54, 0x1a),
};

/// Whether the art sits on a dark or a light background.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Dark,
    Light,
}

impl Surface {
    /// A surface color's side; `None` when the color is the terminal's own.
    #[must_use]
    pub fn of(color: Color) -> Option<Self> {
        match color {
            Color::Rgb(r, g, b) => Some(if u16::from(r) + u16::from(g) + u16::from(b) > 480 {
                Self::Light
            } else {
                Self::Dark
            }),
            Color::White | Color::Gray => Some(Self::Light),
            Color::Black | Color::DarkGray => Some(Self::Dark),
            _ => None,
        }
    }

    /// The background half of `COLORFGBG` (`15;0`, `0;default;15`), where a
    /// terminal sets it. Light backgrounds are 7 and 15.
    #[must_use]
    pub fn from_colorfgbg(value: &str) -> Option<Self> {
        let background: u8 = value.rsplit(';').next()?.trim().parse().ok()?;
        Some(if matches!(background, 7 | 15) {
            Self::Light
        } else {
            Self::Dark
        })
    }

    const fn colors(self) -> ScreenColors {
        match self {
            Self::Dark => DARK_SCREEN,
            Self::Light => LIGHT_SCREEN,
        }
    }
}

/// How many colors the terminal can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorDepth {
    /// `NO_COLOR`: shapes only, in the terminal's own foreground.
    Mono,
    /// The sixteen named colors.
    Ansi16,
    /// The 256-color cube.
    Ansi256,
    /// 24-bit color.
    TrueColor,
}

impl ColorDepth {
    /// Read the depth from the environment: `NO_COLOR`, `COLORTERM`, `TERM`.
    #[must_use]
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Self {
        if env("NO_COLOR").is_some_and(|value| !value.is_empty()) {
            return Self::Mono;
        }
        let term = env("TERM").unwrap_or_default();
        if env("COLORTERM").is_some_and(|value| value == "truecolor" || value == "24bit")
            || term.ends_with("-direct")
        {
            Self::TrueColor
        } else if term.contains("256color") {
            Self::Ansi256
        } else {
            Self::Ansi16
        }
    }

    fn color(self, rgb: Rgb, named: Color) -> Color {
        match self {
            Self::Mono => Color::Reset,
            Self::Ansi16 => named,
            Self::Ansi256 => Color::Indexed(nearest_indexed(rgb)),
            Self::TrueColor => Color::Rgb(rgb.0, rgb.1, rgb.2),
        }
    }
}

/// Narrower terminals get the caller's ordinary text and no art.
pub const MIN_ART_WIDTH: u16 = 60;

/// Whether art may be drawn, and with how many colors.
///
/// `None` means plain text only: the stream is not a terminal (a pipe, a file,
/// `--print` or JSON output), `TERM` is `dumb` or unset, or the terminal is
/// narrower than [`MIN_ART_WIDTH`] or of unknown width.
#[must_use]
pub fn art_depth(
    is_terminal: bool,
    width: Option<u16>,
    env: impl Fn(&str) -> Option<String>,
) -> Option<ColorDepth> {
    if !is_terminal || width.is_none_or(|width| width < MIN_ART_WIDTH) {
        return None;
    }
    match env("TERM").as_deref() {
        None | Some("") => None,
        term if !term_allows_art(term) => None,
        Some(_) => Some(ColorDepth::from_env(env)),
    }
}

/// False for `TERM=dumb`, which cannot place half blocks or color. An unset
/// `TERM` is left to the caller: command output treats it as plain text.
#[must_use]
pub fn term_allows_art(term: Option<&str>) -> bool {
    term != Some("dumb")
}

/// A scene ready to print on this process's stdout: indented two columns,
/// with a blank line before and after. Empty when stdout must stay plain text
/// (see [`art_depth`]), so piped, redirected and narrow output is unchanged.
#[must_use]
pub fn stdout_scene(scene: DexScene) -> Vec<String> {
    use std::io::IsTerminal;
    let is_terminal = std::io::stdout().is_terminal();
    let width = is_terminal
        .then(|| crossterm::terminal::size().ok())
        .flatten()
        .map(|(width, _)| width);
    let env = |name: &str| std::env::var(name).ok();
    let Some((depth, width)) = art_depth(is_terminal, width, env).zip(width) else {
        return Vec::new();
    };
    let palette = PixelPalette::for_terminal(depth, env("COLORFGBG").as_deref());
    printable_scene(scene, &palette, width)
}

const SCENE_INDENT: usize = 2;

/// What [`stdout_scene`] prints for a terminal `width` columns wide, for
/// callers that already know the palette.
#[must_use]
pub fn printable_scene(scene: DexScene, palette: &PixelPalette, width: u16) -> Vec<String> {
    let lines = scene.lines(palette, usize::from(width).saturating_sub(SCENE_INDENT * 2));
    let mut out = vec![String::new()];
    out.extend(ansi_lines(&lines).into_iter().map(|line| {
        if line.is_empty() {
            line
        } else {
            format!("{}{line}", " ".repeat(SCENE_INDENT))
        }
    }));
    out.push(String::new());
    out
}

fn nearest_indexed((r, g, b): Rgb) -> u8 {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let nearest = |value: u8| {
        (0..6_u8)
            .min_by_key(|level| (i16::from(LEVELS[usize::from(*level)]) - i16::from(value)).abs())
            .unwrap_or(0)
    };
    let (cr, cg, cb) = (nearest(r), nearest(g), nearest(b));
    let distance = |(x, y, z): Rgb| {
        let d = |a: u8, b: u8| (i32::from(a) - i32::from(b)).pow(2);
        d(x, r) + d(y, g) + d(z, b)
    };
    let cube = (
        LEVELS[usize::from(cr)],
        LEVELS[usize::from(cg)],
        LEVELS[usize::from(cb)],
    );
    let gray_step = ((u16::from(r) + u16::from(g) + u16::from(b)) / 3).saturating_sub(8) / 10;
    let gray_step = gray_step.min(23) as u8;
    let gray = 8 + gray_step * 10;
    if distance((gray, gray, gray)) < distance(cube) {
        232 + gray_step
    } else {
        16 + 36 * cr + 6 * cg + cb
    }
}

/// What a pixel is, before a palette gives it a color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Dex, props and captions.
    Ink,
    /// The same shapes when the flow has stopped.
    Dim,
    /// The lit signal dot.
    Signal,
    /// The dot and caption after success.
    Success,
    Spark,
    /// Dex's signal dot itself, lit. Without color it is a cutout, so it
    /// stays apart from sparks and captions drawn in [`Tone::Signal`].
    SignalDot,
    /// Dex's signal dot after success; a cutout without color.
    SuccessDot,
}

impl Tone {
    /// The tone a sprite's `o` pixels take when the scene asks for `self`.
    const fn dot(self) -> Self {
        match self {
            Self::Signal => Self::SignalDot,
            Self::Success => Self::SuccessDot,
            other => other,
        }
    }
}

/// Colors for one place the art is drawn, already reduced to what the
/// terminal can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelPalette {
    depth: ColorDepth,
    ink: Color,
    dim: Color,
    signal: Color,
    success: Color,
    spark: Color,
}

impl PixelPalette {
    /// The shared screen colors for a known surface.
    #[must_use]
    pub fn new(surface: Surface, depth: ColorDepth) -> Self {
        let colors = surface.colors();
        let half = |ink: u8, screen: u8| ((u16::from(ink) + u16::from(screen)) / 2) as u8;
        // The pages dim a stopped Dex to half opacity over the screen.
        let dim = (
            half(colors.ink.0, colors.screen.0),
            half(colors.ink.1, colors.screen.1),
            half(colors.ink.2, colors.screen.2),
        );
        Self {
            depth,
            ink: depth.color(
                colors.ink,
                match surface {
                    Surface::Dark => Color::White,
                    Surface::Light => Color::Black,
                },
            ),
            dim: depth.color(dim, Color::DarkGray),
            signal: depth.color(colors.signal, Color::LightMagenta),
            success: depth.color(colors.success, Color::Green),
            spark: depth.color(colors.spark, Color::Yellow),
        }
    }

    /// For plain command output, where the background is the terminal's own
    /// and unknown: ink is the terminal's foreground, so it reads on either.
    /// `colorfgbg` is the `COLORFGBG` variable when the terminal sets it.
    #[must_use]
    pub fn for_terminal(depth: ColorDepth, colorfgbg: Option<&str>) -> Self {
        let surface = colorfgbg
            .and_then(Surface::from_colorfgbg)
            .unwrap_or(Surface::Dark);
        Self::new(surface, depth).ink(Color::Reset)
    }

    /// Draw ink in the caller's text color instead of the screen's.
    #[must_use]
    pub const fn ink(mut self, ink: Color) -> Self {
        self.ink = ink;
        self
    }

    /// `None` is a hole. Without color the signal dot is a cutout, as it is
    /// in the one-color brand mark, and every other pixel is ink: the
    /// terminal's foreground in command output, or the caller's text color
    /// (see [`Self::ink`]) where the caller paints its own background.
    #[must_use]
    pub fn color(&self, tone: Tone) -> Option<Color> {
        match (self.depth, tone) {
            (ColorDepth::Mono, Tone::SignalDot | Tone::SuccessDot) => None,
            (ColorDepth::Mono, _) => Some(self.ink),
            (_, Tone::Ink) => Some(self.ink),
            (_, Tone::Dim) => Some(self.dim),
            (_, Tone::Signal | Tone::SignalDot) => Some(self.signal),
            (_, Tone::Success | Tone::SuccessDot) => Some(self.success),
            (_, Tone::Spark) => Some(self.spark),
        }
    }

    /// Style for a plain-text caption beside the art.
    #[must_use]
    pub fn text_style(&self, tone: Tone) -> Style {
        match (self.depth, self.color(tone)) {
            (ColorDepth::Mono, _) | (_, None) => Style::default(),
            (_, Some(color)) => Style::default().fg(color).add_modifier(Modifier::BOLD),
        }
    }
}

/// A grid of pixels that renders to half-block terminal rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixelCanvas {
    width: usize,
    height: usize,
    pixels: Vec<Option<Tone>>,
}

impl PixelCanvas {
    #[must_use]
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![None; width * height],
        }
    }

    /// One sprite at `scale` terminal pixels per sprite pixel.
    #[must_use]
    pub fn sprite(bitmap: Bitmap, scale: usize, ink: Tone, dot: Option<Tone>) -> Self {
        let width = bitmap.first().map_or(0, |row| row.len());
        let mut canvas = Self::new(width * scale, bitmap.len() * scale);
        canvas.blit(bitmap, 0, 0, scale, ink, dot);
        canvas
    }

    /// `text` in the caption letters.
    #[must_use]
    pub fn caption(text: &str, tone: Tone) -> Self {
        let mut canvas = Self::new(text_width(text), GLYPH_HEIGHT);
        let mut x = 0;
        for character in text.chars() {
            if let Some(rows) = glyph(character) {
                canvas.blit(rows, x, 0, 1, tone, None);
            }
            x += if character == ' ' { 4 } else { GLYPH_WIDTH + 1 };
        }
        canvas
    }

    /// Width in terminal columns.
    #[must_use]
    pub const fn columns(&self) -> usize {
        self.width
    }

    /// Height in terminal rows: two pixels per row.
    #[must_use]
    pub const fn rows(&self) -> usize {
        self.height.div_ceil(2)
    }

    /// Paint `bitmap` with its top-left pixel at (`x`, `y`). `#` takes `ink`;
    /// `o` takes `dot`, or stays a hole when `dot` is `None`.
    pub fn blit(
        &mut self,
        bitmap: &[&str],
        x: usize,
        y: usize,
        scale: usize,
        ink: Tone,
        dot: Option<Tone>,
    ) {
        for (row, line) in bitmap.iter().enumerate() {
            for (col, cell) in line.bytes().enumerate() {
                let tone = match cell {
                    b'#' => Some(ink),
                    b'o' => dot.map(Tone::dot),
                    _ => continue,
                };
                for dy in 0..scale {
                    for dx in 0..scale {
                        let (px, py) = (x + col * scale + dx, y + row * scale + dy);
                        if px < self.width && py < self.height {
                            self.pixels[py * self.width + px] = tone;
                        }
                    }
                }
            }
        }
    }

    fn pixel(&self, x: usize, y: usize) -> Option<Tone> {
        (y < self.height)
            .then(|| self.pixels[y * self.width + x])
            .flatten()
    }

    /// The canvas as styled lines, one per terminal row. Empty cells are
    /// unstyled spaces, so the caller's background shows through.
    #[must_use]
    pub fn lines(&self, palette: &PixelPalette) -> Vec<Line<'static>> {
        (0..self.rows())
            .map(|row| {
                let mut spans: Vec<Span<'static>> = Vec::new();
                for x in 0..self.width {
                    let top = self.pixel(x, row * 2).and_then(|tone| palette.color(tone));
                    let bottom = self
                        .pixel(x, row * 2 + 1)
                        .and_then(|tone| palette.color(tone));
                    let (symbol, style) = match (top, bottom) {
                        (None, None) => (' ', Style::default()),
                        (Some(top), None) => ('▀', Style::default().fg(top)),
                        (None, Some(bottom)) => ('▄', Style::default().fg(bottom)),
                        (Some(top), Some(bottom)) if top == bottom => {
                            ('█', Style::default().fg(top))
                        }
                        // The terminal's own foreground cannot be a background:
                        // `Reset` there is the default background, a hole.
                        // Flip the half block so the foreground carries it.
                        (Some(top), Some(Color::Reset)) => {
                            ('▄', Style::default().fg(Color::Reset).bg(top))
                        }
                        (Some(top), Some(bottom)) => ('▀', Style::default().fg(top).bg(bottom)),
                    };
                    match spans.last_mut() {
                        Some(last) if last.style == style => {
                            last.content.to_mut().push(symbol);
                        }
                        _ => spans.push(Span::styled(symbol.to_string(), style)),
                    }
                }
                Line::from(spans)
            })
            .collect()
    }
}

/// A moment Dex plays, named as the device sign-in pages name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DexScene {
    /// Dex alone, signal lit.
    Idle,
    /// Dex alone with the signal unlit: the off half of a blink.
    Blink,
    /// Dex waits beside a padlock.
    SignIn,
    /// Signed in: the signal turns green and sparks appear.
    LevelClear,
    /// Something went wrong: Dex dims and the signal goes dark.
    TryAgain,
}

impl DexScene {
    /// The short word the scene carries; never translated, like the pages.
    #[must_use]
    pub const fn caption(self) -> Option<&'static str> {
        match self {
            Self::Idle | Self::Blink => None,
            Self::SignIn => Some("SIGN IN"),
            Self::LevelClear => Some("LEVEL CLEAR"),
            Self::TryAgain => Some("TRY AGAIN"),
        }
    }

    const fn caption_tone(self) -> Tone {
        match self {
            Self::LevelClear => Tone::Success,
            Self::TryAgain => Tone::Dim,
            _ => Tone::Ink,
        }
    }

    /// The sprites of the scene, `scale` terminal pixels per sprite pixel.
    #[must_use]
    pub fn canvas(self, scale: usize) -> PixelCanvas {
        let dex = |canvas: &mut PixelCanvas, x: usize, ink: Tone, dot: Option<Tone>| {
            canvas.blit(DEX_SPRITE, x * scale, 0, scale, ink, dot);
        };
        match self {
            Self::Idle => PixelCanvas::sprite(DEX_SPRITE, scale, Tone::Ink, Some(Tone::Signal)),
            Self::Blink => PixelCanvas::sprite(DEX_SPRITE, scale, Tone::Ink, None),
            Self::SignIn => {
                let mut canvas = PixelCanvas::new(29 * scale, 16 * scale);
                dex(&mut canvas, 0, Tone::Ink, Some(Tone::Signal));
                canvas.blit(
                    PADLOCK_SPRITE,
                    20 * scale,
                    6 * scale,
                    scale,
                    Tone::Ink,
                    None,
                );
                canvas
            }
            Self::LevelClear => {
                let mut canvas = PixelCanvas::new(28 * scale, 16 * scale);
                dex(&mut canvas, 6, Tone::Ink, Some(Tone::Success));
                for (x, y, tone) in [
                    (0, 1, Tone::Success),
                    (24, 0, Tone::Spark),
                    (25, 8, Tone::Signal),
                    (1, 10, Tone::Signal),
                ] {
                    canvas.blit(SPARK_SPRITE, x * scale, y * scale, scale, tone, None);
                }
                canvas
            }
            Self::TryAgain => PixelCanvas::sprite(DEX_SPRITE, scale, Tone::Dim, None),
        }
    }

    /// The whole scene: sprites, then the caption under them. The caption is
    /// set in pixel letters when `max_width` columns hold it, else in text.
    #[must_use]
    pub fn lines(self, palette: &PixelPalette, max_width: usize) -> Vec<Line<'static>> {
        let mut lines = self.canvas(1).lines(palette);
        if let Some(caption) = self.caption() {
            lines.push(Line::default());
            lines.extend(caption_lines(
                caption,
                self.caption_tone(),
                palette,
                max_width,
            ));
        }
        lines
    }
}

/// `text` in pixel letters when `max_width` columns hold it, else one line of
/// ordinary bold text.
#[must_use]
pub fn caption_lines(
    text: &str,
    tone: Tone,
    palette: &PixelPalette,
    max_width: usize,
) -> Vec<Line<'static>> {
    if text_width(text) <= max_width {
        PixelCanvas::caption(text, tone).lines(palette)
    } else {
        vec![Line::styled(text.to_owned(), palette.text_style(tone))]
    }
}

/// Lines as text with ANSI color codes, for plain command output. A line with
/// no styled cells carries no escape codes at all, and trailing blanks go.
#[must_use]
pub fn ansi_lines(lines: &[Line<'_>]) -> Vec<String> {
    lines
        .iter()
        .map(|line| {
            let mut out = String::new();
            for span in &line.spans {
                let style = line.style.patch(span.style);
                let codes = sgr(style);
                if codes.is_empty() {
                    out.push_str(&span.content);
                } else {
                    out.push_str(&format!("\x1b[{codes}m{}\x1b[0m", span.content));
                }
            }
            out.truncate(out.trim_end_matches(' ').len());
            out
        })
        .collect()
}

fn sgr(style: Style) -> String {
    let mut codes: Vec<String> = Vec::new();
    if style.add_modifier.contains(Modifier::BOLD) {
        codes.push("1".to_owned());
    }
    for (color, base) in [(style.fg, 30_u8), (style.bg, 40)] {
        let Some(color) = color else { continue };
        let named = |offset: u8, bright: bool| base + offset + if bright { 60 } else { 0 };
        codes.push(match color {
            Color::Reset => continue,
            Color::Black => named(0, false).to_string(),
            Color::Red => named(1, false).to_string(),
            Color::Green => named(2, false).to_string(),
            Color::Yellow => named(3, false).to_string(),
            Color::Blue => named(4, false).to_string(),
            Color::Magenta => named(5, false).to_string(),
            Color::Cyan => named(6, false).to_string(),
            Color::Gray => named(7, false).to_string(),
            Color::DarkGray => named(0, true).to_string(),
            Color::LightRed => named(1, true).to_string(),
            Color::LightGreen => named(2, true).to_string(),
            Color::LightYellow => named(3, true).to_string(),
            Color::LightBlue => named(4, true).to_string(),
            Color::LightMagenta => named(5, true).to_string(),
            Color::LightCyan => named(6, true).to_string(),
            Color::White => named(7, true).to_string(),
            Color::Indexed(index) => format!("{};5;{index}", base + 8),
            Color::Rgb(r, g, b) => format!("{};2;{r};{g};{b}", base + 8),
        });
    }
    codes.join(";")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(Line::to_string).collect()
    }

    #[test]
    fn sprites_are_rectangular() {
        for bitmap in [
            DEX_SPRITE,
            DEX_SPRITE_SMALL,
            TERMINAL_SPRITE,
            PADLOCK_SPRITE,
            KEY_SPRITE,
            SPARK_SPRITE,
        ] {
            let width = bitmap[0].len();
            assert!(bitmap.iter().all(|row| row.len() == width));
        }
        for character in ('A'..='Z').chain('0'..='9').chain(['-', '?']) {
            let rows = glyph(character).unwrap();
            assert!(rows.iter().all(|row| row.len() == GLYPH_WIDTH));
        }
        assert!(glyph('!').is_none());
    }

    #[test]
    fn dex_keeps_the_mark_sheet_aperture_dot_and_no_hat() {
        // The aperture is a cutout on the left, the dot sits to its right.
        assert_eq!(&DEX_SPRITE[7][3..8], ".....");
        assert_eq!(&DEX_SPRITE[7][10..12], "oo");
        // Three feet along the hem; the crown is a plain arc.
        assert_eq!(DEX_SPRITE[15], ".###..###..###..");
        assert_eq!(DEX_SPRITE[0], ".....#####......");
        let mono = PixelPalette::new(Surface::Dark, ColorDepth::Mono);
        let rows =
            text(&PixelCanvas::sprite(DEX_SPRITE, 1, Tone::Ink, Some(Tone::Signal)).lines(&mono));
        assert_eq!(
            rows,
            [
                "   ▄▄█████▄▄    ",
                " ▄███████████▄  ",
                "▄██████████████▄",
                "███    ▀██▀▀███ ",
                "███     ██▄▄███ ",
                "███▄▄▄▄████████ ",
                "███████████████ ",
                "▀███▀▀███▀▀███▀ ",
            ]
        );
    }

    #[test]
    fn a_dot_beside_ink_is_two_colors_in_one_cell() {
        let palette = PixelPalette::new(Surface::Dark, ColorDepth::TrueColor);
        let lines =
            PixelCanvas::sprite(DEX_SPRITE, 1, Tone::Ink, Some(Tone::Signal)).lines(&palette);
        let dot = lines[3]
            .spans
            .iter()
            .find(|span| span.style.bg.is_some())
            .expect("the dot shares a cell with ink above it");
        assert_eq!(dot.content, "▀▀");
        assert_eq!(dot.style.fg, Some(Color::Rgb(0xf5, 0xf4, 0xf7)));
        assert_eq!(dot.style.bg, Some(Color::Rgb(0x8f, 0x83, 0xff)));
        // Everything outside the sprite keeps the caller's background.
        assert!(
            lines
                .iter()
                .flat_map(|line| &line.spans)
                .filter(|span| span.content.trim().is_empty())
                .all(|span| span.style == Style::default())
        );
    }

    #[test]
    fn colors_step_down_with_the_terminal() {
        let signal = |depth| PixelPalette::new(Surface::Light, depth).color(Tone::Signal);
        assert_eq!(
            signal(ColorDepth::TrueColor),
            Some(Color::Rgb(0x68, 0x57, 0xfe))
        );
        assert_eq!(signal(ColorDepth::Ansi256), Some(Color::Indexed(63)));
        assert_eq!(signal(ColorDepth::Ansi16), Some(Color::LightMagenta));
        // Without color, sparks and captions keep their shape in the text
        // color; only Dex's own dot becomes a cutout.
        assert_eq!(signal(ColorDepth::Mono), Some(Color::Reset));
        assert_eq!(
            PixelPalette::new(Surface::Light, ColorDepth::Mono).color(Tone::SignalDot),
            None
        );
        let mono = PixelPalette::new(Surface::Light, ColorDepth::Mono);
        assert_eq!(mono.color(Tone::Ink), Some(Color::Reset));
        assert_eq!(mono.text_style(Tone::Success), Style::default());
        assert_eq!(nearest_indexed((0x80, 0x80, 0x80)), 244);
        assert_eq!(nearest_indexed((0, 0, 0)), 16);
        assert_eq!(nearest_indexed((255, 255, 255)), 231);
    }

    #[test]
    fn depth_follows_no_color_colorterm_and_term() {
        let depth = |pairs: &[(&str, &str)]| ColorDepth::from_env(env(pairs));
        assert_eq!(
            depth(&[("NO_COLOR", "1"), ("COLORTERM", "truecolor")]),
            ColorDepth::Mono
        );
        assert_eq!(
            depth(&[("NO_COLOR", ""), ("COLORTERM", "truecolor")]),
            ColorDepth::TrueColor
        );
        assert_eq!(depth(&[("TERM", "xterm-256color")]), ColorDepth::Ansi256);
        assert_eq!(depth(&[("TERM", "xterm-direct")]), ColorDepth::TrueColor);
        assert_eq!(depth(&[("TERM", "xterm")]), ColorDepth::Ansi16);
        assert_eq!(depth(&[("TERM", "linux")]), ColorDepth::Ansi16);
    }

    #[test]
    fn art_needs_a_terminal_that_is_wide_enough_and_not_dumb() {
        let term = [("TERM", "xterm-256color")];
        assert_eq!(
            art_depth(true, Some(80), env(&term)),
            Some(ColorDepth::Ansi256)
        );
        assert_eq!(
            art_depth(true, Some(MIN_ART_WIDTH), env(&term)),
            Some(ColorDepth::Ansi256)
        );
        assert_eq!(art_depth(true, Some(MIN_ART_WIDTH - 1), env(&term)), None);
        assert_eq!(art_depth(true, None, env(&term)), None);
        assert_eq!(art_depth(false, Some(120), env(&term)), None);
        assert_eq!(art_depth(true, Some(120), env(&[("TERM", "dumb")])), None);
        assert!(!term_allows_art(Some("dumb")));
        assert!(term_allows_art(Some("xterm-256color")));
        assert!(
            term_allows_art(None),
            "the full-screen views decide on unset TERM"
        );
        assert_eq!(art_depth(true, Some(120), env(&[])), None);
        assert_eq!(
            art_depth(
                true,
                Some(120),
                env(&[("TERM", "xterm"), ("NO_COLOR", "1")])
            ),
            Some(ColorDepth::Mono)
        );
    }

    #[test]
    fn the_terminal_palette_draws_ink_in_the_terminals_own_foreground() {
        let dark = PixelPalette::for_terminal(ColorDepth::TrueColor, None);
        assert_eq!(dark.color(Tone::Ink), Some(Color::Reset));
        assert_eq!(dark.color(Tone::Signal), Some(Color::Rgb(0x8f, 0x83, 0xff)));
        let light = PixelPalette::for_terminal(ColorDepth::TrueColor, Some("0;15"));
        assert_eq!(
            light.color(Tone::Signal),
            Some(Color::Rgb(0x68, 0x57, 0xfe))
        );
        assert_eq!(Surface::from_colorfgbg("15;default;0"), Some(Surface::Dark));
        assert_eq!(Surface::from_colorfgbg("nonsense"), None);
        assert_eq!(Surface::of(Color::Rgb(255, 255, 255)), Some(Surface::Light));
        assert_eq!(
            Surface::of(Color::Rgb(0x17, 0x16, 0x24)),
            Some(Surface::Dark)
        );
        assert_eq!(Surface::of(Color::Reset), None);
    }

    #[test]
    fn scenes_carry_their_caption_in_pixels_or_in_text() {
        let palette = PixelPalette::new(Surface::Dark, ColorDepth::TrueColor);
        let wide = DexScene::LevelClear.lines(&palette, 80);
        // Eight sprite rows, a gap, four caption rows.
        assert_eq!(wide.len(), 13);
        assert_eq!(wide[9].width(), text_width("LEVEL CLEAR"));
        assert_eq!(text_width("LEVEL CLEAR"), 63);
        let narrow = DexScene::LevelClear.lines(&palette, 40);
        assert_eq!(narrow.len(), 10);
        assert_eq!(narrow[9].to_string(), "LEVEL CLEAR");
        assert_eq!(
            narrow[9].style.fg,
            Some(Color::Rgb(0x6f, 0xcf, 0x87)),
            "the caption turns green with the signal"
        );
        assert_eq!(DexScene::Idle.lines(&palette, 80).len(), 8);
        // A stopped Dex is dimmed and its signal is a hole, with or without color.
        let stopped = DexScene::TryAgain.canvas(1).lines(&palette);
        assert_eq!(text(&stopped)[3], "███    ▀██▀▀███ ");
        assert!(
            stopped
                .iter()
                .flat_map(|line| &line.spans)
                .all(|span| span.style.bg.is_none())
        );
    }

    #[test]
    fn a_printed_scene_is_indented_and_fits_the_terminal() {
        let palette = PixelPalette::for_terminal(ColorDepth::Mono, None);
        for width in [MIN_ART_WIDTH, 66, 67, 80, 200] {
            let lines = printable_scene(DexScene::LevelClear, &palette, width);
            assert_eq!(lines.first().map(String::as_str), Some(""));
            assert_eq!(lines.last().map(String::as_str), Some(""));
            assert!(
                lines
                    .iter()
                    .all(|line| line.chars().count() <= usize::from(width)),
                "width {width}"
            );
            assert!(lines[1].starts_with("  "));
            // Pixel letters need 63 columns plus the indent on both sides.
            assert_eq!(lines.contains(&"  LEVEL CLEAR".to_owned()), width < 67);
        }
    }

    #[test]
    fn scaled_sprites_double_every_pixel() {
        let canvas = DexScene::Idle.canvas(2);
        assert_eq!((canvas.columns(), canvas.rows()), (32, 16));
        let mono = PixelPalette::new(Surface::Dark, ColorDepth::Mono);
        assert_eq!(
            text(&canvas.lines(&mono))[0],
            "          ██████████            "
        );
    }

    #[test]
    fn ansi_output_has_no_codes_without_color_and_no_trailing_blanks() {
        let mono = PixelPalette::new(Surface::Dark, ColorDepth::Mono);
        let plain = ansi_lines(&DexScene::SignIn.lines(&mono, 80));
        assert!(plain.iter().all(|line| !line.contains('\x1b')));
        assert!(plain.iter().all(|line| !line.ends_with(' ')));
        assert_eq!(plain[0], "   ▄▄█████▄▄");
        let color = PixelPalette::for_terminal(ColorDepth::Ansi16, None);
        let lines = ansi_lines(&DexScene::LevelClear.lines(&color, 80));
        // Ink is the terminal's foreground, so it needs no code; the dot is green.
        assert!(lines[2].contains("█"));
        assert!(lines.iter().any(|line| line.contains("\x1b[32m")));
        let truecolor = PixelPalette::new(Surface::Dark, ColorDepth::TrueColor);
        let lines = ansi_lines(&DexScene::Idle.lines(&truecolor, 80));
        assert!(lines[3].contains("\x1b[38;2;245;244;247;48;2;143;131;255m▀▀\x1b[0m"));
    }

    #[test]
    fn without_color_level_clear_keeps_its_caption_and_sparks() {
        let mono = PixelPalette::new(Surface::Dark, ColorDepth::Mono);
        let lines = text(&DexScene::LevelClear.lines(&mono, 80));
        // Pixel letters under the sprite, not a blank band.
        assert!(
            lines[lines.len() - 4..]
                .iter()
                .all(|row| row.contains('█') || row.contains('▀') || row.contains('▄'))
        );
        // Four sparks: their crosses show on the rows beside Dex.
        assert!(lines[0].trim_start().starts_with('▄'), "{lines:?}");
    }

    #[test]
    fn a_dot_above_terminal_foreground_ink_is_not_a_hole() {
        // Command output draws ink in the terminal's own color (`Reset`).
        let palette = PixelPalette::for_terminal(ColorDepth::TrueColor, None);
        let lines =
            PixelCanvas::sprite(DEX_SPRITE, 1, Tone::Ink, Some(Tone::Signal)).lines(&palette);
        let signal = Some(Color::Rgb(0x8f, 0x83, 0xff));
        for span in lines.iter().flat_map(|line| &line.spans) {
            assert_ne!(span.style.bg, Some(Color::Reset), "{span:?}");
        }
        // Row 4 holds the dot's lower pixel over ink: a lower half block in
        // the foreground on the dot's color.
        let lower = lines[4]
            .spans
            .iter()
            .find(|span| span.style.bg == signal)
            .expect("dot over ink");
        assert_eq!(
            (lower.content.as_ref(), lower.style.fg),
            ("▄▄", Some(Color::Reset))
        );
    }

    #[test]
    fn without_color_a_painted_canvas_keeps_its_own_text_color() {
        // The TUI paints its theme's background, so Dex must use the theme's
        // text color there, not the terminal's foreground.
        let text = Color::Rgb(0x17, 0x16, 0x24);
        let palette = PixelPalette::new(Surface::Light, ColorDepth::Mono).ink(text);
        for tone in [
            Tone::Ink,
            Tone::Dim,
            Tone::Signal,
            Tone::Success,
            Tone::Spark,
        ] {
            assert_eq!(palette.color(tone), Some(text), "{tone:?}");
        }
        assert_eq!(palette.color(Tone::SignalDot), None);
        let command = PixelPalette::for_terminal(ColorDepth::Mono, None);
        assert_eq!(command.color(Tone::Ink), Some(Color::Reset));
    }
}
