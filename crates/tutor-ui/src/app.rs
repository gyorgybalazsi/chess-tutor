//! The application window: board on the left, engine lines, explanation and
//! move list on the right, in a resizable split.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, mpsc},
};

use chess_core::{
    analysis::{AnalysisConfig, MoveReport, PositionAnalysis},
    claude::{ClaudeClient, Message as ChatMessage, Request},
    engine::{SearchLimit, find_stockfish},
    eval::MoveClass,
    import::load_text,
    prompt,
    screenshot::{ScreenshotResult, with_other_side_to_move},
    secrets::{KeySource, OP_REF_VAR, load_api_key},
    shakmaty::{Move, Position, Role},
    tree::{GameTree, NodeId, fen_of, uci_to_move},
};
use iced::{
    Alignment, Color, Element, Font, Length, Subscription, Task, clipboard,
    font::{Style as FontStyle, Weight},
    keyboard::{self, Key, key::Named},
    padding,
    widget::{
        button, canvas, center, checkbox, column, container, mouse_area, opaque, pane_grid, responsive, row,
        rule, scrollable, slider, space, stack, text, text_editor, text_input, tooltip,
    },
};

use crate::{
    board::{BAR_GAP, BAR_WIDTH, Board, BoardEvent, BoardView, ClickOutcome},
    worker::{
        ClaudeEvent, EngineEvent, EngineJob, EngineOutput, ParentInfo, claude_request, engine_stream,
        screenshot_request,
    },
};

const IMPORT_EDITOR: &str = "import-text";
const ERROR: Color = Color::from_rgb8(200, 80, 60);

#[derive(Default)]
struct NodeState {
    /// Engine view of the position at this node.
    position: Option<PositionAnalysis>,
    /// How the move into this node compares with the engine's choice.
    report: Option<MoveReport>,
    engine_pending: bool,
    engine_error: Option<String>,
    chat: Option<Chat>,
    claude_pending: bool,
    claude_error: Option<String>,
}

struct Chat {
    base: Request,
    messages: Vec<ChatMessage>,
    /// (question, answer); the first entry has no question.
    turns: Vec<(Option<String>, String)>,
    model_label: &'static str,
    cost: f64,
}

struct Settings {
    depth: u32,
    multipv: u32,
    auto_explain: bool,
    show_arrow: bool,
    stockfish_path: String,
}

enum ScreenshotState {
    Idle,
    Reading,
    Review {
        result: Arc<ScreenshotResult>,
        fen: String,
    },
    Failed(String),
}

#[derive(Clone, Copy, Debug)]
enum PaneKind {
    Board,
    Analysis,
}

#[derive(Clone, Copy, Debug)]
pub enum Nav {
    Start,
    Back,
    Forward,
    End,
}

#[derive(Clone, Debug)]
pub enum Message {
    Engine(EngineOutput),
    Claude(ClaudeEvent),
    Board(BoardEvent),
    Promote(Move),
    CancelPromotion,
    Nav(Nav),
    PaneResized(pane_grid::ResizeEvent),
    // Top bar.
    NewGame,
    OpenImport,
    PickScreenshot,
    CopyFen,
    CopyPgn,
    Flip,
    ToggleSettings,
    // Right panel.
    Explain(NodeId),
    QuestionChanged(String),
    Ask,
    PlayUci(String),
    /// Plays engine-line moves (UCI) from the current node.
    PlayLine(Vec<String>),
    Goto(NodeId),
    PromoteLine(NodeId),
    // Import dialog.
    ImportEdit(text_editor::Action),
    ImportLoad,
    ImportClose,
    // Screenshot dialog.
    ShotFen(String),
    ShotLoad,
    ShotSwitchSide,
    ShotClose,
    // Settings dialog.
    Depth(u32),
    MultiPv(u32),
    AutoExplain(bool),
    ShowArrow(bool),
    StockfishPath(String),
    RestartEngine,
}

impl From<BoardEvent> for Message {
    fn from(ev: BoardEvent) -> Message {
        Message::Board(ev)
    }
}

pub struct TutorApp {
    tree: GameTree,
    generation: u64,
    nodes: HashMap<NodeId, NodeState>,
    view: BoardView,
    settings: Settings,
    show_settings: bool,
    /// Set once the engine subscription has started its worker.
    engine_tx: Option<mpsc::Sender<EngineJob>>,
    engine_status: Result<String, String>,
    claude: Option<Arc<ClaudeClient>>,
    claude_status: String,
    session_cost: f64,
    import: Option<text_editor::Content>,
    import_error: Option<String>,
    screenshot: ScreenshotState,
    question: String,
    glyph_font: Option<Font>,
    panes: pane_grid::State<PaneKind>,
    toast: Option<String>,
}

impl TutorApp {
    pub fn new(glyph_font: Option<Font>) -> TutorApp {
        // The key is read once, from 1Password, and kept only in memory.
        let (claude, claude_status) = match load_api_key() {
            Ok((key, source)) => (
                Some(Arc::new(ClaudeClient::new(key))),
                match source {
                    KeySource::OnePassword => "Claude: key loaded from 1Password".to_string(),
                    KeySource::Environment => "Claude: key from ANTHROPIC_API_KEY".to_string(),
                },
            ),
            Err(e) => (None, format!("Claude unavailable: {e}")),
        };
        // Optional start position: `chess-tutor game.pgn` or `chess-tutor "<FEN>"`.
        let mut toast = None;
        let tree = match std::env::args().nth(1) {
            Some(arg) => {
                let text = std::fs::read_to_string(&arg).unwrap_or(arg);
                load_text(&text).unwrap_or_else(|e| {
                    toast = Some(format!("Could not load the start position: {e}"));
                    GameTree::default()
                })
            }
            None => GameTree::default(),
        };
        let panes = pane_grid::State::with_configuration(pane_grid::Configuration::Split {
            axis: pane_grid::Axis::Vertical,
            ratio: 0.62,
            a: Box::new(pane_grid::Configuration::Pane(PaneKind::Board)),
            b: Box::new(pane_grid::Configuration::Pane(PaneKind::Analysis)),
        });
        TutorApp {
            tree,
            generation: 0,
            nodes: HashMap::new(),
            view: BoardView::default(),
            settings: Settings {
                depth: 18,
                multipv: 3,
                auto_explain: true,
                show_arrow: true,
                // The engine worker runs its own search; this is only the
                // path shown in Settings.
                stockfish_path: find_stockfish()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
            },
            show_settings: false,
            engine_tx: None,
            engine_status: Err("starting engine…".into()),
            claude,
            claude_status,
            session_cost: 0.0,
            import: None,
            import_error: None,
            screenshot: ScreenshotState::Idle,
            question: String::new(),
            glyph_font,
            panes,
            toast,
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let keys = keyboard::listen().filter_map(|ev| match ev {
            keyboard::Event::KeyPressed {
                key: Key::Named(named),
                ..
            } => match named {
                Named::ArrowLeft => Some(Message::Nav(Nav::Back)),
                Named::ArrowRight => Some(Message::Nav(Nav::Forward)),
                Named::Home => Some(Message::Nav(Nav::Start)),
                Named::End => Some(Message::Nav(Nav::End)),
                _ => None,
            },
            _ => None,
        });
        Subscription::batch([Subscription::run(engine_stream).map(Message::Engine), keys])
    }

    fn config(&self) -> AnalysisConfig {
        AnalysisConfig {
            limit: SearchLimit::Depth(self.settings.depth),
            multipv: self.settings.multipv,
            line_plies: 8,
        }
    }

    fn reset_analysis(&mut self) {
        self.generation += 1;
        self.nodes.clear();
        self.view = BoardView {
            flipped: self.view.flipped,
            ..Default::default()
        };
    }

    fn load_tree(&mut self, tree: GameTree) {
        self.tree = tree;
        self.reset_analysis();
    }

    fn engine_running(&self) -> bool {
        self.engine_status.is_ok()
    }

    /// Asks the engine for whatever the current node is missing.
    fn ensure_analysis(&mut self) {
        let Some(engine_tx) = &self.engine_tx else {
            return;
        };
        if self.engine_status.is_err() {
            return;
        }
        let id = self.tree.current();
        let node = self.tree.node(id);
        let state = self.nodes.entry(id).or_default();
        let needs_report = node.mv.is_some() && state.report.is_none();
        if state.engine_pending || state.engine_error.is_some() || (state.position.is_some() && !needs_report)
        {
            return;
        }
        state.engine_pending = true;
        let parent = match (node.parent, node.mv) {
            (Some(p), Some(mv)) if needs_report => Some(ParentInfo {
                id: p,
                position: self.tree.node(p).position.clone(),
                mv,
                history: self.tree.position_hashes(p),
                moves_so_far: self.tree.numbered_history(p),
            }),
            _ => None,
        };
        let _ = engine_tx.send(EngineJob::Analyse {
            generation: self.generation,
            node: id,
            position: node.position.clone(),
            history: self.tree.position_hashes(id),
            parent,
            config: self.config(),
        });
    }

    /// Explains the current move automatically once its engine report is in.
    fn auto_explain(&mut self) -> Task<Message> {
        let id = self.tree.current();
        if self.settings.auto_explain
            && self.claude.is_some()
            && let Some(s) = self.nodes.get(&id)
            && s.report.is_some()
            && s.chat.is_none()
            && !s.claude_pending
            && s.claude_error.is_none()
        {
            return self.request_explanation(id);
        }
        Task::none()
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.handle(message);
        self.ensure_analysis();
        Task::batch([task, self.auto_explain()])
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Engine(EngineOutput::Connected(tx)) => self.engine_tx = Some(tx),
            Message::Engine(EngineOutput::Event(ev)) => self.engine_event(ev),
            Message::Claude(ev) => self.claude_event(ev),
            Message::Board(BoardEvent::Clicked(sq)) => {
                let position = self.tree.position().clone();
                if let ClickOutcome::Play(m) = self.view.click(&position, sq) {
                    self.play(m);
                }
            }
            Message::Board(BoardEvent::Cancel) => self.view.selected = None,
            Message::Promote(m) => {
                self.view.promotion_choices.clear();
                self.play(m);
            }
            Message::CancelPromotion => self.view.promotion_choices.clear(),
            Message::Nav(nav) => {
                match nav {
                    Nav::Start => self.tree.to_start(),
                    Nav::Back => {
                        self.tree.back();
                    }
                    Nav::Forward => {
                        self.tree.forward();
                    }
                    Nav::End => self.tree.to_end(),
                }
                self.view.selected = None;
                self.view.promotion_choices.clear();
            }
            Message::PaneResized(pane_grid::ResizeEvent { split, ratio }) => {
                self.panes.resize(split, ratio.clamp(0.3, 0.75));
            }
            Message::NewGame => self.load_tree(GameTree::default()),
            Message::OpenImport => {
                self.import = Some(text_editor::Content::new());
                self.import_error = None;
                return iced::widget::operation::focus(IMPORT_EDITOR);
            }
            Message::PickScreenshot => return self.pick_screenshot(),
            Message::CopyFen => {
                self.toast = Some("FEN copied".into());
                return clipboard::write(self.tree.current_fen());
            }
            Message::CopyPgn => {
                self.toast = Some("PGN copied".into());
                return clipboard::write(self.tree.to_pgn());
            }
            Message::Flip => self.view.flipped = !self.view.flipped,
            Message::ToggleSettings => self.show_settings = !self.show_settings,
            Message::Explain(n) => return self.request_explanation(n),
            Message::QuestionChanged(q) => self.question = q,
            Message::Ask => {
                if !self.question.trim().is_empty() {
                    let q = std::mem::take(&mut self.question);
                    return self.ask_follow_up(self.tree.current(), q);
                }
            }
            Message::PlayUci(u) => {
                if let Ok(m) = uci_to_move(self.tree.position(), &u) {
                    self.play(m);
                }
            }
            Message::PlayLine(ucis) => {
                if self.tree.play_line(&ucis).is_ok() {
                    self.view.selected = None;
                    self.view.promotion_choices.clear();
                }
            }
            Message::Goto(n) => {
                self.tree.set_current(n);
                self.view.selected = None;
                self.view.promotion_choices.clear();
            }
            Message::PromoteLine(n) => self.tree.promote_to_mainline(n),
            Message::ImportEdit(action) => {
                if let Some(content) = &mut self.import {
                    content.perform(action);
                }
            }
            Message::ImportLoad => {
                if let Some(content) = &self.import {
                    match load_text(&content.text()) {
                        Ok(tree) => {
                            self.import = None;
                            self.load_tree(tree);
                        }
                        Err(e) => self.import_error = Some(e.to_string()),
                    }
                }
            }
            Message::ImportClose => self.import = None,
            Message::ShotFen(new) => {
                if let ScreenshotState::Review { fen, .. } = &mut self.screenshot {
                    *fen = new;
                }
            }
            Message::ShotLoad => {
                if let ScreenshotState::Review { result, fen } = &self.screenshot {
                    let loaded = match (&result.tree, *fen == result.reading.fen) {
                        (Ok(tree), true) => Ok(tree.clone()),
                        _ => load_text(fen).map_err(|e| e.to_string()),
                    };
                    match loaded {
                        Ok(tree) => {
                            self.screenshot = ScreenshotState::Idle;
                            self.load_tree(tree);
                        }
                        Err(e) => self.toast = Some(e),
                    }
                }
            }
            Message::ShotSwitchSide => {
                if let ScreenshotState::Review { fen, .. } = &mut self.screenshot
                    && let Ok(t) = load_text(fen)
                {
                    match with_other_side_to_move(t.position()) {
                        Some(p) => *fen = fen_of(&p),
                        None => {
                            self.toast =
                                Some("the other side cannot be to move here (a king is in check)".into())
                        }
                    }
                }
            }
            Message::ShotClose => self.screenshot = ScreenshotState::Idle,
            Message::Depth(d) => {
                if d != self.settings.depth {
                    self.settings.depth = d;
                    self.reset_analysis();
                }
            }
            Message::MultiPv(n) => {
                if n != self.settings.multipv {
                    self.settings.multipv = n;
                    self.reset_analysis();
                }
            }
            Message::AutoExplain(on) => self.settings.auto_explain = on,
            Message::ShowArrow(on) => self.settings.show_arrow = on,
            Message::StockfishPath(p) => self.settings.stockfish_path = p,
            Message::RestartEngine => {
                if let Some(tx) = &self.engine_tx {
                    self.engine_status = Err("starting engine…".into());
                    let _ = tx.send(EngineJob::Restart(PathBuf::from(
                        self.settings.stockfish_path.trim(),
                    )));
                }
            }
        }
        Task::none()
    }

    fn engine_event(&mut self, ev: EngineEvent) {
        match ev {
            EngineEvent::Ready(name) => {
                self.engine_status = Ok(name);
                self.reset_analysis();
            }
            EngineEvent::Failed(msg) => self.engine_status = Err(msg),
            EngineEvent::Position {
                generation,
                node,
                analysis,
            } if generation == self.generation => {
                let s = self.nodes.entry(node).or_default();
                s.position = Some(analysis);
                if self.tree.node(node).mv.is_none() || s.report.is_some() {
                    s.engine_pending = false;
                }
            }
            EngineEvent::Move {
                generation,
                node,
                report,
            } if generation == self.generation => {
                self.nodes.entry(node).or_default().report = Some(*report);
            }
            EngineEvent::Dropped { generation, node } if generation == self.generation => {
                self.nodes.entry(node).or_default().engine_pending = false;
            }
            EngineEvent::Error {
                generation,
                node,
                message,
            } if generation == self.generation => {
                let s = self.nodes.entry(node).or_default();
                s.engine_pending = false;
                s.engine_error = Some(message);
            }
            _ => {}
        }
    }

    fn claude_event(&mut self, ev: ClaudeEvent) {
        match ev {
            ClaudeEvent::Explanation {
                generation,
                node,
                request,
                result,
            } => {
                if generation != self.generation {
                    return;
                }
                match result {
                    Ok(reply) => {
                        let cost = reply.usage.cost(reply.model);
                        self.session_cost += cost;
                        let question = (request.messages.len() > 1).then(|| question_from(&request));
                        let s = self.nodes.entry(node).or_default();
                        s.claude_pending = false;
                        let mut messages = request.messages.clone();
                        messages.push(ChatMessage::assistant(reply.text.clone()));
                        match &mut s.chat {
                            Some(chat) if question.is_some() => {
                                chat.messages = messages;
                                chat.turns.push((question, reply.text));
                                chat.cost += cost;
                            }
                            _ => {
                                s.chat = Some(Chat {
                                    base: request,
                                    messages,
                                    turns: vec![(None, reply.text)],
                                    model_label: reply.model.label(),
                                    cost,
                                });
                            }
                        }
                        s.claude_error = None;
                    }
                    Err(e) => {
                        let s = self.nodes.entry(node).or_default();
                        s.claude_pending = false;
                        s.claude_error = Some(e);
                    }
                }
            }
            ClaudeEvent::Screenshot(result) => {
                self.screenshot = match result {
                    Ok(result) => {
                        self.session_cost += result.usage.cost(chess_core::claude::Model::Haiku);
                        let fen = result.reading.fen.clone();
                        ScreenshotState::Review { result, fen }
                    }
                    Err(e) => ScreenshotState::Failed(e),
                };
            }
        }
    }

    fn request_explanation(&mut self, node: NodeId) -> Task<Message> {
        let Some(client) = self.claude.clone() else {
            return Task::none();
        };
        let engine_running = self.engine_running();
        let s = self.nodes.entry(node).or_default();
        if s.claude_pending {
            return Task::none();
        }
        let request = if let Some(report) = &s.report {
            prompt::explain_move(report)
        } else if let (Some(pos), None) = (&s.position, self.tree.node(node).mv) {
            prompt::explain_position(pos, &self.tree.numbered_history(node))
        } else if !engine_running {
            let n = self.tree.node(node);
            let parent_hist = n
                .parent
                .map(|p| self.tree.numbered_history(p))
                .unwrap_or_default();
            prompt::explain_without_engine(&fen_of(&n.position), &parent_hist, n.san.as_deref())
        } else {
            return Task::none();
        };
        s.claude_pending = true;
        s.claude_error = None;
        Task::perform(
            claude_request(client, request, self.generation, node),
            Message::Claude,
        )
    }

    fn ask_follow_up(&mut self, node: NodeId, question: String) -> Task<Message> {
        let Some(client) = self.claude.clone() else {
            return Task::none();
        };
        let s = self.nodes.entry(node).or_default();
        let Some(chat) = &s.chat else {
            return Task::none();
        };
        let request = prompt::follow_up(&chat.base, &chat.messages, &question);
        s.claude_pending = true;
        Task::perform(
            claude_request(client, request, self.generation, node),
            Message::Claude,
        )
    }

    fn play(&mut self, m: Move) {
        if self.tree.play(m).is_ok() {
            self.view.selected = None;
        }
    }

    fn pick_screenshot(&mut self) -> Task<Message> {
        let Some(client) = self.claude.clone() else {
            return Task::none();
        };
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Images", &["png", "jpg", "jpeg", "webp", "gif"])
            .pick_file()
        else {
            return Task::none();
        };
        match std::fs::read(&path) {
            Ok(bytes) => {
                self.screenshot = ScreenshotState::Reading;
                Task::perform(screenshot_request(client, bytes), Message::Claude)
            }
            Err(e) => {
                self.screenshot = ScreenshotState::Failed(format!("could not read {}: {e}", path.display()));
                Task::none()
            }
        }
    }

    // ----- View -----

    pub fn view(&self) -> Element<'_, Message> {
        let grid = pane_grid(&self.panes, |_, kind, _| {
            let body = match kind {
                PaneKind::Board => self.board_pane(),
                PaneKind::Analysis => self.right_panel(),
            };
            pane_grid::Content::new(container(body).padding(8))
        })
        .spacing(6)
        .on_resize(10, Message::PaneResized);

        let mut base: Element<'_, Message> = column![
            container(self.top_bar()).padding([6, 8]),
            rule::horizontal(1),
            grid,
            rule::horizontal(1),
            container(self.status_bar()).padding([4, 8]),
        ]
        .into();

        if let Some(content) = &self.import {
            base = modal(base, self.import_dialog(content), Some(Message::ImportClose));
        }
        if let Some((dialog, on_blur)) = self.screenshot_dialog() {
            base = modal(base, dialog, on_blur);
        }
        if self.show_settings {
            base = modal(base, self.settings_dialog(), Some(Message::ToggleSettings));
        }
        base
    }

    fn top_bar(&self) -> Element<'_, Message> {
        row![
            button("New game").on_press(Message::NewGame),
            button("Load FEN / PGN…").on_press(Message::OpenImport),
            button("Load screenshot…")
                .on_press_maybe(self.claude.is_some().then_some(Message::PickScreenshot)),
            rule::vertical(1),
            button("Copy FEN").on_press(Message::CopyFen),
            button("Copy PGN").on_press(Message::CopyPgn),
            button("Flip board").on_press(Message::Flip),
            rule::vertical(1),
            button("Settings").on_press(Message::ToggleSettings),
        ]
        .spacing(6)
        .height(Length::Shrink)
        .align_y(Alignment::Center)
        .wrap()
        .into()
    }

    fn status_bar(&self) -> Element<'_, Message> {
        let engine = match &self.engine_status {
            Ok(name) => text(format!("Engine: {name}, depth {}", self.settings.depth)),
            Err(e) => text(format!("Engine: {e}")).color(ERROR),
        };
        let mut items: Vec<Element<'_, Message>> = vec![
            engine.size(13).into(),
            text(&self.claude_status).size(13).into(),
            text(format!("Claude cost this session: ${:.4}", self.session_cost))
                .size(13)
                .into(),
        ];
        if let Some(t) = &self.toast {
            items.push(text(t).size(13).into());
        }
        let mut row = row![].spacing(10).align_y(Alignment::Center);
        for (i, item) in items.into_iter().enumerate() {
            if i > 0 {
                row = row.push(container(rule::vertical(1)).height(14));
            }
            row = row.push(item);
        }
        row.wrap().into()
    }

    fn board_pane(&self) -> Element<'_, Message> {
        responsive(move |size| {
            let id = self.tree.current();
            let node = self.tree.node(id);
            let analysis = self.nodes.get(&id).and_then(|s| s.position.as_ref());
            let best = if self.settings.show_arrow {
                analysis
                    .and_then(|a| a.best())
                    .and_then(|c| uci_to_move(&node.position, &c.uci).ok())
            } else {
                None
            };
            let side = (size.width - BAR_WIDTH - BAR_GAP)
                .min(size.height - 90.0)
                .max(160.0);
            let board = canvas(Board {
                position: &node.position,
                last_move: node.mv,
                best,
                eval: analysis.and_then(|a| a.eval),
                flipped: self.view.flipped,
                selected: self.view.selected,
                glyph_font: self.glyph_font,
            })
            .width(side + BAR_WIDTH + BAR_GAP)
            .height(side);

            let mut col = column![board].spacing(8);
            if !self.view.promotion_choices.is_empty() {
                let mut promo = row![text("Promote to:")].spacing(6).align_y(Alignment::Center);
                for &m in &self.view.promotion_choices {
                    let name = match m.promotion() {
                        Some(Role::Queen) => "Queen",
                        Some(Role::Rook) => "Rook",
                        Some(Role::Bishop) => "Bishop",
                        Some(Role::Knight) => "Knight",
                        _ => "?",
                    };
                    promo = promo.push(button(name).on_press(Message::Promote(m)));
                }
                promo = promo.push(
                    button("Cancel")
                        .style(button::secondary)
                        .on_press(Message::CancelPromotion),
                );
                col = col.push(promo);
            }
            let nav = |label: &'static str, tip: &'static str, nav: Nav| {
                tooltip(
                    button(text(label).font(self.symbol_font())).on_press(Message::Nav(nav)),
                    container(text(tip).size(13))
                        .padding(4)
                        .style(container::rounded_box),
                    tooltip::Position::Bottom,
                )
            };
            let to_move = if node.position.turn().is_white() {
                "White"
            } else {
                "Black"
            };
            col = col.push(
                row![
                    nav("|◀", "Start (Home)", Nav::Start),
                    nav("◀", "Back (←)", Nav::Back),
                    nav("▶", "Forward (→)", Nav::Forward),
                    nav("▶|", "End (End)", Nav::End),
                    text(format!("{to_move} to move")),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            );
            col.into()
        })
        .into()
    }

    fn symbol_font(&self) -> Font {
        self.glyph_font.unwrap_or_default()
    }

    fn right_panel(&self) -> Element<'_, Message> {
        let id = self.tree.current();
        let node = self.tree.node(id);
        let state = self.nodes.get(&id);
        let report = state.and_then(|s| s.report.as_ref());
        let mut col = column![].spacing(6);

        // Header: the move just played and its verdict.
        match (&node.san, report) {
            (Some(san), Some(r)) => {
                let parent = &self.tree.node(node.parent.expect("move has parent")).position;
                let number = parent.fullmoves().get();
                let dots = if parent.turn().is_white() { "." } else { "..." };
                let class = r.played.classification;
                col = col.push(
                    row![
                        text(format!("{number}{dots} {san}")).size(22),
                        text(class.label()).font(bold()).color(class_color(class)),
                        text(format!("eval {}", r.played.eval_text)),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                );
                if !r.played.is_engine_choice
                    && let Some(best) = r.position_before.best()
                {
                    col = col.push(text(format!(
                        "Engine preferred {} ({}), {} centipawns better.",
                        best.san, best.eval_text, r.played.cp_loss
                    )));
                }
                if let Some(reply) = &r.played.best_reply {
                    col = col.push(text(format!("Best reply: {reply}   Line: {}", r.played.line)));
                }
            }
            (Some(san), None) => col = col.push(text(san).size(22)),
            (None, _) => col = col.push(text("Start position").size(22)),
        }
        if let Some(s) = state {
            if s.engine_pending {
                col = col.push(text("Stockfish is thinking…").style(text::secondary));
            }
            if let Some(e) = &s.engine_error {
                col = col.push(text(format!("Engine error: {e}")).color(ERROR));
            }
        }
        if let Some(over) = state
            .and_then(|s| s.position.as_ref())
            .and_then(|p| p.game_over.as_ref())
        {
            col = col.push(text(format!("Game over: {over}")).font(bold()));
        }

        // Explanation.
        col = col.push(rule::horizontal(1));
        col = col.push(text("Explanation").font(bold()));
        let mut expl = column![].spacing(6).padding(padding::right(12));
        match state.and_then(|s| s.chat.as_ref()) {
            Some(chat) => {
                for (q, a) in &chat.turns {
                    if let Some(q) = q {
                        expl = expl.push(text(format!("You: {q}")).font(italic()));
                    }
                    expl = expl.push(text(a));
                }
                expl = expl.push(
                    text(format!("{} · ${:.4}", chat.model_label, chat.cost))
                        .size(12)
                        .style(text::secondary),
                );
            }
            None => {
                if self.claude.is_none() {
                    expl = expl.push(text(format!(
                        "Explanations need the Anthropic API key from 1Password. Set {OP_REF_VAR}, or create \
                         op-ref.local from op-ref.example, sign in to the 1Password CLI (op), and restart."
                    )));
                } else if !self.settings.auto_explain || node.mv.is_none() {
                    expl = expl.push(text("Press Explain for Claude's explanation.").style(text::secondary));
                }
            }
        }
        if state.is_some_and(|s| s.claude_pending) {
            expl = expl.push(text("Claude is writing…").style(text::secondary));
        }
        if let Some(e) = state.and_then(|s| s.claude_error.as_ref()) {
            expl = expl.push(text(e).color(ERROR));
        }
        col = col.push(scrollable(expl).height(Length::FillPortion(3)));

        let can_explain = self.claude.is_some()
            && (report.is_some()
                || (node.mv.is_none() && state.and_then(|s| s.position.as_ref()).is_some())
                || !self.engine_running());
        let has_chat = state.is_some_and(|s| s.chat.is_some());
        let mut ask = row![
            button(if has_chat { "Explain again" } else { "Explain" })
                .on_press_maybe(can_explain.then_some(Message::Explain(id)))
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        if has_chat {
            ask = ask.push(
                text_input("Ask a follow-up…", &self.question)
                    .on_input(Message::QuestionChanged)
                    .on_submit(Message::Ask),
            );
            ask = ask.push(button("Ask").on_press(Message::Ask));
        }
        col = col.push(ask);

        // Engine lines.
        col = col.push(rule::horizontal(1));
        col = col.push(text("Engine lines here").font(bold()));
        if let Some(pos) = state.and_then(|s| s.position.as_ref()) {
            for c in &pos.candidates {
                let mut line = row![
                    text(&c.eval_text).font(Font {
                        weight: Weight::Bold,
                        ..Font::MONOSPACE
                    }),
                    tooltip(
                        button(text(&c.san))
                            .style(button::text)
                            .padding([0, 2])
                            .on_press(Message::PlayUci(c.uci.clone())),
                        container(text("Play this move").size(13))
                            .padding(4)
                            .style(container::rounded_box),
                        tooltip::Position::Top,
                    ),
                ]
                .spacing(2)
                .align_y(Alignment::Center);
                // Each move of the line plays the line up to that move.
                let ucis: Vec<String> = c.facts.moves.iter().map(|m| m.uci.clone()).collect();
                let mut number = node.position.fullmoves().get();
                let mut white = node.position.turn().is_white();
                for (i, m) in c.facts.moves.iter().enumerate() {
                    let label = if white {
                        Some(format!("{number}."))
                    } else if i == 0 {
                        Some(format!("{number}..."))
                    } else {
                        None
                    };
                    if let Some(label) = label {
                        let pad = if i == 0 {
                            padding::left(4)
                        } else {
                            padding::left(0)
                        };
                        line = line.push(container(text(label).style(text::secondary)).padding(pad));
                    }
                    line = line.push(
                        button(text(&m.san).style(text::secondary))
                            .style(button::text)
                            .padding([0, 2])
                            .on_press(Message::PlayLine(ucis[..=i].to_vec())),
                    );
                    if !white {
                        number += 1;
                    }
                    white = !white;
                }
                col = col.push(line.wrap());
            }
        }

        // Move list.
        col = col.push(rule::horizontal(1));
        col = col.push(text("Moves").font(bold()));
        let mut moves = column![].spacing(2).padding(padding::right(12));
        if let Some(&first) = self.tree.node(GameTree::ROOT).children.first() {
            for line in self.render_sequence(first, true) {
                moves = moves.push(line);
            }
        } else {
            moves = moves.push(text("Play a move on the board.").style(text::secondary));
        }
        if id != GameTree::ROOT && !self.tree.is_mainline(id) {
            moves = moves.push(
                button(text("Promote line to main line").size(13))
                    .style(button::secondary)
                    .on_press(Message::PromoteLine(id)),
            );
        }
        col = col.push(scrollable(moves).height(Length::FillPortion(2)));
        col.into()
    }

    /// Renders a line starting with the move `first`; variations (siblings)
    /// are shown indented under the move they replace.
    fn render_sequence(&self, first: NodeId, show_alts_of_first: bool) -> Vec<Element<'_, Message>> {
        let tree = &self.tree;
        let mut out = Vec::new();
        let mut n = first;
        let mut alts = show_alts_of_first;
        loop {
            let mut run = Vec::new();
            let mut has_alts = false;
            loop {
                run.push(n);
                let parent = tree.node(n).parent.expect("move has parent");
                if alts && tree.node(parent).children.len() > 1 {
                    has_alts = true;
                    break;
                }
                alts = true;
                match tree.node(n).children.first() {
                    Some(&c) => n = c,
                    None => break,
                }
            }
            let mut line = row![].spacing(2).align_y(Alignment::Center);
            for (i, &m) in run.iter().enumerate() {
                let node = tree.node(m);
                let parent = &tree.node(node.parent.expect("move has parent")).position;
                let num = parent.fullmoves().get();
                if parent.turn().is_white() {
                    line = line.push(text(format!("{num}.")).style(text::secondary));
                } else if i == 0 {
                    line = line.push(text(format!("{num}...")).style(text::secondary));
                }
                let current = m == tree.current();
                let mut san = text(node.san.as_deref().unwrap_or("?"));
                // The highlighted current move keeps the button's own text
                // colour so it stays readable.
                if !current
                    && let Some(class) = self
                        .nodes
                        .get(&m)
                        .and_then(|s| s.report.as_ref())
                        .map(|r| r.played.classification)
                    && matches!(
                        class,
                        MoveClass::Inaccuracy | MoveClass::Mistake | MoveClass::Blunder
                    )
                {
                    san = san.color(class_color(class));
                }
                line = line.push(
                    button(san)
                        .padding([1, 4])
                        .style(if current { button::primary } else { button::text })
                        .on_press(Message::Goto(m)),
                );
            }
            out.push(line.wrap().into());
            let last = *run.last().expect("run is not empty");
            if has_alts {
                let parent = tree.node(last).parent.expect("move has parent");
                for &v in &tree.node(parent).children[1..] {
                    let variation = column(self.render_sequence(v, false)).spacing(2);
                    out.push(container(variation).padding(padding::left(18)).into());
                }
            }
            match tree.node(last).children.first() {
                Some(&c) if has_alts => {
                    n = c;
                    alts = true;
                }
                _ => return out,
            }
        }
    }

    fn import_dialog<'a>(&'a self, content: &'a text_editor::Content) -> Element<'a, Message> {
        let mut col = column![
            dialog_title("Load FEN or PGN", Some(Message::ImportClose)),
            text("Paste a FEN, a PGN, or moves like 1. e4 c5 2. Nf3."),
            text_editor(content)
                .id(IMPORT_EDITOR)
                .on_action(Message::ImportEdit)
                .font(Font::MONOSPACE)
                .height(220),
        ]
        .spacing(8);
        if let Some(e) = &self.import_error {
            col = col.push(text(e).color(ERROR));
        }
        col = col.push(button("Load").on_press(Message::ImportLoad));
        dialog(col, 560.0)
    }

    /// The screenshot dialog, if one is showing, and what a click outside it does.
    fn screenshot_dialog(&self) -> Option<(Element<'_, Message>, Option<Message>)> {
        match &self.screenshot {
            ScreenshotState::Idle => None,
            ScreenshotState::Reading => Some((
                dialog(
                    column![
                        dialog_title("Reading screenshot", None),
                        text("Claude is reading the board…"),
                    ]
                    .spacing(8),
                    400.0,
                ),
                None,
            )),
            ScreenshotState::Failed(e) => Some((
                dialog(
                    column![
                        dialog_title("Screenshot", Some(Message::ShotClose)),
                        text(e).color(ERROR),
                        button("Close").on_press(Message::ShotClose),
                    ]
                    .spacing(8),
                    480.0,
                ),
                Some(Message::ShotClose),
            )),
            ScreenshotState::Review { result, fen } => {
                let r = &result.reading;
                let mut col = column![
                    dialog_title("Check the position", Some(Message::ShotClose)),
                    text(format!(
                        "Orientation: {} · Side to move: {} · Castling: {} · Confidence: {}",
                        r.orientation.replace('_', " "),
                        r.side_to_move,
                        r.castling,
                        r.confidence
                    )),
                ]
                .spacing(8);
                if !r.assumptions.is_empty() {
                    col = col.push(text("Assumptions:").font(bold()));
                    for a in &r.assumptions {
                        col = col.push(text(format!("• {a}")));
                    }
                }
                if result.used_pgn {
                    col = col.push(text(format!("Move list read: {}", r.pgn)));
                }
                col = col.push(text("FEN (edit if anything is wrong):"));
                col = col.push(
                    text_input("", fen)
                        .on_input(Message::ShotFen)
                        .font(Font::MONOSPACE),
                );
                if let Err(e) = &result.tree {
                    col = col.push(text(e).color(ERROR));
                }
                col = col.push(
                    row![
                        button("Load").on_press(Message::ShotLoad),
                        button("Switch side to move")
                            .style(button::secondary)
                            .on_press(Message::ShotSwitchSide),
                        button("Cancel")
                            .style(button::secondary)
                            .on_press(Message::ShotClose),
                    ]
                    .spacing(6),
                );
                Some((dialog(col, 560.0), None))
            }
        }
    }

    fn settings_dialog(&self) -> Element<'_, Message> {
        let s = &self.settings;
        let labelled = |label: &'static str, value: u32, control: Element<'static, Message>| {
            row![container(control).width(220), text(format!("{label}: {value}")),]
                .spacing(10)
                .align_y(Alignment::Center)
        };
        dialog(
            column![
                dialog_title("Settings", Some(Message::ToggleSettings)),
                labelled(
                    "search depth",
                    s.depth,
                    slider(8..=30, s.depth, Message::Depth).into()
                ),
                labelled(
                    "candidate moves",
                    s.multipv,
                    slider(1..=5, s.multipv, Message::MultiPv).into()
                ),
                checkbox(s.auto_explain)
                    .label("Explain every move automatically")
                    .on_toggle(Message::AutoExplain),
                checkbox(s.show_arrow)
                    .label("Show the engine's best move as an arrow")
                    .on_toggle(Message::ShowArrow),
                rule::horizontal(1),
                text("Stockfish executable:"),
                text_input("path to stockfish", &s.stockfish_path).on_input(Message::StockfishPath),
                button("Restart engine").on_press(Message::RestartEngine),
            ]
            .spacing(10),
            440.0,
        )
    }
}

fn question_from(request: &Request) -> String {
    // The last user message starts with the question itself.
    request
        .messages
        .last()
        .and_then(|m| m.content.as_str())
        .map(|s| s.split("\n\n(Answer from").next().unwrap_or(s).to_string())
        .unwrap_or_default()
}

fn bold() -> Font {
    Font {
        weight: Weight::Bold,
        ..Font::DEFAULT
    }
}

fn italic() -> Font {
    Font {
        style: FontStyle::Italic,
        ..Font::DEFAULT
    }
}

fn class_color(class: MoveClass) -> Color {
    match class {
        MoveClass::Best => Color::from_rgb8(90, 170, 90),
        MoveClass::Good => Color::from_rgb8(120, 160, 200),
        MoveClass::Inaccuracy => Color::from_rgb8(220, 180, 60),
        MoveClass::Mistake => Color::from_rgb8(230, 130, 40),
        MoveClass::Blunder => Color::from_rgb8(220, 60, 50),
    }
}

fn dialog_title(title: &str, on_close: Option<Message>) -> Element<'_, Message> {
    let mut r = row![text(title).size(18).font(bold()), space::horizontal()].align_y(Alignment::Center);
    if let Some(close) = on_close {
        r = r.push(
            button(text("✕"))
                .style(button::text)
                .padding([0, 6])
                .on_press(close),
        );
    }
    r.into()
}

fn dialog<'a>(content: impl Into<Element<'a, Message>>, width: f32) -> Element<'a, Message> {
    container(content)
        .padding(16)
        .max_width(width)
        .style(container::bordered_box)
        .into()
}

/// Shows `content` centred over a dimmed `base`; a click on the backdrop
/// sends `on_blur` when given.
fn modal<'a>(
    base: Element<'a, Message>,
    content: Element<'a, Message>,
    on_blur: Option<Message>,
) -> Element<'a, Message> {
    let backdrop = center(opaque(content)).style(|_| container::Style {
        background: Some(
            Color {
                a: 0.6,
                ..Color::BLACK
            }
            .into(),
        ),
        ..container::Style::default()
    });
    let mut area = mouse_area(backdrop);
    if let Some(msg) = on_blur {
        area = area.on_press(msg);
    }
    stack![base, opaque(area)].into()
}
