//! Fartnership bot steering and its short-horizon course planner.

use std::collections::{HashMap, hash_map::Entry};
use std::f64::consts::{PI, TAU};

use super::course::Course;
use super::modes::BotTarget;
use super::obstacles::{Hazard, Obstacle};
use super::raft::{Character, Input, RADIUS, Raft, rotate};

const HORIZON: f64 = 21.0;
const ROW_DISTANCE: f64 = 1.5;
const ROWS: usize = 15;
const LANES: usize = 15;

pub struct BotWorld<'a> {
    pub course: &'a Course,
    pub obstacles: &'a [Obstacle],
    pub t: f64,
    pub countdown: bool,
    pub finished: bool,
    pub no_obstacles: bool,
}

#[derive(Default)]
pub struct Bots {
    plans: HashMap<usize, PushPlan>,
    controls: HashMap<(usize, usize), CharacterControls>,
    planner: PathPlanner,
}

struct PushPlan {
    at: f64,
    slots: Vec<Option<f64>>,
    push_x: f64,
    push_z: f64,
    magnitude: f64,
    speed: f64,
    urgent: bool,
    prepare: bool,
    dodge: f64,
    party: bool,
}

#[derive(Default)]
struct CharacterControls {
    resting: bool,
    last_switch: Option<GasSwitch>,
}

struct GasSwitch {
    on: bool,
    since: f64,
}

impl CharacterControls {
    fn switch_gas(
        &mut self,
        character: &Character,
        now: f64,
        solo: bool,
        urgent: bool,
        want: bool,
    ) -> bool {
        let switch = self.last_switch.get_or_insert(GasSwitch {
            on: character.farting,
            since: now,
        });
        if want != switch.on {
            let elapsed = now - switch.since;
            let min_on = if solo { 0.15 } else { 0.4 };
            let min_off = if solo { 0.1 } else { 0.3 };
            let can_switch = if switch.on {
                elapsed >= min_on || character.gas < 0.03 || character.locked
            } else {
                elapsed >= if urgent { min_off * 0.4 } else { min_off }
            };
            if can_switch {
                switch.on = want;
                switch.since = now;
            }
        }
        switch.on && !character.locked
    }
}

impl Bots {
    pub fn needs_plan(&self, raft_id: usize, time: f64) -> bool {
        self.plans.get(&raft_id).is_none_or(|plan| plan.at != time)
    }

    pub fn input(
        &mut self,
        world: &BotWorld<'_>,
        raft: &Raft,
        character_index: usize,
        target: Option<BotTarget>,
    ) -> Input {
        let Some(character) = raft.chars.get(character_index) else {
            return Input::default();
        };
        if raft.crashed > 0.0 || raft.finished || character.over > 0.0 || world.finished {
            return Input::default();
        }

        let plan = match self.plans.entry(raft.id) {
            Entry::Occupied(entry) if entry.get().at == world.t => entry.into_mut(),
            entry => {
                let plan = self.planner.plan(world, raft, target);
                entry.insert_entry(plan).into_mut()
            }
        };

        let angle = plan.slots[character_index].unwrap_or(character.angle);
        let turn = angle_difference(character.angle, angle);
        let movement = if turn.abs() > 0.1 {
            if turn > 0.0 { -1.0 } else { 1.0 }
        } else {
            0.0
        };
        if world.countdown {
            return Input {
                movement,
                fart: false,
            };
        }

        let solo = raft.chars.len() == 1;
        let dodging = plan.dodge > 0.0 || plan.party;
        let mut aligned = turn.abs() < 0.6;
        if !aligned && dodging && !raft.mega_armed {
            let (x, z) = rotate(-character.angle.cos(), -character.angle.sin(), raft.yaw);
            aligned = x * plan.push_x + z * plan.push_z > if solo { 0.3 } else { 0.6 };
        }

        let (empty, full) = if plan.urgent {
            (0.02, if plan.speed < 2.0 { 0.9 } else { 0.05 })
        } else if plan.party {
            (0.1, 0.5)
        } else if plan.dodge > 0.6 {
            (0.03, 0.25)
        } else if plan.prepare {
            (0.88, 0.97)
        } else if plan.dodge > 0.0 {
            (0.45, 0.7)
        } else {
            (0.06, 0.6)
        };
        let controls = self.controls.entry((raft.id, character_index)).or_default();
        if character.gas < empty || character.locked {
            controls.resting = true;
        } else if character.gas > full {
            controls.resting = false;
        }
        let conserving = plan.prepare && plan.dodge <= 0.6 && plan.speed > 5.5;
        if plan.party && raft.mega_armed && !plan.urgent {
            return Input {
                movement,
                fart: false,
            };
        }

        let enough_push = plan.magnitude > if dodging { 0.45 } else { 0.7 };
        let wants_fart =
            enough_push && aligned && !controls.resting && !conserving && !character.locked;
        let fart = if plan.party {
            wants_fart
        } else {
            controls.switch_gas(character, world.t, solo, plan.urgent, wants_fart)
        };
        Input { movement, fart }
    }
}

#[derive(Default)]
struct PathPlanner {
    hazards: Vec<Hazard>,
    row_hazards: [Vec<Hazard>; ROWS],
    previous_cruise: HashMap<usize, usize>,
    lane_at_two: f64,
}

impl PathPlanner {
    fn plan(&mut self, world: &BotWorld<'_>, raft: &Raft, target: Option<BotTarget>) -> PushPlan {
        let speed = length(raft.vx, raft.vz);
        if let Some(target) = target {
            return DesiredPush {
                urgent: target.burst,
                prepare: false,
                speed,
            }
            .toward(world, raft, target.x, target.z, target.cruise, true);
        }

        let mut slope: f64 = 0.0;
        let mut near_gap = false;
        let mut later_ascent = false;
        for distance in (2..=70).step_by(2).map(f64::from) {
            let frame = world.course.frame_at(raft.s + distance, 0.0);
            if !frame.floor && distance <= 14.0 {
                near_gap = true;
            } else if frame.floor && distance <= 4.0 {
                slope = slope.max(frame.slope);
            } else if !frame.floor || frame.slope > 0.06 {
                later_ascent = true;
            }
        }
        let current_slope = world.course.frame_at(raft.s, 0.0).slope;
        if current_slope > 0.06 {
            slope = slope.max(current_slope);
        }
        let mut cruise: f64 = if near_gap {
            15.0
        } else if slope > 0.06 {
            11.0
        } else {
            7.5
        };

        self.hazards.clear();
        if !world.no_obstacles {
            for obstacle in world.obstacles {
                let distance = obstacle.s - raft.s;
                if (-5.0..=20.0).contains(&distance) {
                    obstacle.hazards(
                        world.t + distance.max(0.0) / speed.max(3.0),
                        &mut self.hazards,
                    );
                }
            }
        }
        let nearest = self
            .hazards
            .iter()
            .map(|hazard| hazard.s - raft.s)
            .filter(|distance| *distance > 2.0)
            .fold(f64::INFINITY, f64::min);
        let look_ahead = if nearest < 14.0 {
            (nearest + 1.5).max(4.0)
        } else {
            7.0 + speed * 0.6
        };
        let target_s = raft.s + look_ahead;

        let mut narrow = false;
        let mut width = f64::INFINITY;
        let mut distance = 0.0;
        while distance <= 18.0_f64.max(target_s - raft.s) {
            let frame = world.course.frame_at(raft.s + distance, 0.0);
            if distance <= target_s - raft.s + 2.0 {
                width = width.min(frame.w);
            }
            narrow |= frame.spike_l
                || frame.spike_r
                || (frame.wall_h == 0.0 && frame.w < 8.0)
                || frame.w < 9.0;
            distance += 2.0;
        }
        let lateral_limit = (width / 2.0 - RADIUS - if narrow { 0.6 } else { 0.4 }).max(0.0);
        if !self.hazards.is_empty() && !near_gap {
            cruise = cruise.min(6.5);
        }
        if narrow && !near_gap {
            cruise = cruise.min(if slope > 0.06 { 7.0 } else { 4.0 });
        }
        let urgent = near_gap || slope > 0.06;
        let desired = DesiredPush {
            urgent,
            prepare: later_ascent && !urgent,
            speed,
        };

        if !world.no_obstacles
            && world.obstacles.iter().any(|obstacle| {
                let distance = obstacle.s - raft.s;
                distance > -5.0 && distance < HORIZON + 4.0
            })
        {
            let (cruise, dodge) = self.dodge(world, raft, speed, cruise, near_gap);
            let frame = world.course.frame_at(raft.s, raft.d);
            let along = raft.vx * frame.tx + raft.vz * frame.tz;
            let sideways = raft.vx * frame.nx + raft.vz * frame.nz;
            let lateral_goal = ((self.lane_at_two - raft.d) * along.max(1.5)
                / (2.0 * ROW_DISTANCE))
                .clamp(-3.2, 3.2);
            let x_acceleration = (cruise - along) * if dodge > 0.3 && !urgent { 0.45 } else { 1.0 };
            let z_acceleration = lateral_goal - sideways;
            let mut plan = desired.velocity(
                world,
                raft,
                raft.vx + frame.tx * x_acceleration + frame.nx * z_acceleration,
                raft.vz + frame.tz * x_acceleration + frame.nz * z_acceleration,
                false,
            );
            plan.dodge = dodge.max(0.01);
            return plan;
        }

        let mut best = f64::INFINITY;
        let mut lane = 0.0;
        for lane_index in -8..=8 {
            let scan_lane = f64::from(lane_index) / 8.0 * lateral_limit;
            let mut cost = scan_lane.abs() * 0.05 + (scan_lane - raft.d).abs() * 0.06;
            for hazard in &self.hazards {
                let clearance = (hazard.d - scan_lane).abs() - (hazard.r + RADIUS + 0.6);
                if clearance >= 0.0 {
                    continue;
                }
                let distance = hazard.s - raft.s;
                let weight = if distance < -1.0 {
                    0.4
                } else if distance < 9.0 {
                    1.0
                } else {
                    0.15_f64.max(1.0 - (distance - 9.0) / 9.0)
                };
                cost += weight * if hazard.spiky { 8.0 } else { 2.0 } * -clearance;
            }
            if cost < best {
                best = cost;
                lane = scan_lane;
            }
        }
        let frame = world.course.frame_at(target_s, lane);
        desired.toward(world, raft, frame.px, frame.pz, cruise, false)
    }

    fn dodge(
        &mut self,
        world: &BotWorld<'_>,
        raft: &Raft,
        speed: f64,
        cruise: f64,
        near_gap: bool,
    ) -> (f64, f64) {
        let mut along = [0.0; ROWS];
        let mut bounds = [0.0; ROWS];
        let mut max_width: f64 = 0.0;
        for row in 0..ROWS {
            along[row] = raft.s + row as f64 * ROW_DISTANCE;
            let frame = world.course.frame_at(along[row], 0.0);
            let margin = if frame.wall_h == 0.0 {
                1.0 - RADIUS
            } else if frame.spike_l || frame.spike_r {
                0.6
            } else {
                0.25
            };
            bounds[row] = if frame.floor {
                (frame.w / 2.0 - RADIUS - margin).max(0.0)
            } else {
                max_width
            };
            max_width = max_width.max(bounds[row]);
        }

        let lanes: [f64; LANES] =
            std::array::from_fn(|i| (i as f64 / 14.0 - 0.5) * 2.0 * max_width);
        let flow = world.course.frame_at(raft.s, 0.0).flow.max(0.0);
        let speeds = [
            cruise,
            1.5_f64.max(cruise * 0.4).max(flow * 0.85),
            12.0_f64.min(cruise * 1.45),
        ];
        let speed_count = if near_gap { 1 } else { speeds.len() };
        let previous = self.previous_cruise.get(&raft.id).copied().unwrap_or(0);
        let mut best = f64::INFINITY;
        let mut selected_speed = 0;
        let mut dodge = 0.0;
        let mut costs = [[0.0; LANES]; ROWS];
        let mut paths = [[0; LANES]; ROWS];

        for (index, candidate) in speeds.into_iter().take(speed_count).enumerate() {
            let effective = 1.2_f64.max(0.45 * speed + 0.55 * candidate.max(flow * 0.9));
            for (row, position) in along.iter().copied().enumerate().skip(1) {
                self.row_hazards[row].clear();
                let at = world.t + row as f64 * ROW_DISTANCE / effective;
                for obstacle in world.obstacles {
                    let distance = obstacle.s - raft.s;
                    if distance <= -6.0 || distance >= 27.0 || (obstacle.s - position).abs() > 9.0 {
                        continue;
                    }
                    for offset in [-0.25, 0.0, 0.25] {
                        self.hazards.clear();
                        obstacle.hazards(at + offset, &mut self.hazards);
                        self.row_hazards[row].extend(self.hazards.iter().copied().filter(
                            |hazard| (hazard.s - position).abs() < hazard.r + RADIUS + 1.0,
                        ));
                    }
                }
            }
            self.hazards.clear();

            let max_side_move = ROW_DISTANCE * (2.3 / effective).clamp(0.25, 1.1);
            let lane_step = lanes[1] - lanes[0];
            for (cost, lane) in costs[0].iter_mut().zip(lanes) {
                *cost = ((lane - raft.d).abs() - lane_step * 0.5).max(0.0) * 40.0;
            }
            for row in 1..ROWS {
                let weight = if row <= 8 {
                    1.0
                } else {
                    1.0 - (row as f64 - 8.0) / 8.0
                };
                for (lane_index, lane) in lanes.into_iter().enumerate() {
                    let mut lane_cost = lane.abs() * 0.02;
                    if lane.abs() > bounds[row] {
                        lane_cost += 40.0 + (lane.abs() - bounds[row]) * 20.0;
                    }
                    for hazard in &self.row_hazards[row] {
                        let range = hazard.r + RADIUS + if hazard.spiky { 0.5 } else { 0.15 };
                        let proximity = hazard_distance(hazard, along[row], lane);
                        if proximity < range {
                            let overlap = range - proximity;
                            let penalty = if hazard.spiky {
                                12.0 + 14.0 * overlap
                            } else {
                                1.0 + 4.0 * overlap
                            };
                            lane_cost += penalty * weight;
                        }
                    }
                    let mut best_previous = f64::INFINITY;
                    let mut previous_lane = 0;
                    for (from_index, from_lane) in lanes.into_iter().enumerate() {
                        let step = (from_lane - lane).abs();
                        let switching_cost = if step > max_side_move {
                            (step - max_side_move) * 40.0
                        } else {
                            0.0
                        };
                        let total = costs[row - 1][from_index] + step * 0.12 + switching_cost;
                        if total < best_previous {
                            best_previous = total;
                            previous_lane = from_index;
                        }
                    }
                    costs[row][lane_index] = best_previous + lane_cost;
                    paths[row][lane_index] = previous_lane;
                }
            }

            let last_row = ROWS - 1;
            let mut final_lane = 0;
            for lane in 1..LANES {
                if costs[last_row][lane] < costs[last_row][final_lane] {
                    final_lane = lane;
                }
            }
            let bias = [0.0, 1.2, 0.6][index] - if index == previous { 0.5 } else { 0.0 };
            let score = costs[last_row][final_lane] + bias;
            if score < best - 1e-9 {
                best = score;
                selected_speed = index;
                let mut lane = final_lane;
                let mut deviation: f64 = 0.0;
                for row in (1..=last_row).rev() {
                    if row <= 9 {
                        deviation = deviation.max((lanes[lane] - raft.d).abs());
                    }
                    if row == 2 {
                        self.lane_at_two = lanes[lane];
                    }
                    lane = paths[row][lane];
                }
                let danger = raft.d.abs() > bounds[4]
                    || (1..=9).any(|row| {
                        self.row_hazards[row].iter().any(|hazard| {
                            let collision_radius =
                                hazard.r + RADIUS + if hazard.spiky { 0.3 } else { 0.0 };
                            hazard_distance(hazard, along[row], raft.d) < collision_radius
                        })
                    });
                dodge = if danger { deviation } else { 0.0 };
            }
        }
        self.previous_cruise.insert(raft.id, selected_speed);
        (speeds[selected_speed], dodge)
    }
}

fn hazard_distance(hazard: &Hazard, s: f64, d: f64) -> f64 {
    ((hazard.s - s).abs() - ROW_DISTANCE / 2.0)
        .max(0.0)
        .hypot(hazard.d - d)
}

struct DesiredPush {
    urgent: bool,
    prepare: bool,
    speed: f64,
}

impl DesiredPush {
    fn toward(
        self,
        world: &BotWorld<'_>,
        raft: &Raft,
        x: f64,
        z: f64,
        speed: f64,
        party: bool,
    ) -> PushPlan {
        let (dx, dz) = (x - raft.x, z - raft.z);
        let distance = length(dx, dz);
        let divisor = if distance == 0.0 || distance.is_nan() {
            1.0
        } else {
            distance
        };
        self.velocity(
            world,
            raft,
            dx / divisor * speed,
            dz / divisor * speed,
            party,
        )
    }

    fn velocity(
        self,
        world: &BotWorld<'_>,
        raft: &Raft,
        vx: f64,
        vz: f64,
        party: bool,
    ) -> PushPlan {
        let (dx, dz) = ((vx - raft.vx) * 1.4, (vz - raft.vz) * 1.4);
        let magnitude = length(dx, dz);
        let (push_x, push_z) = if magnitude > 0.0 {
            (dx / magnitude, dz / magnitude)
        } else {
            (0.0, 0.0)
        };
        let (relative_x, relative_z) = rotate(-push_x, -push_z, -raft.yaw);
        let angle = relative_z.atan2(relative_x);
        let mut bots: Vec<_> = raft
            .chars
            .iter()
            .enumerate()
            .filter(|(_, character)| character.spec.bot && character.over <= 0.0)
            .map(|(index, character)| (index, angle_difference(angle, character.angle)))
            .collect();
        bots.sort_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let midpoint = (bots.len() as f64 - 1.0) / 2.0;
        let mut slots = vec![None; raft.chars.len()];
        for (rank, (index, _)) in bots.into_iter().enumerate() {
            slots[index] = Some(angle + (rank as f64 - midpoint) * 0.82);
        }
        PushPlan {
            at: world.t,
            slots,
            push_x,
            push_z,
            magnitude,
            speed: self.speed,
            urgent: self.urgent,
            prepare: self.prepare,
            dodge: 0.0,
            party,
        }
    }
}

fn angle_difference(from: f64, to: f64) -> f64 {
    let difference = (to - from + PI) % TAU;
    let positive = if difference < 0.0 {
        difference + TAU
    } else {
        difference
    };
    positive - PI
}

fn length(x: f64, z: f64) -> f64 {
    (x * x + z * z).sqrt()
}
