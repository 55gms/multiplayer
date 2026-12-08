//! Authoritative digdig world, shared by the five game modes.

use std::collections::{HashMap, VecDeque};
use std::f64::consts::TAU;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use indexmap::IndexMap;

use super::terrain::Terrain;

pub const TICK_MS: u64 = 50;
pub const TILE: f64 = 16.0;
pub const CHUNK: i32 = 64;
pub const WORLD_TILES: i32 = 8640;
pub const CENTER: f64 = WORLD_TILES as f64 * TILE / 2.0;
pub const VIEW_W: f64 = 1300.0;
pub const VIEW_H: f64 = 950.0;

pub const AMETHYST: u8 = 1;
pub const GOLD: u8 = 2;
pub const DIRT: u8 = 3;
pub const BEDROCK: u8 = 5;
pub const URANIUM: u8 = 6;
pub const LAVA: u8 = 7;
pub const TEAL: u8 = 8;
pub const QUARTZ: u8 = 9;

pub const INPUT_ATTACK: u8 = 1;
pub const INPUT_DEFEND: u8 = 2;
const BASE_RADIUS: f64 = 25.0;
const BASE_MASS: f64 = BASE_RADIUS * BASE_RADIUS;
const MAX_RADIUS: f64 = 1100.0;
const BOOST_TICKS: u32 = 20 * 12;
const REGROW_TICKS: u64 = 20 * 90;
const HURT_PULSE_TICKS: u64 = 4;
static NEXT_DIGGER: AtomicU32 = AtomicU32::new(1);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn view_scale(radius: f64) -> f64 {
    (radius / 220.0).max(1.0)
}

pub struct Chunk {
    pub dug: [u8; 512],
    pub version: u32,
    last_dug_tick: u64,
}

impl Default for Chunk {
    fn default() -> Self {
        Self {
            dug: [0; 512],
            version: 0,
            last_dug_tick: 0,
        }
    }
}

impl Chunk {
    fn index(x: i32, y: i32) -> usize {
        ((y & 63) * CHUNK + (x & 63)) as usize
    }

    pub fn is_dug(&self, x: i32, y: i32) -> bool {
        let index = Self::index(x, y);
        self.dug[index >> 3] & (1 << (index & 7)) != 0
    }

    fn dig(&mut self, x: i32, y: i32, tick: u64) {
        let index = Self::index(x, y);
        self.dug[index >> 3] |= 1 << (index & 7);
        self.last_dug_tick = tick;
        self.version = self.version.wrapping_add(1);
    }
}

#[derive(Clone, Default)]
pub struct Life {
    pub kills: u32,
    pub dirt: u32,
    pub gold: u32,
    pub tags: u32,
    pub br_wins: u32,
    pub ores: u32,
    pub lava: u32,
    pub uranium: u32,
}

#[derive(Clone, Copy, Default)]
pub struct Input {
    pub angle: f64,
    pub throttle: f64,
    pub buttons: u8,
}

#[derive(Clone)]
pub struct Digger {
    pub id: u32,
    pub name: String,
    pub bot: bool,
    pub squad: Option<u32>,
    pub team: Option<u8>,
    pub seeker: Option<bool>,
    pub skins: [u8; 2],
    pub x: f64,
    pub y: f64,
    pub angle: f64,
    pub score: f64,
    pub gold: u32,
    pub bonus_gold: u32,
    pub health: f64,
    pub alive: bool,
    pub input: Input,
    pub uranium: u32,
    pub amethyst: u32,
    pub quartz: u32,
    last_hit_by: Option<u32>,
    hurt: f64,
    pub hurt_pulse: u8,
    last_pulse: Option<u64>,
    pub kills: u32,
    pub spawn_tick: u64,
    pub spawned_at: u64,
    pub died_at: Option<u64>,
    pub max_score: u32,
    pub life: Life,
    pub kill_ticks: VecDeque<u64>,
    pub last_kill_tick: Option<u64>,
    pub last_gold_tick: Option<u64>,
    pub leader_since: Option<u64>,
}

impl Digger {
    fn new(name: String, bot: bool, squad: Option<u32>, tick: u64, (x, y): (f64, f64)) -> Self {
        Self {
            id: NEXT_DIGGER.fetch_add(1, Ordering::Relaxed),
            name,
            bot,
            squad,
            team: None,
            seeker: None,
            skins: [0, 0],
            x,
            y,
            angle: rand::random::<f64>() * TAU,
            score: 0.0,
            gold: 0,
            bonus_gold: 0,
            health: 1.0,
            alive: true,
            input: Input::default(),
            uranium: 0,
            amethyst: 0,
            quartz: 0,
            last_hit_by: None,
            hurt: 0.0,
            hurt_pulse: 0,
            last_pulse: None,
            kills: 0,
            spawn_tick: tick,
            spawned_at: now_ms(),
            died_at: None,
            max_score: 0,
            life: Life::default(),
            kill_ticks: VecDeque::new(),
            last_kill_tick: None,
            last_gold_tick: None,
            leader_since: None,
        }
    }

    pub fn radius(&self) -> f64 {
        let radius = (BASE_MASS + self.score).sqrt();
        let boosted = if self.uranium > 0 {
            radius * 1.25
        } else {
            radius
        };
        boosted.min(MAX_RADIUS)
    }

    pub fn shown_score(&self) -> u32 {
        let radius = self.radius();
        (radius * radius - BASE_MASS).round() as u32
    }

    pub fn vision(&self) -> i32 {
        if self.amethyst > 0 { 9 } else { 3 }
    }
}

pub struct Arena {
    pub seed: u32,
    pub flags: u8,
    pub radius: f64,
    pub base_radius: f64,
    terrain: Terrain,
    pub chunks: HashMap<(i32, i32), Chunk>,
}

impl Arena {
    pub fn new(seed: u32, flags: u8, radius_tiles: f64) -> Self {
        let radius = radius_tiles * TILE;
        Self {
            seed,
            flags,
            radius,
            base_radius: radius,
            terrain: Terrain::new(seed, flags),
            chunks: HashMap::new(),
        }
    }

    pub fn material(&self, x: i32, y: i32) -> u8 {
        if (0..WORLD_TILES).contains(&x) && (0..WORLD_TILES).contains(&y) {
            self.terrain.material(x, y)
        } else {
            BEDROCK
        }
    }

    pub fn in_arena(&self, x: i32, y: i32) -> bool {
        let dx = tile_center(x) - CENTER;
        let dy = tile_center(y) - CENTER;
        dx * dx + dy * dy < self.radius * self.radius
    }

    pub fn is_dug(&self, x: i32, y: i32) -> bool {
        self.chunks
            .get(&(x >> 6, y >> 6))
            .is_some_and(|chunk| chunk.is_dug(x, y))
    }

    pub fn tile_at(&self, x: i32, y: i32) -> u8 {
        if !self.in_arena(x, y) {
            return BEDROCK;
        }
        if self.is_dug(x, y) {
            0
        } else {
            self.material(x, y)
        }
    }

    fn spawn_point(&self, diggers: &IndexMap<u32, Digger>) -> (f64, f64) {
        for attempt in 0..200 {
            let angle = rand::random::<f64>() * TAU;
            let distance = rand::random::<f64>().sqrt() * (self.radius - 400.0);
            let (x, y) = (
                CENTER + angle.cos() * distance,
                CENTER + angle.sin() * distance,
            );
            if matches!(self.tile_at(tile_at(x), tile_at(y)), BEDROCK | LAVA) {
                continue;
            }
            if attempt < 150 && diggers.values().any(|d| (d.x - x).hypot(d.y - y) < 600.0) {
                continue;
            }
            return (x, y);
        }
        (CENTER, CENTER)
    }

    fn dig_around(&mut self, digger: &mut Digger, tick: u64) -> bool {
        let mut lava = false;
        for (x, y) in tiles_in_radius(digger.x, digger.y, digger.radius()) {
            let material = self.tile_at(x, y);
            if matches!(material, 0 | BEDROCK) {
                continue;
            }
            lava |= material == LAVA;
            self.chunks
                .entry((x >> 6, y >> 6))
                .or_default()
                .dig(x, y, tick);
            reward(digger, material, tick);
        }
        lava
    }

    fn blocked(&self, x: f64, y: f64, radius: f64) -> bool {
        tiles_in_radius(x, y, radius * 0.8)
            .any(|(x, y)| self.tile_at(x, y) == BEDROCK && !self.is_dug(x, y))
    }

    fn move_digger(&mut self, digger: &mut Digger, tick: u64) -> bool {
        let Input {
            angle,
            throttle,
            buttons,
        } = digger.input;
        let radius = digger.radius();
        let ratio = BASE_RADIUS / radius;
        let mut speed = 14.0 * ratio.powf(0.35) * throttle;
        if buttons & INPUT_ATTACK != 0 {
            speed *= 1.35;
        } else if buttons & INPUT_DEFEND != 0 {
            speed *= 0.6;
        }

        let diff = angle - digger.angle;
        let turn = 0.35 * ratio.powf(0.3);
        digger.angle += diff.sin().atan2(diff.cos()).clamp(-turn, turn);
        let (cos, sin) = (digger.angle.cos(), digger.angle.sin());
        let (px, py) = (
            digger.x + cos * (radius + TILE * 0.5),
            digger.y + sin * (radius + TILE * 0.5),
        );
        if self.tile_at(tile_at(px), tile_at(py)) != 0 {
            speed *= 0.7;
        }

        let (mut x, mut y) = (digger.x + cos * speed, digger.y + sin * speed);
        if self.blocked(x, y, radius) {
            if !self.blocked(x, digger.y, radius) {
                y = digger.y;
            } else if !self.blocked(digger.x, y, radius) {
                x = digger.x;
            } else {
                return false;
            }
        }
        let (dx, dy) = (x - CENTER, y - CENTER);
        let distance = dx.hypot(dy);
        let max = self.radius - radius;
        if distance > max {
            x = CENTER + (dx / distance) * max;
            y = CENTER + (dy / distance) * max;
        }
        digger.x = x;
        digger.y = y;
        self.dig_around(digger, tick)
    }

    fn regrow(&mut self, tick: u64, diggers: &IndexMap<u32, Digger>) {
        let width = TILE * f64::from(CHUNK);
        let half = width / 2.0;
        self.chunks.retain(|&(cx, cy), chunk| {
            if tick - chunk.last_dug_tick < REGROW_TICKS {
                return true;
            }
            let (x, y) = (f64::from(cx) * width + half, f64::from(cy) * width + half);
            diggers.values().any(|digger| {
                let scale = view_scale(digger.radius());
                (digger.x - x).abs() < VIEW_W * scale + half + 200.0
                    && (digger.y - y).abs() < VIEW_H * scale + half + 200.0
            })
        });
    }
}

fn tiles_in_radius(x: f64, y: f64, radius: f64) -> impl Iterator<Item = (i32, i32)> {
    let (min_x, max_x) = (tile_at(x - radius), tile_at(x + radius));
    (tile_at(y - radius)..=tile_at(y + radius)).flat_map(move |ty| {
        (min_x..=max_x).filter_map(move |tx| {
            let dx = tile_center(tx) - x;
            let dy = tile_center(ty) - y;
            (dx * dx + dy * dy <= radius * radius).then_some((tx, ty))
        })
    })
}

pub fn tile_at(coordinate: f64) -> i32 {
    (coordinate / TILE).floor() as i32
}
pub fn tile_center(tile: i32) -> f64 {
    (f64::from(tile) + 0.5) * TILE
}

fn reward(digger: &mut Digger, material: u8, tick: u64) {
    digger.score += match material {
        AMETHYST | QUARTZ => 4.0,
        GOLD => 6.0,
        DIRT => 1.0,
        URANIUM => 2.0,
        TEAL => 12.0,
        _ => 0.0,
    };
    match material {
        AMETHYST => digger.amethyst = BOOST_TICKS * 2,
        GOLD => {
            digger.gold += 1;
            digger.last_gold_tick = Some(tick);
            digger.life.gold += 1;
        }
        DIRT => digger.life.dirt += 1,
        LAVA => digger.life.lava += 1,
        URANIUM => {
            digger.uranium = BOOST_TICKS;
            digger.life.uranium += 1;
        }
        QUARTZ => digger.quartz = BOOST_TICKS,
        _ => {}
    }
    if matches!(material, AMETHYST | GOLD | URANIUM | QUARTZ) {
        digger.life.ores |= 1 << material;
    }
}

pub struct Death {
    pub digger: Digger,
    pub killer: Option<Digger>,
}

pub struct World {
    pub tick: u64,
    pub arena: Arena,
    pub diggers: IndexMap<u32, Digger>,
    pub peaceful: bool,
    pub kill_gold: bool,
    pub auto_arena: bool,
}

impl World {
    pub fn new(seed: u32, flags: u8, radius_tiles: f64) -> Self {
        Self {
            tick: 0,
            arena: Arena::new(seed, flags, radius_tiles),
            diggers: IndexMap::new(),
            peaceful: false,
            kill_gold: true,
            auto_arena: true,
        }
    }

    pub fn add(
        &mut self,
        name: String,
        bot: bool,
        squad: Option<u32>,
        assign_role: impl FnOnce(&mut Digger, &IndexMap<u32, Digger>),
    ) -> u32 {
        let point = self.arena.spawn_point(&self.diggers);
        let mut digger = Digger::new(name, bot, squad, self.tick, point);
        assign_role(&mut digger, &self.diggers);
        if self.arena.dig_around(&mut digger, self.tick) && !self.peaceful {
            damage(&mut digger, 0.012, None);
        }
        digger.life = Life::default();
        let id = digger.id;
        self.diggers.insert(id, digger);
        id
    }

    pub fn remove(&mut self, id: u32) -> Option<Digger> {
        let mut digger = self.diggers.shift_remove(&id)?;
        digger.alive = false;
        Some(digger)
    }

    fn kill(&mut self, index: usize) -> Option<Death> {
        let (_, digger) = self.diggers.get_index_mut(index)?;
        if !digger.alive {
            return None;
        }
        digger.alive = false;
        digger.health = 0.0;
        digger.died_at = Some(now_ms());
        let victim = digger.clone();
        let killer = victim
            .last_hit_by
            .and_then(|id| self.diggers.get_mut(&id))
            .filter(|killer| killer.alive);
        let killer = killer.map(|killer| {
            killer.score += (victim.score * 0.5).round() + 50.0;
            killer.kills += 1;
            killer.life.kills += 1;
            if killer.kill_ticks.len() == 5 {
                killer.kill_ticks.pop_front();
            }
            killer.kill_ticks.push_back(self.tick);
            killer.last_kill_tick = Some(self.tick);
            if self.kill_gold {
                killer.bonus_gold += (victim.gold + victim.bonus_gold) / 10;
            }
            killer.clone()
        });
        Some(Death {
            digger: victim,
            killer,
        })
    }

    fn collide(
        &mut self,
        touch: &mut impl FnMut(&mut Digger, &mut Digger),
        deaths: &mut Vec<Death>,
    ) {
        let size = self.diggers.len();
        for left in 0..size {
            if self.diggers.get_index(left).is_none_or(|(_, d)| !d.alive) {
                continue;
            }
            for right in left + 1..size {
                let Ok([(_, a), (_, b)]) = self.diggers.get_disjoint_indices_mut([left, right])
                else {
                    continue;
                };
                if !b.alive || !push_apart(a, b) {
                    continue;
                }
                touch(a, b);
                if self.peaceful || friends(a, b) {
                    continue;
                }
                hit(a, b);
                if b.health <= 0.0 {
                    deaths.extend(self.kill(right));
                } else if a.alive {
                    hit(b, a);
                    if a.health <= 0.0 {
                        deaths.extend(self.kill(left));
                    }
                }
            }
        }
    }

    pub fn step(&mut self, mut touch: impl FnMut(&mut Digger, &mut Digger)) -> Vec<Death> {
        self.tick += 1;
        let mut deaths = Vec::new();
        for index in 0..self.diggers.len() {
            let (_, digger) = self
                .diggers
                .get_index_mut(index)
                .expect("existing digger index");
            digger.hurt_pulse = 0;
            let lava = self.arena.move_digger(digger, self.tick);
            if lava && !self.peaceful {
                damage(digger, 0.012, None);
                if digger.health <= 0.0 {
                    deaths.extend(self.kill(index));
                }
            }
        }
        self.collide(&mut touch, &mut deaths);
        for index in 0..self.diggers.len() {
            let (_, digger) = self
                .diggers
                .get_index_mut(index)
                .expect("existing digger index");
            if !digger.alive {
                continue;
            }
            digger.uranium = digger.uranium.saturating_sub(1);
            digger.amethyst = digger.amethyst.saturating_sub(1);
            digger.quartz = digger.quartz.saturating_sub(1);
            if digger.input.buttons & INPUT_ATTACK != 0 {
                digger.health -= 0.003;
            } else {
                let regen = if digger.input.buttons & INPUT_DEFEND != 0 {
                    0.004 * 3.0
                } else {
                    0.004
                };
                digger.health = (digger.health + regen).min(1.0);
            }
            if digger.health <= 0.0 {
                deaths.extend(self.kill(index));
                continue;
            }
            digger.max_score = digger.max_score.max(digger.shown_score());
            if digger.score > 2000.0 {
                digger.score -= digger.score * 0.00003;
            }
            if digger.hurt > 0.0
                && digger
                    .last_pulse
                    .is_none_or(|last| self.tick - last >= HURT_PULSE_TICKS)
            {
                digger.hurt_pulse = (255.0 * (digger.hurt / 0.15).sqrt())
                    .round()
                    .clamp(48.0, 255.0) as u8;
                digger.hurt = 0.0;
                digger.last_pulse = Some(self.tick);
            }
        }
        self.diggers.retain(|_, d| d.alive);
        if self.auto_arena {
            let biggest = self
                .diggers
                .values()
                .map(Digger::radius)
                .fold(0.0, f64::max);
            let want = self.arena.base_radius.max(biggest * 7.0);
            if want > self.arena.radius {
                self.arena.radius = want.min(self.arena.radius + 4.0);
            } else {
                self.arena.radius = want.max(self.arena.radius - 1.0);
            }
        }
        if self.tick.is_multiple_of(20) {
            self.arena.regrow(self.tick, &self.diggers);
        }
        deaths
    }
}

pub fn friends(a: &Digger, b: &Digger) -> bool {
    a.team.is_some() && a.team == b.team || a.squad.is_some() && a.squad == b.squad
}

fn push_apart(a: &mut Digger, b: &mut Digger) -> bool {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let distance = dx.hypot(dy);
    let distance = if distance == 0.0 { 0.01 } else { distance };
    let (ra, rb) = (a.radius(), b.radius());
    let overlap = ra + rb - distance;
    if overlap <= 0.0 {
        return false;
    }
    let (ma, mb) = (ra * ra, rb * rb);
    let (nx, ny) = (dx / distance, dy / distance);
    a.x -= nx * overlap * (mb / (ma + mb));
    a.y -= ny * overlap * (mb / (ma + mb));
    b.x += nx * overlap * (ma / (ma + mb));
    b.y += ny * overlap * (ma / (ma + mb));
    true
}

fn hit(from: &Digger, target: &mut Digger) {
    let ratio = from.radius() / target.radius();
    let mut amount = 0.02 * ratio * ratio;
    if from.input.buttons & INPUT_ATTACK != 0 {
        amount *= 1.8;
    }
    damage(target, amount, Some(from.id));
}

fn damage(digger: &mut Digger, mut amount: f64, from: Option<u32>) {
    if digger.quartz > 0 {
        amount /= 2.0;
    }
    if digger.input.buttons & INPUT_DEFEND != 0 {
        amount *= 0.6;
    }
    digger.health -= amount;
    digger.hurt += amount;
    if from.is_some() {
        digger.last_hit_by = from;
    }
}
