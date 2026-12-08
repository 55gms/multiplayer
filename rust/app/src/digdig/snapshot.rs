//! Binary snapshot encoding for digdig clients.

use super::stream::write_varint;

#[derive(Default)]
pub struct Writer(Vec<u8>);

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bytes(&mut self, bytes: &[u8]) -> &mut Self {
        self.0.extend_from_slice(bytes);
        self
    }

    pub fn u8(&mut self, value: u8) -> &mut Self {
        self.0.push(value);
        self
    }

    pub fn u16(&mut self, value: u16) -> &mut Self {
        self.bytes(&value.to_le_bytes())
    }

    pub fn u32(&mut self, value: u32) -> &mut Self {
        self.bytes(&value.to_le_bytes())
    }

    pub fn f32(&mut self, value: f32) -> &mut Self {
        self.bytes(&value.to_le_bytes())
    }

    pub fn f64(&mut self, value: f64) -> &mut Self {
        self.bytes(&value.to_le_bytes())
    }

    pub fn varint(&mut self, value: u32) -> &mut Self {
        write_varint(&mut self.0, value);
        self
    }

    pub fn zigzag(&mut self, value: i32) -> &mut Self {
        self.varint(((value << 1) ^ (value >> 31)) as u32)
    }

    pub fn string(&mut self, value: &str) -> &mut Self {
        self.bytes(value.as_bytes()).u8(0)
    }

    /// Entity IDs encode the generation in the high half in memory and the low half on the wire.
    pub fn id(&mut self, id: u32) -> &mut Self {
        self.u32(id.rotate_left(16))
    }

    pub fn done(self) -> Vec<u8> {
        self.0
    }
}

pub const fn entity_id(index: u32, generation: u32) -> u32 {
    (generation << 16) | index
}

pub const FLAG_COMPONENT_MASK: u8 = 64;
pub const FLAG_NO_COMPONENTS: u8 = 32;

/// Writes fields in the supplied order. Callers building entity updates
/// sort by field index before encoding the deltas.
pub fn write_entity(
    writer: &mut Writer,
    id: u32,
    components: Option<&[u8]>,
    fields: &[(u32, Vec<u8>)],
    extra_flags: u8,
) {
    writer.id(id);
    if let Some(components) = components {
        writer.u8((extra_flags | FLAG_COMPONENT_MASK) ^ 18);
        let mask = components.iter().fold(0_u32, |mask, &index| {
            mask | 1_u32.wrapping_shl(u32::from(index))
        });
        writer.u16(mask as u16);
    } else {
        writer.u8((extra_flags | FLAG_NO_COMPONENTS) ^ 18);
    }

    let mut previous = 0;
    for (index, bytes) in fields {
        writer.varint(index.wrapping_sub(previous) ^ 1).bytes(bytes);
        previous = *index;
    }
    writer.varint(1);
}
