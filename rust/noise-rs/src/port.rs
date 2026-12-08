//! The 3D Perlin noise used by digdig terrain.
#![forbid(unsafe_code)]

use crate::js;
use serde_json::Value;

#[path = "sampler.rs"]
mod sampler;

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

fn seed_index(x: usize, seed: &Value) -> usize {
    let sum = match seed.as_str() {
        Some(text) => number_from_string(&format!("{x}{text}")),
        None => x as f64 + numeric(seed),
    };
    sampler::low_byte(sum)
}

/// Preserve JavaScript coercion at the bridge. The noise itself rounds each
/// arithmetic operation at the same step as the source's Math.fround.
pub fn noise(x: Value, y: Value, z: Value, seed: Value) -> Result<Value, String> {
    let x = numeric(&primitive(&x)?) as f32;
    let y = numeric(&primitive(&y)?) as f32;
    let z = numeric(&primitive(&z)?) as f32;
    let seed = primitive(&seed)?;
    let result = sampler::sample(x, y, z, |index| seed_index(index, &seed));
    Ok(js::number(f64::from(result)))
}
