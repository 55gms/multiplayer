//! Simulation state for a raft and its crew.

use std::f64::consts::{PI, TAU};

use serde_json::{Value, json};

use super::course::PickupKind;

pub const RADIUS: f64 = 1.7;
pub const RIM_RADIUS: f64 = 1.42;
pub const HEIGHT: f64 = 1.3;
pub const INERTIA: f64 = (0.5 * RADIUS) * RADIUS;

#[derive(Clone, Default)]
pub struct Setup {
    pub course_id: String,
    pub mode: String,
    pub chill: bool,
    pub no_obstacles: bool,
    pub time_limit: Option<f64>,
    pub teams: Vec<Vec<CharacterSpec>>,
}

impl Setup {
    pub fn from_json(setup: &Value) -> Option<Self> {
        let teams = setup["teams"]
            .as_array()?
            .iter()
            .map(|team| {
                team.as_array()?
                    .iter()
                    .map(|character| {
                        Some(CharacterSpec {
                            id: u32::try_from(character["id"].as_u64()?).ok()?,
                            name: character["name"].as_str()?.to_owned(),
                            bot: character["bot"].as_bool().unwrap_or_default(),
                        })
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            course_id: setup["courseId"].as_str()?.to_owned(),
            mode: setup["mode"].as_str()?.to_owned(),
            chill: setup["chill"].as_bool().unwrap_or_default(),
            no_obstacles: setup["noObstacles"].as_bool().unwrap_or_default(),
            time_limit: setup["timeLimit"].as_f64(),
            teams,
        })
    }
}

#[derive(Clone, Default)]
pub struct CharacterSpec {
    pub id: u32,
    pub name: String,
    pub bot: bool,
}

#[derive(Clone, Copy, Default)]
pub struct Input {
    pub movement: f64,
    pub fart: bool,
}

#[derive(Default)]
pub struct Raft {
    pub id: usize,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub vx: f64,
    pub vy: f64,
    pub vz: f64,
    pub yaw: f64,
    pub yaw_rate: f64,
    pub grounded: bool,
    pub hint: usize,
    pub s: f64,
    pub d: f64,
    pub cp: usize,
    pub crashed: f64,
    pub finished: bool,
    pub time: f64,
    pub respawns: u32,
    pub bean: f64,
    pub place: usize,
    pub power: Option<PickupKind>,
    pub power_t: f64,
    pub mega_armed: bool,
    pub dizzy: f64,
    pub symphony: f64,
    pub last_symphony: f64,
    pub out: bool,
    pub sync_counter: u32,
    pub bonk_cooldown: f64,
    pub geyser_cooldown: f64,
    pub finish_t: f64,
    pub chars: Vec<Character>,
}

impl Raft {
    pub fn new(id: usize, specs: &[CharacterSpec]) -> Self {
        let chars = specs
            .iter()
            .enumerate()
            .map(|(i, spec)| {
                let angle = PI + (i as f64 - (specs.len() as f64 - 1.0) / 2.0) * 0.95;
                Character {
                    spec: spec.clone(),
                    pid: spec.id,
                    angle,
                    gas: 1.0,
                    fart_start: -10.0,
                    ..Default::default()
                }
            })
            .collect();
        Self {
            id,
            grounded: true,
            place: id + 1,
            last_symphony: -1e9,
            chars,
            ..Default::default()
        }
    }

    pub fn free_gas(&self) -> bool {
        self.bean > 0.0 || self.power.is_some_and(|food| food != PickupKind::Bean)
    }

    pub fn snapshot(&self, time: f64) -> Value {
        json!({
            "id": self.id, "x": round(self.x), "y": round(self.y), "z": round(self.z),
            "vx": round(self.vx), "vy": round(self.vy), "vz": round(self.vz),
            "yaw": round(self.yaw), "yr": round(self.yaw_rate), "gr": u8::from(self.grounded),
            "s": round(self.s), "cp": self.cp, "cr": round(self.crashed.max(0.0)), "fin": u8::from(self.finished),
            "time": round(self.time), "rs": self.respawns, "bean": round(self.bean), "place": self.place,
            "pw": self.power.map_or(-1, food_index), "pt": round(self.power_t), "mg": u8::from(self.mega_armed),
            "dz": round(self.dizzy), "sym": round(self.symphony), "ot": u8::from(self.out),
            "chars": self.chars.iter().map(|character| character.snapshot(time, self.power)).collect::<Vec<_>>(),
        })
    }

    pub fn results(&self) -> Value {
        json!({
            "id": self.id, "finished": self.finished, "time": round(self.time),
            "respawns": self.respawns, "place": self.place,
            "players": self.chars.iter().map(|character| json!({
                "pid": character.pid, "stats": character.stats.results(),
            })).collect::<Vec<_>>(),
        })
    }
}

#[derive(Default)]
pub struct Character {
    pub spec: CharacterSpec,
    pub pid: u32,
    pub angle: f64,
    pub movement: f64,
    pub farting: bool,
    pub fart_start: f64,
    pub gas: f64,
    pub locked: bool,
    pub regen_wait: f64,
    pub sync: usize,
    pub sync_id: u32,
    pub over: f64,
    pub ox: f64,
    pub oy: f64,
    pub oz: f64,
    pub ovx: f64,
    pub ovy: f64,
    pub ovz: f64,
    pub imp_x: f64,
    pub imp_z: f64,
    pub pressure: f64,
    pub full_for: f64,
    pub walk_t: f64,
    pub walk_dir: f64,
    pub slide: f64,
    pub forced: f64,
    pub stats: Stats,
}

impl Character {
    pub fn soda_on(&self, time: f64) -> bool {
        ((time - self.fart_start) * TAU * 8.0).sin() > -0.15
    }

    fn snapshot(&self, time: f64, power: Option<PickupKind>) -> Value {
        json!({
            "pid": self.pid, "a": round(self.angle), "m": self.movement,
            "f": u8::from(self.farting && (power != Some(PickupKind::Soda) || self.soda_on(time))),
            "g": round(self.gas), "sy": if self.farting { self.sync } else { 0 },
            "lk": u8::from(self.locked), "ob": round(self.over.max(0.0)), "pr": round(self.pressure),
            "ox": round(self.ox), "oy": round(self.oy), "oz": round(self.oz),
        })
    }
}

#[derive(Default)]
pub struct Stats {
    pub gas: f64,
    pub farts: u32,
    pub syncs: u32,
    pub max_sync: usize,
    pub blame: u32,
    pub overboard: u32,
    pub bumps: u32,
    pub bump_kos: u32,
    pub slips: u32,
    pub megas: u32,
    pub longest: f64,
}

impl Stats {
    fn results(&self) -> Value {
        json!({
            "gas": round(self.gas), "farts": self.farts, "syncs": self.syncs,
            "maxSync": self.max_sync, "blame": self.blame, "overboard": self.overboard,
            "bumps": self.bumps, "bumpKos": self.bump_kos, "slips": self.slips,
            "megas": self.megas, "longest": round(self.longest),
        })
    }
}

pub fn food_index(food: PickupKind) -> i32 {
    match food {
        PickupKind::Bean => 0,
        PickupKind::Chili => 1,
        PickupKind::Broccoli => 2,
        PickupKind::Soda => 3,
        PickupKind::Cabbage => 4,
    }
}

pub fn food_name(food: PickupKind) -> &'static str {
    match food {
        PickupKind::Bean => "bean",
        PickupKind::Chili => "chili",
        PickupKind::Broccoli => "broccoli",
        PickupKind::Soda => "soda",
        PickupKind::Cabbage => "cabbage",
    }
}

pub fn round(value: f64) -> f64 {
    (value * 1000.0 + 0.5).floor() / 1000.0
}

pub fn normalize_angle(angle: f64) -> f64 {
    let angle = (angle + PI) % TAU;
    (if angle < 0.0 { angle + TAU } else { angle }) - PI
}

pub fn rotate(x: f64, z: f64, yaw: f64) -> (f64, f64) {
    let (cos, sin) = (yaw.cos(), yaw.sin());
    (x * cos - z * sin, x * sin + z * cos)
}

pub fn cross(x1: f64, z1: f64, x2: f64, z2: f64) -> f64 {
    x1 * z2 - z1 * x2
}

pub struct Rng {
    state: u32,
}

impl Rng {
    pub fn new(course: &str) -> Self {
        let mut state = 2166136261_u32;
        for unit in course.encode_utf16() {
            state = (state ^ u32::from(unit)).wrapping_mul(16777619);
        }
        state ^= 20983;
        Self {
            state: if state == 0 { 2654435769 } else { state },
        }
    }

    pub fn next(&mut self) -> f64 {
        self.state = self.state.wrapping_add(1831565813);
        let state = self.state;
        let mut value = (state ^ (state >> 15)).wrapping_mul(state | 1);
        value ^= value.wrapping_add((value ^ (value >> 7)).wrapping_mul(value | 61));
        f64::from(value ^ (value >> 14)) / 4294967296.0
    }

    pub fn range(&mut self, min: f64, max: f64) -> f64 {
        min + (max - min) * self.next()
    }

    pub fn pick(&mut self, len: usize) -> usize {
        (self.next() * len as f64).floor() as usize
    }

    pub fn chance(&mut self, probability: f64) -> bool {
        self.next() < probability
    }
}
