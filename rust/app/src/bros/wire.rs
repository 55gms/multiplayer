use axum::body::Bytes;

#[derive(Debug)]
pub(super) struct BadFrame;

pub(super) struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, count: usize) -> Result<&'a [u8], BadFrame> {
        let (head, rest) = self.0.split_at_checked(count).ok_or(BadFrame)?;
        self.0 = rest;
        Ok(head)
    }

    pub fn int(&mut self) -> Result<i32, BadFrame> {
        Ok(i32::from_le_bytes(
            self.bytes(4)?.try_into().map_err(|_| BadFrame)?,
        ))
    }

    pub fn read_inputs(&mut self, out: &mut [u8]) {
        // Some client builds omit trailing input fields.
        for button in out {
            *button = self.int().unwrap_or(0) as u8;
        }
    }

    pub fn chat(&mut self) -> Result<String, BadFrame> {
        let len = (self.int()?.max(0) as usize).min(self.0.len());
        Ok(clean_text(self.bytes(len)?, 100))
    }

    pub fn join(&mut self, trailing_int: bool) -> Result<Join, BadFrame> {
        let skin = self.int()?;
        let wins = self.int()?;
        let losses = self.int()?;
        let perk_count = self.int()?;
        if !(0..=64).contains(&perk_count) {
            return Err(BadFrame);
        }
        let perks = self.bytes(perk_count as usize)?.to_vec();
        let outfit = self.bytes(6)?.try_into().map_err(|_| BadFrame)?;
        self.bytes(16)?; // GUID
        let key = self.int()? & 0xff_ffff;
        let length = if trailing_int && self.0.len() >= 4 {
            self.0.len() - 4
        } else {
            self.0.len()
        };
        let name = clean_text(self.bytes(length)?, 20);
        Ok(Join {
            skin,
            wins,
            losses,
            perks,
            outfit,
            key,
            name,
        })
    }
}

fn clean_text(data: &[u8], maximum: usize) -> String {
    let mut ascii = data
        .iter()
        .copied()
        .filter(|byte| (0x20..=0x7e).contains(byte))
        .map(char::from)
        .collect::<String>();
    let trimmed = ascii.trim();
    if trimmed.len() != ascii.len() {
        ascii = trimmed.to_owned();
    }
    ascii.truncate(maximum);
    ascii
}

pub(super) struct Join {
    pub skin: i32,
    wins: i32,
    losses: i32,
    perks: Vec<u8>,
    outfit: [u8; 6],
    pub key: i32,
    pub name: String,
}

pub(super) struct Packet(Vec<u8>);

impl Packet {
    pub fn new(kind: i32) -> Self {
        Self(Vec::new()).int(kind)
    }

    pub fn int(self, value: i32) -> Self {
        self.bytes(&value.to_le_bytes())
    }

    pub fn bytes(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }

    pub fn equipment(self, join: &Join, skin: i32) -> Self {
        self.int(skin)
            .int(join.wins)
            .int(join.losses)
            .int(join.perks.len() as i32)
            .bytes(&join.perks)
            .bytes(&join.outfit)
    }

    pub fn string(self, value: &str) -> Self {
        self.int(value.len() as i32).bytes(value.as_bytes())
    }

    pub fn finish(self) -> Bytes {
        Bytes::from(self.0)
    }
}
