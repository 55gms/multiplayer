//! Raft crew movement, gas, synchronized thrust, and overboard behavior.

use std::collections::HashMap;
use std::f64::consts::TAU;

use serde_json::{Value, json};

use super::course::PickupKind;
use super::raft::{Input, RIM_RADIUS, Raft, Rng, cross, normalize_angle, rotate};

const MIN_SEPARATION: f64 = 0.78;
const DRAIN: f64 = 0.34;
const CREW_SCALE: [f64; 9] = [1.0, 1.55, 1.0, 0.86, 0.76, 0.7, 0.66, 0.62, 0.6];

pub fn update(
    raft: &mut Raft,
    inputs: &HashMap<u32, Input>,
    now: f64,
    dt: f64,
    [running, can_fart]: [bool; 2],
    rng: &mut Rng,
    events: &mut Vec<Value>,
) {
    for i in 0..raft.chars.len() {
        let c = &mut raft.chars[i];
        if c.over > 0.0 {
            step_overboard(raft, i, now, dt, events);
            continue;
        }
        let movement = inputs
            .get(&c.pid)
            .copied()
            .unwrap_or_default()
            .movement
            .clamp(-1.0, 1.0);
        let direction = if movement == 0.0 {
            0.0
        } else {
            movement.signum()
        };
        c.movement = movement;
        c.walk_t = if direction != 0.0 && direction == c.walk_dir {
            c.walk_t + dt
        } else {
            0.0
        };
        c.walk_dir = direction;
        c.angle -= movement * 2.7 * dt;
        c.angle += c.slide * dt;
        c.slide *= (-6.0 * dt).exp();
    }
    if running {
        butt_bumps(raft, now, rng, events);
    }
    separate(raft);
    for i in 0..raft.chars.len() {
        if raft.chars[i].over > 0.0 {
            continue;
        }
        let free = raft.free_gas();
        let c = &mut raft.chars[i];
        c.forced = (c.forced - dt).max(0.0);
        let wants =
            can_fart && (inputs.get(&c.pid).copied().unwrap_or_default().fart || c.forced > 0.0);
        if c.farting {
            if !wants {
                stop(raft, i, now);
            } else if running && !free {
                c.gas -= DRAIN * dt;
                if c.gas <= 0.0 {
                    c.gas = 0.0;
                    c.locked = true;
                    let pid = c.pid;
                    stop(raft, i, now);
                    events.push(json!({ "e": "sputter", "t": now, "raft": raft.id, "pid": pid }));
                }
            }
        } else if wants && !c.locked && c.gas > 0.05 {
            start(raft, i, now, running, events);
        }
        let c = &mut raft.chars[i];
        if !c.farting {
            c.regen_wait -= dt;
            if c.regen_wait <= 0.0 {
                c.gas = (c.gas + 0.3 * dt).min(1.0);
            }
            if c.locked && c.gas >= 0.25 {
                c.locked = false;
            }
        }
        if running && c.gas >= 1.0 && !c.locked {
            c.full_for += dt;
            if c.full_for > 1.2 {
                c.pressure = (c.pressure + dt / 4.0).min(1.0);
            }
            if c.pressure >= 1.0 && c.forced <= 0.0 {
                c.forced = 0.6;
                c.stats.slips += 1;
                events.push(json!({ "e": "slip", "t": now, "raft": raft.id, "pid": c.pid }));
            }
        } else {
            c.full_for = 0.0;
        }
    }
}

pub fn thrust(raft: &mut Raft, now: f64, dt: f64) -> [f64; 3] {
    let count = CREW_SCALE[raft.chars.len().min(CREW_SCALE.len() - 1)];
    let power = match raft.power {
        Some(PickupKind::Chili) => 1.6,
        Some(PickupKind::Soda) => 1.5,
        Some(PickupKind::Cabbage) => 2.2,
        _ => 1.0,
    } * if raft.symphony > 0.0 { 1.35 } else { 1.0 }
        * if raft.dizzy > 0.0 { 0.55 } else { 1.0 };
    let free = raft.free_gas();
    let mut impulse = [0.0; 3];
    for c in &mut raft.chars {
        if !c.farting || c.over > 0.0 || raft.power == Some(PickupKind::Soda) && !c.soda_on(now) {
            continue;
        }
        let sync = if c.sync >= 2 {
            1.0 + 0.3 * (c.sync - 1) as f64
        } else {
            1.0
        };
        let force = 5.4 * count * sync * if raft.bean > 0.0 { 1.25 } else { 1.0 } * power;
        let pid = f64::from(c.pid);
        let wobble = 0.16 * (now * 11.0 + pid * 1.7).sin() * (now * 3.3 + pid).sin();
        let direction = c.angle + wobble;
        let (x, z) = rotate(-direction.cos(), -direction.sin(), raft.yaw);
        let (dx, dz) = (x * force, z * force);
        let (rx, rz) = rotate(
            c.angle.cos() * RIM_RADIUS,
            c.angle.sin() * RIM_RADIUS,
            raft.yaw,
        );
        impulse[0] += dx;
        impulse[1] += dz;
        impulse[2] += cross(rx, rz, dx, dz);
        c.imp_x += dx * dt;
        c.imp_z += dz * dt;
        if !free {
            c.stats.gas += DRAIN * dt;
        }
    }
    impulse
}

fn start(raft: &mut Raft, index: usize, now: f64, running: bool, events: &mut Vec<Value>) {
    let c = &mut raft.chars[index];
    c.farting = true;
    c.fart_start = now;
    c.stats.farts += 1;
    if running {
        let (dx, dz) = rotate(-c.angle.cos(), -c.angle.sin(), raft.yaw);
        if c.pressure > 0.15 {
            let impulse = c.pressure * 4.0;
            raft.vx += dx * impulse;
            raft.vz += dz * impulse;
        }
        if raft.mega_armed {
            raft.mega_armed = false;
            raft.power = Some(PickupKind::Cabbage);
            raft.power_t = 1.4;
            c.forced = 1.4;
            raft.vx += dx * 13.0;
            raft.vz += dz * 13.0;
            if raft.grounded {
                raft.grounded = false;
                raft.vy = 5.0;
            }
            c.stats.megas += 1;
            events.push(json!({ "e": "mega", "t": now, "raft": raft.id, "pid": c.pid }));
        }
    }
    c.pressure = 0.0;
    c.full_for = 0.0;
    let partners: Vec<_> = raft
        .chars
        .iter()
        .enumerate()
        .filter(|(i, c)| *i != index && c.farting && c.over <= 0.0 && now - c.fart_start <= 0.3)
        .map(|(i, _)| i)
        .collect();
    if partners.is_empty() {
        raft.chars[index].sync_id = 0;
        raft.chars[index].sync = 1;
        return;
    }
    let group = partners
        .iter()
        .map(|&i| raft.chars[i].sync_id)
        .find(|id| *id != 0)
        .unwrap_or_else(|| {
            raft.sync_counter += 1;
            raft.sync_counter
        });
    for i in partners {
        let c = &mut raft.chars[i];
        if c.sync_id != group {
            c.sync_id = group;
            c.stats.syncs += 1;
        }
    }
    raft.chars[index].sync_id = group;
    raft.chars[index].stats.syncs += 1;
    let count = raft
        .chars
        .iter()
        .filter(|c| c.farting && c.sync_id == group)
        .count();
    let mut pids = Vec::with_capacity(count);
    let (mut x, mut z) = (0.0, 0.0);
    for c in raft
        .chars
        .iter_mut()
        .filter(|c| c.farting && c.sync_id == group)
    {
        c.sync = count;
        c.stats.max_sync = c.stats.max_sync.max(count);
        let (dx, dz) = rotate(-c.angle.cos(), -c.angle.sin(), raft.yaw);
        x += dx;
        z += dz;
        pids.push(c.pid);
    }
    if running {
        let force = 1.7 / count as f64;
        raft.vx += x * force;
        raft.vz += z * force;
    }
    events.push(json!({ "e": "sync", "t": now, "raft": raft.id, "level": count, "pids": pids }));
    let aboard = raft.chars.iter().filter(|c| c.over <= 0.0).count();
    if running
        && count >= 3
        && count == aboard
        && raft.symphony <= 0.0
        && now - raft.last_symphony > 15.0
    {
        raft.symphony = 2.5;
        raft.last_symphony = now;
        let force = 3.0 / count as f64;
        raft.vx += x * force;
        raft.vz += z * force;
        events.push(json!({ "e": "symphony", "t": now, "raft": raft.id }));
    }
}

pub fn stop(raft: &mut Raft, index: usize, now: f64) {
    let c = &mut raft.chars[index];
    c.farting = false;
    c.stats.longest = c.stats.longest.max(now - c.fart_start);
    c.regen_wait = 0.35;
    let group = std::mem::take(&mut c.sync_id);
    c.sync = 0;
    if group != 0 {
        let count = raft
            .chars
            .iter()
            .filter(|c| c.farting && c.sync_id == group)
            .count();
        for partner in raft
            .chars
            .iter_mut()
            .filter(|c| c.farting && c.sync_id == group)
        {
            partner.sync = count;
            if count < 2 {
                partner.sync_id = 0;
            }
        }
    }
}

fn butt_bumps(raft: &mut Raft, now: f64, rng: &mut Rng, events: &mut Vec<Value>) {
    let aboard: Vec<_> = raft
        .chars
        .iter()
        .enumerate()
        .filter_map(|(i, c)| (c.over <= 0.0).then_some(i))
        .collect();
    if aboard.len() < 2 {
        return;
    }
    for &i in &aboard {
        let c = &raft.chars[i];
        if c.spec.bot || c.walk_t < 0.25 {
            continue;
        }
        let direction = -c.walk_dir;
        for &j in &aboard {
            if i == j {
                continue;
            }
            let target = &raft.chars[j];
            let separation = normalize_angle(target.angle - raft.chars[i].angle) * direction;
            if separation <= 0.0 || separation > MIN_SEPARATION + 0.04 {
                continue;
            }
            let ko = raft.chars[i].walk_t >= 0.6 && rng.chance(0.5);
            raft.chars[i].stats.bumps += 1;
            raft.chars[i].walk_t = 0.0;
            raft.chars[j].slide = direction * 7.0;
            if ko {
                raft.chars[i].stats.bump_kos += 1;
                raft.chars[j].imp_x = 0.0;
                raft.chars[j].imp_z = 0.0;
                let angle = raft.chars[j].angle;
                let (x, z) = rotate(angle.cos(), angle.sin(), raft.yaw);
                overboard(
                    raft,
                    j,
                    [raft.vx + x * 4.0, 7.0, raft.vz + z * 4.0],
                    now,
                    events,
                );
            }
            events.push(json!({
                "e": "bump", "t": now, "raft": raft.id, "pid": raft.chars[i].pid,
                "victim": raft.chars[j].pid, "out": ko,
            }));
            break;
        }
    }
}

fn separate(raft: &mut Raft) {
    let mut aboard: Vec<_> = raft
        .chars
        .iter()
        .enumerate()
        .filter_map(|(i, c)| (c.over <= 0.0).then_some(i))
        .collect();
    if aboard.len() < 2 {
        if let Some(&i) = aboard.first() {
            raft.chars[i].angle = normalize_angle(raft.chars[i].angle);
        }
        return;
    }
    for _ in 0..3 {
        for &i in &aboard {
            raft.chars[i].angle = normalize_angle(raft.chars[i].angle);
        }
        aboard.sort_by(|&a, &b| raft.chars[a].angle.total_cmp(&raft.chars[b].angle));
        for (index, &a) in aboard.iter().enumerate() {
            let b = aboard[(index + 1) % aboard.len()];
            let mut separation = raft.chars[b].angle - raft.chars[a].angle;
            if index == aboard.len() - 1 {
                separation += TAU;
            }
            if separation < MIN_SEPARATION {
                let adjustment = (MIN_SEPARATION - separation) / 2.0;
                raft.chars[a].angle -= adjustment;
                raft.chars[b].angle += adjustment;
            }
        }
    }
}

fn step_overboard(raft: &mut Raft, index: usize, now: f64, dt: f64, events: &mut Vec<Value>) {
    let c = &mut raft.chars[index];
    c.over -= dt;
    c.ovy -= 14.0 * 0.8 * dt;
    c.ox += c.ovx * dt;
    c.oy += c.ovy * dt;
    c.oz += c.ovz * dt;
    let surface = raft.y - 0.3;
    if c.oy < surface {
        c.oy = surface;
        c.ovy = 0.0;
        let drag = (-2.5 * dt).exp();
        c.ovx *= drag;
        c.ovz *= drag;
    }
    let (dx, dz) = (c.ox - raft.x, c.oz - raft.z);
    if c.over <= 0.0 || dx * dx + dz * dz > 30.0 * 30.0 {
        c.over = 0.0;
        let (x, z) = rotate(dx, dz, -raft.yaw);
        c.angle = z.atan2(x);
        events.push(json!({ "e": "aboard", "t": now, "raft": raft.id, "pid": c.pid }));
    }
}

pub fn overboard(
    raft: &mut Raft,
    index: usize,
    velocity: [f64; 3],
    now: f64,
    events: &mut Vec<Value>,
) {
    if raft.chars[index].farting {
        stop(raft, index, now);
    }
    let c = &mut raft.chars[index];
    let (x, z) = rotate(
        c.angle.cos() * RIM_RADIUS,
        c.angle.sin() * RIM_RADIUS,
        raft.yaw,
    );
    c.over = 2.6;
    c.ox = raft.x + x;
    c.oy = raft.y + 0.8;
    c.oz = raft.z + z;
    [c.ovx, c.ovy, c.ovz] = velocity;
    c.stats.overboard += 1;
    events.push(json!({ "e": "overboard", "t": now, "raft": raft.id, "pid": c.pid }));
}
