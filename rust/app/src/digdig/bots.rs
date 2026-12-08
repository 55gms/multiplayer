//! Steering for the bots that populate a digdig lobby.

use std::collections::HashSet;
use std::f64::consts::{PI, TAU};

use super::world::{
    AMETHYST, BEDROCK, CENTER, Digger, GOLD, INPUT_ATTACK, INPUT_DEFEND, Input, LAVA, QUARTZ, TEAL,
    TILE, URANIUM, World, friends, tile_at, tile_center,
};

const NAMES: &[&str] = &[
    "Mole",
    "Drillbit",
    "Gopher",
    "Tunnel Rat",
    "Rocky",
    "Dusty",
    "Pebble",
    "Excavator",
    "Burrow",
    "Digby",
    "Shovel",
    "Nugget",
    "Quartzy",
    "Bedrock Bob",
    "Miner 49",
    "Spelunk",
    "Grit",
    "Clod",
    "Augur",
    "Dirt Devil",
    "Badger",
    "Wormy",
    "Gravel",
    "Pickaxe",
    "Lode",
    "Sandy",
    "Boulder",
];
const PLAYER_SENSE: f64 = 800.0;
const ORE_SENSE_TILES: i32 = 14;

pub fn bot_name(taken: &HashSet<String>) -> &'static str {
    let free: Vec<_> = NAMES
        .iter()
        .copied()
        .filter(|name| !taken.contains(*name))
        .collect();
    let pool = if free.is_empty() { NAMES } else { &free };
    pool[rand::random_range(0..pool.len())]
}

pub struct Bot {
    pub digger_id: u32,
    next_thought: u64,
    wander: f64,
    angle: Option<f64>,
    buttons: u8,
    courage: f64,
    aggression: f64,
    sloppiness: f64,
    swing: f64,
}

impl Bot {
    pub fn new(digger_id: u32) -> Self {
        Self {
            digger_id,
            next_thought: 0,
            wander: rand::random::<f64>() * TAU,
            angle: None,
            buttons: 0,
            courage: 0.8 + rand::random::<f64>() * 0.5,
            aggression: 0.6 + rand::random::<f64>() * 0.6,
            sloppiness: 0.25 + rand::random::<f64>() * 0.3,
            swing: 0.4 + rand::random::<f64>() * 0.3,
        }
    }

    pub fn think(&mut self, world: &mut World) {
        let Some(digger) = world
            .diggers
            .get(&self.digger_id)
            .filter(|digger| digger.alive)
        else {
            return;
        };
        if world.tick >= self.next_thought {
            self.next_thought = world.tick + rand::random_range(12..24);
            self.choose_direction(world, digger);
        }
        let input = Input {
            angle: self.angle.unwrap_or(digger.angle),
            throttle: 1.0,
            buttons: self.buttons,
        };
        if let Some(digger) = world.diggers.get_mut(&self.digger_id) {
            digger.input = input;
        }
    }

    fn choose_direction(&mut self, world: &World, digger: &Digger) {
        let radius = digger.radius();
        let mut threat: Option<(&Digger, f64)> = None;
        let mut prey: Option<(&Digger, f64)> = None;
        for other in world.diggers.values() {
            if other.id == digger.id || !other.alive || friends(digger, other) {
                continue;
            }
            let other_radius = other.radius();
            let distance = (other.x - digger.x).hypot(other.y - digger.y) - other_radius - radius;
            if distance > PLAYER_SENSE {
                continue;
            }

            let (is_threat, prey_score) = if let Some(seeker) = digger.seeker {
                if other.seeker == Some(seeker) {
                    continue;
                }
                // Tag seekers chase hiders regardless of either player's size.
                (other.seeker == Some(true), Some(-distance))
            } else {
                (
                    other_radius > radius * 1.12 * self.courage,
                    (other_radius * 1.12 < radius * self.aggression + radius * 0.4)
                        .then_some(other_radius * 2.0 - distance * 0.08),
                )
            };
            if is_threat {
                if threat.is_none_or(|(_, closest)| distance < closest) {
                    threat = Some((other, distance));
                }
            } else if let Some(score) = prey_score
                && prey.is_none_or(|(_, best)| score > best)
            {
                prey = Some((other, score));
            }
        }

        let (angle, buttons) =
            if let Some((other, distance)) = threat.filter(|(_, distance)| *distance < 500.0) {
                let heading = (digger.y - other.y).atan2(digger.x - other.x);
                let buttons = if distance >= 120.0 {
                    0
                } else if digger.health > 0.35 {
                    INPUT_ATTACK
                } else {
                    INPUT_DEFEND
                };
                (heading, buttons)
            } else if let Some((other, _)) = prey.filter(|_| digger.health > 0.5) {
                let (dx, dy) = (other.x - digger.x, other.y - digger.y);
                let miss = (rand::random::<f64>() - 0.5) * 2.0 * self.sloppiness;
                let close = dx.hypot(dy) < (radius + other.radius()) * 1.8;
                let swing = close && digger.health > 0.6 && rand::random::<f64>() < self.swing;
                (dy.atan2(dx) + miss, if swing { INPUT_ATTACK } else { 0 })
            } else {
                let heading = if let Some((x, y)) = nearest_ore(world, digger) {
                    (y - digger.y).atan2(x - digger.x)
                } else {
                    self.wander += (rand::random::<f64>() - 0.5) * 0.9;
                    self.wander
                };
                (heading, if digger.health < 0.5 { INPUT_DEFEND } else { 0 })
            };
        self.angle = Some(self.avoid(world, digger, angle));
        self.buttons = buttons;
    }

    fn avoid(&mut self, world: &World, digger: &Digger, angle: f64) -> f64 {
        let radius = digger.radius();
        let obstacle = |angle: f64| {
            [1.5, 3.0].iter().any(|step| {
                let distance = radius + TILE * step * 2.0;
                let x = digger.x + angle.cos() * distance;
                let y = digger.y + angle.sin() * distance;
                matches!(world.arena.tile_at(tile_at(x), tile_at(y)), BEDROCK | LAVA)
                    || (x - CENTER).hypot(y - CENTER) > world.arena.radius - radius - 40.0
            })
        };
        if !obstacle(angle) {
            return angle;
        }
        for step in 1..=8 {
            for sign in [1.0, -1.0] {
                let turned = angle + sign * f64::from(step) * 0.35;
                if !obstacle(turned) {
                    self.wander = turned;
                    return turned;
                }
            }
        }
        angle + PI
    }
}

fn nearest_ore(world: &World, digger: &Digger) -> Option<(f64, f64)> {
    let (tile_x, tile_y) = (tile_at(digger.x), tile_at(digger.y));
    for radius in (2..=ORE_SENSE_TILES).step_by(2) {
        let samples = radius * 4;
        let mut best = None;
        let mut best_distance = f64::INFINITY;
        for sample in 0..samples {
            let angle = (f64::from(sample) / f64::from(samples)) * TAU;
            let dx = round_tile(angle.cos() * f64::from(radius));
            let dy = round_tile(angle.sin() * f64::from(radius));
            let (x, y) = (tile_x + dx, tile_y + dy);
            if !matches!(
                world.arena.tile_at(x, y),
                GOLD | TEAL | AMETHYST | QUARTZ | URANIUM
            ) {
                continue;
            }
            let distance = f64::from(dx).hypot(f64::from(dy));
            if distance < best_distance {
                best_distance = distance;
                best = Some((tile_center(x), tile_center(y)));
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

fn round_tile(value: f64) -> i32 {
    // Math.round takes half ties toward positive infinity, including negatives.
    let floor = value.floor();
    floor as i32 + i32::from(value - floor >= 0.5)
}
