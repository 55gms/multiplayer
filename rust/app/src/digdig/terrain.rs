//! DigDig tile material and the bit-packed maze used by maze lobbies.

use std::f64::consts::{PI, TAU};

#[path = "../../../noise-rs/src/sampler.rs"]
mod sampler;

const ORE_THRESHOLD: f64 = 0.62;
const NO_BIG_VEINS: u8 = 1;
const NO_ROCK_PATCHES: u8 = 2;
const NO_MATERIAL_2: u8 = 4;
const NO_MATERIAL_9: u8 = 8;
pub const FLAG_MAZE: u8 = 16;

const MAZE_WIDTH: i32 = 1080;
const TILES_PER_CELL: i32 = 8;
const MINSTD_MODULUS: u32 = 2_147_483_647;

pub struct Terrain {
    seed: u8,
    flags: u8,
    maze: Option<Maze>,
}

impl Terrain {
    pub fn new(seed: u32, flags: u8) -> Self {
        Self {
            seed: seed as u8,
            flags,
            maze: (flags & FLAG_MAZE != 0).then(|| Maze::generate(seed)),
        }
    }

    pub fn material(&self, x: i32, y: i32) -> u8 {
        if self.maze.as_ref().is_some_and(|maze| !maze.open(x, y)) {
            return 5;
        }

        let x = f64::from(x);
        let y = f64::from(y);
        let seed = usize::from(self.seed);
        let noise = |scale: f64, z| {
            f64::from(sampler::sample(
                (x * scale) as f32,
                (y * scale) as f32,
                z,
                |index| (index + seed) & 255,
            ))
        };
        if self.flags & NO_BIG_VEINS == 0 {
            let vein = noise(0.01, 10.0);
            if vein > 0.75 {
                return 8;
            }
            if vein > 0.6 {
                return 5;
            }
        }
        if self.flags & NO_ROCK_PATCHES == 0 && noise(0.1, 0.0) > 0.0 && noise(0.01, 2.0) > 0.5 {
            return 8;
        }
        if noise(0.05, 4.0) > 0.0 && noise(0.015, 6.0) > 0.47 {
            return 7;
        }
        if self.flags & NO_MATERIAL_2 == 0
            && (noise(0.03, 8.0) > ORE_THRESHOLD || noise(0.03, 16.0) > ORE_THRESHOLD)
        {
            return 2;
        }
        if noise(0.03, 12.0) > ORE_THRESHOLD {
            return 6;
        }
        if self.flags & NO_MATERIAL_9 == 0 && noise(0.01, 14.0) > 0.5 {
            return 9;
        }
        if noise(0.03, 18.0) > ORE_THRESHOLD {
            return 1;
        }

        let curve = ((x * 0.001).cos() * -0.5 + 0.5) as f32;
        let mut fractional_y = ((y / 1000.0) % 1.0) as f32;
        if curve < 0.5 && f64::from(fractional_y) > 0.9 {
            fractional_y -= 1.0;
        }
        if f64::from((curve - fractional_y).abs()) < 0.005 {
            7
        } else {
            3
        }
    }
}

struct Maze {
    cells: Box<[u8]>,
}

impl Maze {
    fn generate(seed: u32) -> Self {
        let mut maze = Self {
            cells: vec![0; (MAZE_WIDTH * MAZE_WIDTH / 8) as usize].into_boxed_slice(),
        };
        let mut state = if seed == 0 { 1 } else { seed % MINSTD_MODULUS };
        let mut next = || {
            state = (u64::from(state) * 48_271 % u64::from(MINSTD_MODULUS)) as u32;
            state
        };
        let unit = |value| f64::from(value) / f64::from(MINSTD_MODULUS);

        for _ in 0..150 {
            let heading = unit(next()) * 2.0 * PI;
            let turn_rate = unit(next());
            let turn_side = next();
            let mut x = unit(next()) * f64::from(MAZE_WIDTH);
            let mut y = unit(next()) * f64::from(MAZE_WIDTH);
            let starting_angle = unit(next());
            let mut angle = (starting_angle + starting_angle) * PI;
            let turn = (1.0 - turn_rate) * 0.001 + turn_rate * 0.005;
            let drift = if turn_side & 1 == 1 { turn } else { -turn };

            let mut radius = 7.5;
            while radius > 0.125 {
                angle += drift;
                maze.carve(x as f32, y as f32, radius as f32);
                let direction = (angle % TAU).sin() * 2.199_114_857_512_855 + heading;
                y += radius * direction.sin() * 0.05;
                x += radius * direction.cos() * 0.05;
                radius -= 0.0025;
            }
        }
        maze
    }

    fn carve(&mut self, x: f32, y: f32, radius: f32) {
        // The sample positions are rounded to f32. Their distances from the
        // center are then calculated in f64, as in the original maze code.
        let radius_squared = f64::from(radius) * f64::from(radius);
        let mut sample_x = (x - radius) - 1.0;
        let end_x = (radius + x) + 1.0;
        let start_y = (y - radius) - 1.0;
        let end_y = (radius + y) + 1.0;
        while sample_x < end_x {
            let col = sample_x as i32;
            if (0..MAZE_WIDTH).contains(&col) {
                let dx = f64::from(x) - f64::from(sample_x);
                let mut sample_y = start_y;
                while sample_y < end_y {
                    let dy = f64::from(y) - f64::from(sample_y);
                    let row = sample_y as i32;
                    if dx * dx + dy * dy <= radius_squared && (0..MAZE_WIDTH).contains(&row) {
                        let cell = (row * MAZE_WIDTH + col) as usize;
                        self.cells[cell >> 3] |= 1 << (cell & 7);
                    }
                    sample_y += 1.0;
                }
            }
            sample_x += 1.0;
        }
    }

    fn open(&self, tile_x: i32, tile_y: i32) -> bool {
        let col = (tile_x / TILES_PER_CELL).min(MAZE_WIDTH - 1);
        let row = (tile_y / TILES_PER_CELL).min(MAZE_WIDTH - 1);
        let cell = row.wrapping_mul(MAZE_WIDTH).wrapping_add(col);
        self.cells
            .get((cell >> 3) as usize)
            .is_some_and(|byte| byte & (1 << (cell & 7)) != 0)
    }
}
