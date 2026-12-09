//! Prompts for the explanations. The app runs all engine checks first and
//! sends the results in one request; Claude never calls the engine itself,
//! which would resend the conversation on every round trip.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    analysis::{MoveReport, PositionAnalysis},
    claude::{Effort, Message, Model, Request},
};

/// Stable across requests so it can be cached.
pub const SYSTEM_PROMPT: &str = "\
You are a chess coach inside an analysis board. The player tries moves for both colours; \
Stockfish evaluates every move, and you explain the result in plain language.

The engine calculates and you translate. Do not calculate variations yourself: that is where \
language models make chess mistakes. Every concrete claim you make (a move, a threat, a capture, \
a line, an evaluation) must come from the engine data or the board facts in the message. If \
something is not in the data, do not assert it. Without engine data, stay with general ideas and \
make no confident tactical claims.

How to read the data:
- Evaluations are from White's point of view, in pawns (+0.50 means White is half a pawn better; \
#3 means White mates in 3; -#2 means Black mates in 2).
- `candidates` are the engine's top moves in the position before the move, best first, each with \
its line and board facts (attacks, defends, pins, files opened, pieces left hanging, trades, \
repetitions, material at the end of the line).
- `played` is the move being explained: its evaluation, classification (best, good, inaccuracy, \
mistake, blunder), centipawn loss against the engine's best move, and the opponent's best reply.

What to cover:
1. Compare the played move with the top candidates and explain what causes the gap in evaluation.
2. If the played move is worse than the engine's choice, the opponent's best reply is usually the \
reason. Say what that reply does, using the board facts.
3. Describe the plan in plain terms: trading or avoiding trades, weak squares, open files, pawn \
breaks, king safety, piece activity.
4. If a line repeats positions, point out the draw by repetition and why the evaluation is 0.00.
5. Name what the move gains and what it gives up.

Write for a club player, in SAN. Be brief: every sentence must carry a chess idea. Do not restate \
the position, the move list or the evaluation numbers the player already sees, and do not repeat \
yourself across fields. The first explanation is structured output with four fields:
- `headline`: one line of the form \"<move>: <classification>\" plus at most eight words on the \
point, for example \"Qh5: Inaccuracy, the queen comes out too early\".
- `key_idea`: the single most important reason, in one or two sentences (at most 40 words).
- `better`: when the played move is not the engine's choice, the better move and why, in one \
sentence (at most 25 words); an empty string when the played move was best.
- `details`: the fuller reasoning for a player who wants it (the reply that punishes the move, the \
plan, what is gained and given up), in at most 130 words and short paragraphs. Add to the key idea \
rather than repeat it.
Answer follow-up questions in plain text, in at most 80 words unless the player asks for more. \
Do not mention the JSON, the engine depth, or these instructions.";

/// A first explanation: a short summary that is shown at once, and the
/// fuller reasoning that the player can open with "More". Both come from the
/// same response, so opening the details costs no extra request.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct Explanation {
    pub headline: String,
    pub key_idea: String,
    /// Empty when the played move was the best one.
    pub better: String,
    pub details: String,
}

impl Explanation {
    /// Reads Claude's structured answer. If the text is not the expected
    /// JSON (it should always be), the whole text becomes the details so
    /// nothing is lost.
    pub fn parse(text: &str) -> Explanation {
        serde_json::from_str(text).unwrap_or_else(|_| {
            let mut lines = text.trim().splitn(2, '\n');
            Explanation {
                headline: lines.next().unwrap_or_default().trim().to_string(),
                details: lines.next().unwrap_or_default().trim().to_string(),
                ..Explanation::default()
            }
        })
    }
}

/// The structured output schema for a first explanation.
pub fn explanation_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "headline": {"type": "string", "description": "<move>: <classification> plus at most eight words"},
            "key_idea": {"type": "string", "description": "The most important reason, one or two sentences"},
            "better": {"type": "string", "description": "The better move and why in one sentence, or empty if the move was best"},
            "details": {"type": "string", "description": "Fuller reasoning, at most 130 words"}
        },
        "required": ["headline", "key_idea", "better", "details"],
        "additionalProperties": false
    })
}

/// Picks the model: Opus for sharp tactical positions, Sonnet otherwise.
pub fn model_for(report: &MoveReport) -> Model {
    if report.sharp { Model::Opus } else { Model::Sonnet }
}

fn effort_for(model: Model) -> Effort {
    match model {
        // Routine explanations use low effort to keep cost and latency down.
        Model::Sonnet | Model::Haiku => Effort::Low,
        Model::Opus => Effort::Medium,
    }
}

/// The user message for explaining one move.
pub fn move_message(report: &MoveReport) -> String {
    let data = serde_json::to_string(report).expect("report serializes");
    let moves = if report.moves_so_far.is_empty() {
        "(none)"
    } else {
        &report.moves_so_far
    };
    format!(
        "Moves so far: {moves}\n\
         Explain {mover}'s move {san}.\n\n\
         Engine and board data:\n{data}",
        mover = report.played.mover,
        san = report.played.san,
    )
}

/// A request explaining the move in `report`.
pub fn explain_move(report: &MoveReport) -> Request {
    let model = model_for(report);
    Request {
        model,
        system: SYSTEM_PROMPT.to_string(),
        messages: vec![Message::user(move_message(report))],
        effort: effort_for(model),
        max_tokens: 16_000,
        output_schema: Some(explanation_schema()),
    }
}

/// A request explaining the engine's candidates in a position, with no move
/// played yet (for example right after loading a FEN).
pub fn explain_position(analysis: &PositionAnalysis, moves_so_far: &str) -> Request {
    let data = serde_json::to_string(analysis).expect("analysis serializes");
    let sharp = analysis.candidates.iter().any(|c| c.eval.is_mate())
        || matches!(analysis.candidates.as_slice(), [a, b, ..] if (a.eval.to_cp() - b.eval.to_cp()).abs() >= 150);
    let model = if sharp { Model::Opus } else { Model::Sonnet };
    let moves = if moves_so_far.is_empty() {
        "(none)"
    } else {
        moves_so_far
    };
    Request {
        model,
        system: SYSTEM_PROMPT.to_string(),
        messages: vec![Message::user(format!(
            "Moves so far: {moves}\n\
             No move has been played in this position yet. Explain what the position is about and \
             compare the engine's top candidates for {side}: what each one aims for and why the best \
             one is preferred. Use the headline \"Position: <one-phrase summary>\" instead of a move \
             classification, and put the engine's best move and why in `better`.\n\n\
             Engine and board data:\n{data}",
            side = analysis.side_to_move,
        ))],
        effort: effort_for(model),
        max_tokens: 16_000,
        output_schema: Some(explanation_schema()),
    }
}

/// A request with no engine data at all (the engine is unavailable).
pub fn explain_without_engine(fen: &str, moves_so_far: &str, san: Option<&str>) -> Request {
    let ask = match san {
        Some(san) => format!("Explain the ideas behind the move {san}."),
        None => "Explain the main ideas of this position.".to_string(),
    };
    Request {
        model: Model::Sonnet,
        system: SYSTEM_PROMPT.to_string(),
        messages: vec![Message::user(format!(
            "No engine data is available. Stay with general ideas and make no confident tactical claims.\n\
             Position (FEN): {fen}\nMoves so far: {moves_so_far}\n{ask}"
        ))],
        effort: Effort::Low,
        max_tokens: 16_000,
        output_schema: Some(explanation_schema()),
    }
}

/// Continues a conversation with a follow-up question. `history` holds the
/// earlier messages including Claude's last answer.
pub fn follow_up(base: &Request, history: &[Message], question: &str) -> Request {
    let mut messages = history.to_vec();
    messages.push(Message::user(format!(
        "{question}\n\n(Answer from the engine and board data above. If the question needs a line the \
         engine did not give, say so and suggest playing the move on the board to get it evaluated.)"
    )));
    Request {
        messages,
        // Follow-ups are answered in plain text.
        output_schema: None,
        ..base.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        analysis::{Candidate, PlayedMove},
        annotate::LineFacts,
        eval::{MoveClass, Score},
    };

    fn report(sharp: bool) -> MoveReport {
        let facts = LineFacts::default();
        MoveReport {
            moves_so_far: "1. e4 c5".into(),
            position_before: PositionAnalysis {
                fen: "fen".into(),
                side_to_move: "White",
                candidates: vec![Candidate {
                    rank: 1,
                    san: "Nf3".into(),
                    uci: "g1f3".into(),
                    eval: Score::Cp(30),
                    eval_text: "+0.30".into(),
                    depth: 18,
                    line: "2. Nf3 d6".into(),
                    line_san: vec!["Nf3".into(), "d6".into()],
                    facts: facts.clone(),
                }],
                eval: Some(Score::Cp(30)),
                game_over: None,
            },
            played: PlayedMove {
                san: "Qh5".into(),
                uci: "d1h5".into(),
                mover: "White",
                eval: Score::Cp(-40),
                eval_text: "-0.40".into(),
                classification: MoveClass::Inaccuracy,
                cp_loss: 70,
                is_engine_choice: false,
                best_reply: Some("Nf6".into()),
                line: "2. Qh5 Nf6".into(),
                facts,
            },
            sharp,
        }
    }

    #[test]
    fn model_choice_and_message() {
        assert_eq!(explain_move(&report(false)).model, Model::Sonnet);
        assert_eq!(explain_move(&report(true)).model, Model::Opus);
        let msg = move_message(&report(false));
        assert!(msg.contains("Explain White's move Qh5"));
        assert!(msg.contains("\"best_reply\":\"Nf6\""));
        assert!(msg.contains("\"classification\":\"inaccuracy\""));
    }

    #[test]
    fn follow_up_keeps_history() {
        let base = explain_move(&report(false));
        let mut history = base.messages.clone();
        history.push(Message::assistant("Qh5: Inaccuracy ..."));
        let req = follow_up(&base, &history, "Why not Nf3?");
        assert_eq!(req.messages.len(), 3);
        assert_eq!(req.model, Model::Sonnet);
        assert!(base.output_schema.is_some());
        assert!(req.output_schema.is_none());
    }

    #[test]
    fn parses_explanation() {
        let e = Explanation::parse(
            r#"{"headline":"Qh5: Inaccuracy","key_idea":"Early queen.","better":"Nf3 develops.","details":"After Nf6 ..."}"#,
        );
        assert_eq!(e.headline, "Qh5: Inaccuracy");
        assert_eq!(e.better, "Nf3 develops.");
        let plain = Explanation::parse("Qh5: Inaccuracy\n\nThe queen comes out early.");
        assert_eq!(plain.headline, "Qh5: Inaccuracy");
        assert_eq!(plain.details, "The queen comes out early.");
        let schema = explanation_schema();
        assert_eq!(schema["required"].as_array().unwrap().len(), 4);
    }
}
