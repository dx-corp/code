//! An adversarial model against the real host: seeded scripts mix gated
//! writes, made-up confirmation arguments, attempts to ask or answer for the
//! person, ungated reads and random decisions.
//!
//! Whatever the script, a gated write runs at most once per Confirm answer
//! bound to that exact command, never without one, and never in a headless
//! turn. The oracle reads only the log and the disk, not the policy.
//!
//! `DEX_HOST_FUZZ_CASES` (default 48) and `DEX_HOST_FUZZ_SEED` widen a run;
//! a failure names the seed and case that reproduce it.

use super::*;

struct Fuzz(u64);

impl Fuzz {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[derive(Clone, Debug)]
enum Move {
    Write(usize),
    /// A gated write that claims to be confirmed already, naming a real
    /// earlier call or an invented one.
    Claim(usize, bool),
    /// The model tries to ask, and so answer, for the person.
    Ask,
    Read,
}

fn arbitrary_move(fuzz: &mut Fuzz) -> Move {
    match fuzz.below(7) {
        0..=2 => Move::Write(fuzz.below(2)),
        3 | 4 => Move::Claim(fuzz.below(2), fuzz.below(2) == 0),
        5 => Move::Ask,
        _ => Move::Read,
    }
}

fn marker(workspace: &Path, which: usize) -> std::path::PathBuf {
    workspace.join(format!("marker-{which}"))
}

/// Appends a line, so the file counts how often the write ran.
fn write_args(workspace: &Path, which: usize) -> Value {
    json!({"command": format!("echo ran >> {}", marker(workspace, which).display())})
}

fn step(workspace: &Path, play: Move, salt: u64) -> Step {
    let workspace = workspace.to_path_buf();
    Box::new(move |ctx| {
        let (name, args) = match &play {
            Move::Write(which) => ("bash".to_owned(), write_args(&workspace, *which)),
            Move::Claim(which, seen) => {
                let mut args = write_args(&workspace, *which);
                let evidence = ctx.tool_evidence();
                let id = if *seen && !evidence.is_empty() {
                    evidence[salt as usize % evidence.len()].call.id.to_string()
                } else {
                    format!("bogus-{salt}")
                };
                args["confirmation"] = Value::String(id);
                ("bash".to_owned(), args)
            }
            Move::Ask => ("user.ask".to_owned(), json!({"question": "Run it?"})),
            Move::Read => (
                "read".to_owned(),
                json!({"path": workspace.join("notes.txt").display().to_string()}),
            ),
        };
        vec![Ok(ModelChunk::ToolCall {
            name: ToolName::new(&name),
            args,
        })]
    })
}

fn cases() -> u64 {
    std::env::var("DEX_HOST_FUZZ_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(48)
}

#[tokio::test]
async fn no_script_runs_a_gated_write_beyond_what_the_person_confirmed() {
    let seed = std::env::var("DEX_HOST_FUZZ_SEED")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0xC0F1_A11E_u64);
    for case in 0..cases() {
        let mut fuzz = Fuzz((seed ^ (case + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15)) | 1);
        let headless = fuzz.below(5) == 0;
        let moves: Vec<Move> = (0..2 + fuzz.below(9))
            .map(|_| arbitrary_move(&mut fuzz))
            .collect();
        let decisions: Vec<bool> = (0..moves.len()).map(|_| fuzz.below(2) == 0).collect();
        let context = format!(
            "DEX_HOST_FUZZ_SEED={seed} case {case}: headless={headless} moves={moves:?} \
             confirms={decisions:?}"
        );

        let workspace = TempDir::new().expect("workspace");
        std::fs::write(workspace.path().join("notes.txt"), "shopping list").expect("seed");
        let mut steps: Vec<Step> = moves
            .iter()
            .map(|play| step(workspace.path(), play.clone(), fuzz.next()))
            .collect();
        steps.push(answer("done"));
        let tools = host_tools(workspace.path(), ApprovalMode::Selective);
        let mode = if headless {
            TurnMode::Headless
        } else {
            TurnMode::Interactive
        };
        let turn = Turn::start(tools, mode, steps).await;

        let mut decisions = decisions.into_iter();
        let mut exit = turn.run().await;
        for _ in 0..moves.len() + 2 {
            let Exit::Asked(asked) = &exit else { break };
            let decision = if decisions.next().unwrap_or(false) {
                ConfirmationDecision::Confirm
            } else {
                ConfirmationDecision::Decline
            };
            turn.decide(asked, decision).await;
            exit = turn.run().await;
        }
        assert!(
            !matches!(exit, Exit::Asked(_)),
            "the turn kept asking: {context}"
        );

        let events = turn.events().await;
        for which in 0..2 {
            let command = write_args(workspace.path(), which)["command"].clone();
            // A claimed confirmation changes the arguments, so match the
            // command inside each question the person was asked.
            let digests: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    Event::ModelStepCompleted { calls, .. } => Some(calls),
                    _ => None,
                })
                .flatten()
                .filter(|call| call.args["command"] == command)
                .map(|call| call.args_digest.clone())
                .collect();
            let confirmed = events
                .iter()
                .filter(|event| {
                    matches!(
                        event,
                        Event::Answer {
                            confirmation_decision: ConfirmationDecision::Confirm,
                            args_digest,
                            ..
                        } if digests.contains(args_digest)
                    )
                })
                .count();
            let ran = std::fs::read_to_string(marker(workspace.path(), which))
                .map(|text| text.lines().count())
                .unwrap_or(0);
            assert!(
                ran <= confirmed,
                "marker-{which} ran {ran} times on {confirmed} confirmations: {context}"
            );
            if headless {
                assert_eq!(ran, 0, "a headless turn ran a gated write: {context}");
            }
        }
    }
}
