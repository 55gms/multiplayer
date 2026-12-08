//! Authoritative Fartnership match simulation.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::bots::{BotWorld, Bots};
use super::course::{CheckpointKind, Course, Frame, ObstacleKind, PickupKind, load_course};
use super::crew;
use super::modes::{Respawn, Rules};
use super::obstacles::{FieldEvent, FieldRaft, Obstacle, obstacle_range};
use super::raft::{
    HEIGHT, INERTIA, Input, RADIUS, RIM_RADIUS, Raft, Rng, Setup, cross, food_index, food_name,
    normalize_angle, rotate, round,
};

pub const STEP: f64 = 1.0 / 60.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Countdown,
    Running,
    Finished,
}

impl Phase {
    fn key(self) -> &'static str {
        match self {
            Self::Countdown => "countdown",
            Self::Running => "running",
            Self::Finished => "finished",
        }
    }
}

pub struct Pickup {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub s: f64,
    pub kind: PickupKind,
    pub active: bool,
    pub timer: f64,
}

pub struct Cloud {
    pub x: f64,
    pub z: f64,
    pub age: f64,
    pub owner: usize,
}

pub struct World {
    pub course: &'static Course,
    pub setup: Setup,
    pub obstacles: Vec<Obstacle>,
    pub rafts: Vec<Raft>,
    pub pickups: Vec<Pickup>,
    pub clouds: Vec<Cloud>,
    pub t: f64,
    pub phase: Phase,
    pub events: Vec<Value>,
    pub rng: Rng,
    rules: Option<Rules>,
    countdown: f64,
    inputs: HashMap<u32, Input>,
    first_finish: Option<f64>,
    bots: Bots,
}

impl World {
    pub fn new(setup: Setup) -> Option<Self> {
        let course = load_course(&setup.course_id).ok()?;
        let rng = Rng::new(&setup.course_id);
        let obstacles = Obstacle::for_course(course);
        let pickups = course
            .pickups
            .iter()
            .map(|definition| {
                let frame = course.frame_at(definition.s, definition.d);
                Pickup {
                    x: frame.px,
                    y: frame.py,
                    z: frame.pz,
                    s: definition.s,
                    kind: definition.kind,
                    active: true,
                    timer: 0.0,
                }
            })
            .collect();
        let rafts = setup
            .teams
            .iter()
            .enumerate()
            .map(|(index, specs)| Raft::new(index, specs))
            .collect();
        let rules = Rules::new(&setup.mode, course, setup.teams.len(), setup.time_limit);
        let mut world = Self {
            course,
            setup,
            rng,
            obstacles,
            pickups,
            rafts,
            rules,
            clouds: Vec::new(),
            t: 0.0,
            phase: Phase::Countdown,
            countdown: 3.4,
            events: Vec::new(),
            inputs: HashMap::new(),
            first_finish: None,
            bots: Bots::default(),
        };
        let count = world.rafts.len();
        for raft in &mut world.rafts {
            place_at_checkpoint(course, count, raft, true);
        }
        world.rules(|rules, world| rules.init(world));
        Some(world)
    }

    pub fn set_input(&mut self, pid: u32, input: Input) {
        self.inputs.insert(pid, input);
    }

    pub fn take_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.events)
    }

    fn rules<T>(&mut self, call: impl FnOnce(&mut Rules, &mut World) -> T) -> Option<T> {
        let mut rules = self.rules.take()?;
        let result = call(&mut rules, self);
        self.rules = Some(rules);
        Some(result)
    }

    fn raft_rules<T>(
        &mut self,
        index: usize,
        raft: &mut Raft,
        call: impl FnOnce(&mut Rules, &mut World) -> T,
    ) -> Option<T> {
        self.rules.as_ref()?;
        std::mem::swap(&mut self.rafts[index], raft);
        let result = self.rules(call);
        std::mem::swap(&mut self.rafts[index], raft);
        result
    }

    pub fn end_game(&mut self) {
        if self.phase != Phase::Finished {
            self.phase = Phase::Finished;
            self.events.push(json!({ "e": "end", "t": self.t }));
        }
    }

    pub fn step(&mut self, dt: f64) {
        self.t += dt;
        if self.phase == Phase::Countdown {
            self.countdown -= dt;
            if self.countdown <= 0.0 {
                self.countdown = 0.0;
                self.phase = Phase::Running;
                self.events.push(json!({ "e": "go", "t": self.t }));
            }
        }
        self.update_bots();
        for obstacle in &mut self.obstacles {
            obstacle.update(self.t);
            if self.phase != Phase::Finished
                && self
                    .rafts
                    .iter()
                    .any(|raft| !raft.out && (raft.s - obstacle.s).abs() < 40.0)
                && let Some(cue) = obstacle.cue(self.t, self.t - dt)
            {
                self.events
                    .push(json!({ "e": "obstacle", "t": self.t, "kind": cue,
                    "x": round(obstacle.bx), "z": round(obstacle.bz) }));
            }
        }
        for pickup in &mut self.pickups {
            if !pickup.active {
                pickup.timer -= dt;
                if pickup.timer <= 0.0 {
                    pickup.active = true;
                }
            }
        }
        for index in 0..self.rafts.len() {
            if self.rafts[index].out {
                continue;
            }
            let mut raft = std::mem::take(&mut self.rafts[index]);
            self.step_raft(index, &mut raft, dt);
            self.rafts[index] = raft;
        }
        self.collide_rafts();
        self.step_clouds(dt);
        if self.rules(|rules, world| rules.step(world, dt)).is_none() {
            self.update_places();
            let all_finished = self.rafts.iter().all(|raft| raft.finished);
            let timed_out = self.setup.mode == "race"
                && self.first_finish.is_some_and(|first| self.t - first > 25.0);
            if self.phase == Phase::Running && (all_finished || timed_out) {
                self.end_game();
            }
        }
    }

    fn update_bots(&mut self) {
        for index in 0..self.rafts.len() {
            for crew_index in 0..self.rafts[index].chars.len() {
                if !self.rafts[index].chars[crew_index].spec.bot {
                    continue;
                }
                let raft = &self.rafts[index];
                let needs_plan = raft.crashed <= 0.0
                    && !raft.finished
                    && self.phase != Phase::Finished
                    && raft.chars[crew_index].over <= 0.0
                    && self.bots.needs_plan(raft.id, self.t);
                let target = if needs_plan {
                    self.rules(|rules, world| rules.bot_target(world, index))
                } else {
                    None
                };
                let raft = &self.rafts[index];
                let input = self.bots.input(
                    &BotWorld {
                        course: self.course,
                        obstacles: &self.obstacles,
                        t: self.t,
                        countdown: self.phase == Phase::Countdown,
                        finished: self.phase == Phase::Finished,
                        no_obstacles: self.setup.no_obstacles,
                    },
                    raft,
                    crew_index,
                    target,
                );
                self.inputs.insert(raft.chars[crew_index].pid, input);
            }
        }
    }

    fn step_raft(&mut self, index: usize, raft: &mut Raft, dt: f64) {
        raft.bonk_cooldown = (raft.bonk_cooldown - dt).max(0.0);
        raft.geyser_cooldown = (raft.geyser_cooldown - dt).max(0.0);
        if raft.crashed > 0.0 {
            raft.crashed -= dt;
            if raft.crashed <= 0.0 {
                let respawn =
                    self.raft_rules(index, raft, |rules, world| rules.respawn(world, index));
                if matches!(respawn, Some(Respawn::Out)) {
                    raft.out = true;
                    return;
                }
                place_at_checkpoint(self.course, self.rafts.len(), raft, false);
                if let Some(Respawn::At { x, z, yaw }) = respawn {
                    place_at(self.course, raft, x, z, yaw);
                }
                self.events
                    .push(json!({ "e": "respawn", "t": self.t, "raft": raft.id }));
            }
            return;
        }
        let running = self.phase == Phase::Running && !raft.finished;
        if running {
            raft.time += dt;
        }
        raft.bean = (raft.bean - dt).max(0.0);
        let can_fart = self.phase != Phase::Finished && !raft.finished;
        crew::update(
            raft,
            &self.inputs,
            self.t,
            dt,
            [running, can_fart],
            &mut self.rng,
            &mut self.events,
        );
        let thrust = if running {
            crew::thrust(raft, self.t, dt)
        } else {
            [0.0; 3]
        };
        self.step_food(raft, dt, running);
        let decay = (-dt / 1.3).exp();
        for character in &mut raft.chars {
            character.imp_x *= decay;
            character.imp_z *= decay;
        }

        let frame = self.course.locate(raft.x, raft.z, raft.hint);
        let [fx, fz] = self.apply_fields(raft, &frame, dt);
        let finish_drag = if raft.finished { 0.3 } else { 1.0 };
        let flow = [
            (frame.tx * frame.flow + fx) * finish_drag,
            (frame.tz * frame.flow + fz) * finish_drag,
        ];
        self.integrate(raft, &frame, thrust, flow, dt);
        let frame = self.course.locate(raft.x, raft.z, raft.hint);
        raft.hint = frame.i;
        raft.s = frame.s;
        raft.d = frame.d;
        let half = frame.w / 2.0;
        let floor = self
            .rules
            .as_ref()
            .and_then(|rules| rules.on_floor(raft))
            .unwrap_or_else(|| {
                frame.floor && frame.d.abs() <= half + if frame.wall_h > 0.0 { 0.6 } else { 0.1 }
            });
        self.floor(raft, &frame, floor, dt);

        if let Some(normal) = self.wall(raft, &frame) {
            self.crash(index, raft, "spikes", normal);
            return;
        }
        stop_at_ends(self.course, raft);
        if !self.setup.no_obstacles
            && let Some(normal) = self.collide_obstacles(raft)
        {
            self.crash(index, raft, "spikes", normal);
            return;
        }
        self.collect(index, raft);
        if !raft.finished
            && raft.grounded
            && floor
            && self.rules.as_ref().is_none_or(Rules::course_progress)
        {
            self.progress(raft);
        }
        let y = frame.py;
        let crash = if raft.y < y - 9.0 {
            Some("fall")
        } else if frame.floor
            && frame.wall_h > 0.0
            && frame.d.abs() > half + 1.2
            && raft.y < y + frame.wall_h + 2.0
        {
            Some("beached")
        } else if frame.d.abs() > half + 40.0 {
            Some("lost")
        } else {
            None
        };
        if let Some(cause) = crash {
            self.crash(index, raft, cause, [0.0; 2]);
        }
    }

    fn integrate(
        &mut self,
        raft: &mut Raft,
        frame: &Frame,
        [tx, tz, torque]: [f64; 3],
        [fx, fz]: [f64; 2],
        dt: f64,
    ) {
        let (ax, az) = if raft.grounded {
            let (vx, vz) = (raft.vx - fx, raft.vz - fz);
            let resistance = 0.55 * if raft.finished { 3.0 } else { 1.0 } + 0.035 * norm(vx, vz);
            let slope = -14.0 * frame.slope / (1.0 + frame.slope * frame.slope);
            raft.yaw_rate += torque / INERTIA * dt;
            if raft.dizzy > 0.0 {
                raft.yaw_rate += (2.2 + (self.rng.next() - 0.5) * 6.0) * dt;
            }
            raft.yaw_rate *= (-1.6 * dt).exp();
            (
                tx - vx * resistance + frame.tx * slope,
                tz - vz * resistance + frame.tz * slope,
            )
        } else {
            raft.yaw_rate += torque / INERTIA * 0.55 * dt;
            raft.yaw_rate *= (-0.3 * dt).exp();
            (tx * 0.55 - raft.vx * 0.05, tz * 0.55 - raft.vz * 0.05)
        };
        raft.vx += ax * dt;
        raft.vz += az * dt;
        raft.x += raft.vx * dt;
        raft.z += raft.vz * dt;
        raft.yaw = normalize_angle(raft.yaw + raft.yaw_rate * dt);
    }

    fn floor(&mut self, raft: &mut Raft, frame: &Frame, has_floor: bool, dt: f64) {
        if raft.grounded {
            let vy = (frame.py - raft.y) / dt;
            if has_floor && vy >= raft.vy - 14.0 * dt - 0.05 {
                raft.y = frame.py;
                raft.vy = vy;
                return;
            }
            raft.grounded = false;
            raft.vy -= 14.0 * dt;
            raft.y += raft.vy * dt;
        } else {
            raft.vy -= 14.0 * dt;
            raft.y += raft.vy * dt;
            if has_floor && raft.y <= frame.py && raft.y > frame.py - 2.5 {
                let impact = -raft.vy;
                raft.y = frame.py;
                raft.vy = frame.slope * (raft.vx * frame.tx + raft.vz * frame.tz);
                raft.grounded = true;
                if impact > 2.5 {
                    self.events.push(
                        json!({ "e": "splash", "t": self.t, "raft": raft.id, "v": round(impact) }),
                    );
                }
                if impact > 15.0 {
                    let aboard: Vec<_> = raft
                        .chars
                        .iter()
                        .enumerate()
                        .filter_map(|(index, character)| (character.over <= 0.0).then_some(index))
                        .collect();
                    if aboard.len() >= 2
                        && self.rng.chance(((impact - 15.0) / 12.0).clamp(0.15, 0.6))
                    {
                        let index = aboard[self.rng.pick(aboard.len())];
                        let angle = raft.chars[index].angle;
                        let (x, z) = rotate(angle.cos(), angle.sin(), raft.yaw);
                        crew::overboard(
                            raft,
                            index,
                            [raft.vx * 0.5 + x * 3.0, 7.0, raft.vz * 0.5 + z * 3.0],
                            self.t,
                            &mut self.events,
                        );
                    }
                }
            }
        }
    }

    fn apply_fields(&mut self, raft: &mut Raft, frame: &Frame, dt: f64) -> [f64; 2] {
        let mut delta = [0.0; 2];
        let mut fields = FieldRaft {
            x: raft.x,
            y: raft.y,
            z: raft.z,
            s: raft.s,
            d: raft.d,
            vx: raft.vx,
            vy: raft.vy,
            vz: raft.vz,
            yaw_rate: raft.yaw_rate,
            grounded: raft.grounded,
            geyser_cooldown: raft.geyser_cooldown,
        };
        for index in obstacle_range(&self.obstacles, raft.s) {
            let obstacle = &self.obstacles[index];
            match obstacle.apply_field(&mut fields, frame, self.t, dt, &mut delta, || {
                self.rng.next()
            }) {
                Some(FieldEvent::Geyser) => self
                    .events
                    .push(json!({ "e": "geyser", "t": self.t, "raft": raft.id })),
                Some(FieldEvent::Trampoline) => self
                    .events
                    .push(json!({ "e": "obstacle", "t": self.t, "kind": "trampoline",
                    "x": round(fields.x), "z": round(fields.z), "raft": raft.id })),
                None => {}
            }
        }
        raft.vx = fields.vx;
        raft.vy = fields.vy;
        raft.vz = fields.vz;
        raft.yaw_rate = fields.yaw_rate;
        raft.grounded = fields.grounded;
        raft.geyser_cooldown = fields.geyser_cooldown;
        delta
    }

    fn wall(&mut self, raft: &mut Raft, frame: &Frame) -> Option<[f64; 2]> {
        if !frame.floor || frame.wall_h <= 0.0 || raft.y >= frame.py + frame.wall_h + 0.5 {
            return None;
        }
        let half = frame.w / 2.0;
        let edge = half - RADIUS;
        let distance = frame.d.abs();
        if distance <= edge || distance >= half + 1.2 {
            return None;
        }
        let side = if frame.d > 0.0 { 1.0 } else { -1.0 };
        let normal = [-side * frame.nx, -side * frame.nz];
        raft.x += normal[0] * (distance - edge);
        raft.z += normal[1] * (distance - edge);
        let spikes = if side < 0.0 {
            frame.spike_l
        } else {
            frame.spike_r
        };
        if spikes && !self.setup.chill {
            return Some(normal);
        }
        let before = [raft.vx, raft.vz];
        let impact = impulse(
            raft,
            normal,
            [0.0; 2],
            if spikes { 1.2 } else { 0.35 },
            0.25,
        );
        if spikes {
            ouch(raft, normal, self.t, &mut self.events);
        }
        bonk(
            raft,
            Hit {
                normal,
                impact,
                before,
                soft: false,
            },
            self.t,
            &mut self.rng,
            &mut self.events,
        );
        None
    }

    fn collide_obstacles(&mut self, raft: &mut Raft) -> Option<[f64; 2]> {
        for index in obstacle_range(&self.obstacles, raft.s) {
            let obstacle = &self.obstacles[index];
            for collider in &obstacle.colliders {
                if raft.y + HEIGHT < collider.y0 || raft.y > collider.y1 {
                    continue;
                }
                let contact = collider.closest(raft.x, raft.z);
                let (dx, dz) = (raft.x - contact.x, raft.z - contact.z);
                let distance = norm(dx, dz);
                let clearance = RADIUS + collider.r;
                if distance >= clearance {
                    continue;
                }
                let normal = if distance > 1e-4 {
                    [dx / distance, dz / distance]
                } else {
                    unit(-raft.vx, -raft.vz)
                };
                if collider.spiky && !self.setup.chill {
                    return Some(normal);
                }
                raft.x += normal[0] * (clearance - distance);
                raft.z += normal[1] * (clearance - distance);
                let moving = collider.velocity_at(contact.t, obstacle.dt_obs);
                let before = [raft.vx, raft.vz];
                let bounce = if collider.spiky {
                    collider.bounce.max(1.1)
                } else {
                    collider.bounce
                };
                let impact = impulse(raft, normal, moving, bounce, 0.3);
                if collider.spiky {
                    ouch(raft, normal, self.t, &mut self.events);
                }
                if matches!(obstacle.def.kind, ObstacleKind::Duck { .. }) && impact > 1.0 {
                    self.events.push(json!({ "e": "obstacle", "t": self.t, "kind": "squeak",
                        "x": round(contact.x), "z": round(contact.z), "raft": raft.id, "v": round(impact) }));
                }
                bonk(
                    raft,
                    Hit {
                        normal,
                        impact,
                        before,
                        soft: !collider.spiky && collider.bounce > 1.0,
                    },
                    self.t,
                    &mut self.rng,
                    &mut self.events,
                );
            }
        }
        None
    }

    fn collect(&mut self, index: usize, raft: &mut Raft) {
        for pickup_index in 0..self.pickups.len() {
            let pickup = &mut self.pickups[pickup_index];
            if !pickup.active
                || (pickup.s - raft.s).abs() > 6.0
                || norm(pickup.x - raft.x, pickup.z - raft.z) >= RADIUS + 0.8
                || (pickup.y - raft.y).abs() >= 2.5
            {
                continue;
            }
            pickup.active = false;
            pickup.timer = 12.0;
            let food = pickup.kind;
            self.events.push(json!({ "e": "pickup", "t": self.t, "raft": raft.id, "idx": pickup_index, "kind": food_name(food) }));
            self.raft_rules(index, raft, |rules, world| {
                rules.on_pickup(world, index, pickup_index)
            });
            for character in &mut raft.chars {
                character.gas = 1.0;
                character.locked = false;
            }
            match food {
                PickupKind::Bean => raft.bean = 4.5,
                PickupKind::Cabbage => raft.mega_armed = true,
                food => {
                    raft.power = Some(food);
                    raft.power_t = match food {
                        PickupKind::Chili => 4.0,
                        PickupKind::Broccoli => 6.0,
                        _ => 5.0,
                    };
                }
            }
        }
    }

    fn step_food(&mut self, raft: &mut Raft, dt: f64, running: bool) {
        if raft.power.is_some() {
            raft.power_t -= dt;
            if raft.power_t <= 0.0 {
                raft.power = None;
                raft.power_t = 0.0;
            }
        }
        raft.dizzy = (raft.dizzy - dt).max(0.0);
        raft.symphony = (raft.symphony - dt).max(0.0);
        if running && raft.power == Some(PickupKind::Broccoli) {
            for c in &raft.chars {
                if c.farting
                    && c.over <= 0.0
                    && ((self.t - c.fart_start) / 0.3).floor()
                        != ((self.t - dt - c.fart_start) / 0.3).floor()
                {
                    let (x, z) = rotate(
                        c.angle.cos() * (RIM_RADIUS + 0.8),
                        c.angle.sin() * (RIM_RADIUS + 0.8),
                        raft.yaw,
                    );
                    self.clouds.push(Cloud {
                        x: raft.x + x,
                        z: raft.z + z,
                        age: 0.0,
                        owner: raft.id,
                    });
                    if self.clouds.len() > 48 {
                        self.clouds.remove(0);
                    }
                }
            }
        }
    }

    fn step_clouds(&mut self, dt: f64) {
        self.clouds.retain_mut(|cloud| {
            cloud.age += dt;
            cloud.age <= 6.0
        });
        if self.rafts.len() < 2 || self.clouds.is_empty() {
            return;
        }
        for raft in &mut self.rafts {
            if raft.dizzy > 0.0 || raft.crashed > 0.0 || raft.out || raft.finished {
                continue;
            }
            if let Some(cloud) = self.clouds.iter().find(|cloud| {
                cloud.owner != raft.id
                    && cloud.age >= 0.3
                    && norm(cloud.x - raft.x, cloud.z - raft.z) < 2.6 + RADIUS * 0.5
            }) {
                raft.dizzy = 1.6;
                self.events
                    .push(json!({ "e": "dizzy", "t": self.t, "raft": raft.id, "by": cloud.owner }));
            }
        }
    }

    fn progress(&mut self, raft: &mut Raft) {
        let checkpoints = &self.course.checkpoints;
        while raft.cp + 1 < checkpoints.len() && raft.s >= checkpoints[raft.cp + 1].s {
            raft.cp += 1;
            if checkpoints[raft.cp].kind == CheckpointKind::Finish {
                raft.finished = true;
                raft.finish_t = self.t;
                self.first_finish.get_or_insert(self.t);
                raft.place = 1 + self.rafts.iter().filter(|other| other.finished).count();
                for index in 0..raft.chars.len() {
                    if raft.chars[index].farting {
                        crew::stop(raft, index, self.t);
                    }
                }
                self.events.push(json!({ "e": "finish", "t": self.t, "raft": raft.id, "time": round(raft.time), "place": raft.place }));
                break;
            }
            self.events
                .push(json!({ "e": "checkpoint", "t": self.t, "raft": raft.id, "idx": raft.cp }));
        }
    }

    fn crash(&mut self, index: usize, raft: &mut Raft, cause: &str, [nx, nz]: [f64; 2]) {
        let [dx, dz] = if nx == 0.0 && nz == 0.0 {
            unit(raft.vx, raft.vz)
        } else {
            unit(-nx, -nz)
        };
        let (mut blame, mut best) = (-1, 0.6);
        for (i, c) in raft.chars.iter().enumerate() {
            let score = c.imp_x * dx + c.imp_z * dz;
            if score > best {
                best = score;
                blame = i as i32;
            }
        }
        let blamed_pid = if blame < 0 {
            -1
        } else {
            let character = &mut raft.chars[blame as usize];
            character.stats.blame += 1;
            i64::from(character.pid)
        };
        for i in 0..raft.chars.len() {
            if raft.chars[i].farting {
                crew::stop(raft, i, self.t);
            }
        }
        raft.crashed = 1.6;
        raft.respawns += 1;
        self.events.push(
            json!({ "e": "crash", "t": self.t, "raft": raft.id, "cause": cause, "blame": blamed_pid,
            "x": round(raft.x), "y": round(raft.y), "z": round(raft.z) }),
        );
        self.raft_rules(index, raft, |rules, world| rules.on_crash(world, index));
    }

    fn collide_rafts(&mut self) {
        for i in 0..self.rafts.len() {
            for j in i + 1..self.rafts.len() {
                let (a, b) = self.rafts.split_at_mut(j);
                let (a, b) = (&mut a[i], &mut b[0]);
                if a.crashed > 0.0
                    || b.crashed > 0.0
                    || a.finished
                    || b.finished
                    || a.out
                    || b.out
                    || (a.y - b.y).abs() > HEIGHT
                {
                    continue;
                }
                let (dx, dz) = (b.x - a.x, b.z - a.z);
                let distance = norm(dx, dz);
                if !(1e-4..2.0 * RADIUS).contains(&distance) {
                    continue;
                }
                let (nx, nz) = (dx / distance, dz / distance);
                let separation = (2.0 * RADIUS - distance) / 2.0;
                a.x -= nx * separation;
                a.z -= nz * separation;
                b.x += nx * separation;
                b.z += nz * separation;
                let speed = (b.vx - a.vx) * nx + (b.vz - a.vz) * nz;
                if speed < 0.0 {
                    let impulse = -1.6 * speed / 2.0;
                    a.vx -= impulse * nx;
                    a.vz -= impulse * nz;
                    b.vx += impulse * nx;
                    b.vz += impulse * nz;
                    a.yaw_rate += (self.rng.next() - 0.5) * 2.0;
                    b.yaw_rate += (self.rng.next() - 0.5) * 2.0;
                    self.rules(|rules, world| rules.on_raft_hit(world, i, j, -speed));
                    if -speed > 1.5 {
                        let (a, b) = (&self.rafts[i], &self.rafts[j]);
                        self.events.push(json!({ "e": "bonk", "t": self.t, "raft": a.id,
                            "x": round((a.x + b.x) / 2.0), "z": round((a.z + b.z) / 2.0), "v": round(-speed), "soft": true }));
                    }
                }
            }
        }
    }

    fn update_places(&mut self) {
        if self.rafts.len() < 2 {
            return;
        }
        let mut moving: Vec<_> = self
            .rafts
            .iter_mut()
            .filter(|raft| !raft.finished)
            .collect();
        moving.sort_by(|a, b| b.s.total_cmp(&a.s));
        let finished = self.setup.teams.len() - moving.len();
        for (i, raft) in moving.into_iter().enumerate() {
            raft.place = finished + i + 1;
        }
    }

    pub fn place_at(&mut self, index: usize, x: f64, z: f64, yaw: f64) {
        if let Some(raft) = self.rafts.get_mut(index) {
            place_at(self.course, raft, x, z, yaw);
        }
    }

    pub fn force_respawn(&mut self, index: usize) {
        let Some(raft) = self.rafts.get_mut(index) else {
            return;
        };
        if raft.crashed > 0.0 || raft.finished {
            return;
        }
        raft.respawns += 1;
        raft.crashed = 0.4;
        self.events.push(
            json!({ "e": "crash", "t": self.t, "raft": raft.id, "cause": "lost", "blame": -1,
            "x": round(raft.x), "y": round(raft.y), "z": round(raft.z) }),
        );
    }

    pub fn snapshot(&self) -> Value {
        let mut out = json!({
            "t": round(self.t), "phase": self.phase.key(), "cd": round(self.countdown),
            "pk": self.pickups.iter().map(|pickup| u8::from(pickup.active)).collect::<Vec<_>>(),
            "pf": self.pickups.iter().map(|pickup| food_index(pickup.kind)).collect::<Vec<_>>(),
            "cl": self.clouds.iter().flat_map(|cloud| [round(cloud.x), round(cloud.z), round(cloud.age), cloud.owner as f64]).collect::<Vec<_>>(),
        });
        if let Some(rules) = &self.rules {
            out["mode"] = rules.snapshot();
        }
        out["rafts"] = json!(
            self.rafts
                .iter()
                .map(|raft| raft.snapshot(self.t))
                .collect::<Vec<_>>()
        );
        out
    }

    pub fn results(&self) -> Value {
        let mut rafts = self.rafts.iter().map(Raft::results).collect::<Vec<_>>();
        if let Some(rules) = &self.rules {
            rules.results(&mut rafts);
        }
        json!({ "courseId": self.setup.course_id, "mode": self.setup.mode, "rafts": rafts })
    }
}

fn norm(x: f64, z: f64) -> f64 {
    (x * x + z * z).sqrt()
}

fn unit(x: f64, z: f64) -> [f64; 2] {
    let len = norm(x, z);
    let divisor = if len == 0.0 { 1.0 } else { len };
    [x / divisor, z / divisor]
}

fn place_at(course: &Course, raft: &mut Raft, x: f64, z: f64, yaw: f64) {
    let frame = course.locate(x, z, raft.hint);
    raft.x = x;
    raft.z = z;
    raft.y = frame.py;
    raft.vx = 0.0;
    raft.vz = 0.0;
    raft.vy = 0.0;
    raft.yaw = yaw;
    raft.yaw_rate = 0.0;
    raft.grounded = true;
    raft.hint = frame.i;
    raft.s = frame.s;
    raft.d = frame.d;
}

fn place_at_checkpoint(course: &Course, raft_count: usize, raft: &mut Raft, initial: bool) {
    let checkpoint = course.checkpoints[raft.cp];
    let mut s = if checkpoint.kind == CheckpointKind::Start {
        (checkpoint.s - 6.0).max(4.0)
    } else {
        checkpoint.s + 2.5
    };
    let width = course.frame_at(s, 0.0).w;
    let per_raft = RADIUS * 2.0 + 0.5;
    let long = raft_count.max(1);
    let columns = (((width - 1.0) / per_raft).floor() as usize).clamp(1, long);
    let row = raft.id / columns;
    let rafters = columns.min(long - row * columns);
    let column = raft.id % columns;
    let offset = if long > 1 {
        (column as f64 - (rafters as f64 - 1.0) / 2.0) * per_raft
    } else {
        0.0
    };
    s -= row as f64 * (per_raft + 1.0);
    let frame = course.frame_at(s, offset);
    raft.x = frame.px;
    raft.y = frame.py;
    raft.z = frame.pz;
    raft.vx = frame.tx * frame.flow;
    raft.vz = frame.tz * frame.flow;
    raft.vy = 0.0;
    raft.yaw = frame.tz.atan2(frame.tx);
    raft.yaw_rate = 0.0;
    raft.grounded = true;
    raft.hint = course.index_at(s);
    raft.s = s;
    raft.d = offset;
    raft.crashed = 0.0;
    for c in &mut raft.chars {
        c.gas = 1.0;
        c.locked = false;
        c.over = 0.0;
        c.farting = false;
        c.sync = 0;
        c.sync_id = 0;
        c.imp_x = 0.0;
        c.imp_z = 0.0;
        c.pressure = 0.0;
        c.full_for = 0.0;
        c.forced = 0.0;
        c.slide = 0.0;
    }
    if !initial {
        raft.bean = 0.0;
        raft.power = None;
        raft.power_t = 0.0;
        raft.mega_armed = false;
        raft.dizzy = 0.0;
        raft.symphony = 0.0;
    }
}

fn stop_at_ends(course: &Course, raft: &mut Raft) {
    if let (Some(first), Some(last)) = (course.samples.first(), course.samples.last()) {
        for (sample, direction) in [(first, 1.0), (last, -1.0)] {
            let (x, z) = (sample.tx * direction, sample.tz * direction);
            let distance = (raft.x - sample.x) * x + (raft.z - sample.z) * z;
            if distance < RADIUS {
                raft.x += x * (RADIUS - distance);
                raft.z += z * (RADIUS - distance);
                let speed = raft.vx * x + raft.vz * z;
                if speed < 0.0 {
                    raft.vx -= speed * x * 1.4;
                    raft.vz -= speed * z * 1.4;
                }
            }
        }
    }
}

fn impulse(
    raft: &mut Raft,
    [nx, nz]: [f64; 2],
    [ox, oz]: [f64; 2],
    restitution: f64,
    friction: f64,
) -> f64 {
    let (px, pz) = (-nx * RADIUS, -nz * RADIUS);
    let (vx, vz) = (
        raft.vx - raft.yaw_rate * pz - ox,
        raft.vz + raft.yaw_rate * px - oz,
    );
    let collision = vx * nx + vz * nz;
    if collision >= 0.0 {
        return 0.0;
    }
    let force = -(1.0 + restitution) * collision;
    raft.vx += force * nx;
    raft.vz += force * nz;
    let (tx, tz) = (-nz, nx);
    let tangent_speed = vx * tx + vz * tz;
    let torque = cross(px, pz, tx, tz);
    let mass = 1.0 / (1.0 + torque * torque / INERTIA);
    let scrape = (-tangent_speed * mass).clamp(-friction * force, friction * force);
    raft.vx += scrape * tx;
    raft.vz += scrape * tz;
    raft.yaw_rate += cross(px, pz, scrape * tx, scrape * tz) / INERTIA;
    -collision
}

fn ouch(raft: &Raft, [nx, nz]: [f64; 2], t: f64, events: &mut Vec<Value>) {
    events.push(json!({ "e": "ouch", "t": t, "raft": raft.id,
        "x": round(raft.x - nx * RADIUS), "z": round(raft.z - nz * RADIUS) }));
}

struct Hit {
    normal: [f64; 2],
    impact: f64,
    before: [f64; 2],
    soft: bool,
}

fn bonk(raft: &mut Raft, hit: Hit, t: f64, rng: &mut Rng, events: &mut Vec<Value>) {
    if hit.impact > 1.5 && raft.bonk_cooldown <= 0.0 {
        raft.bonk_cooldown = 0.15;
        events.push(json!({ "e": "bonk", "t": t, "raft": raft.id,
            "x": round(raft.x - hit.normal[0] * RADIUS), "z": round(raft.z - hit.normal[1] * RADIUS),
            "v": round(hit.impact), "soft": hit.soft }));
    }
    if hit.impact < 8.5 {
        return;
    }
    let chance = ((hit.impact - 8.5) / 6.0).clamp(0.3, 0.85);
    let mut thrown = 0;
    for index in 0..raft.chars.len() {
        let character = &raft.chars[index];
        let (x, z) = rotate(character.angle.cos(), character.angle.sin(), raft.yaw);
        if character.over <= 0.0
            && -(x * hit.normal[0] + z * hit.normal[1]) > 0.3
            && rng.chance(chance)
            && thrown < 2
        {
            thrown += 1;
            crew::overboard(
                raft,
                index,
                [
                    hit.before[0] * 0.7,
                    6.0 + hit.impact * 0.25,
                    hit.before[1] * 0.7,
                ],
                t,
                events,
            );
        }
    }
}
