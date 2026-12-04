//! Print Dex's scenes as command output shows them.
//!
//! ```sh
//! cargo run -p maestro-ui --example pixel_art --locked -- [light] [mono|16|256|true] [width=80]
//! ```
use maestro_ui::pixel_art::{
    ColorDepth, DexScene, PixelPalette, art_depth, printable_scene, stdout_scene,
};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        // Exactly what a command prints here: nothing when piped or narrow.
        for scene in [DexScene::SignIn, DexScene::LevelClear, DexScene::TryAgain] {
            for line in stdout_scene(scene) {
                println!("{line}");
            }
        }
        return;
    }
    let has = |name: &str| args.iter().any(|arg| arg == name);
    let depth = if has("mono") {
        ColorDepth::Mono
    } else if has("16") {
        ColorDepth::Ansi16
    } else if has("256") {
        ColorDepth::Ansi256
    } else {
        ColorDepth::TrueColor
    };
    let width = args
        .iter()
        .find_map(|arg| arg.strip_prefix("width=")?.parse::<u16>().ok())
        .unwrap_or(80);
    let palette = PixelPalette::for_terminal(depth, has("light").then_some("0;15"));
    // The same gate commands use, with the width and terminal named here.
    if art_depth(true, Some(width), |name| {
        (name == "TERM").then(|| "xterm".to_owned())
    })
    .is_none()
    {
        println!("(plain text only at {width} columns)");
        return;
    }
    for scene in [DexScene::SignIn, DexScene::LevelClear, DexScene::TryAgain] {
        for line in printable_scene(scene, &palette, width) {
            println!("{line}");
        }
    }
}
