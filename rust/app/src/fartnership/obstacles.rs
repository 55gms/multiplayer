//! Course obstacle motion, collision geometry, and forces used by the raft simulation.

use std::f64::consts::TAU;
use std::ops::Range;

use super::course::{Course, Frame, Obstacle as ObstacleDef, ObstacleKind};

const OBSTACLE_RANGE: f64 = 18.0;
const RAFT_RADIUS: f64 = 1.7;
const RAFT_HEIGHT: f64 = 1.3;
const BOB_RADIUS: f64 = 1.15;
const ERUPTION_TIME: f64 = 1.0;
const PLUNGER_HOLD: f64 = 1.1;
const PLUNGER_DOWN_Y: f64 = 0.9;
const PLUNGER_WARN: f64 = 0.8;
const FOAM_POP_PERIOD: f64 = 2.6;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ColliderKind {
    Circle,
    Capsule,
}

pub struct Closest {
    pub x: f64,
    pub z: f64,
    pub t: f64,
}

pub struct Collider {
    pub kind: ColliderKind,
    pub ax: f64,
    pub az: f64,
    pub bx: f64,
    pub bz: f64,
    pub pax: f64,
    pub paz: f64,
    pub pbx: f64,
    pub pbz: f64,
    pub r: f64,
    pub y0: f64,
    pub y1: f64,
    pub spiky: bool,
    pub bounce: f64,
}

impl Collider {
    fn new(kind: ColliderKind, r: f64, spiky: bool, bounce: f64) -> Self {
        Self {
            kind,
            ax: 0.0,
            az: 0.0,
            bx: 0.0,
            bz: 0.0,
            pax: 0.0,
            paz: 0.0,
            pbx: 0.0,
            pbz: 0.0,
            r,
            y0: 0.0,
            y1: 0.0,
            spiky,
            bounce,
        }
    }

    fn position_circle(&mut self, x: f64, z: f64, y0: f64, y1: f64) {
        self.ax = x;
        self.az = z;
        self.bx = x;
        self.bz = z;
        self.y0 = y0;
        self.y1 = y1;
    }

    fn remember_endpoints(&mut self) {
        self.pax = self.ax;
        self.paz = self.az;
        self.pbx = self.bx;
        self.pbz = self.bz;
    }

    pub fn closest(&self, x: f64, z: f64) -> Closest {
        if self.kind == ColliderKind::Circle {
            return Closest {
                x: self.ax,
                z: self.az,
                t: 0.0,
            };
        }
        let dx = self.bx - self.ax;
        let dz = self.bz - self.az;
        let length_squared = dx * dx + dz * dz;
        let t = if length_squared > 1e-9 {
            (((x - self.ax) * dx + (z - self.az) * dz) / length_squared).clamp(0.0, 1.0)
        } else {
            0.0
        };
        Closest {
            x: self.ax + dx * t,
            z: self.az + dz * t,
            t,
        }
    }

    pub fn velocity_at(&self, t: f64, dt_obs: f64) -> [f64; 2] {
        let rate = 1.0 / dt_obs;
        [
            ((self.ax - self.pax) * (1.0 - t) + (self.bx - self.pbx) * t) * rate,
            ((self.az - self.paz) * (1.0 - t) + (self.bz - self.pbz) * t) * rate,
        ]
    }
}

#[derive(Clone, Copy)]
pub struct Hazard {
    pub s: f64,
    pub d: f64,
    pub r: f64,
    pub spiky: bool,
}

#[derive(Clone, Copy, Default)]
pub struct FieldRaft {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub s: f64,
    pub d: f64,
    pub vx: f64,
    pub vy: f64,
    pub vz: f64,
    pub yaw_rate: f64,
    pub grounded: bool,
    pub geyser_cooldown: f64,
}

impl FieldRaft {
    fn launch(&mut self, speed: f64, cooldown: f64) {
        self.grounded = false;
        self.vy = speed;
        self.geyser_cooldown = cooldown;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FieldEvent {
    Geyser,
    Trampoline,
}

pub struct Obstacle {
    pub def: ObstacleDef,
    pub colliders: Vec<Collider>,
    pub s: f64,
    pub bx: f64,
    pub by: f64,
    pub bz: f64,
    pub dt_obs: f64,
    tx: f64,
    tz: f64,
    nx: f64,
    nz: f64,
    heading: f64,
    width: f64,
    flow: f64,
    last_time: Option<f64>,
}

pub fn obstacle_range(obstacles: &[Obstacle], s: f64) -> Range<usize> {
    let left = obstacles.partition_point(|obstacle| obstacle.s < s - OBSTACLE_RANGE);
    let right = obstacles.partition_point(|obstacle| obstacle.s <= s + OBSTACLE_RANGE);
    left..right
}

fn cycle(time: f64, period: f64, phase: f64) -> f64 {
    (((time + phase) % period) + period) % period
}

fn oscillation(time: f64, amp: f64, period: f64, phase: f64) -> f64 {
    amp * (TAU * time / period + phase).sin()
}

fn smooth_step(from: f64, to: f64, value: f64) -> f64 {
    let t = ((value - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn fan_cycle(time: f64, period: f64, on: f64, phase: f64) -> f64 {
    let t = cycle(time, period, phase);
    if t > on {
        return 0.0;
    }
    smooth_step(0.0, 0.35, t) * smooth_step(on, on - 0.35, t)
}

fn foam_pop(time: f64, s: f64) -> f64 {
    // Offset the phase by the obstacle's distance along the course.
    let phase = cycle(time, FOAM_POP_PERIOD, s * 0.37);
    if phase < 0.3 { 1.0 - phase / 0.3 } else { 0.0 }
}

impl Obstacle {
    pub fn new(course: &Course, def: &ObstacleDef) -> Self {
        let frame = course.frame_at(def.s, def.d);
        let mut obstacle = Self {
            def: *def,
            colliders: Vec::new(),
            s: def.s,
            bx: frame.px,
            by: frame.py,
            bz: frame.pz,
            dt_obs: 1.0 / 60.0,
            tx: frame.tx,
            tz: frame.tz,
            nx: frame.nx,
            nz: frame.nz,
            heading: frame.tz.atan2(frame.tx),
            width: frame.w,
            flow: frame.flow,
            last_time: None,
        };
        use ColliderKind::{Capsule, Circle};
        match def.kind {
            ObstacleKind::Rock { r, h } => {
                obstacle.add_fixed_circle(r, 0.35, h);
            }
            ObstacleKind::Bumper { r } => {
                obstacle.add_fixed_circle(r, 1.25, 1.6);
            }
            ObstacleKind::Mine { r, .. } => {
                obstacle.colliders.push(Collider::new(Circle, r, true, 0.6));
            }
            ObstacleKind::Roller { r, spiky, .. } => {
                obstacle
                    .colliders
                    .push(Collider::new(Capsule, r, spiky, 0.5));
            }
            ObstacleKind::Spinner { arms, .. } => {
                obstacle.add_fixed_circle(0.8, 0.4, 3.0);
                for _ in 0..arms {
                    let mut arm = Collider::new(Capsule, 0.42, true, 0.5);
                    arm.y0 = obstacle.by - 1.0;
                    arm.y1 = obstacle.by + 1.5;
                    obstacle.colliders.push(arm);
                }
            }
            ObstacleKind::Pendulum { .. } => {
                obstacle
                    .colliders
                    .push(Collider::new(Circle, BOB_RADIUS, true, 0.6));
            }
            ObstacleKind::Duck { r, .. } => {
                obstacle
                    .colliders
                    .push(Collider::new(Circle, r, false, 1.6));
            }
            _ => {}
        }
        obstacle
    }

    pub fn for_course(course: &Course) -> Vec<Self> {
        course
            .obstacles
            .iter()
            .map(|def| {
                let mut obstacle = Self::new(course, def);
                obstacle.update(0.0);
                obstacle
            })
            .collect()
    }

    fn add_fixed_circle(&mut self, radius: f64, bounce: f64, height: f64) {
        let mut circle = Collider::new(ColliderKind::Circle, radius, false, bounce);
        circle.position_circle(self.bx, self.bz, self.by - 2.0, self.by + height);
        self.colliders.push(circle);
    }

    pub fn update(&mut self, time: f64) {
        if let Some(last) = self.last_time.filter(|&last| last >= 0.0 && time > last) {
            self.dt_obs = time - last;
        }
        let first_frame = self.last_time.replace(time).is_none();
        for collider in &mut self.colliders {
            collider.remember_endpoints();
        }
        self.place_colliders(time);
        if first_frame {
            // The obstacle starts at rest for the first collision query.
            for collider in &mut self.colliders {
                collider.remember_endpoints();
            }
        }
    }

    fn place_colliders(&mut self, time: f64) {
        match self.def.kind {
            ObstacleKind::Mine {
                amp,
                period,
                phase,
                r,
            } => {
                let offset = oscillation(time, amp, period, phase);
                let x = self.bx + self.nx * offset;
                let z = self.bz + self.nz * offset;
                self.colliders[0].position_circle(x, z, self.by - 1.0, self.by + r * 1.6);
            }
            ObstacleKind::Duck {
                amp,
                period,
                phase,
                r,
            } => {
                let offset = oscillation(time, amp, period, phase);
                let x = self.bx + self.nx * offset;
                let z = self.bz + self.nz * offset;
                self.colliders[0].position_circle(x, z, self.by - 1.0, self.by + r * 1.8);
            }
            ObstacleKind::Roller {
                amp,
                period,
                phase,
                angle,
                spin,
                len,
                r,
                ..
            } => {
                let offset = oscillation(time, amp, period, phase);
                let x = self.bx + self.nx * offset;
                let z = self.bz + self.nz * offset;
                let angle = self.nz.atan2(self.nx) + angle + spin * time;
                let dx = angle.cos() * len / 2.0;
                let dz = angle.sin() * len / 2.0;
                let collider = &mut self.colliders[0];
                collider.ax = x - dx;
                collider.az = z - dz;
                collider.bx = x + dx;
                collider.bz = z + dz;
                collider.y0 = self.by - 1.0;
                collider.y1 = self.by + r * 2.0 + 0.4;
            }
            ObstacleKind::Spinner {
                arms,
                speed,
                phase,
                len,
            } => {
                let angle = self.heading + phase + speed * time;
                for (index, arm) in self.colliders.iter_mut().skip(1).enumerate() {
                    let theta = angle + index as f64 * TAU / arms as f64;
                    let x = theta.cos();
                    let z = theta.sin();
                    arm.ax = self.bx + x * 0.7;
                    arm.az = self.bz + z * 0.7;
                    arm.bx = self.bx + x * len;
                    arm.bz = self.bz + z * len;
                }
            }
            ObstacleKind::Pendulum {
                amp,
                period,
                phase,
                len,
                lateral,
            } => {
                let angle = oscillation(time, amp, period, phase);
                let (dir_x, dir_z) = if lateral {
                    (self.nx, self.nz)
                } else {
                    (self.tx, self.tz)
                };
                let offset = angle.sin() * len;
                let x = self.bx + dir_x * offset;
                let z = self.bz + dir_z * offset;
                let y = self.pendulum_pivot(len) - angle.cos() * len;
                self.colliders[0].position_circle(x, z, y - BOB_RADIUS, y + BOB_RADIUS);
            }
            _ => {}
        }
    }

    fn pendulum_pivot(&self, length: f64) -> f64 {
        self.by + length + 1.6
    }

    pub fn is_erupting(&self, time: f64) -> bool {
        if let ObstacleKind::Geyser { period, phase, .. } = self.def.kind {
            return cycle(time, period, phase) < ERUPTION_TIME;
        }
        false
    }

    pub fn plunger_down(&self, time: f64) -> bool {
        if let ObstacleKind::Plunger { period, phase, .. } = self.def.kind {
            return cycle(time, period, phase) < PLUNGER_HOLD;
        }
        false
    }

    pub fn fan_power(&self, time: f64) -> f64 {
        if let ObstacleKind::Fan {
            period, on, phase, ..
        } = self.def.kind
        {
            return fan_cycle(time, period, on, phase);
        }
        0.0
    }

    /// Returns the cue activated by this time step. The caller checks raft
    /// proximity before emitting it.
    pub fn cue(&self, time: f64, previous: f64) -> Option<&'static str> {
        match self.def.kind {
            ObstacleKind::Plunger { .. }
                if self.plunger_down(time) && !self.plunger_down(previous) =>
            {
                Some("thwomp")
            }
            ObstacleKind::Fan { .. }
                if self.fan_power(time) > 0.5 && self.fan_power(previous) <= 0.5 =>
            {
                Some("fan")
            }
            _ => None,
        }
    }

    pub fn apply_field(
        &self,
        raft: &mut FieldRaft,
        frame: &Frame,
        time: f64,
        dt: f64,
        acceleration: &mut [f64; 2],
        random: impl FnOnce() -> f64,
    ) -> Option<FieldEvent> {
        match self.def.kind {
            ObstacleKind::Whirl { r, strength } => {
                let dx = raft.x - self.bx;
                let dz = raft.z - self.bz;
                let distance = (dx * dx + dz * dz).sqrt();
                if distance < r && distance > 0.3 && raft.grounded {
                    let power = strength * (1.0 - distance / r);
                    acceleration[0] += -dz / distance * power * 1.4 - dx / distance * power * 0.4;
                    acceleration[1] += dx / distance * power * 1.4 - dz / distance * power * 0.4;
                    raft.yaw_rate += power * 0.9 * dt;
                }
            }
            ObstacleKind::Boost { len, w, power } => {
                let progress = raft.s - self.s;
                if progress >= 0.0
                    && progress <= len
                    && (frame.d - self.def.d).abs() < w / 2.0
                    && raft.grounded
                {
                    acceleration[0] += frame.tx * power;
                    acceleration[1] += frame.tz * power;
                }
            }
            ObstacleKind::Geyser { r, power, .. } => {
                let (dx, dz) = (raft.x - self.bx, raft.z - self.bz);
                if raft.geyser_cooldown <= 0.0
                    && raft.grounded
                    && self.is_erupting(time)
                    && (dx * dx + dz * dz).sqrt() < r + RAFT_RADIUS * 0.6
                {
                    raft.launch(power, 1.5);
                    raft.yaw_rate += (random() - 0.5) * 6.0;
                    return Some(FieldEvent::Geyser);
                }
            }
            ObstacleKind::Fan {
                side, len, power, ..
            } if raft.grounded => {
                let progress = 2.0 * (raft.s - self.s) / len;
                if progress > -1.0 && progress < 1.0 {
                    let strength = self.fan_power(time);
                    if strength > 0.0 {
                        let fan_d = side * (self.width / 2.0 + 1.8);
                        let across =
                            (1.15 - 0.45 * (fan_d - raft.d).abs() / self.width).clamp(0.4, 1.0);
                        let local = power
                            * strength
                            * across
                            * (1.0 - progress * progress * progress * progress);
                        acceleration[0] -= side * self.nx * local;
                        acceleration[1] -= side * self.nz * local;
                    }
                }
            }
            ObstacleKind::Plunger { r, .. } if self.plunger_down(time) => {
                self.apply_plunger(raft, dt, r);
            }
            ObstacleKind::Foam { r, drag, bubbles } if raft.grounded => {
                let distance = (raft.x - self.bx).hypot(raft.z - self.bz);
                let edge = r + RAFT_RADIUS * 0.5;
                if distance < edge {
                    let factor = 1.0 - distance / edge * (distance / edge);
                    let drag_factor = (-drag * factor * dt).exp();
                    let flow_x = self.tx * self.flow;
                    let flow_z = self.tz * self.flow;
                    raft.vx = flow_x + (raft.vx - flow_x) * drag_factor;
                    raft.vz = flow_z + (raft.vz - flow_z) * drag_factor;
                    raft.yaw_rate *= (-drag * 0.5 * factor * dt).exp();
                    if bubbles
                        && raft.geyser_cooldown <= 0.0
                        && foam_pop(time, self.s) > 0.9
                        && distance < r * 0.5 + RAFT_RADIUS * 0.5
                    {
                        raft.launch(4.5, 1.0);
                        return Some(FieldEvent::Geyser);
                    }
                }
            }
            ObstacleKind::Trampoline { r, power }
                if raft.grounded
                    && raft.geyser_cooldown <= 0.0
                    && (raft.x - self.bx).hypot(raft.z - self.bz) < r + RAFT_RADIUS * 0.4 =>
            {
                raft.launch(power, 1.0);
                raft.vx += self.tx * 1.5;
                raft.vz += self.tz * 1.5;
                return Some(FieldEvent::Trampoline);
            }
            _ => {}
        }
        None
    }

    fn apply_plunger(&self, raft: &mut FieldRaft, dt: f64, radius: f64) {
        if raft.y > self.by + PLUNGER_DOWN_Y + 2.0 {
            return;
        }
        let (dx, dz) = (raft.x - self.bx, raft.z - self.bz);
        let distance = dx.hypot(dz);
        let min_distance = radius + RAFT_RADIUS;
        if distance >= min_distance {
            return;
        }
        if distance < radius + RAFT_RADIUS * 0.35 {
            let damping = (-9.0 * dt).exp();
            raft.vx = raft.vx * damping - dx * 3.0 * dt;
            raft.vz = raft.vz * damping - dz * 3.0 * dt;
            raft.yaw_rate *= (-5.0 * dt).exp();
            return;
        }
        let (nx, nz) = if distance > 1e-4 {
            (dx / distance, dz / distance)
        } else {
            (self.nx, self.nz)
        };
        raft.x += nx * (min_distance - distance);
        raft.z += nz * (min_distance - distance);
        let incoming = raft.vx * nx + raft.vz * nz;
        if incoming < 0.0 {
            raft.vx -= 1.5 * incoming * nx;
            raft.vz -= 1.5 * incoming * nz;
        }
    }

    /// Samples the active obstacle in course coordinates for bot avoidance.
    pub fn hazards(&self, time: f64, out: &mut Vec<Hazard>) {
        let s = self.s;
        let d = self.def.d;
        let mut add = |s, d, r, spiky| out.push(Hazard { s, d, r, spiky });
        match self.def.kind {
            ObstacleKind::Rock { r, .. } | ObstacleKind::Bumper { r } => add(s, d, r, false),
            ObstacleKind::Mine {
                r,
                amp,
                period,
                phase,
            } => {
                add(s, d + oscillation(time, amp, period, phase), r, true);
            }
            ObstacleKind::Duck {
                r,
                amp,
                period,
                phase,
            } => {
                add(s, d + oscillation(time, amp, period, phase), r, false);
            }
            ObstacleKind::Roller {
                r,
                amp,
                period,
                phase,
                angle,
                spin,
                len,
                spiky,
            } => {
                let offset = oscillation(time, amp, period, phase);
                let angle = angle + spin * time;
                let steps = (len / 0.8).ceil().max(1.0) as usize;
                for step in 0..=steps {
                    let along = (step as f64 / steps as f64 - 0.5) * len;
                    add(
                        s - angle.sin() * along,
                        d + offset + angle.cos() * along,
                        r + 0.1,
                        spiky,
                    );
                }
            }
            ObstacleKind::Spinner {
                arms,
                speed,
                phase,
                len,
            } => {
                add(s, d, 0.8, false);
                for arm in 0..arms {
                    let angle = phase + speed * time + arm as f64 * TAU / arms as f64;
                    let mut along = 0.7;
                    while along <= len + 0.01 {
                        add(s + angle.cos() * along, d + angle.sin() * along, 0.55, true);
                        along += 0.8;
                    }
                }
            }
            ObstacleKind::Pendulum {
                amp,
                period,
                phase,
                len,
                lateral,
            } => {
                let window = if lateral { 0.3 } else { 0.0 };
                let mut offset = -window;
                while offset <= window + 1e-6 {
                    let angle = oscillation(time + offset, amp, period, phase);
                    if self.pendulum_pivot(len) - angle.cos() * len - BOB_RADIUS
                        < self.by + RAFT_HEIGHT + 0.3
                    {
                        let displacement = angle.sin() * len;
                        let (s, d) = if lateral {
                            (s, d + displacement)
                        } else {
                            (s + displacement, d)
                        };
                        add(s, d, BOB_RADIUS, true);
                    }
                    offset += 0.06;
                }
            }
            ObstacleKind::Whirl { r, .. } => add(s, d, r * 0.7, false),
            ObstacleKind::Geyser { r, .. } if self.is_erupting(time) => add(s, d, r, false),
            ObstacleKind::Plunger { r, period, phase } => {
                let time = cycle(time, period, phase);
                if time < PLUNGER_HOLD + 0.2 || time > period - PLUNGER_WARN - 0.6 {
                    add(s, d, r + 0.5, false);
                }
            }
            _ => {}
        }
    }
}
