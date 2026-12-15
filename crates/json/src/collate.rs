//! Key order of Foundation's `.sortedKeys`.
//!
//! Foundation sorts keys with a numeric, case-insensitive, forced-ordering string
//! comparison that follows the Unicode root collation. This module reproduces that
//! order exactly for ASCII keys:
//!
//! 1. primary weights, compared left to right: whitespace, then punctuation and symbols
//!    in collation order (`_ - , ; : ! ? . ' " ( ) [ ] { } @ * / \ & # % ` ^ + < = > | ~ $`),
//!    then digit runs by numeric value, then letters case-folded;
//! 2. secondary weights (accents);
//! 3. tertiary weights, left to right: lowercase before uppercase, and for equal
//!    numbers fewer leading zeros first;
//! 4. finally the raw bytes.
//!
//! Latin-1 letters are folded to their base letter with an accent weight, `ß` and `æ`
//! expand to two letters; other scripts and symbols are ordered by code point within
//! their class, which only approximates the full collation.

use std::cmp::Ordering;

const PUNCT_ORDER: &[u8] = b" _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Primary {
    Space(u32),
    Punct(u32),
    Symbol(u32),
    /// Digit run without leading zeros: compared by length, then digits.
    Number(usize, Vec<u8>),
    Letter(u32),
    OtherLetter(u32),
}

struct Element {
    primary: Primary,
    secondary: u8,
    tertiary: u32,
}

fn latin1_fold(c: char) -> Option<(char, u8)> {
    // (base letter, accent weight): acute 1, grave 2, circumflex 3, ring 4,
    // diaeresis 5, tilde 6, cedilla 7, stroke 8.
    let lower = match c {
        'À'..='Þ' => char::from_u32(c as u32 + 0x20)?,
        _ => c,
    };
    let r = match lower {
        'à' => ('a', 2),
        'á' => ('a', 1),
        'â' => ('a', 3),
        'ã' => ('a', 6),
        'ä' => ('a', 5),
        'å' => ('a', 4),
        'ç' => ('c', 7),
        'è' => ('e', 2),
        'é' => ('e', 1),
        'ê' => ('e', 3),
        'ë' => ('e', 5),
        'ì' => ('i', 2),
        'í' => ('i', 1),
        'î' => ('i', 3),
        'ï' => ('i', 5),
        'ð' => ('d', 8),
        'ñ' => ('n', 6),
        'ò' => ('o', 2),
        'ó' => ('o', 1),
        'ô' => ('o', 3),
        'õ' => ('o', 6),
        'ö' => ('o', 5),
        'ø' => ('o', 8),
        'ù' => ('u', 2),
        'ú' => ('u', 1),
        'û' => ('u', 3),
        'ü' => ('u', 5),
        'ý' => ('y', 1),
        'ÿ' => ('y', 5),
        _ => return None,
    };
    Some(r)
}

fn elements(s: &str) -> Vec<Element> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let run: Vec<u8> = chars[start..i].iter().map(|&d| d as u8).collect();
            let zeros = run.iter().take_while(|&&d| d == b'0').count();
            out.push(Element {
                primary: Primary::Number(run.len() - zeros, run[zeros..].to_vec()),
                secondary: 0,
                tertiary: zeros as u32,
            });
            continue;
        }
        i += 1;
        let code = c as u32;
        if c.is_ascii_alphabetic() {
            out.push(Element {
                primary: Primary::Letter(c.to_ascii_lowercase() as u32),
                secondary: 0,
                tertiary: c.is_ascii_uppercase() as u32,
            });
        } else if let Some(pos) = PUNCT_ORDER.iter().position(|&p| p as char == c) {
            let primary = if c == ' ' {
                Primary::Space(code)
            } else {
                Primary::Punct(pos as u32)
            };
            out.push(Element {
                primary,
                secondary: 0,
                tertiary: 0,
            });
        } else if c.is_whitespace() || c.is_control() {
            out.push(Element {
                primary: Primary::Space(code),
                secondary: 0,
                tertiary: 0,
            });
        } else if let Some((base, accent)) = latin1_fold(c) {
            out.push(Element {
                primary: Primary::Letter(base as u32),
                secondary: accent,
                tertiary: c.is_uppercase() as u32,
            });
        } else if c == 'ß' || c == 'æ' || c == 'Æ' {
            let (a, b, t) = match c {
                'ß' => ('s', 's', 2),
                'æ' => ('a', 'e', 2),
                _ => ('a', 'e', 3),
            };
            for base in [a, b] {
                out.push(Element {
                    primary: Primary::Letter(base as u32),
                    secondary: 0,
                    tertiary: t,
                });
            }
        } else if c.is_alphabetic() {
            let folded = if c == 'µ' {
                'μ'
            } else {
                c.to_lowercase().next().unwrap_or(c)
            };
            out.push(Element {
                primary: Primary::OtherLetter(folded as u32),
                secondary: 0,
                tertiary: c.is_uppercase() as u32,
            });
        } else {
            out.push(Element {
                primary: Primary::Symbol(code),
                secondary: 0,
                tertiary: 0,
            });
        }
    }
    out
}

/// Compares two object keys in Foundation `.sortedKeys` order.
pub fn compare_keys(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let ea = elements(a);
    let eb = elements(b);
    let primary = ea
        .iter()
        .map(|e| &e.primary)
        .cmp(eb.iter().map(|e| &e.primary));
    if primary != Ordering::Equal {
        return primary;
    }
    let secondary = ea
        .iter()
        .map(|e| e.secondary)
        .cmp(eb.iter().map(|e| e.secondary));
    if secondary != Ordering::Equal {
        return secondary;
    }
    let tertiary = ea
        .iter()
        .map(|e| e.tertiary)
        .cmp(eb.iter().map(|e| e.tertiary));
    if tertiary != Ordering::Equal {
        return tertiary;
    }
    a.as_bytes().cmp(b.as_bytes())
}
