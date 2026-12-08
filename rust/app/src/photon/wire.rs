//! Photon GpBinaryV18 values and parameter tables.

use indexmap::IndexMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Byte(u8),
    Short(i16),
    Int(i32),
    Long(i128),
    Float(f32),
    Double(f64),
    String(String),
    Table(IndexMap<String, (Value, Value)>),
    Objects(Vec<Value>),
    Bytes(Vec<u8>),
    Strings(Vec<String>),
    Bools(Vec<bool>),
    Ints(Vec<i32>),
    Raw(Vec<u8>),
}

impl Value {
    pub fn text(&self) -> Option<&str> {
        if let Self::String(text) = self {
            Some(text)
        } else {
            None
        }
    }

    pub fn int(&self) -> Option<i32> {
        match self {
            Self::Byte(value) => Some(i32::from(*value)),
            Self::Short(value) => Some(i32::from(*value)),
            Self::Int(value) => Some(*value),
            _ => None,
        }
    }

    pub fn table(&self) -> Option<&Table> {
        if let Self::Table(table) = self {
            Some(table)
        } else {
            None
        }
    }

    pub fn encoded(&self) -> Vec<u8> {
        let mut writer = Writer::new(&[]);
        writer.value(self);
        writer.finish()
    }

    pub fn key(&self) -> String {
        match self {
            Self::Byte(value) => format!("b:{value}"),
            Self::Short(value) => format!("s:{value}"),
            Self::Int(value) => format!("i:{value}"),
            Self::Long(value) => format!("l:{value}"),
            Self::Float(value) => format!("f:{}", number_key(f64::from(*value))),
            Self::Double(value) => format!("d:{}", number_key(*value)),
            Self::String(value) => format!("s:{value}"),
            Self::Bool(value) => format!("o:{value}"),
            Self::Raw(bytes) => {
                use std::fmt::Write;
                let mut key = String::from("r:");
                for byte in bytes {
                    let _ = write!(key, "{byte:02x}");
                }
                key
            }
            Self::Null => "?:null".into(),
            Self::Table(_) => "?:[object Object]".into(),
            Self::Objects(values) => format!(
                "?:{}",
                values
                    .iter()
                    .map(Value::array_item)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            Self::Bytes(values) => array_key(values),
            Self::Strings(values) => array_key(values),
            Self::Ints(values) => array_key(values),
            Self::Bools(values) => array_key(values),
        }
    }

    fn array_item(&self) -> String {
        match self {
            Self::Null => String::new(),
            Self::Table(_) => "[object Object]".into(),
            _ => self
                .key()
                .split_once(':')
                .map_or("", |(_, key)| key)
                .to_owned(),
        }
    }
}

fn number_key(number: f64) -> String {
    if number == 0.0 {
        return "0".into();
    }
    if number.is_infinite() {
        return if number.is_sign_positive() {
            "Infinity"
        } else {
            "-Infinity"
        }
        .into();
    }
    if number.is_finite() && !(1e-6..1e21).contains(&number.abs()) {
        let formatted = format!("{number:e}");
        if let Some((significand, exponent)) = formatted.split_once('e')
            && !exponent.starts_with('-')
        {
            return format!("{significand}e+{exponent}");
        }
        return formatted;
    }
    number.to_string()
}

fn array_key<T: ToString>(values: &[T]) -> String {
    format!(
        "?:{}",
        values
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    )
}

pub type Params = IndexMap<u8, Value>;
pub type RawParams = IndexMap<u8, Vec<u8>>;
pub type Table = IndexMap<String, (Value, Value)>;

pub fn table_set(table: &mut Table, key: Value, value: Value) {
    table.insert(key.key(), (key, value));
}

#[derive(Debug)]
pub enum Error {
    Short,
    Length,
    Varint,
    Nesting,
    Unknown(u8),
}

impl std::fmt::Display for Error {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Short => write!(out, "photon: read past end"),
            Self::Length => write!(out, "photon: length past end"),
            Self::Varint => write!(out, "photon: varint too long"),
            Self::Nesting => write!(out, "photon: nested too deep"),
            Self::Unknown(kind) => write!(out, "photon: unknown type {kind}"),
        }
    }
}

type Result<T> = std::result::Result<T, Error>;

const DEPTH_LIMIT: u8 = 32;

#[derive(Clone)]
pub struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let data = self.bytes.get(self.pos..self.pos + n).ok_or(Error::Short)?;
        self.pos += n;
        Ok(data)
    }

    fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| Error::Short)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.fixed::<1>()?[0])
    }

    fn unsigned(&mut self, bytes: usize) -> Result<u128> {
        let mut result = 0;
        for shift in (0..bytes * 7).step_by(7) {
            let byte = self.byte()?;
            result |= u128::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Ok(result);
            }
        }
        Err(Error::Varint)
    }

    fn int(&mut self) -> Result<i32> {
        let value = self.unsigned(5)? as u32;
        Ok((value >> 1) as i32 ^ -((value & 1) as i32))
    }

    fn length(&mut self) -> Result<usize> {
        let size = (self.unsigned(5)? as u32) as usize;
        if size > self.bytes.len() - self.pos {
            return Err(Error::Length);
        }
        Ok(size)
    }

    fn length_bytes(&mut self) -> Result<&'a [u8]> {
        let size = self.length()?;
        self.take(size)
    }

    fn string(&mut self) -> Result<String> {
        let bytes = self.length_bytes()?;
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    fn value(&mut self, depth: u8) -> Result<Value> {
        if depth >= DEPTH_LIMIT {
            return Err(Error::Nesting);
        }
        let start = self.pos;
        let kind = self.byte()?;
        Ok(match kind {
            2 => Value::Bool(self.byte()? != 0),
            3 => Value::Byte(self.byte()?),
            4 => Value::Short(i16::from_le_bytes(self.fixed()?)),
            5 => Value::Float(f32::from_le_bytes(self.fixed()?)),
            6 => Value::Double(f64::from_le_bytes(self.fixed()?)),
            7 => Value::String(self.string()?),
            8 => Value::Null,
            9 => Value::Int(self.int()?),
            10 => {
                let value = self.unsigned(10)? as i128;
                Value::Long((value >> 1) ^ -(value & 1))
            }
            11 => Value::Int(i32::from(self.byte()?)),
            12 => Value::Int(-i32::from(self.byte()?)),
            13 => Value::Int(i32::from(u16::from_le_bytes(self.fixed()?))),
            14 => Value::Int(-i32::from(u16::from_le_bytes(self.fixed()?))),
            15 => Value::Long(i128::from(self.byte()?)),
            16 => Value::Long(-i128::from(self.byte()?)),
            17 => Value::Long(i128::from(u16::from_le_bytes(self.fixed()?))),
            18 => Value::Long(-i128::from(u16::from_le_bytes(self.fixed()?))),
            21 => {
                let count = self.length()?;
                let mut table = IndexMap::new();
                for _ in 0..count {
                    let key = self.value(depth + 1)?;
                    let value = self.value(depth + 1)?;
                    if key != Value::Null {
                        table.insert(key.key(), (key, value));
                    }
                }
                Value::Table(table)
            }
            23 => Value::Objects(
                (0..self.length()?)
                    .map(|_| self.value(depth + 1))
                    .collect::<Result<_>>()?,
            ),
            27 => Value::Bool(false),
            28 => Value::Bool(true),
            29 => Value::Short(0),
            30 => Value::Int(0),
            31 => Value::Long(0),
            32 => Value::Float(0.0),
            33 => Value::Double(0.0),
            34 => Value::Byte(0),
            67 => Value::Bytes(self.length_bytes()?.to_owned()),
            71 => Value::Strings(
                (0..self.length()?)
                    .map(|_| self.string())
                    .collect::<Result<_>>()?,
            ),
            73 => Value::Ints(
                (0..self.length()?)
                    .map(|_| self.int())
                    .collect::<Result<_>>()?,
            ),
            _ => {
                self.skip(kind, depth)?;
                Value::Raw(self.bytes[start..self.pos].to_owned())
            }
        })
    }

    fn skip_value(&mut self, depth: u8) -> Result<()> {
        let kind = self.byte()?;
        self.skip(kind, depth)
    }

    fn dictionary_header(&mut self) -> Result<(u8, u8)> {
        let first = (self.byte()?, self.byte()?);
        let mut value = first.1;
        while value == 20 {
            self.byte()?;
            value = self.byte()?;
        }
        if value == 64 {
            while self.byte()? == 64 {}
        }
        Ok(first)
    }

    fn dictionary(&mut self, (key, value): (u8, u8), depth: u8) -> Result<()> {
        for _ in 0..self.length()? {
            for declared in [key, value] {
                let kind = if declared == 0 {
                    self.byte()?
                } else {
                    declared
                };
                self.skip(kind, depth + 1)?;
            }
        }
        Ok(())
    }

    fn skip_params(&mut self, depth: u8) -> Result<()> {
        for _ in 0..self.byte()? {
            self.byte()?;
            self.skip_value(depth + 1)?;
        }
        Ok(())
    }

    fn skip(&mut self, kind: u8, depth: u8) -> Result<()> {
        if depth >= DEPTH_LIMIT {
            return Err(Error::Nesting);
        }
        match kind {
            8 | 27..=34 => {}
            2 | 3 | 11 | 12 | 15 | 16 => {
                self.take(1)?;
            }
            4 | 13 | 14 | 17 | 18 => {
                self.take(2)?;
            }
            5 => {
                self.take(4)?;
            }
            6 => {
                self.take(8)?;
            }
            7 | 67 | 128..=255 => {
                self.length_bytes()?;
            }
            9 => {
                self.unsigned(5)?;
            }
            10 => {
                self.unsigned(10)?;
            }
            19 => {
                self.byte()?;
                self.length_bytes()?;
            }
            20 => {
                let types = self.dictionary_header()?;
                self.dictionary(types, depth)?;
            }
            21 => {
                for _ in 0..self.length()? {
                    self.skip_value(depth + 1)?;
                    self.skip_value(depth + 1)?;
                }
            }
            23 | 64 => {
                for _ in 0..self.length()? {
                    self.skip_value(depth + 1)?;
                }
            }
            24 | 26 => {
                self.byte()?;
                self.skip_params(depth)?;
            }
            25 => {
                self.take(3)?;
                self.skip_value(depth + 1)?;
                self.skip_params(depth)?;
            }
            66 => {
                let packed = ((self.unsigned(5)? as u32) as usize).div_ceil(8);
                self.take(packed)?;
            }
            68..=70 => {
                let size = self.length()? * (2 << (kind - 68));
                self.take(size)?;
            }
            71 | 83 => {
                let count = self.length()?;
                if kind == 83 {
                    self.byte()?;
                }
                for _ in 0..count {
                    self.length_bytes()?;
                }
            }
            73 | 74 => {
                for _ in 0..self.length()? {
                    self.unsigned(if kind == 73 { 5 } else { 10 })?;
                }
            }
            84 => {
                let types = self.dictionary_header()?;
                for _ in 0..self.length()? {
                    self.dictionary(types, depth)?;
                }
            }
            85 => {
                for _ in 0..self.length()? {
                    self.skip(21, depth)?;
                }
            }
            _ => return Err(Error::Unknown(kind)),
        }
        Ok(())
    }

    pub fn params(&mut self) -> Result<Params> {
        let count = self.byte()?;
        let mut params = Params::with_capacity(usize::from(count));
        for _ in 0..count {
            let key = self.byte()?;
            params.insert(key, self.value(0)?);
        }
        Ok(params)
    }

    pub fn read_value(&mut self) -> Result<Value> {
        self.value(0)
    }

    pub fn raw_params(&mut self) -> Result<RawParams> {
        let count = self.byte()?;
        let mut params = RawParams::with_capacity(usize::from(count));
        for _ in 0..count {
            let key = self.byte()?;
            let start = self.pos;
            self.skip_value(0)?;
            params.insert(key, self.bytes[start..self.pos].to_owned());
        }
        Ok(params)
    }
}

pub struct Writer(Vec<u8>);

impl Writer {
    pub fn new(header: &[u8]) -> Self {
        Self(header.to_owned())
    }

    pub fn finish(self) -> Vec<u8> {
        self.0
    }

    fn unsigned(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.0.push((value as u8) | 0x80);
            value >>= 7;
        }
        self.0.push(value as u8);
    }

    fn int(&mut self, value: i32) {
        self.unsigned(u64::from(((value << 1) ^ (value >> 31)) as u32));
    }

    fn compressed(&mut self, value: i128, zero_tag: u8, short_tag: u8, long: bool) {
        let magnitude = value.unsigned_abs();
        let negative = u8::from(value < 0);
        match magnitude {
            0 => self.0.push(zero_tag),
            1..=255 => self
                .0
                .extend_from_slice(&[short_tag + negative, magnitude as u8]),
            256..=65535 => {
                self.0.push(short_tag + 2 + negative);
                self.0.extend_from_slice(&(magnitude as u16).to_le_bytes());
            }
            _ if long => {
                self.0.push(10);
                let n = value as i64;
                self.unsigned(((n << 1) ^ (n >> 63)) as u64);
            }
            _ => {
                self.0.push(9);
                self.int(value as i32);
            }
        }
    }

    fn length_bytes(&mut self, bytes: &[u8]) {
        self.unsigned(bytes.len() as u64);
        self.0.extend_from_slice(bytes);
    }

    pub fn value(&mut self, value: &Value) {
        match value {
            Value::Null => self.0.push(8),
            Value::Bool(flag) => self.0.push(27 + u8::from(*flag)),
            Value::Byte(0) => self.0.push(34),
            Value::Byte(value) => self.0.extend_from_slice(&[3, *value]),
            Value::Short(0) => self.0.push(29),
            Value::Short(value) => {
                self.0.push(4);
                self.0.extend_from_slice(&value.to_le_bytes());
            }
            Value::Int(value) => self.compressed(i128::from(*value), 30, 11, false),
            Value::Long(value) => self.compressed(*value, 31, 15, true),
            Value::Float(value) if value.to_bits() == 0 => self.0.push(32),
            Value::Float(value) => {
                self.0.push(5);
                self.0.extend_from_slice(&value.to_le_bytes());
            }
            Value::Double(value) if value.to_bits() == 0 => self.0.push(33),
            Value::Double(value) => {
                self.0.push(6);
                self.0.extend_from_slice(&value.to_le_bytes());
            }
            Value::String(text) => {
                self.0.push(7);
                self.length_bytes(text.as_bytes());
            }
            Value::Table(table) => {
                self.0.push(21);
                self.unsigned(table.len() as u64);
                for (key, value) in table.values() {
                    self.value(key);
                    self.value(value);
                }
            }
            Value::Objects(values) => {
                self.0.push(23);
                self.unsigned(values.len() as u64);
                for value in values {
                    self.value(value);
                }
            }
            Value::Bytes(bytes) => {
                self.0.push(67);
                self.length_bytes(bytes);
            }
            Value::Strings(values) => {
                self.0.push(71);
                self.unsigned(values.len() as u64);
                for value in values {
                    self.length_bytes(value.as_bytes());
                }
            }
            Value::Bools(values) => {
                self.0.push(66);
                self.unsigned(values.len() as u64);
                for chunk in values.chunks(8) {
                    self.0.push(
                        chunk
                            .iter()
                            .enumerate()
                            .fold(0, |bits, (index, &value)| bits | (u8::from(value) << index)),
                    );
                }
            }
            Value::Ints(values) => {
                self.0.push(73);
                self.unsigned(values.len() as u64);
                for value in values {
                    self.int(*value);
                }
            }
            Value::Raw(bytes) => self.0.extend_from_slice(bytes),
        }
    }

    pub fn params(&mut self, values: &Params) {
        self.params_and_raw(values, &RawParams::new());
    }

    pub fn params_and_raw(&mut self, values: &Params, raw: &RawParams) {
        self.0.push(values.len().wrapping_add(raw.len()) as u8);
        for (key, value) in values {
            self.0.push(*key);
            self.value(value);
        }
        for (key, bytes) in raw {
            self.0.push(*key);
            self.0.extend_from_slice(bytes);
        }
    }
}
