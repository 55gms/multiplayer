//! MemoryPack fields and envelopes used by the Kart Bros session server.

pub(super) const PING: u32 = id("ping");
pub(super) const PROTOCOL_HELLO: u32 = id("protocol_hello");
pub(super) const CLIENT_CAPABILITIES: u32 = id("client_capabilities");
pub(super) const CREATE_SESSION: u32 = id("create_session");
pub(super) const JOIN_SESSION: u32 = id("join_session");
pub(super) const RESUME_SESSION: u32 = id("resume_session");
pub(super) const LEAVE_SESSION: u32 = id("leave_session");
pub(super) const SET_MEMBER_ROLE: u32 = id("set_member_role");
pub(super) const MEMBER_AWAY_REPORT: u32 = id("member_away_report");
pub(super) const HOST_TRANSFER_REQUEST: u32 = id("host_transfer_request");
pub(super) const HOST_CLAIM: u32 = id("host_claim");
pub(super) const RACE_START_ROSTER: u32 = id("race_start_roster");
pub(super) const PLAYER_FINISHED: u32 = id("player_finished");
pub(super) const RACE_ORDER_RESPONSE: u32 = id("race_order_response");
pub(super) const REMATCH_READY: u32 = id("rematch_ready");
pub(super) const RACE_COUNTDOWN_START: u32 = id("race_countdown_start");
pub(super) const REMATCH_TRIGGERED: u32 = id("rematch_triggered");

pub(super) const fn id(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut hash = 0x811c9dc5_u32;
    let mut index = 0;
    while index < bytes.len() {
        hash = (hash ^ bytes[index] as u32).wrapping_mul(16_777_619);
        index += 1;
    }
    hash
}

#[derive(Debug)]
pub(super) enum PacketError {
    Short,
    FrameTooLong,
}

impl std::fmt::Display for PacketError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Short => f.write_str("short message"),
            Self::FrameTooLong => f.write_str("frame too long"),
        }
    }
}

pub(super) type Result<T> = std::result::Result<T, PacketError>;

// Keep UTF-16 units until encoding to preserve JS's length and truncation,
// including a surrogate split at a display name's length limit.
#[derive(Clone, Default)]
pub(super) struct Text(Vec<u16>);

impl Text {
    pub(super) fn clean(mut self, max: usize) -> Self {
        self.0.retain(|&unit| unit > 31 && unit != 127);
        self.0.truncate(max);
        self
    }

    pub(super) fn fallback(self, value: &str) -> Self {
        if self.0.is_empty() {
            Self::from(value)
        } else {
            self
        }
    }

    pub(super) fn uppercase(&self) -> String {
        String::from_utf16_lossy(&self.0).to_uppercase()
    }
}

impl From<&str> for Text {
    fn from(value: &str) -> Self {
        Self(value.encode_utf16().collect())
    }
}

pub(super) fn message_id(frame: &[u8]) -> Result<u32> {
    let Some(bytes) = frame.get(1..5) else {
        return Err(PacketError::Short);
    };
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

pub(super) fn byte(payload: &[u8]) -> Result<u8> {
    payload.first().copied().ok_or(PacketError::Short)
}

pub(super) fn finisher(payload: &[u8]) -> Result<u8> {
    // The unmanaged struct aligns its double to offset 8 and occupies 16 bytes.
    if payload.len() < 16 {
        return Err(PacketError::Short);
    }
    Ok(payload[0])
}

pub(super) struct Fields<'a> {
    rest: &'a [u8],
    count: u8,
}

impl<'a> Fields<'a> {
    pub(super) fn new(payload: &'a [u8]) -> Result<Self> {
        let (count, rest) = payload.split_first().ok_or(PacketError::Short)?;
        Ok(Self {
            rest,
            count: *count,
        })
    }

    fn read<T>(&mut self, field: impl FnOnce(&mut Self) -> Result<T>) -> Result<Option<T>> {
        if self.count == 0 {
            return Ok(None);
        }
        self.count -= 1;
        field(self).map(Some)
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let (bytes, rest) = self
            .rest
            .split_at_checked(count)
            .ok_or(PacketError::Short)?;
        self.rest = rest;
        Ok(bytes)
    }

    fn primitive<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| PacketError::Short)
    }

    fn length(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.primitive()?))
    }

    pub(super) fn text(&mut self) -> Result<Option<Text>> {
        self.read(|fields| {
            let length = fields.length()?;
            match length {
                -1 => Ok(None),
                0 => Ok(Some(Text::default())),
                len if len < 0 => {
                    fields.length()?; // The UTF-16 code unit count accompanying UTF-8.
                    let utf8 = fields.take(!len as usize)?;
                    Ok(Some(Text(
                        String::from_utf8_lossy(utf8).encode_utf16().collect(),
                    )))
                }
                len => {
                    let utf16 = fields.take(len as usize * 2)?;
                    Ok(Some(Text(
                        utf16
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .copied()
                            .map(u16::from_le_bytes)
                            .collect(),
                    )))
                }
            }
        })
        .map(Option::flatten)
    }

    pub(super) fn bytes(&mut self) -> Result<&'a [u8]> {
        Ok(self
            .read(|fields| {
                let count = fields.length()?;
                if count == -1 {
                    return Ok(&[][..]);
                }
                fields.take(usize::try_from(count).map_err(|_| PacketError::Short)?)
            })?
            .unwrap_or_default())
    }

    pub(super) fn int(&mut self) -> Result<i32> {
        Ok(self.read(Self::length)?.unwrap_or_default())
    }

    pub(super) fn float(&mut self) -> Result<f32> {
        Ok(self
            .read(|fields| Ok(f32::from_le_bytes(fields.primitive()?)))?
            .unwrap_or_default())
    }

    pub(super) fn skip_double(&mut self) -> Result<()> {
        self.read(|fields| fields.take(8))?;
        Ok(())
    }
}

pub(super) struct Frame(Vec<u8>);

impl Frame {
    fn header(kind: u8, name: &str) -> Self {
        let mut frame = Self(vec![kind]);
        frame.uint(id(name));
        frame
    }

    pub(super) fn server(name: &str) -> Self {
        Self::header(2, name)
    }

    pub(super) fn client(name: &str) -> Self {
        Self::header(1, name)
    }

    // MemoryPack unmanaged structs with no fields still occupy one byte.
    pub(super) fn empty(name: &str) -> Vec<u8> {
        let mut frame = Self::server(name);
        frame.byte(0);
        frame.finish()
    }

    pub(super) fn raw(&mut self, bytes: &[u8]) -> &mut Self {
        self.0.extend_from_slice(bytes);
        self
    }

    pub(super) fn byte(&mut self, value: u8) -> &mut Self {
        self.0.push(value);
        self
    }

    pub(super) fn flag(&mut self, value: bool) -> &mut Self {
        self.byte(u8::from(value))
    }

    pub(super) fn int(&mut self, value: i32) -> &mut Self {
        self.raw(&value.to_le_bytes())
    }

    pub(super) fn uint(&mut self, value: u32) -> &mut Self {
        self.raw(&value.to_le_bytes())
    }

    pub(super) fn float(&mut self, value: f32) -> &mut Self {
        let bits = if value.is_nan() {
            value.to_bits() | 0x0040_0000
        } else {
            value.to_bits()
        };
        self.uint(bits)
    }

    pub(super) fn double(&mut self, value: f64) -> &mut Self {
        self.raw(&value.to_le_bytes())
    }

    pub(super) fn text(&mut self, value: Option<&Text>) -> &mut Self {
        let Some(Text(units)) = value else {
            return self.int(-1);
        };
        if units.is_empty() {
            return self.int(0);
        }
        let value = String::from_utf16_lossy(units);
        self.int(!(value.len() as i32))
            .int(units.len() as i32)
            .raw(value.as_bytes())
    }

    pub(super) fn string(&mut self, value: &str) -> &mut Self {
        self.text(Some(&Text::from(value)))
    }

    pub(super) fn bytes(&mut self, bytes: &[u8]) -> &mut Self {
        self.int(bytes.len() as i32).raw(bytes)
    }

    pub(super) fn finish(self) -> Vec<u8> {
        self.0
    }
}

pub(super) fn sequenced(sequence: u32, frame: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(5 + frame.len());
    packet.push(6);
    packet.extend_from_slice(&sequence.to_le_bytes());
    packet.extend_from_slice(frame);
    packet
}

pub(super) fn relayed(sender: u8, epoch: u32, frame: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(3 + frame.len());
    packet.extend_from_slice(&[5, sender, epoch as u8]);
    packet.extend_from_slice(frame);
    packet
}

pub(super) fn pack(frames: &[&[u8]]) -> Result<Vec<u8>> {
    let size = frames.iter().map(|frame| frame.len() + 2).sum();
    let mut packet = Vec::with_capacity(size);
    for frame in frames {
        let len = u16::try_from(frame.len()).map_err(|_| PacketError::FrameTooLong)?;
        packet.extend_from_slice(&len.to_le_bytes());
        packet.extend_from_slice(frame);
    }
    Ok(packet)
}
