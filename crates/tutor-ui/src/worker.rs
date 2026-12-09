//! Background work: one thread owns the Stockfish process, and each Claude
//! request runs on its own short-lived thread, so the board never blocks.
//! Results reach the Iced runtime through a subscription (engine) or a task
//! (Claude), which wakes the event loop.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
};

use iced::futures::{
    SinkExt, Stream, StreamExt,
    channel::{mpsc as async_mpsc, oneshot},
};

use chess_core::{
    analysis::{AnalysisConfig, MoveReport, PositionAnalysis, analyse_move, analyse_position},
    claude::{ClaudeClient, Reply, Request},
    engine::{Engine, find_stockfish},
    screenshot::{ScreenshotResult, read_screenshot},
    shakmaty::{Chess, Move},
    tree::NodeId,
};

/// The move that led to the node being analysed.
pub struct ParentInfo {
    pub id: NodeId,
    pub position: Chess,
    pub mv: Move,
    pub history: Vec<u64>,
    pub moves_so_far: String,
}

#[allow(clippy::large_enum_variant)]
pub enum EngineJob {
    Analyse {
        generation: u64,
        node: NodeId,
        position: Chess,
        history: Vec<u64>,
        parent: Option<ParentInfo>,
        config: AnalysisConfig,
    },
    Restart(PathBuf),
}

#[derive(Clone, Debug)]
pub enum EngineEvent {
    Ready(String),
    Failed(String),
    Position {
        generation: u64,
        node: NodeId,
        analysis: PositionAnalysis,
    },
    Move {
        generation: u64,
        node: NodeId,
        report: Box<MoveReport>,
    },
    /// The job was skipped because a newer one arrived; ask again if needed.
    Dropped {
        generation: u64,
        node: NodeId,
    },
    Error {
        generation: u64,
        node: NodeId,
        message: String,
    },
}

/// What the engine subscription reports to the app.
#[derive(Clone, Debug)]
pub enum EngineOutput {
    /// The worker is up; send it jobs through this channel.
    Connected(mpsc::Sender<EngineJob>),
    Event(EngineEvent),
}

/// The engine worker as a stream, for `Subscription::run`. It looks for
/// Stockfish itself, so the subscription needs no input.
pub fn engine_stream() -> impl Stream<Item = EngineOutput> {
    iced::stream::channel(64, async |mut output| {
        let (ev_tx, mut ev_rx) = async_mpsc::unbounded();
        let jobs = spawn_engine_worker(find_stockfish(), ev_tx);
        let _ = output.send(EngineOutput::Connected(jobs)).await;
        while let Some(ev) = ev_rx.next().await {
            if output.send(EngineOutput::Event(ev)).await.is_err() {
                break;
            }
        }
    })
}

fn spawn_engine_worker(
    path: Option<PathBuf>,
    ev_tx: async_mpsc::UnboundedSender<EngineEvent>,
) -> mpsc::Sender<EngineJob> {
    let (job_tx, job_rx) = mpsc::channel::<EngineJob>();
    thread::spawn(move || {
        let send = |ev: EngineEvent| {
            let _ = ev_tx.unbounded_send(ev);
        };
        let start = |path: Option<PathBuf>| -> Option<Engine> {
            let Some(path) = path else {
                send(EngineEvent::Failed(
                    "Stockfish not found. Install it, or set STOCKFISH_PATH or the path in Settings.".into(),
                ));
                return None;
            };
            match Engine::spawn(&path) {
                Ok(e) => {
                    send(EngineEvent::Ready(e.name().to_string()));
                    Some(e)
                }
                Err(e) => {
                    send(EngineEvent::Failed(e.to_string()));
                    None
                }
            }
        };
        let mut engine = start(path);
        let mut cache: HashMap<(u64, NodeId), PositionAnalysis> = HashMap::new();

        while let Ok(first) = job_rx.recv() {
            // Only the newest analysis request matters when the user clicks
            // through moves quickly; older ones are reported as dropped.
            let mut pending = vec![first];
            while let Ok(more) = job_rx.try_recv() {
                pending.push(more);
            }
            let mut restart = None;
            let mut latest = None;
            for job in pending {
                match job {
                    EngineJob::Restart(p) => restart = Some(EngineJob::Restart(p)),
                    analyse => {
                        if let Some(EngineJob::Analyse { generation, node, .. }) = latest.replace(analyse) {
                            send(EngineEvent::Dropped { generation, node });
                        }
                    }
                }
            }
            for job in restart.into_iter().chain(latest) {
                match job {
                    EngineJob::Restart(path) => {
                        drop(engine.take());
                        cache.clear();
                        engine = start(Some(path));
                    }
                    EngineJob::Analyse {
                        generation,
                        node,
                        position,
                        history,
                        parent,
                        config,
                    } => {
                        let Some(eng) = engine.as_mut() else {
                            send(EngineEvent::Error {
                                generation,
                                node,
                                message: "engine not running".into(),
                            });
                            continue;
                        };
                        cache.retain(|(g, _), _| *g == generation);
                        let result = (|| -> Result<(), String> {
                            if let Some(p) = parent {
                                let before = match cache.get(&(generation, p.id)) {
                                    Some(a) => a.clone(),
                                    None => {
                                        let a = analyse_position(eng, &p.position, &p.history, &config)
                                            .map_err(|e| e.to_string())?;
                                        cache.insert((generation, p.id), a.clone());
                                        send(EngineEvent::Position {
                                            generation,
                                            node: p.id,
                                            analysis: a.clone(),
                                        });
                                        a
                                    }
                                };
                                let report = analyse_move(
                                    eng,
                                    &p.position,
                                    &before,
                                    p.mv,
                                    &p.moves_so_far,
                                    &p.history,
                                    &config,
                                )
                                .map_err(|e| e.to_string())?;
                                send(EngineEvent::Move {
                                    generation,
                                    node,
                                    report: Box::new(report),
                                });
                            }
                            let a = match cache.get(&(generation, node)) {
                                Some(a) => a.clone(),
                                None => {
                                    let a = analyse_position(eng, &position, &history, &config)
                                        .map_err(|e| e.to_string())?;
                                    cache.insert((generation, node), a.clone());
                                    a
                                }
                            };
                            send(EngineEvent::Position {
                                generation,
                                node,
                                analysis: a,
                            });
                            Ok(())
                        })();
                        if let Err(message) = result {
                            send(EngineEvent::Error {
                                generation,
                                node,
                                message,
                            });
                            // The engine may have died; it is restarted on the
                            // next Restart job from the settings window.
                        }
                    }
                }
            }
        }
    });
    job_tx
}

#[derive(Clone, Debug)]
pub enum ClaudeEvent {
    Explanation {
        generation: u64,
        node: NodeId,
        request: Request,
        result: Result<Reply, String>,
    },
    Screenshot(Result<Arc<ScreenshotResult>, String>),
}

/// Runs blocking work on its own thread and resolves when it finishes, so a
/// slow HTTP call never holds up the executor.
fn on_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> impl Future<Output = T> {
    let (tx, rx) = oneshot::channel();
    thread::spawn(move || {
        let _ = tx.send(f());
    });
    async move { rx.await.expect("worker thread finished without a result") }
}

pub fn claude_request(
    client: Arc<ClaudeClient>,
    request: Request,
    generation: u64,
    node: NodeId,
) -> impl Future<Output = ClaudeEvent> {
    on_thread(move || {
        let result = client.send(&request).map_err(|e| e.to_string());
        ClaudeEvent::Explanation {
            generation,
            node,
            request,
            result,
        }
    })
}

pub fn screenshot_request(client: Arc<ClaudeClient>, image: Vec<u8>) -> impl Future<Output = ClaudeEvent> {
    on_thread(move || {
        ClaudeEvent::Screenshot(
            read_screenshot(&client, &image)
                .map(Arc::new)
                .map_err(|e| e.to_string()),
        )
    })
}
