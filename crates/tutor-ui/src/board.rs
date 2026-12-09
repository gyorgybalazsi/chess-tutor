//! The interactive chessboard, drawn on an Iced canvas: click a piece, then
//! click its target square. The selection logic lives in the app; the canvas
//! only reports which square was clicked.

use chess_core::{
    eval::{Score, win_percent},
    shakmaty::{Chess, Color as Side, File, Move, Position, Rank, Role, Square},
};
use iced::{
    Color, Font, Pixels, Point, Rectangle, Renderer, Size, Theme, Vector,
    alignment::Vertical,
    mouse,
    widget::{
        Action,
        canvas::{self, Event, Frame, Geometry, Path, Stroke, Text},
        text::Alignment,
    },
};

const LIGHT: Color = Color::from_rgb8(240, 217, 181);
const DARK: Color = Color::from_rgb8(181, 136, 99);
const LAST_MOVE: Color = Color::from_rgba8(155, 199, 0, 0.41);
const SELECTED: Color = Color::from_rgba8(20, 85, 30, 0.43);
const ARROW: Color = Color::from_rgba8(0, 90, 200, 0.67);

/// Width of the eval bar and the gap between it and the board.
pub const BAR_WIDTH: f32 = 18.0;
pub const BAR_GAP: f32 = 8.0;

#[derive(Default)]
pub struct BoardView {
    pub flipped: bool,
    pub selected: Option<Square>,
    /// Moves waiting for the user to pick a promotion piece.
    pub promotion_choices: Vec<Move>,
}

/// What a click on the board means for the selection.
pub enum ClickOutcome {
    None,
    Play(Move),
}

impl BoardView {
    /// Applies a click on `target`: selects a piece, plays a move, or opens
    /// the promotion choice.
    pub fn click(&mut self, pos: &Chess, target: Square) -> ClickOutcome {
        if !self.promotion_choices.is_empty() {
            return ClickOutcome::None;
        }
        let Some(sel) = self.selected else {
            if pos.board().color_at(target) == Some(pos.turn()) {
                self.selected = Some(target);
            }
            return ClickOutcome::None;
        };
        let matching: Vec<Move> = pos
            .legal_moves()
            .iter()
            .filter(|m| m.from() == Some(sel) && (destination(m) == target || m.to() == target))
            .copied()
            .collect();
        match matching.len() {
            0 => {
                let own = pos.board().color_at(target) == Some(pos.turn());
                self.selected = own.then_some(target);
                ClickOutcome::None
            }
            1 => {
                self.selected = None;
                ClickOutcome::Play(matching[0])
            }
            _ => {
                self.promotion_choices = matching;
                self.selected = None;
                ClickOutcome::None
            }
        }
    }
}

/// King's destination for castling moves (shakmaty encodes castling as
/// king-takes-rook), else the plain target square.
pub fn destination(m: &Move) -> Square {
    match *m {
        Move::Castle { king, rook } => {
            let file = if rook.file() > king.file() {
                File::G
            } else {
                File::C
            };
            Square::from_coords(file, king.rank())
        }
        _ => m.to(),
    }
}

fn square_rect(board: Rectangle, sq: Square, flipped: bool) -> Rectangle {
    let size = board.width / 8.0;
    let (col, row) = if flipped {
        (7 - sq.file().to_u32(), sq.rank().to_u32())
    } else {
        (sq.file().to_u32(), 7 - sq.rank().to_u32())
    };
    Rectangle::new(
        Point::new(board.x + col as f32 * size, board.y + row as f32 * size),
        Size::new(size, size),
    )
}

fn square_at(board: Rectangle, p: Point, flipped: bool) -> Option<Square> {
    if !board.contains(p) {
        return None;
    }
    let size = board.width / 8.0;
    let col = (((p.x - board.x) / size) as u32).min(7);
    let row = (((p.y - board.y) / size) as u32).min(7);
    let (file, rank) = if flipped { (7 - col, row) } else { (col, 7 - row) };
    Some(Square::from_coords(File::new(file), Rank::new(rank)))
}

fn glyph(role: Role, outline: bool) -> char {
    match (role, outline) {
        (Role::King, false) => '♚',
        (Role::Queen, false) => '♛',
        (Role::Rook, false) => '♜',
        (Role::Bishop, false) => '♝',
        (Role::Knight, false) => '♞',
        (Role::Pawn, false) => '♟',
        (Role::King, true) => '♔',
        (Role::Queen, true) => '♕',
        (Role::Rook, true) => '♖',
        (Role::Bishop, true) => '♗',
        (Role::Knight, true) => '♘',
        (Role::Pawn, true) => '♙',
    }
}

fn gray(v: u8) -> Color {
    Color::from_rgb8(v, v, v)
}

fn text_at(
    content: impl Into<String>,
    position: Point,
    size: f32,
    color: Color,
    font: Font,
    align_x: Alignment,
    align_y: Vertical,
) -> Text {
    Text {
        content: content.into(),
        position,
        size: Pixels(size),
        color,
        font,
        align_x,
        align_y,
        ..Text::default()
    }
}

fn draw_piece(frame: &mut Frame, rect: Rectangle, side: Side, role: Role, glyph_font: Option<Font>) {
    let size = rect.width;
    let center = rect.center();
    if let Some(font) = glyph_font {
        let at = center + Vector::new(0.0, size * 0.02);
        let piece = |outline: bool, color: Color| {
            text_at(
                glyph(role, outline),
                at,
                size * 0.82,
                color,
                font,
                Alignment::Center,
                Vertical::Center,
            )
        };
        match side {
            Side::White => {
                frame.fill_text(piece(false, Color::WHITE));
                frame.fill_text(piece(true, Color::BLACK));
            }
            Side::Black => frame.fill_text(piece(false, gray(20))),
        }
    } else {
        // No font with chess symbols: draw a disc with the piece letter.
        let (fill, text) = match side {
            Side::White => (gray(250), Color::BLACK),
            Side::Black => (gray(30), Color::WHITE),
        };
        let disc = Path::circle(center, size * 0.38);
        frame.fill(&disc, fill);
        frame.stroke(&disc, Stroke::default().with_width(1.5).with_color(gray(60)));
        frame.fill_text(text_at(
            role.upper_char().to_string(),
            center,
            size * 0.45,
            text,
            Font::DEFAULT,
            Alignment::Center,
            Vertical::Center,
        ));
    }
}

/// Everything the board needs to draw one frame.
pub struct Board<'a> {
    pub position: &'a Chess,
    pub last_move: Option<Move>,
    /// Engine's best move in the position, drawn as an arrow.
    pub best: Option<Move>,
    /// White's point of view.
    pub eval: Option<Score>,
    pub flipped: bool,
    pub selected: Option<Square>,
    /// Font with the chess symbols, when one was found.
    pub glyph_font: Option<Font>,
}

/// Messages the board produces.
#[derive(Clone, Debug)]
pub enum BoardEvent {
    Clicked(Square),
    Cancel,
}

impl Board<'_> {
    fn layout(bounds: Size) -> (Rectangle, Rectangle) {
        let side = (bounds.width - BAR_WIDTH - BAR_GAP).min(bounds.height).max(0.0);
        let bar = Rectangle::new(Point::ORIGIN, Size::new(BAR_WIDTH, side));
        let board = Rectangle::new(Point::new(BAR_WIDTH + BAR_GAP, 0.0), Size::new(side, side));
        (bar, board)
    }
}

impl<Message: From<BoardEvent>> canvas::Program<Message> for Board<'_> {
    type State = ();

    fn update(
        &self,
        _state: &mut (),
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Message>> {
        let Event::Mouse(mouse::Event::ButtonPressed(button)) = event else {
            return None;
        };
        let p = cursor.position_in(bounds)?;
        let (_, board) = Self::layout(bounds.size());
        match button {
            mouse::Button::Left => {
                let sq = square_at(board, p, self.flipped)?;
                Some(Action::publish(BoardEvent::Clicked(sq).into()).and_capture())
            }
            mouse::Button::Right => Some(Action::publish(BoardEvent::Cancel.into()).and_capture()),
            _ => None,
        }
    }

    fn draw(
        &self,
        _state: &(),
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let (bar, board) = Self::layout(bounds.size());
        let flipped = self.flipped;

        draw_eval_bar(&mut frame, bar, self.eval, flipped);

        let fill_sq = |frame: &mut Frame, sq: Square, color: Color| {
            let r = square_rect(board, sq, flipped);
            frame.fill_rectangle(r.position(), r.size(), color);
        };
        for i in 0..64u32 {
            let sq = Square::new(i);
            fill_sq(&mut frame, sq, if sq.is_light() { LIGHT } else { DARK });
        }
        if let Some(m) = self.last_move {
            if let Some(from) = m.from() {
                fill_sq(&mut frame, from, LAST_MOVE);
            }
            fill_sq(&mut frame, destination(&m), LAST_MOVE);
        }
        if let Some(sel) = self.selected {
            fill_sq(&mut frame, sel, SELECTED);
        }

        // Coordinates.
        let sq_size = board.width / 8.0;
        let coord_size = (sq_size * 0.18).max(9.0);
        for i in 0..8u32 {
            let file_sq = Square::from_coords(File::new(i), if flipped { Rank::Eighth } else { Rank::First });
            let r = square_rect(board, file_sq, flipped);
            frame.fill_text(text_at(
                File::new(i).char().to_string(),
                Point::new(r.x + r.width - 3.0, r.y + r.height - 2.0),
                coord_size,
                if file_sq.is_light() { DARK } else { LIGHT },
                Font::DEFAULT,
                Alignment::Right,
                Vertical::Bottom,
            ));
            let rank_sq = Square::from_coords(if flipped { File::H } else { File::A }, Rank::new(i));
            let r = square_rect(board, rank_sq, flipped);
            frame.fill_text(text_at(
                Rank::new(i).char().to_string(),
                Point::new(r.x + 3.0, r.y + 2.0),
                coord_size,
                if rank_sq.is_light() { DARK } else { LIGHT },
                Font::DEFAULT,
                Alignment::Left,
                Vertical::Top,
            ));
        }

        let pos = self.position;
        for sq in pos.board().occupied() {
            let piece = pos.board().piece_at(sq).expect("occupied square");
            draw_piece(
                &mut frame,
                square_rect(board, sq, flipped),
                piece.color,
                piece.role,
                self.glyph_font,
            );
        }

        // Legal targets of the selected piece.
        if let Some(sel) = self.selected {
            for m in pos.legal_moves().iter().filter(|m| m.from() == Some(sel)) {
                let c = square_rect(board, destination(m), flipped).center();
                if pos.board().piece_at(m.to()).is_some() && !m.is_castle() {
                    frame.stroke(
                        &Path::circle(c, sq_size * 0.42),
                        Stroke::default().with_width(sq_size * 0.07).with_color(SELECTED),
                    );
                } else {
                    frame.fill(&Path::circle(c, sq_size * 0.15), SELECTED);
                }
            }
        }

        if let Some(m) = self.best
            && let Some(from) = m.from()
        {
            let a = square_rect(board, from, flipped).center();
            let b = square_rect(board, destination(&m), flipped).center();
            draw_arrow(&mut frame, a, b, sq_size);
        }

        frame.stroke(
            &Path::rectangle(board.position(), board.size()),
            Stroke::default().with_width(1.0).with_color(gray(80)),
        );

        vec![frame.into_geometry()]
    }

    fn mouse_interaction(&self, _state: &(), bounds: Rectangle, cursor: mouse::Cursor) -> mouse::Interaction {
        let (_, board) = Self::layout(bounds.size());
        match cursor
            .position_in(bounds)
            .and_then(|p| square_at(board, p, self.flipped))
        {
            Some(sq) if self.position.board().color_at(sq) == Some(self.position.turn()) => {
                mouse::Interaction::Pointer
            }
            _ => mouse::Interaction::default(),
        }
    }
}

/// A shaft and a filled head pointing from `a` to `b`.
fn draw_arrow(frame: &mut Frame, a: Point, b: Point, sq_size: f32) {
    let d = b - a;
    let len = (d.x * d.x + d.y * d.y).sqrt();
    if len < 1.0 {
        return;
    }
    let (ux, uy) = (d.x / len, d.y / len);
    let head_len = sq_size * 0.38;
    let head_half = sq_size * 0.2;
    let base = Point::new(b.x - ux * head_len, b.y - uy * head_len);
    frame.stroke(
        &Path::line(a, base),
        Stroke::default().with_width(sq_size * 0.12).with_color(ARROW),
    );
    let head = Path::new(|p| {
        p.move_to(b);
        p.line_to(Point::new(base.x - uy * head_half, base.y + ux * head_half));
        p.line_to(Point::new(base.x + uy * head_half, base.y - ux * head_half));
        p.close();
    });
    frame.fill(&head, ARROW);
}

fn draw_eval_bar(frame: &mut Frame, bar: Rectangle, eval: Option<Score>, flipped: bool) {
    frame.fill(
        &Path::rounded_rectangle(bar.position(), bar.size(), 2.0.into()),
        gray(40),
    );
    let Some(eval) = eval else { return };
    let white_share = (win_percent(eval.to_cp()) / 100.0) as f32;
    let h = bar.height * white_share;
    let top = if flipped { bar.y } else { bar.y + bar.height - h };
    frame.fill(
        &Path::rounded_rectangle(Point::new(bar.x, top), Size::new(bar.width, h), 2.0.into()),
        gray(235),
    );
    let text = eval.display();
    let white_better = eval.to_cp() >= 0;
    let at_bottom = white_better != flipped;
    let center_x = bar.x + bar.width / 2.0;
    let (align_y, p) = if at_bottom {
        (Vertical::Bottom, Point::new(center_x, bar.y + bar.height - 2.0))
    } else {
        (Vertical::Top, Point::new(center_x, bar.y + 2.0))
    };
    let color = if white_better { Color::BLACK } else { Color::WHITE };
    frame.fill_text(text_at(
        text.trim_start_matches('+'),
        p,
        9.0,
        color,
        Font::DEFAULT,
        Alignment::Center,
        align_y,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn square_mapping_round_trips() {
        let board = Rectangle::new(Point::new(10.0, 20.0), Size::new(400.0, 400.0));
        for flipped in [false, true] {
            for i in 0..64 {
                let sq = Square::new(i);
                let r = square_rect(board, sq, flipped);
                assert_eq!(square_at(board, r.center(), flipped), Some(sq));
            }
        }
        // a1 is bottom-left from White's side.
        let a1 = square_rect(board, Square::A1, false);
        assert!(a1.x < 20.0 && a1.y + a1.height > 410.0);
    }

    #[test]
    fn castling_destination() {
        let pos =
            chess_core::import::parse_fen("r3k2r/pppppppp/8/8/8/8/PPPPPPPP/R3K2R w KQkq - 0 1").unwrap();
        let dests: Vec<Square> = pos
            .legal_moves()
            .iter()
            .filter(|m| m.is_castle())
            .map(destination)
            .collect();
        assert!(dests.contains(&Square::G1) && dests.contains(&Square::C1));
    }

    #[test]
    fn click_selects_then_plays() {
        let pos = Chess::default();
        let mut view = BoardView::default();
        // An empty square or an opponent piece selects nothing.
        assert!(matches!(view.click(&pos, Square::E4), ClickOutcome::None));
        assert!(matches!(view.click(&pos, Square::E7), ClickOutcome::None));
        assert_eq!(view.selected, None);
        view.click(&pos, Square::E2);
        assert_eq!(view.selected, Some(Square::E2));
        // Clicking another own piece switches the selection.
        view.click(&pos, Square::G1);
        assert_eq!(view.selected, Some(Square::G1));
        match view.click(&pos, Square::F3) {
            ClickOutcome::Play(m) => assert_eq!(m.to(), Square::F3),
            ClickOutcome::None => panic!("expected a move"),
        }
        assert_eq!(view.selected, None);
    }

    #[test]
    fn promotion_offers_a_choice() {
        let pos = chess_core::import::parse_fen("8/P7/8/8/8/8/8/k6K w - - 0 1").unwrap();
        let mut view = BoardView::default();
        view.click(&pos, Square::A7);
        assert!(matches!(view.click(&pos, Square::A8), ClickOutcome::None));
        assert_eq!(view.promotion_choices.len(), 4);
        // Board clicks are ignored until the choice is made.
        assert!(matches!(view.click(&pos, Square::H1), ClickOutcome::None));
        assert_eq!(view.selected, None);
    }
}
