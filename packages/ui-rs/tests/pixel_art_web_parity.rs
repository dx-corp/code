//! The terminal sprites, caption letters and colors are the ones the sign-in
//! pages draw (`apps/ui/src/app/brand/dex/pixel/`, shared by app.deixic.com
//! and the Identity device pages). In Mono the sources sit beside this
//! workspace and these tests compare them; the public mirror has no `apps/`
//! and skips. Inside Mono a missing file fails, so a move cannot pass silently.

use maestro_ui::pixel_art::{
    Bitmap, DARK_SCREEN, DEX_SPRITE, GLYPH_HEIGHT, KEY_SPRITE, LIGHT_SCREEN, PADLOCK_SPRITE, Rgb,
    SPARK_SPRITE, ScreenColors, TERMINAL_SPRITE, glyph,
};
use std::path::Path;

fn page_source(name: &str) -> Option<String> {
    let apps = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../apps");
    if !apps.is_dir() {
        return None;
    }
    let path = apps.join("ui/src/app/brand/dex/pixel").join(name);
    Some(
        std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{} is unreadable: {error}", path.display())),
    )
}

/// Every quoted bitmap row between `start` and the next `end`.
fn rows(source: &str, start: &str, end: &str) -> Vec<String> {
    let body = source
        .split_once(start)
        .unwrap_or_else(|| panic!("{start} is missing from pixel-art.ts"))
        .1;
    let body = body.split_once(end).map_or(body, |(body, _)| body);
    body.split('\'')
        .skip(1)
        .step_by(2)
        .filter(|row| !row.is_empty() && row.chars().all(|cell| ".#o".contains(cell)))
        .map(str::to_owned)
        .collect()
}

#[test]
fn sprites_and_letters_match_the_sign_in_pages() {
    let Some(source) = page_source("pixel-art.ts") else {
        return;
    };
    let sprites: [(&str, Bitmap); 5] = [
        ("DEX_SPRITE = [", DEX_SPRITE),
        ("TERMINAL_SPRITE = [", TERMINAL_SPRITE),
        ("PADLOCK_SPRITE = [", PADLOCK_SPRITE),
        ("KEY_SPRITE = [", KEY_SPRITE),
        ("SPARK_SPRITE = [", SPARK_SPRITE),
    ];
    for (name, bitmap) in sprites {
        assert_eq!(rows(&source, name, "] as const"), bitmap, "{name}");
    }
    let letters = source
        .split_once("PIXEL_GLYPHS")
        .and_then(|(_, rest)| rest.split_once("};"))
        .expect("PIXEL_GLYPHS is missing from pixel-art.ts")
        .0;
    let mut seen = 0;
    for line in letters.lines() {
        let Some((key, value)) = line.trim().split_once(": [") else {
            continue;
        };
        let character = key.trim_matches('\'').chars().next().unwrap();
        let expected = rows(value, "", "]");
        assert_eq!(expected.len(), GLYPH_HEIGHT, "{character}");
        assert_eq!(
            glyph(character).map(|rows| rows.to_vec()),
            Some(expected.iter().map(String::as_str).collect()),
            "{character}"
        );
        seen += 1;
    }
    assert!(seen > 0, "no letters were read from pixel-art.ts");
}

fn hex(css: &str, name: &str) -> Vec<Rgb> {
    css.lines()
        .filter_map(|line| {
            let value = line
                .trim()
                .strip_prefix(&format!("--{name}: #"))?
                .trim_end_matches(';');
            let channel = |at: usize| u8::from_str_radix(value.get(at..at + 2)?, 16).ok();
            Some((channel(0)?, channel(2)?, channel(4)?))
        })
        .collect()
}

#[test]
fn colors_match_the_sign_in_pages_stylesheet() {
    let Some(css) = page_source("pixel-dex.css") else {
        return;
    };
    // The stylesheet declares the light screen, then the dark one for an
    // explicit dark theme and again for `prefers-color-scheme: dark`.
    let pick = |colors: ScreenColors| {
        [
            ("pixel-screen", colors.screen),
            ("pixel-screen-ink", colors.ink),
            ("pixel-signal", colors.signal),
            ("pixel-success", colors.success),
            ("pixel-spark", colors.spark),
        ]
    };
    for ((name, dark), (_, light)) in pick(DARK_SCREEN).into_iter().zip(pick(LIGHT_SCREEN)) {
        let declared = hex(&css, name);
        assert_eq!(declared.first(), Some(&light), "--{name} light");
        assert!(declared.len() > 1, "--{name} has no dark value");
        assert!(
            declared[1..].iter().all(|rgb| *rgb == dark),
            "--{name} dark: {declared:?}"
        );
    }
}
