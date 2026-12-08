//! Arena rules for Sumo, Bean Rush, Fart Ball, and Stink Tag.

use std::{
    cmp::Ordering,
    collections::HashSet,
    f64::consts::{PI, TAU},
};

use serde_json::{Value, json};

use super::{
    course::{Arena, Course, PickupKind},
    raft::{RADIUS, Raft, round},
    world::{Phase, World},
};

const BALL_RADIUS: f64 = 1.3;
const BALL_MASS: f64 = 0.15;
const BALL_BOUNCE: f64 = 0.75;
const GOAL_HALF_WIDTH: f64 = 5.0;
const GOAL_DEPTH: f64 = 2.6;
const TEAM_NAMES: [&str; 2] = ["Team Peach", "Team Blue"];

#[derive(Clone, Copy)]
pub struct BotTarget {
    pub x: f64,
    pub z: f64,
    pub cruise: f64,
    pub burst: bool,
}

impl BotTarget {
    fn at((x, z): (f64, f64), cruise: f64) -> Self {
        Self {
            x,
            z,
            cruise,
            burst: false,
        }
    }

    fn burst(mut self, burst: bool) -> Self {
        self.burst = burst;
        self
    }
}

pub enum Respawn {
    Out,
    At { x: f64, z: f64, yaw: f64 },
}

pub struct Rules {
    arena: Arena,
    limit: f64,
    elapsed: f64,
    over: bool,
    mode: Mode,
}

enum Mode {
    Sumo(Sumo),
    Beans(Beans),
    Ball(Ball),
    Tag(Tag),
}

impl Rules {
    pub fn new(
        mode: &str,
        course: &Course,
        raft_count: usize,
        time_limit: Option<f64>,
    ) -> Option<Self> {
        let arena = course.arena()?;
        let (mode, default_limit) = match mode {
            "sumo" => (Mode::Sumo(Sumo::new(raft_count)), 150.0),
            "beans" => (Mode::Beans(Beans::new(raft_count)), 90.0),
            "ball" => (Mode::Ball(Ball::new(raft_count, arena.cy)), 120.0),
            "tag" => (Mode::Tag(Tag::new(raft_count)), 120.0),
            _ => return None,
        };
        let limit = time_limit
            .filter(|value| *value > 0.0)
            .unwrap_or(default_limit);
        Some(Self {
            arena,
            mode,
            limit,
            elapsed: 0.0,
            over: false,
        })
    }

    pub fn init(&mut self, world: &mut World) {
        if let Mode::Ball(ball) = &mut self.mode {
            for pickup in &mut world.pickups {
                pickup.active = false;
                pickup.timer = 1e9;
            }
            ball.kickoff(world, &self.arena);
            return;
        }
        let arena = &self.arena;
        let count = world.rafts.len();
        let radius = arena.half_l.min(arena.half_w) * 0.55;
        for i in 0..count {
            let angle = i as f64 / count as f64 * TAU + PI;
            let (x, z) = arena.world(angle.cos() * radius, angle.sin() * radius);
            world.place_at(i, x, z, (arena.cz - z).atan2(arena.cx - x));
        }
    }

    pub fn course_progress(&self) -> bool {
        false
    }

    pub fn step(&mut self, world: &mut World, dt: f64) {
        if world.phase != Phase::Running || self.over {
            return;
        }
        self.elapsed += dt;
        let mut finished = match &mut self.mode {
            Mode::Sumo(sumo) => sumo.step(world),
            Mode::Beans(beans) => {
                beans.step(world);
                false
            }
            Mode::Ball(ball) => {
                ball.step(world, &self.arena, dt);
                false
            }
            Mode::Tag(tag) => tag.step(world, dt),
        };
        if !finished && self.elapsed >= self.limit {
            let text = [
                "Time's up! Hold your breath.",
                "Time! Everybody clench.",
                "That's the whistle!",
            ][world.rng.pick(3)];
            emit(world, "time", None, None, text);
            finished = true;
        }
        if finished {
            self.over = true;
            world.end_game();
        }
    }

    pub fn on_floor(&self, raft: &Raft) -> Option<bool> {
        if !matches!(self.mode, Mode::Sumo(_)) {
            return None;
        }
        let (along, side) = self.arena.local(raft.x, raft.z);
        Some(along.abs() <= self.arena.half_l && side.abs() <= self.arena.half_w)
    }

    pub fn on_raft_hit(&mut self, world: &mut World, a: usize, b: usize, speed: f64) {
        match &mut self.mode {
            Mode::Sumo(sumo) => sumo.on_hit(world, a, b, speed),
            Mode::Tag(tag) if world.phase == Phase::Running && !self.over => {
                tag.on_hit(world, a, b)
            }
            _ => {}
        }
    }

    pub fn on_crash(&mut self, world: &mut World, raft: usize) {
        if world.phase == Phase::Running
            && !self.over
            && let Mode::Sumo(sumo) = &mut self.mode
        {
            sumo.on_crash(world, raft);
        }
    }

    pub fn on_pickup(&mut self, world: &mut World, raft: usize, pickup: usize) {
        if world.phase == Phase::Running
            && !self.over
            && let Mode::Beans(beans) = &mut self.mode
        {
            beans.score(world, raft, pickup, world.t);
        }
    }

    pub fn respawn(&self, world: &mut World, raft: usize) -> Respawn {
        let extra = match &self.mode {
            Mode::Sumo(sumo) if sumo.lives[raft] == 0 => return Respawn::Out,
            Mode::Ball(ball) => Some((ball.x, ball.z)),
            _ => None,
        };
        safe_spot(&self.arena, world, raft, extra)
    }

    pub fn bot_target(&mut self, world: &World, raft_index: usize) -> BotTarget {
        let raft = &world.rafts[raft_index];
        match &mut self.mode {
            Mode::Sumo(sumo) => sumo.target(&self.arena, world, raft),
            Mode::Beans(beans) => beans.target(&self.arena, world, raft),
            Mode::Ball(ball) => ball.target(&self.arena, world, raft),
            Mode::Tag(tag) => tag.target(&self.arena, world, raft),
        }
    }

    pub fn snapshot(&self) -> Value {
        let left = round((self.limit - self.elapsed).max(0.0));
        let limit = self.limit;
        match &self.mode {
            Mode::Sumo(sumo) => {
                json!({ "k": "sumo", "tl": left, "lim": limit, "lv": sumo.lives, "ko": sumo.kos })
            }
            Mode::Beans(beans) => {
                json!({ "k": "beans", "tl": left, "lim": limit, "sc": beans.scores })
            }
            Mode::Ball(ball) => json!({
                "k": "ball", "tl": left, "lim": limit,
                "b": [round(ball.x), round(ball.y), round(ball.z), round(ball.vx), round(ball.vz)],
                "ts": ball.team_score, "gs": ball.goals, "gp": round(ball.pause),
            }),
            Mode::Tag(tag) => json!({
                "k": "tag", "tl": left, "lim": limit, "h": tag.holder.map_or(-1, |id| id as i64),
                "fu": round(tag.fuse.max(0.0)), "fl": round(tag.fuse_len), "bm": tag.booms, "st": tag.stink,
            }),
        }
    }

    pub fn results(&self, results: &mut [Value]) {
        let ids: Vec<_> = results
            .iter()
            .filter_map(|value| usize::try_from(value["id"].as_u64()?).ok())
            .collect();
        let places = match &self.mode {
            Mode::Sumo(sumo) => rank(&ids, |id| {
                [
                    if sumo.lives[id] > 0 { 1.0 } else { 0.0 },
                    sumo.out_at[id],
                    f64::from(sumo.kos[id] + sumo.lives[id]),
                ]
            }),
            Mode::Beans(beans) => rank(&ids, |id| [f64::from(beans.scores[id])]),
            Mode::Tag(tag) => rank(&ids, |id| {
                [-f64::from(tag.stink[id]), -(tag.held[id] + 0.5).floor()]
            }),
            Mode::Ball(ball) => {
                let [peach, blue] = ball.team_score;
                ids.iter()
                    .map(|id| {
                        if peach == blue || (id & 1 == 0) == (peach > blue) {
                            1
                        } else {
                            2
                        }
                    })
                    .collect()
            }
        };
        for ((raft, id), place) in results.iter_mut().zip(ids).zip(places) {
            raft["score"] = match &self.mode {
                Mode::Sumo(sumo) => json!(sumo.kos[id] + sumo.lives[id]),
                Mode::Beans(beans) => json!(beans.scores[id]),
                Mode::Ball(ball) => json!(ball.team_score[id & 1]),
                Mode::Tag(tag) => json!(tag.stink[id]),
            };
            raft["place"] = json!(place);
        }
    }
}

fn length(x: f64, z: f64) -> f64 {
    (x * x + z * z).sqrt()
}

fn distance(a: &Raft, b: &Raft) -> f64 {
    length(a.x - b.x, a.z - b.z)
}

fn sign(value: f64) -> f64 {
    if value == 0.0 { value } else { value.signum() }
}

fn norm(x: f64, z: f64) -> (f64, f64) {
    let length = length(x, z);
    let divisor = if length == 0.0 { 1.0 } else { length };
    (x / divisor, z / divisor)
}

fn center(arena: &Arena) -> (f64, f64) {
    (arena.cx, arena.cz)
}

fn clamp_in(arena: &Arena, x: f64, z: f64, margin: f64) -> (f64, f64) {
    let (along, across) = arena.local(x, z);
    arena.world(
        along.max(-arena.half_l + margin).min(arena.half_l - margin),
        across
            .max(-arena.half_w + margin)
            .min(arena.half_w - margin),
    )
}

fn safe_spot(arena: &Arena, world: &mut World, raft: usize, extra: Option<(f64, f64)>) -> Respawn {
    let margin = if arena.open { 4.5 } else { RADIUS + 1.0 };
    let mut best_dist = -1.0;
    let mut best = (0.0, 0.0);
    for _ in 0..10 {
        let along = world
            .rng
            .range(-arena.half_l + margin, arena.half_l - margin);
        let across = world
            .rng
            .range(-arena.half_w + margin, arena.half_w - margin);
        let (x, z) = arena.world(along, across);
        let mut nearest = 1e9_f64;
        for other in &world.rafts {
            if other.id != raft && !other.out && other.crashed <= 0.0 {
                nearest = nearest.min(length(other.x - x, other.z - z));
            }
        }
        if let Some((extra_x, extra_z)) = extra {
            nearest = nearest.min(length(extra_x - x, extra_z - z));
        }
        for collider in world
            .obstacles
            .iter()
            .flat_map(|obstacle| &obstacle.colliders)
        {
            nearest = nearest.min(length(collider.ax - x, collider.az - z) - collider.r);
        }
        if nearest > best_dist {
            best_dist = nearest;
            best = (x, z);
        }
    }
    let (x, z) = best;
    Respawn::At {
        x,
        z,
        yaw: (arena.cz - z).atan2(arena.cx - x),
    }
}

fn raft_name(raft: &Raft) -> String {
    if raft.chars.len() <= 2 {
        raft.chars
            .iter()
            .map(|ch| ch.spec.name.as_str())
            .collect::<Vec<_>>()
            .join(" & ")
    } else {
        format!("{} & co", raft.chars[0].spec.name)
    }
}

fn emit(
    world: &mut World,
    kind: &str,
    raft: Option<i64>,
    value: Option<i64>,
    text: impl AsRef<str>,
) {
    let mut event = json!({ "e": "mode", "t": world.t, "kind": kind });
    if let Some(raft) = raft {
        event["raft"] = raft.into();
    }
    if let Some(value) = value {
        event["value"] = value.into();
    }
    event["text"] = text.as_ref().into();
    world.events.push(event);
}

fn choose<const N: usize>(world: &mut World, options: [String; N]) -> String {
    options
        .into_iter()
        .nth(world.rng.pick(N))
        .unwrap_or_default()
}

fn rank<const N: usize>(ids: &[usize], score: impl Fn(usize) -> [f64; N]) -> Vec<usize> {
    let scores: Vec<_> = ids.iter().map(|&id| score(id)).collect();
    let mut order: Vec<_> = (0..ids.len()).collect();
    order.sort_by(|&a, &b| {
        scores[a]
            .iter()
            .zip(scores[b])
            .find_map(|(&a, b)| {
                let order = b.partial_cmp(&a)?;
                (order != Ordering::Equal).then_some(order)
            })
            .unwrap_or(Ordering::Equal)
    });
    let mut places = vec![0; scores.len()];
    for (i, index) in order.iter().copied().enumerate() {
        places[index] = if i > 0 && scores[index] == scores[order[i - 1]] {
            places[order[i - 1]]
        } else {
            i + 1
        };
    }
    places
}

struct Sumo {
    lives: Vec<u32>,
    kos: Vec<u32>,
    hitter: Vec<Option<usize>>,
    hit_at: Vec<f64>,
    out_at: Vec<f64>,
}

impl Sumo {
    fn new(count: usize) -> Self {
        Self {
            lives: vec![3; count],
            kos: vec![0; count],
            hitter: vec![None; count],
            hit_at: vec![-1e9; count],
            out_at: vec![-1.0; count],
        }
    }

    fn on_hit(&mut self, world: &mut World, a: usize, b: usize, speed: f64) {
        self.hitter[a] = Some(b);
        self.hitter[b] = Some(a);
        self.hit_at[a] = world.t;
        self.hit_at[b] = world.t;
        let Ok([left, right]) = world.rafts.get_disjoint_mut([a, b]) else {
            return;
        };
        let (dx, dz) = norm(right.x - left.x, right.z - left.z);
        let left_along = left.vx * dx + left.vz * dz;
        let right_along = -(right.vx * dx + right.vz * dz);
        let bump = speed.min(14.0) * 0.45;
        let share = if left_along >= right_along { 0.7 } else { 0.3 };
        right.vx += dx * bump * share;
        right.vz += dz * bump * share;
        left.vx -= dx * bump * (1.0 - share);
        left.vz -= dz * bump * (1.0 - share);
    }

    fn on_crash(&mut self, world: &mut World, id: usize) {
        if self.lives[id] == 0 {
            return;
        }
        self.lives[id] -= 1;
        let crashed = raft_name(&world.rafts[id]);
        let hitter = self.hitter[id]
            .take()
            .filter(|&hitter| hitter != id && world.t - self.hit_at[id] <= 4.0);
        let text = if let Some(hitter) = hitter {
            self.kos[hitter] += 1;
            let name = raft_name(&world.rafts[hitter]);
            choose(
                world,
                [
                    format!("{name} butt-bumped {crashed} into the clouds!"),
                    format!("{crashed} got yeeted by {name}!"),
                    format!("{name} sends {crashed} sky-diving!"),
                    format!("{crashed} was cheeked off by {name}!"),
                ],
            )
        } else {
            choose(
                world,
                [
                    format!("{crashed} farted off the edge. Classic."),
                    format!("{crashed} self-propelled into the void!"),
                    format!("{crashed} forgot where the floor was."),
                ],
            )
        };
        emit(
            world,
            "ko",
            Some(hitter.map_or(-1, |actor| actor as i64)),
            Some(id as i64),
            text,
        );
        if self.lives[id] == 0 {
            self.out_at[id] = world.t;
            let text = choose(
                world,
                [
                    format!("{crashed} is out of lives! 💨"),
                    format!("{crashed} has left the platform. Forever."),
                ],
            );
            emit(world, "out", Some(id as i64), None, text);
        }
    }

    fn step(&self, world: &mut World) -> bool {
        if world.rafts.len() < 2 {
            return false;
        }
        let mut remaining = world.rafts.iter().filter(|raft| self.lives[raft.id] > 0);
        let winner = remaining.next();
        if remaining.next().is_some() {
            return false;
        }
        if let Some(winner) = winner {
            emit(
                world,
                "win",
                Some(winner.id as i64),
                None,
                format!("{} is the last butt standing!", raft_name(winner)),
            );
        }
        true
    }

    fn target(&self, arena: &Arena, world: &World, raft: &Raft) -> BotTarget {
        let (along, across) = arena.local(raft.x, raft.z);
        let edge = (arena.half_l - along.abs()).min(arena.half_w - across.abs());
        let outward = if along.abs() / arena.half_l > across.abs() / arena.half_w {
            sign(along) * (raft.vx * arena.tx + raft.vz * arena.tz)
        } else {
            sign(across) * (raft.vx * arena.nx + raft.vz * arena.nz)
        };
        let stop = if outward > 0.0 {
            outward * outward
                / if raft.power.is_some() || raft.bean > 0.0 {
                    10.0
                } else {
                    8.0
                }
        } else {
            0.0
        };
        if edge < 3.0 || edge < 2.0 + stop {
            return BotTarget::at(center(arena), 4.0).burst(edge < 1.5 + stop);
        }
        if raft.power == Some(PickupKind::Cabbage) {
            return BotTarget::at(center(arena), 2.0);
        }
        let nearest = world
            .rafts
            .iter()
            .filter(|other| {
                other.id != raft.id
                    && !other.out
                    && other.crashed <= 0.0
                    && self.lives[other.id] > 0
            })
            .min_by(|a, b| distance(a, raft).total_cmp(&distance(b, raft)));
        let Some(opponent) = nearest else {
            return BotTarget::at(center(arena), 3.0);
        };
        let nearest = distance(raft, opponent);
        if !raft.mega_armed {
            let weight = |pickup: &super::world::Pickup| {
                length(pickup.x - raft.x, pickup.z - raft.z)
                    / if pickup.kind == PickupKind::Cabbage {
                        1.6
                    } else {
                        1.0
                    }
            };
            if let Some(food) = world
                .pickups
                .iter()
                .filter(|pickup| pickup.active && weight(pickup) < nearest * 0.7)
                .min_by(|a, b| weight(a).total_cmp(&weight(b)))
            {
                return BotTarget::at((food.x, food.z), 6.0);
            }
        }
        let (dx, dz) = norm(opponent.x - arena.cx, opponent.z - arena.cz);
        let (ax, az) = norm(raft.x - opponent.x, raft.z - opponent.z);
        if ax * -dx + az * -dz < 0.3 && nearest > 4.0 {
            BotTarget::at(
                clamp_in(arena, opponent.x - dx * 5.0, opponent.z - dz * 5.0, 5.0),
                7.0,
            )
        } else {
            let point = clamp_in(
                arena,
                opponent.x + opponent.vx * 0.3 + dx * 2.0,
                opponent.z + opponent.vz * 0.3 + dz * 2.0,
                3.0,
            );
            BotTarget::at(point, 10.0).burst(
                raft.mega_armed && nearest < 9.0 && Self::push_room(arena, raft, opponent) > 12.0,
            )
        }
    }

    fn push_room(arena: &Arena, raft: &Raft, toward: &Raft) -> f64 {
        let (dx, dz) = norm(toward.x - raft.x, toward.z - raft.z);
        let along = dx * arena.tx + dz * arena.tz;
        let across = dx * arena.nx + dz * arena.nz;
        let (s, d) = arena.local(raft.x, raft.z);
        let reach = |value: f64, speed: f64, half: f64| {
            if speed > 1e-6 {
                (half - value) / speed
            } else if speed < -1e-6 {
                (-half - value) / speed
            } else {
                f64::INFINITY
            }
        };
        reach(s, along, arena.half_l).min(reach(d, across, arena.half_w))
    }
}

struct Beans {
    scores: Vec<u32>,
    scored: HashSet<(u64, usize)>,
}

impl Beans {
    fn new(count: usize) -> Self {
        Self {
            scores: vec![0; count],
            scored: HashSet::new(),
        }
    }

    fn score(&mut self, world: &mut World, raft: usize, slot: usize, time: f64) {
        if !self.scored.insert((round(time).to_bits(), slot)) {
            return;
        }
        let food = world
            .pickups
            .get(slot)
            .map_or(PickupKind::Bean, |pickup| pickup.kind);
        let name = raft_name(&world.rafts[raft]);
        let kind = food.as_str();
        let points = if food == PickupKind::Bean { 1 } else { 2 };
        self.scores[raft] += points;
        let text = if points == 1 {
            choose(
                world,
                [
                    format!("{name} +1 bean"),
                    format!("{name} gobbles a bean"),
                    format!("{name}: nom"),
                ],
            )
        } else {
            choose(
                world,
                [
                    format!("{name} +2 {kind}! Big gas energy."),
                    format!("{name} scoffs the {kind}! +2"),
                    format!("{name} +2, that {kind} will haunt them"),
                ],
            )
        };
        emit(
            world,
            "score",
            Some(raft as i64),
            Some(i64::from(points)),
            text,
        );
    }

    fn step(&mut self, world: &mut World) {
        // Pickup callbacks normally score before the world eats the food. The
        // event path also accepts pickups supplied through the simulation events.
        let unprocessed: Vec<_> = world
            .events
            .iter()
            .filter_map(|event| {
                if event["e"].as_str() != Some("pickup") {
                    return None;
                }
                let raft = usize::try_from(event["raft"].as_u64()?).ok()?;
                let slot = usize::try_from(event["idx"].as_u64()?).ok()?;
                let time = event["t"].as_f64()?;
                (raft < world.rafts.len() && !self.scored.contains(&(round(time).to_bits(), slot)))
                    .then_some((raft, slot, time))
            })
            .collect();
        for (raft, slot, time) in unprocessed {
            self.score(world, raft, slot, time);
        }
        for pickup in &mut world.pickups {
            if !pickup.active && pickup.timer > 3.5 {
                pickup.timer = 3.5;
            }
        }
    }

    fn target(&self, arena: &Arena, world: &World, raft: &Raft) -> BotTarget {
        let mut best = None;
        let mut lowest = f64::INFINITY;
        for food in &world.pickups {
            let distance = length(food.x - raft.x, food.z - raft.z);
            let velocity = if distance > 0.1 {
                ((food.x - raft.x) * raft.vx + (food.z - raft.z) * raft.vz) / distance
            } else {
                0.0
            };
            let weight = if food.kind == PickupKind::Bean {
                1.0
            } else if distance < 14.0 {
                2.6
            } else {
                1.8
            };
            let penalty = if food.active { 0.0 } else { food.timer * 6.0 };
            let mut cost = (distance - velocity * 0.6 + penalty) / weight;
            if world.clouds.iter().any(|cloud| {
                cloud.owner != raft.id && length(food.x - cloud.x, food.z - cloud.z) < 2.6 + RADIUS
            }) {
                cost += 5.0;
            }
            for other in &world.rafts {
                if other.id != raft.id
                    && !other.out
                    && other.crashed <= 0.0
                    && length(food.x - other.x, food.z - other.z) < distance * 0.45
                {
                    cost += 6.0;
                }
            }
            if cost < lowest {
                lowest = cost;
                best = Some((food, distance));
            }
        }
        best.map_or_else(
            || BotTarget::at(center(arena), 4.0),
            |(food, distance)| BotTarget::at((food.x, food.z), (distance * 0.9).clamp(5.0, 9.0)),
        )
    }
}

struct Ball {
    x: f64,
    y: f64,
    z: f64,
    vx: f64,
    vz: f64,
    team_score: [u32; 2],
    goals: Vec<u32>,
    last_touch: Option<usize>,
    commit_until: Vec<Option<f64>>,
    pause: f64,
}

impl Ball {
    fn new(count: usize, y: f64) -> Self {
        Self {
            x: 0.0,
            y,
            z: 0.0,
            vx: 0.0,
            vz: 0.0,
            team_score: [0, 0],
            goals: vec![0; count],
            last_touch: None,
            commit_until: vec![None; count],
            pause: 0.0,
        }
    }

    fn kickoff(&mut self, world: &mut World, arena: &Arena) {
        for team in [0, 1] {
            let members: Vec<_> = world
                .rafts
                .iter()
                .filter(|raft| raft.id & 1 == team)
                .map(|raft| raft.id)
                .collect();
            let side = if team == 0 { -1.0 } else { 1.0 };
            for (i, id) in members.iter().copied().enumerate() {
                let across = (i as f64 - (members.len() as f64 - 1.0) / 2.0) * 7.0;
                let s = side
                    * if i == 0 || members.len() < 3 {
                        9.0
                    } else {
                        15.0
                    };
                let (x, z) = arena.world(s, across);
                world.place_at(id, x, z, (arena.tz * -side).atan2(arena.tx * -side));
            }
        }
        self.x = arena.cx;
        self.z = arena.cz;
        self.vx = 0.0;
        self.vz = 0.0;
        self.last_touch = None;
    }

    fn move_ball(&mut self, drag: f64, dt: f64) {
        let decay = (-drag * dt).exp();
        self.vx *= decay;
        self.vz *= decay;
        self.x += self.vx * dt;
        self.z += self.vz * dt;
    }

    fn step(&mut self, world: &mut World, arena: &Arena, dt: f64) {
        if self.pause > 0.0 {
            self.pause -= dt;
            self.move_ball(4.0, dt);
            let (s, d) = arena.local(self.x, self.z);
            let limit = arena.half_l - BALL_RADIUS;
            if s.abs() > limit {
                (self.x, self.z) = arena.world(s.signum() * limit, d);
                self.vx = 0.0;
                self.vz = 0.0;
            }
            if self.pause <= 0.0 {
                self.pause = 0.0;
                self.kickoff(world, arena);
            }
            return;
        }
        self.move_ball(0.22, dt);
        for raft in &mut world.rafts {
            if raft.out || raft.crashed > 0.0 || (raft.y - self.y).abs() > 2.0 {
                continue;
            }
            let (dx, dz) = (self.x - raft.x, self.z - raft.z);
            let distance = length(dx, dz);
            let threshold = RADIUS + BALL_RADIUS;
            if distance >= threshold || distance < 1e-4 {
                continue;
            }
            let (nx, nz) = (dx / distance, dz / distance);
            let penetration = threshold - distance;
            self.x += nx * penetration * (1.0 / (1.0 + BALL_MASS));
            self.z += nz * penetration * (1.0 / (1.0 + BALL_MASS));
            raft.x -= nx * penetration * (BALL_MASS / (1.0 + BALL_MASS));
            raft.z -= nz * penetration * (BALL_MASS / (1.0 + BALL_MASS));
            let normal_velocity = (self.vx - raft.vx) * nx + (self.vz - raft.vz) * nz;
            if normal_velocity < 0.0 {
                let impulse = -(1.0 + BALL_BOUNCE) * normal_velocity / (1.0 + 1.0 / BALL_MASS);
                self.vx += impulse / BALL_MASS * nx;
                self.vz += impulse / BALL_MASS * nz;
                raft.vx -= impulse * nx;
                raft.vz -= impulse * nz;
                let toward = (raft.vx * nx + raft.vz * nz).max(0.0);
                self.vx += nx * toward * 1.3;
                self.vz += nz * toward * 1.3;
            }
            self.last_touch = Some(raft.id);
        }
        for collider in world
            .obstacles
            .iter()
            .flat_map(|obstacle| &obstacle.colliders)
        {
            let closest = collider.closest(self.x, self.z);
            let (dx, dz) = (self.x - closest.x, self.z - closest.z);
            let distance = length(dx, dz);
            let limit = collider.r + BALL_RADIUS;
            if distance >= limit || distance < 1e-4 {
                continue;
            }
            let (nx, nz) = (dx / distance, dz / distance);
            self.x += nx * (limit - distance);
            self.z += nz * (limit - distance);
            let velocity = self.vx * nx + self.vz * nz;
            if velocity < 0.0 {
                let bounce = BALL_BOUNCE.max(collider.bounce);
                self.vx -= (1.0 + bounce) * velocity * nx;
                self.vz -= (1.0 + bounce) * velocity * nz;
            }
        }
        let speed = length(self.vx, self.vz);
        if speed > 24.0 {
            self.vx *= 24.0 / speed;
            self.vz *= 24.0 / speed;
        }
        let (mut s, mut d) = arena.local(self.x, self.z);
        let (mut vs, mut vd) = (
            self.vx * arena.tx + self.vz * arena.tz,
            self.vx * arena.nx + self.vz * arena.nz,
        );
        let width = arena.half_w - BALL_RADIUS;
        let end = arena.half_l - BALL_RADIUS;
        rebound(&mut d, &mut vd, width);
        rebound(&mut s, &mut vs, end);
        let line = arena.half_l - GOAL_DEPTH;
        let edge = d.abs();
        let side = if d >= 0.0 { 1.0 } else { -1.0 };
        if s.abs() > line - BALL_RADIUS * 0.3 {
            if (GOAL_HALF_WIDTH..GOAL_HALF_WIDTH + BALL_RADIUS).contains(&edge) {
                d = side * (GOAL_HALF_WIDTH + BALL_RADIUS);
                vd = side * vd.abs() * BALL_BOUNCE;
            } else if edge < GOAL_HALF_WIDTH
                && edge > GOAL_HALF_WIDTH - BALL_RADIUS
                && s.abs() > line + 0.3
            {
                d = side * (GOAL_HALF_WIDTH - BALL_RADIUS);
                vd = -side * vd.abs() * BALL_BOUNCE;
            }
        }
        let in_mouth = d.abs() < GOAL_HALF_WIDTH;
        if s.abs() > end - 1.5 && d.abs() > width - 1.5 && length(vs, vd) < 0.6 {
            vs -= s.signum() * 1.5;
            vd -= d.signum() * 1.5;
        }
        (self.x, self.z) = arena.world(s, d);
        self.vx = vs * arena.tx + vd * arena.nx;
        self.vz = vs * arena.tz + vd * arena.nz;
        if in_mouth && s.abs() > line + BALL_RADIUS * 0.8 {
            self.goal(world, usize::from(s <= 0.0));
        }
    }

    fn goal(&mut self, world: &mut World, team: usize) {
        self.team_score[team] += 1;
        let own = self.last_touch.is_some_and(|touch| touch & 1 != team);
        if let Some(touch) = self.last_touch.filter(|_| !own) {
            self.goals[touch] += 1;
        }
        let name = self
            .last_touch
            .map_or("Nobody".into(), |touch| raft_name(&world.rafts[touch]));
        let team_name = TEAM_NAMES[team];
        let text = if own {
            choose(
                world,
                [
                    format!("OWN GOAL by {name}! Smells like betrayal."),
                    format!("{name} scores... for {team_name}. Oops."),
                ],
            )
        } else {
            choose(
                world,
                [
                    format!("GOOOAL! {name} blasts one in for {team_name}!"),
                    format!("{name} scores with a cheeky toot!"),
                    format!("What a rip! {name} scores!"),
                ],
            )
        };
        emit(
            world,
            "goal",
            Some(self.last_touch.map_or(-1, |touch| touch as i64)),
            Some(team as i64),
            text,
        );
        self.pause = 1.6;
    }

    fn target(&mut self, arena: &Arena, world: &World, raft: &Raft) -> BotTarget {
        let team = raft.id & 1;
        let attack = if team == 0 { 1.0 } else { -1.0 };
        if self.pause > 0.0 {
            return BotTarget::at(arena.world(-attack * 8.0, 0.0), 3.0);
        }
        let (ball_x, ball_z) = (self.x + self.vx * 0.3, self.z + self.vz * 0.3);
        let (s, d) = arena.local(ball_x, ball_z);
        let mut lateral_aim = 0.0;
        let mut closest_defender = f64::INFINITY;
        for other in &world.rafts {
            if other.id & 1 == team || other.out || other.crashed > 0.0 {
                continue;
            }
            let (s, d) = arena.local(other.x, other.z);
            let distance = (s - attack * arena.half_l).abs();
            if distance < closest_defender {
                closest_defender = distance;
                lateral_aim = if distance < 12.0 {
                    (if d > 0.0 { -1.0 } else { 1.0 }) * (GOAL_HALF_WIDTH - 1.6)
                } else {
                    0.0
                };
            }
        }
        let follow = RADIUS + BALL_RADIUS + 2.5;
        let aims = [
            (attack * (arena.half_l - GOAL_DEPTH + 1.0), lateral_aim),
            (s + attack * 6.0, 0.0),
            (s - attack * 2.0, 0.0),
        ];
        let (mut dx, mut dz) = (0.0, 0.0);
        for (along, across) in aims {
            let (x, z) = arena.world(along, across);
            (dx, dz) = norm(x - ball_x, z - ball_z);
            let (s, d) = arena.local(ball_x - dx * follow, ball_z - dz * follow);
            if s.abs() < arena.half_l - RADIUS && d.abs() < arena.half_w - RADIUS {
                break;
            }
        }
        let (relative_x, relative_z) = (raft.x - ball_x, raft.z - ball_z);
        let behind = relative_x * dx + relative_z * dz;
        let lateral = relative_x * -dz + relative_z * dx;
        let commit = &mut self.commit_until[raft.id];
        let mut committed = commit.is_some_and(|time| time > world.t);
        if committed && (behind > 0.5 || lateral.abs() > 2.5) {
            committed = false;
            *commit = None;
        }
        let gas = raft.chars.iter().map(|ch| ch.gas).sum::<f64>() / raft.chars.len().max(1) as f64;
        let lateral_speed = raft.vx * -dz + raft.vz * dx;
        let lined_up =
            behind < -1.2 && lateral.abs() < 0.45 - behind * 0.08 && lateral_speed.abs() < 1.5;
        if committed || (lined_up && (gas > 0.45 || behind > -5.0)) {
            if !committed {
                *commit = Some(world.t + 2.5);
            }
            let correction = (lateral * 0.8).clamp(-2.0, 2.0);
            return BotTarget::at(
                (
                    ball_x + dx * 5.0 + dz * correction,
                    ball_z + dz * 5.0 - dx * correction,
                ),
                12.0,
            )
            .burst(true);
        }
        let team_live: Vec<_> = world
            .rafts
            .iter()
            .filter(|other| other.id & 1 == team && !other.out && other.crashed <= 0.0)
            .collect();
        let priority =
            |other: &Raft| length(other.x - ball_x, other.z - ball_z) + other.id as f64 * 1e-3;
        if team_live.len() >= 2
            && team_live
                .iter()
                .max_by(|a, b| priority(a).total_cmp(&priority(b)))
                .is_some_and(|other| other.id == raft.id)
        {
            let defend = s * attack < -arena.half_l / 2.0;
            let advanced = s * attack > 0.0;
            let local = if defend {
                (
                    -attack * (arena.half_l - GOAL_DEPTH - 3.0),
                    (d * 0.25).clamp(-GOAL_HALF_WIDTH + 1.0, GOAL_HALF_WIDTH - 1.0),
                )
            } else if advanced {
                (
                    attack * (arena.half_l - GOAL_DEPTH - 5.0),
                    if d > 0.0 { -5.0 } else { 5.0 },
                )
            } else {
                (s - attack * 8.0, d * 0.5)
            };
            let (x, z) = arena.world(local.0, local.1);
            let point = clamp_in(arena, x, z, RADIUS + 0.5);
            return BotTarget::at(
                point,
                (length(point.0 - raft.x, point.1 - raft.z) * 0.6).clamp(1.5, 4.0),
            );
        }
        let (mut x, mut z) = (ball_x - dx * follow, ball_z - dz * follow);
        if behind > -1.5 {
            let side = if lateral >= 0.0 { 1.0 } else { -1.0 };
            x += -dz * side * (RADIUS + BALL_RADIUS + 1.0);
            z += dx * side * (RADIUS + BALL_RADIUS + 1.0);
        }
        let point = clamp_in(arena, x, z, RADIUS + 0.5);
        let distance = length(point.0 - raft.x, point.1 - raft.z);
        BotTarget::at(
            point,
            if lined_up {
                1.5
            } else {
                (distance * 0.9 + 2.0).clamp(3.0, 8.0)
            },
        )
    }
}

fn rebound(position: &mut f64, velocity: &mut f64, limit: f64) {
    if *position > limit {
        *position = limit;
        *velocity = -velocity.abs() * BALL_BOUNCE;
    } else if *position < -limit {
        *position = -limit;
        *velocity = velocity.abs() * BALL_BOUNCE;
    }
}

struct Tag {
    holder: Option<usize>,
    fuse: f64,
    fuse_len: f64,
    booms: u32,
    stink: Vec<u32>,
    held: Vec<f64>,
    previous: Option<usize>,
    no_back: f64,
}

impl Tag {
    fn new(count: usize) -> Self {
        Self {
            holder: None,
            fuse: 0.0,
            fuse_len: 0.0,
            booms: 0,
            stink: vec![0; count],
            held: vec![0.0; count],
            previous: None,
            no_back: 0.0,
        }
    }

    fn reset_fuse(&mut self, world: &mut World) {
        self.fuse_len = world.rng.range(15.0, 25.0);
        self.fuse = self.fuse_len;
    }

    fn pick_holder(&self, world: &mut World, except: Option<usize>) -> Option<usize> {
        let choices: Vec<_> = world
            .rafts
            .iter()
            .filter(|raft| Some(raft.id) != except && !raft.out)
            .map(|raft| raft.id)
            .collect();
        if choices.is_empty() {
            except
        } else {
            Some(choices[world.rng.pick(choices.len())])
        }
    }

    fn on_hit(&mut self, world: &mut World, a: usize, b: usize) {
        let Some(holder) = self.holder else { return };
        let next = if a == holder {
            b
        } else if b == holder {
            a
        } else {
            return;
        };
        if Some(next) == self.previous && self.no_back > 0.0 {
            return;
        }
        self.previous = Some(holder);
        self.no_back = 1.0;
        self.holder = Some(next);
        let from = raft_name(&world.rafts[holder]);
        let to = raft_name(&world.rafts[next]);
        let text = choose(
            world,
            [
                format!("{from} passes the stink to {to}!"),
                format!("{to} is IT! Pee-yew!"),
                format!("Tagged! {to} holds the bomb."),
            ],
        );
        emit(world, "tag", Some(next as i64), Some(holder as i64), text);
    }

    fn step(&mut self, world: &mut World, dt: f64) -> bool {
        if self.holder.is_none() {
            self.holder = self.pick_holder(world, None);
            if let Some(holder) = self.holder {
                self.reset_fuse(world);
                let name = raft_name(&world.rafts[holder]);
                emit(
                    world,
                    "tag",
                    Some(holder as i64),
                    Some(-1),
                    format!("{name} starts with the stink bomb!"),
                );
            }
        }
        self.no_back = (self.no_back - dt).max(0.0);
        let Some(holder) = self.holder else {
            return false;
        };
        self.held[holder] += dt;
        let raft = &mut world.rafts[holder];
        if raft.crashed <= 0.0 && raft.grounded {
            raft.vx += raft.vx * 0.14 * dt;
            raft.vz += raft.vz * 0.14 * dt;
        }
        self.fuse -= dt;
        self.fuse <= 0.0 && self.boom(world, holder)
    }

    fn boom(&mut self, world: &mut World, holder: usize) -> bool {
        self.stink[holder] += 1;
        self.booms += 1;
        let name = raft_name(&world.rafts[holder]);
        let text = choose(
            world,
            [
                format!("💥 KA-PFFT! {name} is stinky now."),
                format!("💥 The bomb goes off on {name}! Eau de butt."),
                format!("💥 {name} will smell that for weeks."),
            ],
        );
        emit(
            world,
            "boom",
            Some(holder as i64),
            Some(i64::from(self.stink[holder])),
            text,
        );
        let exploding = &mut world.rafts[holder];
        if exploding.crashed <= 0.0 {
            exploding.grounded = false;
            exploding.vy = 5.5;
            let angle = world.rng.next() * TAU;
            exploding.vx += angle.cos() * 3.0;
            exploding.vz += angle.sin() * 3.0;
            exploding.yaw_rate += (world.rng.next() - 0.5) * 8.0;
        }
        let (x, z) = (exploding.x, exploding.z);
        for other in &mut world.rafts {
            if other.id == holder || other.out || other.crashed > 0.0 {
                continue;
            }
            let (dx, dz) = (other.x - x, other.z - z);
            let distance = length(dx, dz);
            if !(1e-3..=8.0).contains(&distance) {
                continue;
            }
            let push = (8.0 - distance) * 1.4;
            other.vx += dx / distance * push;
            other.vz += dz / distance * push;
        }
        if self.booms >= 4 {
            emit(
                world,
                "time",
                None,
                None,
                "Four booms! The air is unbreathable. Game over.",
            );
            return true;
        }
        self.previous = None;
        self.no_back = 0.0;
        let next = self.pick_holder(world, Some(holder)).unwrap_or(holder);
        self.holder = Some(next);
        self.reset_fuse(world);
        let name = raft_name(&world.rafts[next]);
        emit(
            world,
            "tag",
            Some(next as i64),
            Some(-1),
            format!("New bomb! {name} has it."),
        );
        false
    }

    fn target(&self, arena: &Arena, world: &World, raft: &Raft) -> BotTarget {
        let Some(holder) = self.holder else {
            return BotTarget::at(center(arena), 2.0);
        };
        if raft.id == holder {
            let nearest = world
                .rafts
                .iter()
                .filter(|other| {
                    other.id != raft.id
                        && !other.out
                        && other.crashed <= 0.0
                        && !(self.previous == Some(other.id) && self.no_back > 0.0)
                })
                .min_by(|a, b| distance(a, raft).total_cmp(&distance(b, raft)));
            return nearest.map_or_else(
                || BotTarget::at(center(arena), 3.0),
                |other| {
                    let lead = (distance(other, raft) / 10.0).min(1.0);
                    BotTarget::at((other.x + other.vx * lead, other.z + other.vz * lead), 10.0)
                },
            );
        }
        let holder = &world.rafts[holder];
        let pursuit = distance(holder, raft);
        let mut best = (raft.x, raft.z);
        let mut safest = f64::NEG_INFINITY;
        for step in 0..12 {
            let angle = f64::from(step) / 12.0 * TAU;
            let candidate = clamp_in(
                arena,
                raft.x + angle.cos() * 8.0,
                raft.z + angle.sin() * 8.0,
                RADIUS + 2.0,
            );
            let (s, d) = arena.local(candidate.0, candidate.1);
            let edge = (arena.half_l - s.abs()).min(arena.half_w - d.abs());
            let score = length(
                candidate.0 - holder.x - holder.vx * 0.5,
                candidate.1 - holder.z - holder.vz * 0.5,
            ) + edge.min(6.0) * 0.8;
            if score > safest {
                safest = score;
                best = candidate;
            }
        }
        BotTarget::at(best, if pursuit < 12.0 { 8.0 } else { 3.0 })
    }
}
