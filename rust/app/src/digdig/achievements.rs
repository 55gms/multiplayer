//! digdig's client achievement order and per-connection progress.

use std::collections::HashSet;

use super::{
    accounts::{Account, Stats},
    world::{AMETHYST, Digger, GOLD, Life, QUARTZ, TICK_MS, URANIUM},
};

const ALL_ORES: u32 = (1 << AMETHYST) | (1 << GOLD) | (1 << URANIUM) | (1 << QUARTZ);
const fn sec(seconds: u64) -> u64 {
    (seconds * 1000 + TICK_MS / 2) / TICK_MS
}

#[derive(Clone, Copy)]
enum Stat {
    Kills,
    Dirt,
    Gold,
    Tags,
    Wins,
    Ores,
}

const IDS: [&str; 35] = [
    "score_1",
    "score_2",
    "score_3",
    "one_of_many",
    "getting_better",
    "killer",
    "triple_kill",
    "genocide",
    "pacifist",
    "david",
    "consolation_prize",
    "excavator",
    "miner_not_digger",
    "how",
    "gold_digger",
    "ouch",
    "mechanic_abuse",
    "collector",
    "efficient_collector",
    "leader",
    "supreme_leader",
    "speedrun",
    "survivor",
    "willpower",
    "worth_it",
    "deflation",
    "hider",
    "seeker",
    "efficient_seeker",
    "master_seeker",
    "royal",
    "jack",
    "queen",
    "king",
    "merciless",
];

const GOALS: &[(usize, Stat, f64)] = &[
    (3, Stat::Kills, 1.0),
    (4, Stat::Kills, 10.0),
    (5, Stat::Kills, 100.0),
    (11, Stat::Dirt, 1_000_000.0),
    (14, Stat::Gold, 1000.0),
    (17, Stat::Ores, 4.0),
    (27, Stat::Tags, 10.0),
    (29, Stat::Tags, 1000.0),
    (30, Stat::Wins, 1.0),
    (31, Stat::Wins, 10.0),
    (33, Stat::Wins, 100.0),
];

pub fn achievement_id(index: u8) -> Option<&'static str> {
    IDS.get(usize::from(index)).copied()
}

#[derive(Default)]
pub struct Achievements {
    unlocked: HashSet<String>,
    totals: Stats,
    saved_digger: Option<u32>,
}

impl Achievements {
    pub fn load(&mut self, account: Option<&Account>) {
        self.unlocked = account.map_or_else(HashSet::new, |account| {
            account.achievements.iter().cloned().collect()
        });
        self.totals = account.map_or_else(Stats::default, |account| account.stats.clone());
    }

    pub fn set_totals(&mut self, stats: Stats) {
        self.totals = stats;
    }

    fn total(&self, stat: Stat, digger: Option<&Digger>) -> f64 {
        let life = digger
            .filter(|d| Some(d.id) != self.saved_digger)
            .map(|d| &d.life);
        let added = |counter: fn(&Life) -> u32| f64::from(life.map_or(0, counter));
        match stat {
            Stat::Kills => self.totals.kills + added(|life| life.kills),
            Stat::Dirt => self.totals.dirt + added(|life| life.dirt),
            Stat::Gold => self.totals.gold + added(|life| life.gold),
            Stat::Tags => self.totals.tags + added(|life| life.tags),
            Stat::Wins => self.totals.br_wins + added(|life| life.br_wins),
            Stat::Ores => f64::from(
                ((self.totals.ores | life.map_or(0, |life| life.ores)) & ALL_ORES).count_ones(),
            ),
        }
    }

    pub fn progress(&self, digger: Option<&Digger>) -> [u8; IDS.len()] {
        let mut progress = std::array::from_fn(|i| u8::from(self.unlocked.contains(IDS[i])) * 100);
        for &(i, stat, goal) in GOALS {
            if progress[i] != 100 {
                let progress_value = ((self.total(stat, digger) / goal) * 100.0)
                    .floor()
                    .min(99.0);
                progress[i] = progress_value.rem_euclid(256.0) as u8;
            }
        }
        progress
    }

    fn unlock(&mut self, index: usize, into: &mut Vec<u8>) {
        let id = IDS[index];
        if !self.unlocked.contains(id) {
            self.unlocked.insert(id.to_owned());
            into.push(index as u8);
        }
    }

    fn check_totals(&mut self, d: &Digger, into: &mut Vec<u8>) {
        for &(i, stat, goal) in GOALS {
            if self.total(stat, Some(d)) >= goal {
                self.unlock(i, into);
            }
        }
    }

    pub fn tick(&mut self, d: &mut Digger, tick: u64, leader: bool) -> Vec<u8> {
        if !d.alive {
            return Vec::new();
        }
        let mut unlocked = Vec::new();
        let score = d.shown_score();
        let alive = tick.saturating_sub(d.spawn_tick);
        let life = &d.life;
        for (condition, index) in [
            (score >= 10_000, 0),
            (score >= 100_000, 1),
            (score >= 1_000_000, 2),
            (score >= 10_000 && life.dirt == 0, 12),
            (
                score >= 10_000 && life.dirt == 0 && life.uranium == 0 && life.kills == 0,
                13,
            ),
            (d.max_score >= 100_000 && score <= 10_000, 25),
            (life.lava != 0, 15),
            (life.lava >= 1000, 16),
            ((life.ores & ALL_ORES) == ALL_ORES, 18),
            (life.tags >= 5, 28),
            (alive >= sec(5 * 60), 22),
            (alive >= sec(60 * 60), 23),
            (
                tick.saturating_sub(d.last_kill_tick.unwrap_or(0).max(d.spawn_tick))
                    >= sec(30 * 60),
                8,
            ),
        ] {
            if condition {
                self.unlock(index, &mut unlocked);
            }
        }
        if leader {
            self.unlock(19, &mut unlocked);
            let since = *d.leader_since.get_or_insert(tick);
            if tick.saturating_sub(since) >= sec(30 * 60) {
                self.unlock(20, &mut unlocked);
            }
        } else {
            d.leader_since = None;
        }
        if let Some(&last) = d.kill_ticks.back() {
            let mut chain = 1;
            let mut next = last;
            for &previous in d.kill_ticks.iter().rev().skip(1) {
                if next.saturating_sub(previous) > sec(15) {
                    break;
                }
                chain += 1;
                next = previous;
            }
            if chain >= 3 {
                self.unlock(6, &mut unlocked);
            }
            if chain >= 5 {
                self.unlock(7, &mut unlocked);
            }
        }
        if tick.is_multiple_of(20) {
            self.check_totals(d, &mut unlocked);
        }
        unlocked
    }

    pub fn on_kill(&mut self, d: &Digger, victim: &Digger) -> Vec<u8> {
        let mut unlocked = Vec::new();
        if victim.radius().powi(2) >= d.radius().powi(2) * 10.0 {
            self.unlock(9, &mut unlocked);
        }
        self.check_totals(d, &mut unlocked);
        unlocked
    }

    pub fn on_death(&mut self, d: &Digger, killer: Option<&Digger>, tick: u64) -> Vec<u8> {
        let mut unlocked = Vec::new();
        if tick.saturating_sub(d.spawn_tick) <= sec(5) {
            self.unlock(21, &mut unlocked);
        }
        if d.last_gold_tick
            .is_some_and(|last| tick.saturating_sub(last) <= sec(5))
        {
            self.unlock(24, &mut unlocked);
        }
        if killer.is_some_and(|killer| killer.radius().powi(2) * 10.0 <= d.radius().powi(2)) {
            self.unlock(10, &mut unlocked);
        }
        unlocked
    }

    pub fn on_win(&mut self, d: &mut Digger, mode: &str) -> Vec<u8> {
        let mut unlocked = Vec::new();
        match mode {
            "tag" => self.unlock(26, &mut unlocked),
            "br" => {
                if d.life.br_wins == 0 {
                    d.life.br_wins = 1;
                }
                if d.life.kills == 0 {
                    self.unlock(32, &mut unlocked);
                }
                if d.life.kills >= 5 {
                    self.unlock(34, &mut unlocked);
                }
                self.check_totals(d, &mut unlocked);
            }
            _ => {}
        }
        unlocked
    }

    pub fn end_life(&mut self, d: &Digger) -> (Vec<u8>, Option<Life>) {
        if self.saved_digger == Some(d.id) {
            return (Vec::new(), None);
        }
        let mut unlocked = Vec::new();
        self.check_totals(d, &mut unlocked);
        self.saved_digger = Some(d.id);
        let life = &d.life;
        self.totals.add_life(life);
        let any = [
            life.kills,
            life.dirt,
            life.gold,
            life.tags,
            life.br_wins,
            life.ores,
        ]
        .into_iter()
        .any(|n| n != 0);
        (unlocked, any.then(|| life.clone()))
    }
}
