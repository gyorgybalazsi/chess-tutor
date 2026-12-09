//! chess-tutor: an analysis board where Stockfish evaluates every move you
//! try and Claude explains the engine's verdict in plain language.

mod app;
mod board;
mod worker;

use iced::{Font, Size, window};

fn main() -> iced::Result {
    let chess_font = find_chess_font();
    let glyph_font = chess_font.as_ref().map(|(name, _)| Font::with_name(name));
    let mut application = iced::application(
        move || app::TutorApp::new(glyph_font),
        app::TutorApp::update,
        app::TutorApp::view,
    )
    .title("Chess Tutor")
    .subscription(app::TutorApp::subscription)
    .window(window::Settings {
        size: Size::new(1280.0, 820.0),
        min_size: Some(Size::new(800.0, 560.0)),
        ..window::Settings::default()
    });
    if let Some((_, bytes)) = chess_font {
        application = application.font(bytes);
    }
    application.run()
}

/// Finds a system font that has the chess symbols (U+2654–U+265F), returning
/// its family name and bytes. Without one, pieces are drawn as lettered discs.
fn find_chess_font() -> Option<(&'static str, Vec<u8>)> {
    const CANDIDATES: &[(&str, &str)] = &[
        ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", "DejaVu Sans"),
        ("/usr/share/fonts/TTF/DejaVuSans.ttf", "DejaVu Sans"),
        ("/usr/share/fonts/dejavu/DejaVuSans.ttf", "DejaVu Sans"),
        ("/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf", "DejaVu Sans"),
        ("/usr/share/fonts/truetype/freefont/FreeSerif.ttf", "FreeSerif"),
        ("/System/Library/Fonts/Apple Symbols.ttf", "Apple Symbols"),
        ("/Library/Fonts/Arial Unicode.ttf", "Arial Unicode MS"),
        ("C:\\Windows\\Fonts\\seguisym.ttf", "Segoe UI Symbol"),
    ];
    CANDIDATES
        .iter()
        .find_map(|(path, name)| std::fs::read(path).ok().map(|bytes| (*name, bytes)))
}
