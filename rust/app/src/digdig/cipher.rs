//! Stateful packet encoding and decoding for digdig's multiplayer protocol.

const CLIENT_TYPE_TO_WIRE: [u8; 100] = [
    94, 4, 34, 3, 40, 8, 19, 46, 84, 51, 45, 91, 56, 57, 72, 73, 18, 26, 10, 28, 74, 55, 85, 24,
    47, 61, 42, 76, 22, 49, 78, 43, 60, 99, 36, 83, 12, 88, 38, 39, 1, 81, 54, 13, 52, 62, 7, 86,
    48, 50, 17, 27, 53, 70, 98, 9, 2, 15, 30, 23, 32, 90, 63, 82, 64, 65, 66, 67, 44, 97, 80, 89,
    96, 37, 20, 69, 75, 11, 6, 79, 59, 29, 95, 71, 16, 33, 35, 87, 21, 5, 58, 77, 14, 25, 0, 41,
    92, 93, 68, 31,
];

const SERVER_WIRE_TO_TYPE: [[u8; 100]; 3] = [
    [
        0, 13, 16, 67, 4, 87, 86, 33, 38, 51, 99, 77, 56, 3, 12, 15, 14, 62, 90, 46, 84, 36, 65,
        70, 83, 61, 76, 19, 11, 96, 42, 22, 74, 31, 34, 89, 1, 37, 88, 30, 18, 24, 93, 98, 43, 52,
        55, 59, 8, 20, 66, 60, 79, 53, 6, 73, 2, 80, 58, 10, 81, 75, 26, 82, 64, 97, 35, 27, 40,
        69, 25, 49, 45, 9, 32, 5, 17, 28, 95, 91, 78, 72, 85, 41, 71, 63, 29, 47, 68, 50, 48, 21,
        7, 39, 44, 57, 92, 23, 94, 54,
    ],
    [
        0, 55, 14, 9, 4, 86, 22, 25, 68, 79, 7, 83, 2, 73, 56, 37, 12, 93, 8, 81, 76, 19, 5, 59,
        82, 99, 30, 60, 24, 97, 20, 75, 74, 61, 34, 98, 46, 69, 40, 49, 48, 63, 84, 78, 80, 13, 72,
        96, 88, 26, 44, 91, 3, 53, 31, 45, 16, 50, 58, 92, 21, 54, 39, 28, 64, 87, 43, 51, 90, 15,
        10, 62, 1, 52, 32, 6, 42, 41, 35, 67, 66, 36, 11, 85, 17, 77, 65, 29, 18, 94, 38, 27, 70,
        71, 57, 89, 23, 47, 95, 33,
    ],
    [
        0, 45, 56, 79, 4, 65, 5, 99, 90, 67, 25, 85, 14, 52, 16, 69, 2, 71, 68, 36, 42, 81, 86, 92,
        11, 33, 20, 21, 82, 47, 76, 6, 32, 54, 34, 95, 72, 15, 48, 26, 88, 28, 17, 35, 66, 73, 1,
        23, 18, 30, 80, 27, 9, 53, 75, 13, 12, 44, 58, 70, 19, 31, 49, 24, 64, 29, 78, 91, 38, 37,
        7, 39, 55, 3, 74, 22, 84, 63, 98, 51, 43, 46, 83, 77, 93, 41, 87, 97, 8, 57, 40, 60, 10,
        62, 50, 94, 59, 96, 89, 61,
    ],
];

const UNKNOWN: u8 = u8::MAX;

const fn invert<const N: usize, const M: usize>(permutation: &[u8; N]) -> [u8; M] {
    let mut inverse = [UNKNOWN; M];
    let mut index = 0;
    while index < N {
        inverse[permutation[index] as usize] = index as u8;
        index += 1;
    }
    inverse
}

const CLIENT_WIRE_TO_TYPE: [u8; 256] = invert(&CLIENT_TYPE_TO_WIRE);
const SERVER_TYPE_TO_WIRE: [[u8; 100]; 3] = [
    invert(&SERVER_WIRE_TO_TYPE[0]),
    invert(&SERVER_WIRE_TO_TYPE[1]),
    invert(&SERVER_WIRE_TO_TYPE[2]),
];

pub const INITIAL_STATE: u32 = 0x1cf4_3c04;
pub const SERVER_INITIAL_STATE: u32 = 0x09bc_0703;

const STATE_MODULUS: u64 = 0x7fff_fffe;
const STEP_ADD: u64 = 0x42d5_c88f;
const STEP_MUL: u64 = 0x72af_1866;
const KEY_MODULUS: u64 = (1 << 30) - 1;
const ALPHA: [u64; 7] = [
    0x171f_0ac3,
    0x2900_15ad,
    0x2424_bddc,
    0x082f_53b8,
    0x2c2f_80d6,
    0x19f2_af18,
    0x01b3_5269,
];
const BETA: [u64; 7] = [
    0x0584_61a7,
    0x2ec2_da5c,
    0x09c5_d11a,
    0x3acb_c641,
    0x1944_386e,
    0x23c2_d5c8,
    0x0a00_1d4b,
];

pub fn next_state(state: u32) -> u32 {
    ((STEP_ADD + STEP_MUL * (u64::from(state) % STATE_MODULUS)) % STATE_MODULUS) as u32
}

pub fn key_for(state: u32) -> [u8; 7] {
    let state = u64::from(state) % STATE_MODULUS;
    std::array::from_fn(|index| {
        let value = (BETA[index] + ALPHA[index] * state) % KEY_MODULUS;
        ((value >> 22) as u8) | 1
    })
}

const fn client_raw(kind: u8) -> bool {
    matches!(kind, 3 | 48 | 64..=67)
}

const fn server_raw(kind: u8) -> bool {
    matches!(kind, 0 | 4 | 64)
}

fn encode(wire: u8, body: &[u8], raw: bool, state: &mut u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 1);
    out.push(wire);
    if raw {
        out.extend_from_slice(body);
    } else {
        out.extend(keyed(body, state));
    }
    out
}

fn keyed(body: &[u8], state: &mut u32) -> impl Iterator<Item = u8> {
    let key = key_for(*state);
    *state = next_state(*state);
    body.iter()
        .zip(key.into_iter().cycle())
        .map(|(&byte, key)| byte ^ key)
}

pub struct Packet {
    pub kind: u8,
    pub body: Vec<u8>,
}

pub struct ClientCipher {
    state: u32,
}

impl Default for ClientCipher {
    fn default() -> Self {
        Self::new(INITIAL_STATE)
    }
}

impl ClientCipher {
    pub fn new(state: u32) -> Self {
        Self { state }
    }

    pub fn open(&mut self, packet: &[u8]) -> Option<Packet> {
        let (&wire, body) = packet.split_first()?;
        let kind = CLIENT_WIRE_TO_TYPE[usize::from(wire)];
        if kind == UNKNOWN {
            return None;
        }
        let body = if client_raw(kind) {
            body.to_vec()
        } else {
            keyed(body, &mut self.state).collect()
        };
        Some(Packet { kind, body })
    }
}

pub struct ServerCipher {
    state: u32,
}

impl Default for ServerCipher {
    fn default() -> Self {
        Self::new(SERVER_INITIAL_STATE)
    }
}

impl ServerCipher {
    pub fn new(state: u32) -> Self {
        Self { state }
    }

    pub fn seal(&mut self, kind: u8, body: &[u8]) -> Vec<u8> {
        let raw = server_raw(kind);
        let wire = if raw {
            kind
        } else {
            SERVER_TYPE_TO_WIRE[(self.state % 3) as usize]
                .get(usize::from(kind))
                .copied()
                .unwrap_or_default()
        };
        encode(wire, body, raw, &mut self.state)
    }
}
