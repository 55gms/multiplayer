//! Fartnership courses and the spatial queries used by authoritative physics.
//!
//! The original course builder rounds its samples to f32. Those exact samples
//! are embedded as binary data, then widened before interpolation as in JS.
//! Update the data with `node tools/fartnership-course-data.mjs`.

use std::fmt;
use std::sync::OnceLock;

const SAMPLE_BYTES: usize = 39;
const GEOMETRY: &[u8] = include_bytes!("data/courses.bin");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArenaKind {
    Open,
    Walled,
}

#[derive(Clone, Copy, Debug)]
pub struct CourseInfo {
    pub id: &'static str,
    pub arena: Option<ArenaKind>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckpointKind {
    Start,
    Checkpoint,
    Finish,
}

#[derive(Clone, Copy, Debug)]
pub struct Checkpoint {
    pub s: f64,
    pub kind: CheckpointKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum PickupKind {
    Bean,
    Chili,
    Broccoli,
    Soda,
    Cabbage,
}

impl PickupKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bean => "bean",
            Self::Chili => "chili",
            Self::Broccoli => "broccoli",
            Self::Soda => "soda",
            Self::Cabbage => "cabbage",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Pickup {
    pub s: f64,
    pub d: f64,
    pub kind: PickupKind,
}

#[derive(Clone, Copy, Debug)]
pub enum ObstacleKind {
    Rock {
        r: f64,
        h: f64,
    },
    Bumper {
        r: f64,
    },
    Mine {
        r: f64,
        amp: f64,
        period: f64,
        phase: f64,
    },
    Roller {
        len: f64,
        r: f64,
        angle: f64,
        amp: f64,
        period: f64,
        phase: f64,
        spin: f64,
        spiky: bool,
    },
    Spinner {
        len: f64,
        arms: usize,
        speed: f64,
        phase: f64,
    },
    Pendulum {
        len: f64,
        amp: f64,
        period: f64,
        phase: f64,
        lateral: bool,
    },
    Whirl {
        r: f64,
        strength: f64,
    },
    Boost {
        len: f64,
        w: f64,
        power: f64,
    },
    Geyser {
        r: f64,
        period: f64,
        phase: f64,
        power: f64,
    },
    Duck {
        r: f64,
        amp: f64,
        period: f64,
        phase: f64,
    },
    Fan {
        side: f64,
        len: f64,
        power: f64,
        period: f64,
        on: f64,
        phase: f64,
    },
    Plunger {
        r: f64,
        period: f64,
        phase: f64,
    },
    Foam {
        r: f64,
        drag: f64,
        bubbles: bool,
    },
    Trampoline {
        r: f64,
        power: f64,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct Obstacle {
    pub s: f64,
    pub d: f64,
    pub kind: ObstacleKind,
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub tx: f64,
    pub tz: f64,
    pub s: f64,
    pub w: f64,
    pub wall_h: f64,
    pub flow: f64,
    pub floor: bool,
    pub spike_l: bool,
    pub spike_r: bool,
}

impl Sample {
    fn from_bytes(bytes: [u8; SAMPLE_BYTES]) -> Self {
        let [x, y, z, tx, tz, s, w, wall_h, flow] = std::array::from_fn(|index| {
            let i = index * 4;
            f64::from(f32::from_le_bytes([
                bytes[i],
                bytes[i + 1],
                bytes[i + 2],
                bytes[i + 3],
            ]))
        });
        Self {
            x,
            y,
            z,
            tx,
            tz,
            s,
            w,
            wall_h,
            flow,
            floor: bytes[36] == 1,
            spike_l: bytes[37] == 1,
            spike_r: bytes[38] == 1,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub i: usize,
    pub s: f64,
    pub d: f64,
    pub px: f64,
    pub py: f64,
    pub pz: f64,
    pub tx: f64,
    pub tz: f64,
    pub nx: f64,
    pub nz: f64,
    pub w: f64,
    pub wall_h: f64,
    pub floor: bool,
    pub flow: f64,
    pub spike_l: bool,
    pub spike_r: bool,
    pub slope: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct Arena {
    pub half_l: f64,
    pub half_w: f64,
    pub open: bool,
    pub cx: f64,
    pub cy: f64,
    pub cz: f64,
    pub tx: f64,
    pub tz: f64,
    pub nx: f64,
    pub nz: f64,
}

impl Arena {
    pub fn local(&self, x: f64, z: f64) -> (f64, f64) {
        let x = x - self.cx;
        let z = z - self.cz;
        (x * self.tx + z * self.tz, x * self.nx + z * self.nz)
    }

    pub fn world(&self, along: f64, lateral: f64) -> (f64, f64) {
        (
            self.cx + self.tx * along + self.nx * lateral,
            self.cz + self.tz * along + self.nz * lateral,
        )
    }
}

pub struct Course {
    pub info: CourseInfo,
    pub samples: Vec<Sample>,
    pub length: f64,
    pub checkpoints: Vec<Checkpoint>,
    pub obstacles: Vec<Obstacle>,
    pub pickups: Vec<Pickup>,
}

impl Course {
    pub fn index_at(&self, s: f64) -> usize {
        if s <= self.samples[0].s {
            return 0;
        }
        self.samples
            .partition_point(|sample| sample.s <= s)
            .saturating_sub(1)
            .min(self.samples.len() - 2)
    }

    pub fn frame_at(&self, s: f64, d: f64) -> Frame {
        let index = self.index_at(s);
        let segment_start = self.samples[index].s;
        let segment_length = self.samples[index + 1].s - segment_start;
        let fraction = if segment_length > 1e-6 {
            ((s - segment_start) / segment_length).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let mut frame = self.fill(index, fraction);
        frame.d = d;
        frame.px += frame.nx * d;
        frame.pz += frame.nz * d;
        frame
    }

    pub fn locate(&self, x: f64, z: f64, hint: usize) -> Frame {
        let last = self.samples.len() - 1;
        let mut lo = hint.saturating_sub(30);
        let mut hi = hint.saturating_add(60).min(last);
        let mut closest = None;
        let mut nearest_distance = f64::INFINITY;
        for attempt in 0..6 {
            for (index, sample) in self.samples.iter().enumerate().take(hi + 1).skip(lo) {
                let dx = sample.x - x;
                let dz = sample.z - z;
                let squared = dx * dx + dz * dz;
                if squared < nearest_distance {
                    nearest_distance = squared;
                    closest = Some(index);
                }
            }
            let boundary = (closest == Some(lo) && lo > 0) || (closest == Some(hi) && hi < last);
            if !boundary {
                break;
            }
            (lo, hi) = if attempt == 4 {
                (0, last)
            } else {
                (lo.saturating_sub(200), hi.saturating_add(200).min(last))
            };
        }

        let closest = closest.unwrap_or(0);
        let mut index = closest.min(last - 1);
        let mut fraction = self.project(index, x, z);
        if closest > 0 {
            let previous = closest - 1;
            let projected = self.project(previous, x, z);
            if self.distance_squared(previous, projected, x, z)
                < self.distance_squared(index, fraction, x, z)
            {
                index = previous;
                fraction = projected;
            }
        }
        let mut frame = self.fill(index, fraction);
        frame.d = (x - frame.px) * frame.nx + (z - frame.pz) * frame.nz;
        frame
    }

    pub fn arena(&self) -> Option<Arena> {
        let kind = self.info.arena?;
        let (s0, s1, half_w) = if self.info.id == "arena-sky" {
            (6.0, 34.0, 14.0)
        } else {
            (
                0.0,
                self.length,
                self.samples[self.samples.len() / 2].w / 2.0,
            )
        };
        let frame = self.frame_at((s0 + s1) / 2.0, 0.0);
        Some(Arena {
            half_l: (s1 - s0) / 2.0,
            half_w,
            open: kind == ArenaKind::Open,
            cx: frame.px,
            cy: frame.py,
            cz: frame.pz,
            tx: frame.tx,
            tz: frame.tz,
            nx: frame.nx,
            nz: frame.nz,
        })
    }

    fn project(&self, index: usize, x: f64, z: f64) -> f64 {
        let [a, b] = [self.samples[index], self.samples[index + 1]];
        let dx = b.x - a.x;
        let dz = b.z - a.z;
        let squared = dx * dx + dz * dz;
        if squared < 1e-9 {
            0.0
        } else {
            (((x - a.x) * dx + (z - a.z) * dz) / squared).clamp(0.0, 1.0)
        }
    }

    fn distance_squared(&self, index: usize, fraction: f64, x: f64, z: f64) -> f64 {
        let [a, b] = [self.samples[index], self.samples[index + 1]];
        let dx = x - lerp(a.x, b.x, fraction);
        let dz = z - lerp(a.z, b.z, fraction);
        dx * dx + dz * dz
    }

    fn fill(&self, i: usize, f: f64) -> Frame {
        let [a, b] = [self.samples[i], self.samples[i + 1]];
        let tx = lerp(a.tx, b.tx, f);
        let tz = lerp(a.tz, b.tz, f);
        let norm = tx.hypot(tz);
        let divisor = if norm == 0.0 || norm.is_nan() {
            1.0
        } else {
            norm
        };
        let (tx, tz) = (tx / divisor, tz / divisor);
        let nearest = if f < 0.5 { a } else { b };
        let length = b.s - a.s;
        Frame {
            i,
            s: lerp(a.s, b.s, f),
            d: 0.0,
            px: lerp(a.x, b.x, f),
            py: lerp(a.y, b.y, f),
            pz: lerp(a.z, b.z, f),
            tx,
            tz,
            nx: -tz,
            nz: tx,
            w: lerp(a.w, b.w, f),
            wall_h: lerp(a.wall_h, b.wall_h, f),
            floor: nearest.floor,
            flow: lerp(a.flow, b.flow, f),
            spike_l: nearest.spike_l,
            spike_r: nearest.spike_r,
            slope: if length > 1e-6 {
                (b.y - a.y) / length
            } else {
                0.0
            },
        }
    }
}

fn lerp(a: f64, b: f64, fraction: f64) -> f64 {
    a + (b - a) * fraction
}

#[derive(Debug, Clone)]
pub enum CourseError {
    UnknownCourse(String),
    InvalidAsset(&'static str),
}

impl fmt::Display for CourseError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownCourse(id) => write!(out, "Unknown course: {id}"),
            Self::InvalidAsset(id) => write!(out, "Invalid course data: {id}"),
        }
    }
}

impl std::error::Error for CourseError {}

struct CourseAsset {
    info: CourseInfo,
    first_sample: usize,
    sample_count: usize,
    checkpoints: &'static [Checkpoint],
    obstacles: &'static [Obstacle],
    pickups: &'static [Pickup],
}

include!("data/catalog.rs");

static LOADED: [OnceLock<Result<Course, CourseError>>; COURSE_IDS.len()] =
    [const { OnceLock::new() }; COURSE_IDS.len()];

pub fn load_course(id: &str) -> Result<&'static Course, CourseError> {
    let Some(index) = COURSE_IDS.iter().position(|course_id| *course_id == id) else {
        return Err(CourseError::UnknownCourse(id.to_owned()));
    };
    LOADED[index]
        .get_or_init(|| ASSETS[index].decode())
        .as_ref()
        .map_err(Clone::clone)
}

impl CourseAsset {
    fn decode(&self) -> Result<Course, CourseError> {
        let invalid = CourseError::InvalidAsset(self.info.id);
        if self.sample_count < 2 || self.checkpoints.len() < 2 {
            return Err(invalid);
        }
        let start = self.first_sample * SAMPLE_BYTES;
        let end = start + self.sample_count * SAMPLE_BYTES;
        let geometry = GEOMETRY.get(start..end).ok_or_else(|| invalid.clone())?;
        let samples: Vec<_> = geometry
            .as_chunks()
            .0
            .iter()
            .copied()
            .map(Sample::from_bytes)
            .collect();
        let length = samples.last().ok_or(invalid)?.s;
        Ok(Course {
            info: self.info,
            samples,
            length,
            checkpoints: self.checkpoints.to_vec(),
            obstacles: self.obstacles.to_vec(),
            pickups: self.pickups.to_vec(),
        })
    }
}
