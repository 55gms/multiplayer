//! Per-client digdig world view and incremental snapshot encoding.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;

use indexmap::{IndexMap, map::Entry};

use super::snapshot::{Writer, entity_id, write_entity};
use super::stream::varint;
use super::world::{CENTER, CHUNK, Digger, TILE, VIEW_H, VIEW_W, World, tile_at, view_scale};

const WORLD_ID: u32 = 1;
const VIEW: u32 = entity_id(1, 1);
const ARENA: u32 = entity_id(2, 1);
const ROLE: u32 = entity_id(3, 1);
const SQUAD: u32 = entity_id(4, 1);
const DEATH_SHOW_TICKS: u64 = 40;
const LEADERBOARD: usize = 10;
const MSG_HURT: u32 = 25;
const STATE_RUNNING: u32 = 2;
const STATE_WAITING: u32 = 0;
const GREY: [u8; 3] = [153, 153, 153];
const ZERO_CHUNK: [u8; 512] = [0; 512];

type Tile = (i32, i32);
type ChunkBits = [u8; 512];
type Field = (u32, Vec<u8>);

#[derive(Clone, Copy)]
pub struct ArenaView {
    pub state: u32,
    pub countdown_ms: f64,
    pub needed: u32,
    pub round_ms: Option<f64>,
    pub can_spawn: bool,
    pub won: bool,
}

pub struct SquadMember<'a> {
    /// Only attach a digger here if it belongs to the viewing player's lobby.
    pub digger: Option<&'a Digger>,
    pub face: u8,
    pub nickname: &'a str,
}

pub struct SquadView<'a> {
    pub code: &'a str,
    pub public: bool,
    pub members: [Option<SquadMember<'a>>; 4],
}

pub struct ViewInput<'a> {
    pub me: Option<&'a Digger>,
    pub dead_at: u64,
    pub ack: u32,
    pub ranked: &'a [&'a Digger],
    pub arena: ArenaView,
    pub squad: Option<SquadView<'a>>,
    pub achievement_progress: &'a [u8],
    pub items: &'a [String],
    pub gold: f64,
}

pub struct ViewOutput {
    pub snapshot: Vec<u8>,
    pub hurt: Vec<(u32, Vec<u8>)>,
    /// Drop the saved digger after sending this frame, which still shows its last state.
    pub forget_digger: bool,
}

pub struct View {
    camera: (f64, f64),
    tick: u32,
    known: IndexMap<u32, HashMap<u32, Vec<u8>>>,
    chunks: HashMap<u32, CachedChunk>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            camera: (CENTER, CENTER),
            tick: 0,
            known: IndexMap::new(),
            chunks: HashMap::new(),
        }
    }
}

impl View {
    /// On a lobby change the next snapshot still diffs against the old world.
    pub fn reset_camera(&mut self) {
        self.camera = (CENTER, CENTER);
    }

    pub fn render(
        &mut self,
        world: &World,
        input: ViewInput<'_>,
        mut color_of: impl FnMut(&Digger) -> Option<[u8; 3]>,
    ) -> ViewOutput {
        let mut forget_digger = false;
        if let Some(me) = input.me {
            if me.alive || world.tick.saturating_sub(input.dead_at) < DEATH_SHOW_TICKS {
                self.camera = (me.x, me.y);
            } else {
                forget_digger = true;
            }
        }
        let scale = view_scale(input.me.map_or(0.0, Digger::radius));
        let width = VIEW_W * scale;
        let height = VIEW_H * scale;
        let visible = visible_diggers(
            world,
            self.camera,
            (width, height),
            input.me,
            input.squad.as_ref(),
        );
        let mut entities = IndexMap::new();
        entities.insert(ARENA, arena_entity(world, &input, &mut color_of));
        for digger in &visible {
            entities.insert(digger_entity(digger), digger_fields(digger, &mut color_of));
        }
        if let Some(squad) = &input.squad {
            entities.insert(SQUAD, squad_entity(squad));
        }
        if let Some(me) = input.me.filter(|me| me.alive)
            && input.arena.round_ms.is_some()
        {
            let hider = !me.seeker.unwrap_or(false);
            entities.insert(
                ROLE,
                EntityDraft::new(&[11], vec![(71, vec![u8::from(hider)])]),
            );
        }
        entities.insert(VIEW, camera_entity(self.camera, &input));

        let reveal = reveal_terrain(world, input.me, input.squad.as_ref(), width, height);
        let chunk_size = TILE * f64::from(CHUNK);
        let (x, y) = self.camera;
        let min_x = (((x - width - 200.0) / chunk_size).floor() as i32).max(0);
        let max_x = ((x + width + 200.0) / chunk_size).floor() as i32;
        let min_y = (((y - height - 200.0) / chunk_size).floor() as i32).max(0);
        let max_y = ((y + height + 200.0) / chunk_size).floor() as i32;
        for cy in min_y..=max_y {
            for cx in min_x..=max_x {
                let id = chunk_entity(cx, cy);
                let position = (cx, cy);
                let mut entity =
                    EntityDraft::new(&[6], vec![(32, varint(cx as u32)), (33, varint(cy as u32))]);
                entity.chunk = Some(ChunkView {
                    dug: world
                        .arena
                        .chunks
                        .get(&position)
                        .map_or(&ZERO_CHUNK, |chunk| &chunk.dug),
                    revealed: reveal.get(&position).unwrap_or(&ZERO_CHUNK),
                });
                entities.insert(id, entity);
            }
        }

        let snapshot = self.encode_snapshot(input.ack, entities);
        let hurt = visible
            .into_iter()
            .filter_map(|digger| {
                let id = digger_entity(digger);
                if digger.hurt_pulse == 0 || !self.known.contains_key(&id) {
                    return None;
                }
                let mut payload = Writer::new();
                payload.id(id).u8(digger.hurt_pulse);
                Some((MSG_HURT, payload.done()))
            })
            .collect();
        ViewOutput {
            snapshot,
            hurt,
            forget_digger,
        }
    }

    fn encode_snapshot(&mut self, ack: u32, entities: IndexMap<u32, EntityDraft<'_>>) -> Vec<u8> {
        let mut writer = Writer::new();
        self.tick = self.tick.wrapping_add(1);
        writer
            .varint(WORLD_ID)
            .varint(self.tick)
            .varint(ack)
            .varint(0);

        let deleted: Vec<_> = self
            .known
            .keys()
            .copied()
            .filter(|id| !entities.contains_key(id))
            .collect();
        writer.varint(deleted.len() as u32).u16(0);
        for id in deleted {
            writer.id(id);
            self.known.shift_remove(&id);
            self.chunks.remove(&id);
        }

        writer.u16(0);
        for (id, entity) in entities {
            let (is_new, known_fields) = match self.known.entry(id) {
                Entry::Vacant(entry) => (true, entry.insert(HashMap::new())),
                Entry::Occupied(entry) => (false, entry.into_mut()),
            };
            let mut changes = Vec::new();
            for (index, bytes) in entity.fields {
                if known_fields.get(&index) != Some(&bytes) {
                    known_fields.insert(index, bytes.clone());
                    changes.push((index, bytes));
                }
            }
            if let Some(chunk) = entity.chunk
                && let Some(bytes) = self.chunks.entry(id).or_default().update(chunk)
            {
                changes.push((31, bytes));
            }
            if is_new || !changes.is_empty() {
                changes.sort_by_key(|(index, _)| *index);
                let components = is_new.then_some(entity.components);
                write_entity(&mut writer, id, components, &changes, 0);
            }
        }
        writer.u32(0).varint(0).bytes(&[0; 3]);
        writer.done()
    }
}

struct EntityDraft<'a> {
    components: &'static [u8],
    fields: Vec<Field>,
    chunk: Option<ChunkView<'a>>,
}

impl EntityDraft<'_> {
    fn new(components: &'static [u8], fields: Vec<Field>) -> Self {
        Self {
            components,
            fields,
            chunk: None,
        }
    }
}

struct ChunkView<'a> {
    dug: &'a ChunkBits,
    revealed: &'a ChunkBits,
}

struct CachedChunk {
    dug: ChunkBits,
    revealed: ChunkBits,
}

impl Default for CachedChunk {
    fn default() -> Self {
        Self {
            dug: ZERO_CHUNK,
            revealed: ZERO_CHUNK,
        }
    }
}

impl CachedChunk {
    fn update(&mut self, view: ChunkView<'_>) -> Option<Vec<u8>> {
        let mut writer = Writer::new();
        let mut previous = 0;
        for (offset, cached, current) in [
            (0, &mut self.dug, view.dug),
            (3060, &mut self.revealed, view.revealed),
        ] {
            for (index, (cached, &current)) in cached.iter_mut().zip(current).enumerate() {
                if *cached != current {
                    let position = offset + index as u32 + 1;
                    writer.varint((position - previous) ^ 1).u8(current);
                    previous = position;
                    *cached = current;
                }
            }
        }
        if previous == 0 {
            return None;
        }
        writer.varint(1);
        Some(writer.done())
    }
}

pub fn digger_entity(digger: &Digger) -> u32 {
    entity_id(100 + digger.id % 20_000, 1 + (digger.id / 20_000) % 65_000)
}

fn chunk_entity(cx: i32, cy: i32) -> u32 {
    entity_id((30_000 + cy * 135 + cx) as u32, 1)
}

/// Ties stay in the world's insertion order, as in the original leaderboard.
pub fn ranked(world: &World) -> Vec<&Digger> {
    let mut ranked: Vec<_> = world.diggers.values().collect();
    ranked.sort_by_cached_key(|digger| Reverse(digger.shown_score()));
    ranked
}

fn visible_diggers<'a>(
    world: &'a World,
    (x, y): (f64, f64),
    (width, height): (f64, f64),
    me: Option<&'a Digger>,
    squad: Option<&SquadView<'a>>,
) -> Vec<&'a Digger> {
    let mut visible: Vec<_> = world
        .diggers
        .values()
        .filter(|digger| {
            let radius = digger.radius();
            (digger.x - x).abs() < width + radius && (digger.y - y).abs() < height + radius
        })
        .collect();
    if let Some(me) = me.filter(|me| !me.alive)
        && !visible.iter().any(|digger| digger.id == me.id)
    {
        visible.push(me);
    }
    for teammate in playing_squad(squad) {
        if !visible.iter().any(|digger| digger.id == teammate.id) {
            visible.push(teammate);
        }
    }
    visible
}

fn playing_squad<'a>(squad: Option<&SquadView<'a>>) -> impl Iterator<Item = &'a Digger> {
    squad
        .into_iter()
        .flat_map(|squad| &squad.members)
        .filter_map(|slot| slot.as_ref()?.digger.filter(|digger| digger.alive))
}

fn encoded(write: impl FnOnce(&mut Writer)) -> Vec<u8> {
    let mut writer = Writer::new();
    write(&mut writer);
    writer.done()
}

fn sparse<T>(
    entries: impl IntoIterator<Item = T>,
    mut write: impl FnMut(&mut Writer, T),
) -> Vec<u8> {
    encoded(|writer| {
        // Each element advances the sparse index by exactly one.
        for item in entries {
            writer.varint(0);
            write(writer, item);
        }
        writer.varint(1);
    })
}

fn string_list(items: &[String]) -> Vec<u8> {
    encoded(|writer| {
        writer.varint(items.len() as u32);
        if !items.is_empty() {
            writer.bytes(&sparse(items, |writer, item| {
                writer.string(item);
            }));
        }
    })
}

fn float(value: f64) -> Vec<u8> {
    encoded(|writer| {
        writer.f32(value as f32);
    })
}

fn double(value: f64) -> Vec<u8> {
    encoded(|writer| {
        writer.f64(value);
    })
}

fn round_js(value: f64) -> f64 {
    let below = value.floor();
    below + f64::from(u8::from(value - below >= 0.5))
}

fn coordinates(value: f64) -> Vec<u8> {
    encoded(|writer| {
        writer.zigzag(round_js(value * 4.0) as i32);
    })
}

fn reference(id: u32) -> Vec<u8> {
    encoded(|writer| {
        writer.id(id);
    })
}

fn cstring(text: &str) -> Vec<u8> {
    encoded(|writer| {
        writer.string(text);
    })
}

fn arena_entity<'a>(
    world: &World,
    input: &ViewInput<'_>,
    color_of: &mut impl FnMut(&Digger) -> Option<[u8; 3]>,
) -> EntityDraft<'a> {
    let arena = input.arena;
    let state =
        if arena.state == STATE_RUNNING && !input.me.is_some_and(|me| me.alive) && !arena.can_spawn
        {
            STATE_WAITING
        } else {
            arena.state
        };
    let top = &input.ranked[..input.ranked.len().min(LEADERBOARD)];
    let mut fields = vec![
        (9, vec![top.len() as u8]),
        (11, vec![world.arena.flags]),
        (12, float(world.arena.radius * 2.0)),
        (13, float(CENTER)),
        (15, float(CENTER)),
        (16, varint(input.ranked.len() as u32)),
        (17, varint(state)),
        (
            18,
            sparse(top.iter().copied(), |writer, digger| {
                let color = if input.me.is_some_and(|me| me.id == digger.id)
                    && digger.team.unwrap_or(0) == 0
                {
                    [255, 214, 64]
                } else {
                    color_of(digger).unwrap_or([150, 150, 150])
                };
                writer.bytes(&color);
            }),
        ),
        (
            20,
            sparse(top.iter().copied(), |writer, digger| {
                writer.string(&digger.name);
            }),
        ),
        (21, float(arena.countdown_ms)),
        (24, varint(arena.needed)),
        (
            22,
            sparse(top.iter().copied(), |writer, digger| {
                writer.id(digger_entity(digger));
            }),
        ),
        (25, float(1.0)),
        (27, varint(world.arena.seed)),
        (
            28,
            sparse(top.iter().copied(), |writer, digger| {
                writer.varint(digger.shown_score());
            }),
        ),
    ];
    if let Some(round_ms) = arena.round_ms {
        fields.push((19, float(round_ms)));
    }
    EntityDraft::new(&[4, 12], fields)
}

fn digger_fields<'a>(
    digger: &Digger,
    color_of: &mut impl FnMut(&Digger) -> Option<[u8; 3]>,
) -> EntityDraft<'a> {
    let angle = round_js(((digger.angle % TAU + TAU) / TAU) * 65_536.0) as i32 as u16;
    let health = if digger.alive {
        digger.health.max(0.001)
    } else {
        0.0
    };
    let skins = sparse(digger.skins, |writer, value| {
        writer.u8(value);
    });
    EntityDraft::new(
        &[0, 1, 2, 3, 7, 10],
        vec![
            (1, coordinates(digger.x)),
            (2, coordinates(digger.y)),
            (3, angle.to_le_bytes().to_vec()),
            (4, float(1.0)),
            (5, float(health)),
            (6, float(1.0)),
            (8, float(digger.radius())),
            (34, cstring(&digger.name)),
            (66, color_of(digger).unwrap_or(GREY).to_vec()),
            (68, skins),
            (69, float(f64::from(digger.shown_score()))),
        ],
    )
}

fn squad_entity<'a>(squad: &SquadView<'_>) -> EntityDraft<'a> {
    let slots = &squad.members;
    EntityDraft::new(
        &[9],
        vec![
            (
                56,
                sparse(slots, |writer, slot| {
                    let status = slot.as_ref().map_or(0, |member| {
                        if member.digger.is_some_and(|digger| digger.alive) {
                            2
                        } else {
                            1
                        }
                    });
                    writer.u8(status);
                }),
            ),
            (57, cstring(squad.code)),
            (
                59,
                sparse(slots, |writer, slot| {
                    writer.u8(slot.as_ref().map_or(0, |member| member.face));
                }),
            ),
            (
                60,
                sparse(slots, |writer, slot| {
                    let name = slot
                        .as_ref()
                        .map_or("", |member| nonempty_name(member.nickname));
                    writer.string(name);
                }),
            ),
            (
                61,
                sparse(slots, |writer, slot| {
                    let id = slot
                        .as_ref()
                        .and_then(|member| member.digger)
                        .filter(|digger| digger.alive)
                        .map_or(0, digger_entity);
                    writer.id(id);
                }),
            ),
            (63, vec![u8::from(squad.public)]),
        ],
    )
}

fn nonempty_name(name: &str) -> &str {
    if name.is_empty() { "Unnamed" } else { name }
}

fn camera_entity<'a>((x, y): (f64, f64), input: &ViewInput<'_>) -> EntityDraft<'a> {
    let view_flags = 2 | 4 | if input.arena.won { 8 } else { 0 };
    let mut fields = vec![
        (35, vec![view_flags]),
        (37, coordinates(x)),
        (
            43,
            sparse(input.achievement_progress, |writer, &value| {
                writer.u8(value);
            }),
        ),
        (44, string_list(input.items)),
        (47, coordinates(y)),
        (51, double(input.gold)),
    ];
    if let Some(me) = input.me {
        fields.extend([
            (38, varint(me.kills)),
            (41, float(f64::from(me.gold) + f64::from(me.bonus_gold))),
            (49, double(me.spawned_at as f64)),
            (52, double(me.died_at.unwrap_or(me.spawned_at) as f64)),
            (53, reference(digger_entity(me))),
            (55, float(f64::from(me.max_score.max(me.shown_score())))),
        ]);
    } else {
        fields.push((53, reference(0)));
    }
    EntityDraft::new(&[8], fields)
}

fn mark_tile(out: &mut HashMap<Tile, ChunkBits>, x: i32, y: i32) {
    if x < 0 || y < 0 {
        return;
    }
    let bits = out.entry((x >> 6, y >> 6)).or_insert(ZERO_CHUNK);
    let bit = (((y & 63) * CHUNK) + (x & 63)) as usize;
    bits[bit >> 3] |= 1 << (bit & 7);
}

fn mark_disc(out: &mut HashMap<Tile, ChunkBits>, digger: &Digger) {
    let (x, y) = (tile_at(digger.x), tile_at(digger.y));
    let radius = (digger.radius() / TILE).ceil() as i32 + digger.vision();
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            if dx * dx + dy * dy <= radius * radius {
                mark_tile(out, x + dx, y + dy);
            }
        }
    }
}

fn reveal_terrain(
    world: &World,
    me: Option<&Digger>,
    squad: Option<&SquadView<'_>>,
    width: f64,
    height: f64,
) -> HashMap<Tile, ChunkBits> {
    let mut out = HashMap::new();
    for digger in playing_squad(squad).filter(|digger| !me.is_some_and(|me| me.id == digger.id)) {
        mark_disc(&mut out, digger);
    }
    let Some(me) = me else {
        return out;
    };
    mark_disc(&mut out, me);
    let center = (tile_at(me.x), tile_at(me.y));
    let max_x = (width / TILE).ceil() as i32;
    let max_y = (height / TILE).ceil() as i32;
    let budget = (12_000.0 * (width / VIEW_W).powi(2)).min(60_000.0);
    let mut seen = HashSet::from([center]);
    let mut stack = vec![center];

    // Follow dug tiles and reveal the walls immediately around them.
    const NEIGHBORS: [Tile; 8] = [
        (1, 0),
        (-1, 0),
        (0, 1),
        (0, -1),
        (1, 1),
        (-1, -1),
        (1, -1),
        (-1, 1),
    ];
    while (seen.len() as f64) < budget
        && let Some((x, y)) = stack.pop()
    {
        for (dx, dy) in NEIGHBORS {
            let nx = x + dx;
            let ny = y + dy;
            if (nx - center.0).abs() > max_x
                || (ny - center.1).abs() > max_y
                || !seen.insert((nx, ny))
            {
                continue;
            }
            mark_tile(&mut out, nx, ny);
            if world.arena.is_dug(nx, ny) {
                stack.push((nx, ny));
            }
        }
    }
    out
}
