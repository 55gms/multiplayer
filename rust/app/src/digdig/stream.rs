//! Reliable message stream inside digdig type-1 packets.

pub const STREAM_MASK: [u8; 256] = [
    32, 3, 233, 163, 177, 114, 240, 119, 30, 29, 61, 191, 92, 78, 179, 42, 225, 18, 217, 166, 153,
    194, 98, 86, 246, 68, 190, 210, 104, 181, 4, 38, 147, 244, 113, 153, 10, 127, 179, 1, 210, 54,
    222, 182, 14, 159, 49, 68, 143, 71, 0, 158, 185, 161, 31, 221, 241, 111, 230, 118, 39, 20, 98,
    93, 77, 80, 241, 161, 125, 236, 197, 0, 25, 187, 45, 134, 176, 65, 33, 98, 243, 246, 86, 181,
    191, 124, 62, 98, 85, 109, 133, 157, 151, 98, 7, 65, 230, 155, 145, 125, 120, 134, 111, 193,
    65, 117, 140, 162, 179, 111, 80, 64, 249, 210, 146, 164, 197, 22, 182, 236, 7, 17, 202, 222,
    182, 195, 146, 140, 50, 36, 161, 156, 160, 235, 208, 8, 89, 158, 0, 253, 116, 222, 136, 101,
    153, 164, 219, 43, 246, 118, 114, 175, 81, 2, 248, 146, 239, 62, 122, 43, 160, 22, 57, 201, 39,
    112, 85, 59, 176, 160, 139, 236, 137, 216, 64, 220, 215, 104, 105, 18, 245, 73, 171, 46, 169,
    10, 100, 241, 62, 151, 60, 105, 165, 117, 220, 187, 137, 107, 61, 249, 251, 69, 153, 253, 106,
    93, 162, 173, 100, 149, 148, 156, 253, 244, 123, 30, 211, 104, 215, 64, 67, 81, 44, 13, 59, 97,
    255, 46, 11, 108, 51, 0, 187, 82, 255, 70, 33, 25, 110, 77, 114, 117, 226, 205, 41, 81, 49,
    198, 117, 34, 251, 245, 16, 80, 147, 185,
];

pub fn mask_stream(stream: &mut [u8]) {
    for (byte, mask) in stream.iter_mut().zip(STREAM_MASK.into_iter().cycle()) {
        *byte ^= mask;
    }
}

/// The client's first body byte is not masked.
pub fn unmask_client(body: &[u8]) -> Vec<u8> {
    let mut decoded = body.to_vec();
    if let Some((_, stream)) = decoded.split_first_mut() {
        mask_stream(stream);
    }
    decoded
}

pub fn write_varint(out: &mut Vec<u8>, mut value: u32) {
    while value >= 128 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub fn varint(value: u32) -> Vec<u8> {
    let mut out = Vec::new();
    write_varint(&mut out, value);
    out
}

/// Truncated varints return the bits present and consume as much as possible.
pub fn read_varint(buf: &[u8], mut pos: usize) -> (u32, usize) {
    let mut value = 0;
    for shift in [0, 7, 14, 21, 28] {
        let Some(&byte) = buf.get(pos) else {
            break;
        };
        pos += 1;
        value |= u32::from(byte & 127) << shift;
        if byte < 128 {
            break;
        }
    }
    (value, pos)
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn varint(&mut self) -> u32 {
        let (value, pos) = read_varint(self.buf, self.pos);
        self.pos = pos;
        value
    }

    fn byte(&mut self) -> Option<u8> {
        let value = self.buf.get(self.pos).copied();
        self.pos += 1;
        value
    }

    fn cstring(&mut self) -> Option<String> {
        let bytes = self.buf.get(self.pos..).unwrap_or_default();
        let Some(end) = bytes.iter().position(|&byte| byte == 0) else {
            self.pos = self.buf.len();
            return None;
        };
        self.pos += end + 1;
        Some(String::from_utf8_lossy(&bytes[..end]).into_owned())
    }

    fn login_expiration(&mut self) -> f64 {
        let expires = self
            .buf
            .get(self.pos..self.pos + 8)
            .and_then(|bytes| bytes.try_into().ok())
            .map(f64::from_le_bytes)
            .unwrap_or_default();
        self.pos += 8;
        expires
    }

    fn input_direction(&mut self) -> (f32, f32) {
        let Some(bytes) = self.buf.get(self.pos..self.pos + 8) else {
            self.pos = self.buf.len();
            return (0.0, 0.0);
        };
        self.pos += 8;
        let [angle, distance]: [f32; 2] = [
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        ]
        .map(|value| if value.is_finite() { value } else { 0.0 });
        (angle, distance)
    }
}

#[derive(Debug, PartialEq)]
pub struct ClientMessage {
    pub seq: u32,
    pub id: u32,
    pub kind: ClientMessageKind,
}

#[derive(Debug, PartialEq)]
pub enum ClientMessageKind {
    Start,
    Play,
    M3,
    Leave,
    M24,
    M34,
    M21 {
        byte: Option<u8>,
    },
    Buy {
        item: Option<String>,
    },
    Squad {
        request: u32,
    },
    SquadNew {
        request: u32,
    },
    SquadPublic {
        on: bool,
    },
    SquadJoin {
        request: u32,
        code: Option<String>,
    },
    M14 {
        text: Option<String>,
    },
    Report {
        parts: [Option<String>; 4],
    },
    Login {
        parts: [Option<String>; 3],
        expires: f64,
    },
    Client {
        platform: Option<u8>,
        user_agent: Option<String>,
        token: Option<String>,
        language: Option<String>,
    },
    Equip {
        face: u8,
        spinner: u8,
    },
    Input {
        flags: u32,
        angle: f32,
        distance: f32,
    },
    Keepalive,
    M29,
    Nickname {
        nickname: Option<String>,
    },
    Unknown {
        payload: Vec<u8>,
    },
}

/// Parses the unmasked stream following its acknowledgment, stopping at an unknown ID.
pub fn read_client_messages(buf: &[u8], pos: usize) -> Vec<ClientMessage> {
    use ClientMessageKind::*;
    let mut reader = Reader { buf, pos };
    let mut out = Vec::new();
    while reader.pos < buf.len() {
        let seq = reader.varint();
        let id = reader.varint();
        let kind = match id {
            10 => Start,
            1 => Play,
            3 => M3,
            4 => Leave,
            24 => M24,
            34 => M34,
            21 => M21 {
                byte: reader.byte(),
            },
            2 => Buy {
                item: reader.cstring(),
            },
            7 => Squad {
                request: reader.varint(),
            },
            9 => SquadNew {
                request: reader.varint(),
            },
            17 => SquadPublic {
                on: reader.byte() == Some(1),
            },
            32 => SquadJoin {
                request: reader.varint(),
                code: reader.cstring(),
            },
            14 => M14 {
                text: reader.cstring(),
            },
            15 => Report {
                parts: std::array::from_fn(|_| reader.cstring()),
            },
            28 => Login {
                parts: std::array::from_fn(|_| reader.cstring()),
                expires: reader.login_expiration(),
            },
            13 => Client {
                platform: reader.byte(),
                user_agent: reader.cstring(),
                token: reader.cstring(),
                language: reader.cstring(),
            },
            20 => Equip {
                face: reader.byte().unwrap_or_default(),
                spinner: reader.byte().unwrap_or_default(),
            },
            5 => {
                let flags = reader.varint();
                let (angle, distance) = reader.input_direction();
                Input {
                    flags,
                    angle,
                    distance,
                }
            }
            23 => Keepalive,
            29 => M29,
            16 => Nickname {
                nickname: reader.cstring(),
            },
            _ => {
                out.push(ClientMessage {
                    seq,
                    id,
                    kind: Unknown {
                        payload: buf[reader.pos..].to_vec(),
                    },
                });
                break;
            }
        };
        out.push(ClientMessage { seq, id, kind });
    }
    out
}
