//! Mode-specific rules for digdig lobbies.

use indexmap::{IndexMap, IndexSet};

use super::view::ArenaView;
use super::world::{Digger, TICK_MS, World};

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Mode {
    Ffa,
    Teams,
    Tag,
    Royale,
    Maze,
}

impl Mode {
    pub fn parse(name: Option<&str>) -> Self {
        match name {
            Some("teams") => Self::Teams,
            Some("tag") => Self::Tag,
            Some("br") => Self::Royale,
            Some("maze") => Self::Maze,
            _ => Self::Ffa,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Ffa => "ffa",
            Self::Teams => "teams",
            Self::Tag => "tag",
            Self::Royale => "br",
            Self::Maze => "maze",
        }
    }

    pub fn allows_squads(self) -> bool {
        matches!(self, Self::Ffa | Self::Teams | Self::Maze)
    }

    pub fn assign_role(self, digger: &mut Digger, diggers: &IndexMap<u32, Digger>) {
        match self {
            Self::Tag => {
                digger.seeker = Some(!diggers.values().any(|digger| digger.seeker == Some(true)))
            }
            Self::Teams => {
                let mate = digger.squad.and_then(|squad| {
                    diggers
                        .values()
                        .filter(|other| other.squad == Some(squad))
                        .find_map(|other| other.team)
                });
                digger.team = Some(mate.unwrap_or_else(|| {
                    let mut counts = [0; 3];
                    for team in diggers.values().filter_map(|other| other.team) {
                        counts[usize::from(team)] += 1;
                    }
                    counts
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, count)| **count)
                        .map_or(0, |(team, _)| team as u8)
                }));
            }
            _ => {}
        }
    }

    pub fn color(self, digger: &Digger) -> Option<[u8; 3]> {
        match self {
            Self::Teams => [[0, 178, 225], [241, 78, 84], [0, 225, 110]]
                .get(usize::from(digger.team?))
                .copied(),
            Self::Tag => Some(if digger.seeker == Some(true) {
                [230, 60, 60]
            } else {
                [153, 153, 153]
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
enum Royale {
    Waiting,
    Countdown { until: u64 },
    Running { since: u64 },
    Over { until: u64, winner: Option<u32> },
}

pub enum Round {
    Idle,
    Countdown,
    New { countdown: bool },
    Winners(Vec<u32>),
}

pub struct Rules {
    pub mode: Mode,
    scale: f64,
    royale: Royale,
    start_tick: u64,
    tag_until: Option<u64>,
    tag_winners: IndexSet<u32>,
}

impl Rules {
    pub fn new(mode: Mode, world: &mut World, scale: f64) -> Self {
        if mode == Mode::Royale {
            world.auto_arena = false;
        }
        if mode == Mode::Tag {
            world.peaceful = true;
            world.kill_gold = false;
        }
        Self {
            mode,
            scale,
            royale: Royale::Waiting,
            start_tick: world.tick,
            tag_until: None,
            tag_winners: IndexSet::new(),
        }
    }

    fn ticks(&self, seconds: f64) -> u64 {
        (seconds * self.scale * 1000.0 / TICK_MS as f64).round() as u64
    }

    pub fn can_spawn(&self) -> bool {
        self.mode != Mode::Royale
            || matches!(self.royale, Royale::Waiting | Royale::Countdown { .. })
    }

    pub fn want_bots(&self) -> bool {
        self.mode != Mode::Royale || matches!(self.royale, Royale::Countdown { .. })
    }

    pub fn touch(&self, a: &mut Digger, b: &mut Digger) {
        if self.mode != Mode::Tag || self.tag_until.is_some() {
            return;
        }
        let (seeker, hider) = match (a.seeker, b.seeker) {
            (Some(true), Some(false)) => (a, b),
            (Some(false), Some(true)) => (b, a),
            _ => return,
        };
        hider.seeker = Some(true);
        seeker.bonus_gold += 10;
        seeker.kills += 1;
        seeker.life.tags += 1;
    }

    pub fn advance(&mut self, world: &mut World, has_humans: bool) -> Round {
        match self.mode {
            Mode::Tag => self.tag_step(world),
            Mode::Royale => self.royale_step(world, has_humans),
            _ => Round::Idle,
        }
    }

    fn tag_step(&mut self, world: &mut World) -> Round {
        if let Some(until) = self.tag_until {
            if world.tick >= until {
                for digger in world.diggers.values_mut() {
                    digger.seeker = Some(false);
                }
                if !world.diggers.is_empty() {
                    let pick = rand::random_range(0..world.diggers.len());
                    if let Some((_, digger)) = world.diggers.get_index_mut(pick) {
                        digger.seeker = Some(true);
                    }
                }
                self.tag_until = None;
                self.tag_winners.clear();
                self.start_tick = world.tick;
            }
            return Round::Idle;
        }
        if world.diggers.len() <= 1 {
            return Round::Idle;
        }
        let seekers = world
            .diggers
            .values()
            .filter(|digger| digger.seeker == Some(true))
            .count();
        if seekers < world.diggers.len().div_ceil(8)
            && let Some((_, pick)) = world
                .diggers
                .values_mut()
                .filter(|digger| digger.seeker != Some(true))
                .enumerate()
                .max_by(|(i, a), (j, b)| a.score.total_cmp(&b.score).then_with(|| j.cmp(i)))
        {
            pick.seeker = Some(true);
        }
        let has_hiders = world
            .diggers
            .values()
            .any(|digger| digger.seeker != Some(true));
        if has_hiders && world.tick - self.start_tick < self.ticks(300.0) {
            return Round::Idle;
        }
        self.tag_winners = world
            .diggers
            .values_mut()
            .filter(|digger| digger.seeker != Some(true))
            .map(|digger| {
                digger.bonus_gold += 100;
                digger.id
            })
            .collect();
        self.tag_until = Some(world.tick + self.ticks(6.0));
        Round::Winners(self.tag_winners.iter().copied().collect())
    }

    fn royale_step(&mut self, world: &mut World, has_humans: bool) -> Round {
        let tick = world.tick;
        world.peaceful = !matches!(self.royale, Royale::Running { .. });
        match self.royale {
            Royale::Waiting if has_humans => {
                self.royale = Royale::Countdown {
                    until: tick + self.ticks(15.0),
                };
                Round::Countdown
            }
            Royale::Countdown { .. } if !has_humans => {
                self.royale = Royale::Waiting;
                Round::New { countdown: false }
            }
            Royale::Countdown { until } if tick >= until => {
                self.royale = Royale::Running { since: tick };
                Round::Idle
            }
            Royale::Running { since } => {
                let shrink = self.ticks(150.0);
                let elapsed = tick - since;
                let fraction = (elapsed as f64 / shrink as f64).min(1.0);
                world.arena.radius =
                    world.arena.base_radius - (world.arena.base_radius - 480.0) * fraction;
                if world.diggers.len() > 1 && has_humans && elapsed <= shrink + self.ticks(60.0) {
                    return Round::Idle;
                }
                let winner = world
                    .diggers
                    .values()
                    .enumerate()
                    .max_by(|(i, a), (j, b)| a.score.total_cmp(&b.score).then_with(|| j.cmp(i)))
                    .map(|(_, digger)| digger.id);
                self.royale = Royale::Over {
                    until: tick + self.ticks(7.0),
                    winner,
                };
                Round::Winners(winner.into_iter().collect())
            }
            Royale::Over { until, .. } if tick >= until => {
                self.royale = if has_humans {
                    Royale::Countdown {
                        until: tick + self.ticks(15.0),
                    }
                } else {
                    Royale::Waiting
                };
                Round::New {
                    countdown: has_humans,
                }
            }
            _ => Round::Idle,
        }
    }

    pub fn view(&self, world: &World, digger: Option<&Digger>) -> ArenaView {
        let (state, countdown_ms, needed) = if self.mode == Mode::Royale {
            match self.royale {
                Royale::Waiting => (0, 0.0, 1),
                Royale::Countdown { until } => {
                    (8, (until.saturating_sub(world.tick) * TICK_MS) as f64, 0)
                }
                _ => (2, 0.0, 0),
            }
        } else {
            (2, 0.0, 0)
        };
        let won = digger.is_some_and(|digger| {
            self.tag_winners.contains(&digger.id)
                || matches!(self.royale, Royale::Over { winner: Some(id), .. } if id == digger.id)
        });
        let round_ms = (self.mode == Mode::Tag)
            .then(|| ((world.tick - self.start_tick).min(self.ticks(300.0)) * TICK_MS) as f64);
        ArenaView {
            state,
            countdown_ms,
            needed,
            round_ms,
            can_spawn: self.can_spawn(),
            won,
        }
    }
}
