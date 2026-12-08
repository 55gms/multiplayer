//! The 3D Perlin noise used by digdig terrain.
#![forbid(unsafe_code)]

use crate::js;
use serde_json::Value;

const PERM: [usize; 256] = [
    23, 125, 161, 52, 103, 117, 70, 37, 247, 101, 203, 169, 124, 126, 44, 123, 152, 238, 145, 45,
    171, 114, 253, 10, 192, 136, 4, 157, 249, 30, 35, 72, 175, 63, 77, 90, 181, 16, 96, 111, 133,
    104, 75, 162, 93, 56, 66, 240, 8, 50, 84, 229, 49, 210, 173, 239, 141, 1, 87, 18, 2, 198, 143,
    57, 225, 160, 58, 217, 168, 206, 245, 204, 199, 6, 73, 60, 20, 230, 211, 233, 94, 200, 88, 9,
    74, 155, 33, 15, 219, 130, 226, 202, 83, 236, 42, 172, 165, 218, 55, 222, 46, 107, 98, 154,
    109, 67, 196, 178, 127, 158, 13, 243, 65, 79, 166, 248, 25, 224, 115, 80, 68, 51, 184, 128,
    232, 208, 151, 122, 26, 212, 105, 43, 179, 213, 235, 148, 146, 89, 14, 195, 28, 78, 112, 76,
    250, 47, 24, 251, 140, 108, 186, 190, 228, 170, 183, 139, 39, 188, 244, 246, 132, 48, 119, 144,
    180, 138, 134, 193, 82, 182, 120, 121, 86, 220, 209, 3, 91, 241, 149, 85, 205, 150, 113, 216,
    31, 100, 41, 164, 177, 214, 153, 231, 38, 71, 185, 174, 97, 201, 29, 95, 7, 92, 54, 254, 191,
    118, 34, 221, 131, 11, 163, 99, 234, 81, 227, 147, 156, 176, 17, 142, 69, 12, 110, 62, 27, 255,
    0, 194, 59, 116, 242, 252, 19, 21, 187, 53, 207, 129, 64, 135, 61, 40, 167, 237, 102, 223, 106,
    159, 197, 189, 215, 137, 36, 32, 22, 5,
];

const HASH_GRAD: [usize; 256] = [
    7, 9, 5, 0, 11, 1, 6, 9, 3, 9, 11, 1, 8, 10, 4, 7, 8, 6, 1, 5, 3, 10, 9, 10, 0, 8, 4, 1, 5, 2,
    7, 8, 7, 11, 9, 10, 1, 0, 4, 7, 5, 0, 11, 6, 1, 4, 2, 8, 8, 10, 4, 9, 9, 2, 5, 7, 9, 1, 7, 2,
    2, 6, 11, 5, 5, 4, 6, 9, 0, 1, 1, 0, 7, 6, 9, 8, 4, 10, 3, 1, 2, 8, 8, 9, 10, 11, 5, 11, 11, 2,
    6, 10, 3, 4, 2, 4, 9, 10, 3, 2, 6, 3, 6, 10, 5, 3, 4, 10, 11, 2, 9, 11, 1, 11, 10, 4, 9, 4, 11,
    0, 4, 11, 4, 0, 0, 0, 7, 6, 10, 4, 1, 3, 11, 5, 3, 4, 2, 9, 1, 3, 0, 1, 8, 0, 6, 7, 8, 7, 0, 4,
    6, 10, 8, 2, 3, 11, 11, 8, 0, 2, 4, 8, 3, 0, 0, 10, 6, 1, 2, 2, 4, 5, 6, 0, 1, 3, 11, 9, 5, 5,
    9, 6, 9, 8, 3, 8, 1, 8, 9, 6, 9, 11, 10, 7, 5, 6, 5, 9, 1, 3, 7, 0, 2, 10, 11, 2, 6, 1, 3, 11,
    7, 7, 2, 1, 7, 3, 0, 8, 1, 1, 5, 0, 6, 10, 11, 11, 0, 2, 7, 0, 10, 8, 3, 5, 7, 1, 11, 1, 0, 7,
    9, 0, 11, 5, 10, 3, 2, 3, 5, 9, 7, 9, 8, 4, 6, 5,
];

const GRAD: [[f32; 3]; 12] = [
    [1., 1., 0.],
    [-1., 1., 0.],
    [1., -1., 0.],
    [-1., -1., 0.],
    [1., 0., 1.],
    [-1., 0., 1.],
    [1., 0., -1.],
    [-1., 0., -1.],
    [0., 1., 1.],
    [0., -1., 1.],
    [0., 1., -1.],
    [0., -1., -1.],
];

fn number_from_string(text: &str) -> f64 {
    let text = text.trim_matches(|ch| {
        matches!(ch, '\u{9}'..='\u{d}' | ' ' | '\u{a0}' | '\u{1680}'
            | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}'
            | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
    });
    match text {
        "" => return 0.0,
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    for (prefixes, radix) in [(['x', 'X'], 16), (['b', 'B'], 2), (['o', 'O'], 8)] {
        if let Some(digits) = text
            .strip_prefix('0')
            .and_then(|rest| rest.strip_prefix(prefixes))
            && !digits.is_empty()
        {
            return digits
                .chars()
                .try_fold(0.0, |value, digit| {
                    Some(value * f64::from(radix) + f64::from(digit.to_digit(radix)?))
                })
                .unwrap_or(f64::NAN);
        }
    }
    if text
        .bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E'))
    {
        return text.parse().unwrap_or(f64::NAN);
    }
    f64::NAN
}

fn primitive(value: &Value) -> Result<Value, String> {
    if let Value::Array(items) = value {
        let parts = items
            .iter()
            .map(|item| {
                if item.is_null() || js::is_undefined(item) {
                    Ok(String::new())
                } else {
                    let item = primitive(item)?;
                    Ok(if let Some(text) = item.as_str() {
                        text.to_owned()
                    } else if let Some(number) = js::as_number(&item) {
                        js::number_to_string(number)
                    } else {
                        item.to_string()
                    })
                }
            })
            .collect::<Result<Vec<_>, String>>()?;
        return Ok(Value::String(parts.join(",")));
    }
    if value.is_object() && js::as_number(value).is_none() && !js::is_undefined(value) {
        if value.get("toString").is_some() {
            return Err("TypeError: Cannot convert object to primitive value".into());
        }
        return Ok(Value::String("[object Object]".into()));
    }
    Ok(value.clone())
}

fn numeric(value: &Value) -> f64 {
    if let Some(number) = js::as_number(value) {
        return number;
    }
    match value {
        Value::String(text) => number_from_string(text),
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        Value::Null => 0.0,
        _ => f64::NAN,
    }
}

fn low_byte(value: f64) -> usize {
    (value.trunc() % 256.0) as i32 as usize & 255
}

fn seed_hash(x: usize, seed: &Value) -> usize {
    let sum = match seed.as_str() {
        Some(text) => number_from_string(&format!("{x}{text}")),
        None => x as f64 + numeric(seed),
    };
    PERM[low_byte(sum)]
}

fn gradient(hash: usize, x: f32, y: f32, z: f32) -> f32 {
    let [gx, gy, gz] = GRAD[HASH_GRAD[hash & 255]];
    gz * z + (gx * x + y * gy)
}

fn fade(t: f32) -> f32 {
    t * (t * (t * (t * (t * 6.0 - 15.0) + 10.0)))
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    (b - a) * t + a
}

/// Preserve JavaScript coercion at the bridge. The noise itself rounds each
/// arithmetic operation at the same step as the source's Math.fround.
pub fn noise(x: Value, y: Value, z: Value, seed: Value) -> Result<Value, String> {
    let x = numeric(&primitive(&x)?) as f32;
    let y = numeric(&primitive(&y)?) as f32;
    let z = numeric(&primitive(&z)?) as f32;
    let seed = primitive(&seed)?;
    let [xi, yi, zi] = [x.floor(), y.floor(), z.floor()];
    let [ix, iy, iz] = [xi, yi, zi].map(|coordinate| low_byte(f64::from(coordinate)));
    let ix1 = low_byte(f64::from(xi) + 1.0);
    let iy1 = low_byte(f64::from(yi) + 1.0);
    let iz1 = low_byte(f64::from(zi) + 1.0);
    let a = seed_hash(ix, &seed);
    let b = seed_hash(ix1, &seed);
    let aa = PERM[(iy + a) & 255];
    let ab = PERM[(iy1 + a) & 255];
    let ba = PERM[(iy + b) & 255];
    let bb = PERM[(iy1 + b) & 255];
    let [xf, yf, zf] = [x - xi, y - yi, z - zi];
    let [x1, y1, z1] = [xf - 1.0, yf - 1.0, zf - 1.0];
    let [fx, fy, fz] = [xf, yf, zf].map(fade);
    let layer = |hash, dx, dy| {
        lerp(
            gradient(iz + hash, dx, dy, zf),
            gradient(iz1 + hash, dx, dy, z1),
            fz,
        )
    };
    let near = lerp(layer(aa, xf, yf), layer(ab, xf, y1), fy);
    let far = lerp(layer(ba, x1, yf), layer(bb, x1, y1), fy);
    Ok(js::number(f64::from(lerp(near, far, fx))))
}
