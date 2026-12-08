use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use rand::Rng;
use serde_json::Value;
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;

const TIERS: [&str; 6] = [
    "plankton",
    "tooclever",
    "schooler",
    "rare",
    "deepcut",
    "krillion",
];
pub const TIER_SCORE: [usize; 6] = [10, 15, 30, 60, 85, 100];

#[derive(Clone, Debug)]
pub struct Answer {
    pub text: String,
    pub tier: usize,
}

impl Answer {
    pub fn tier_name(&self) -> &'static str {
        TIERS[self.tier]
    }
}

pub struct Prompt {
    pub text: String,
    pub key: String,
    pub answers: Vec<Answer>,
    keys: HashMap<String, usize>,
}

pub fn is_word_character(c: char) -> bool {
    matches!(
        get_general_category(c),
        GeneralCategory::UppercaseLetter
            | GeneralCategory::LowercaseLetter
            | GeneralCategory::TitlecaseLetter
            | GeneralCategory::ModifierLetter
            | GeneralCategory::OtherLetter
            | GeneralCategory::DecimalNumber
            | GeneralCategory::LetterNumber
            | GeneralCategory::OtherNumber
    )
}

pub fn is_js_space(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
        | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

pub fn collapse_space(text: &str) -> String {
    text.split(is_js_space)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalize(text: &str) -> String {
    let decomposed: String = text
        .nfkd()
        .filter(|ch| !matches!(ch, '\u{300}'..='\u{36f}'))
        .collect();
    let expanded = decomposed.to_lowercase().replace('&', " and ");
    expanded
        .split(|c| !is_word_character(c))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn base36(mut number: u64) -> String {
    let mut digits = Vec::new();
    loop {
        digits.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(number % 36) as usize] as char);
        number /= 36;
        if number == 0 {
            return digits.into_iter().rev().collect();
        }
    }
}

fn category_key(text: &str) -> String {
    let hash = collapse_space(&text.to_lowercase())
        .encode_utf16()
        .fold(0x811c9dc5_u32, |hash, unit| {
            (hash ^ u32::from(unit)).wrapping_mul(0x1000193)
        });
    base36(u64::from(hash))
}

impl Prompt {
    fn from_json(raw: &Value) -> Option<Self> {
        let text = raw.get("text")?.as_str()?.to_owned();
        let mut answers: Vec<Answer> = Vec::new();
        let mut keys = HashMap::<String, usize>::new();
        for item in raw.get("answers")?.as_array()? {
            let Some(answer) = item["answer"].as_str() else {
                continue;
            };
            let Some(tier) = TIERS
                .iter()
                .position(|name| item["tier"].as_str() == Some(name))
            else {
                continue;
            };
            let at = answers.len();
            answers.push(Answer {
                text: answer.to_owned(),
                tier,
            });
            for name in [answer.to_owned()].into_iter().chain(
                item["aliases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(super::js_string),
            ) {
                let key = normalize(&name);
                if !key.is_empty() && keys.get(&key).is_none_or(|old| answers[*old].tier < tier) {
                    keys.insert(key, at);
                }
            }
        }
        (answers.len() >= 12).then(|| Self {
            key: category_key(&text),
            text,
            answers,
            keys,
        })
    }

    pub fn find(&self, typed: &str) -> Option<(usize, Answer)> {
        let key = normalize(typed);
        if key.is_empty() {
            return None;
        }
        let forms = [Some(key.as_str()), key.strip_prefix("the ")];
        for form in forms.into_iter().flatten() {
            if let Some(at) = self.keys.get(form) {
                return Some((*at, self.answers[*at].clone()));
            }
        }
        for form in forms.into_iter().flatten() {
            if form.encode_utf16().count() < 4 {
                continue;
            }
            let candidates = if let Some(base) = form.strip_suffix("es") {
                vec![format!("{base}e"), base.to_owned()]
            } else if let Some(base) = form.strip_suffix('s') {
                vec![base.to_owned()]
            } else {
                vec![format!("{form}s"), format!("{form}es")]
            };
            for candidate in candidates {
                if let Some(at) = self.keys.get(&candidate) {
                    return Some((*at, self.answers[*at].clone()));
                }
            }
        }
        None
    }
}

#[derive(Default)]
pub struct Pool {
    pub prompts: Vec<Arc<Prompt>>,
    pub version: Option<String>,
}

impl Pool {
    pub fn update(&mut self, body: &Value) -> bool {
        let version = super::js_string(&body["version"]);
        if self.version.as_deref() == Some(&version) {
            return true;
        }
        let Some(prompts) = body["prompts"].as_array() else {
            return false;
        };
        let indexed: Vec<_> = prompts
            .iter()
            .filter_map(Prompt::from_json)
            .map(Arc::new)
            .collect();
        if indexed.is_empty() {
            return false;
        }
        self.prompts = indexed;
        self.version = Some(version);
        true
    }

    pub fn deal<'a>(
        &self,
        seen: impl Iterator<Item = &'a HashSet<String>> + Clone,
        dealt: &HashSet<String>,
    ) -> Option<Arc<Prompt>> {
        let fresh = self
            .prompts
            .iter()
            .any(|prompt| !dealt.contains(&prompt.key));
        let mut best = Vec::new();
        let mut best_seen = usize::MAX;
        for prompt in &self.prompts {
            if fresh && dealt.contains(&prompt.key) {
                continue;
            }
            let count = seen.clone().filter(|set| set.contains(&prompt.key)).count();
            if count < best_seen {
                best.clear();
                best_seen = count;
            }
            if count == best_seen {
                best.push(prompt);
            }
        }
        if best.is_empty() {
            None
        } else {
            Some(Arc::clone(best[rand::rng().random_range(0..best.len())]))
        }
    }
}
