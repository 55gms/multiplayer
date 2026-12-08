//! Native game catalog and fixed-step snapshot publication.

use indexmap::IndexMap;
use serde_json::{Value, json};

use super::course::RACE_COURSE_IDS;
use super::world::{Phase, STEP, World};

const SNAPSHOT_EVERY: u32 = 3;
const MAX_GAME_SECONDS: f64 = 15.0 * 60.0;
const AFTER_END_SECONDS: f64 = 3.0;

pub struct ModeSpec {
    pub arena: Option<String>,
    pub min_rafts: usize,
    pub party: bool,
}

pub struct Catalog {
    pub animals: Vec<String>,
    pub outfits: Vec<String>,
    pub emotes: Vec<String>,
    pub race_courses: Vec<String>,
    pub modes: IndexMap<String, ModeSpec>,
}

impl Default for Catalog {
    fn default() -> Self {
        let modes = [
            ("coop", None, 1),
            ("race", None, 2),
            ("sumo", Some("arena-sky"), 2),
            ("beans", Some("arena-pool"), 2),
            ("ball", Some("arena-pool"), 2),
            ("tag", Some("arena-pool"), 2),
        ]
        .into_iter()
        .map(|(id, arena, min_rafts)| {
            (
                id.to_owned(),
                ModeSpec {
                    arena: arena.map(str::to_owned),
                    min_rafts,
                    party: arena.is_some(),
                },
            )
        })
        .collect();
        Self {
            animals: strings(&["hippo", "capy", "croc", "pig"]),
            outfits: strings(&["none", "briefs", "kilt", "diaper", "tutu"]),
            emotes: strings(&[
                "Not me! 🙅",
                "It was {name}! 👈",
                "Oops 😳",
                "Smell ya later 😎",
            ]),
            race_courses: strings(RACE_COURSE_IDS),
            modes,
        }
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|&value| value.to_owned()).collect()
}

pub struct Match {
    pub world: World,
    steps: u32,
    events: Vec<Value>,
    ended_at: Option<f64>,
}

impl Match {
    pub fn new(world: World) -> Self {
        Self {
            world,
            steps: 0,
            events: Vec::new(),
            ended_at: None,
        }
    }

    pub fn tick(&mut self, steps: usize) -> (Vec<Value>, bool) {
        let mut frames = Vec::new();
        for _ in 0..steps {
            self.world.step(STEP);
            self.events.append(&mut self.world.take_events());
            if self.world.t > MAX_GAME_SECONDS && self.world.phase != Phase::Finished {
                self.world.end_game();
            }
            self.steps += 1;
            if self.steps.is_multiple_of(SNAPSHOT_EVERY) {
                frames.push(json!({ "t": "snap", "s": self.world.snapshot(), "ev": std::mem::take(&mut self.events) }));
            }
            if self.world.phase == Phase::Finished && self.ended_at.is_none() {
                self.ended_at = Some(self.world.t);
                frames.push(json!({ "t": "results", "results": self.world.results() }));
            }
            if self
                .ended_at
                .is_some_and(|end| self.world.t - end >= AFTER_END_SECONDS)
            {
                return (frames, true);
            }
        }
        (frames, false)
    }
}
