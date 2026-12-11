//! Duration parsing: `2 ساعت`, `بیست و چهار ساعت`, `30m`, `2h`, `1d`, `1h30m`.
//!
//! A bare number without a unit is rejected on purpose.

use super::normalize::normalize;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadDuration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Word {
    Num(u64),
    Thousand,
    And,
}

const WORDS: &[(&str, Word)] = &[
    ("صفر", Word::Num(0)),
    ("یک", Word::Num(1)),
    ("یه", Word::Num(1)),
    ("دو", Word::Num(2)),
    ("سه", Word::Num(3)),
    ("چهار", Word::Num(4)),
    ("پنج", Word::Num(5)),
    ("شش", Word::Num(6)),
    ("شیش", Word::Num(6)),
    ("هفت", Word::Num(7)),
    ("هشت", Word::Num(8)),
    ("نه", Word::Num(9)),
    ("ده", Word::Num(10)),
    ("یازده", Word::Num(11)),
    ("دوازده", Word::Num(12)),
    ("سیزده", Word::Num(13)),
    ("چهارده", Word::Num(14)),
    ("پانزده", Word::Num(15)),
    ("پونزده", Word::Num(15)),
    ("شانزده", Word::Num(16)),
    ("هفده", Word::Num(17)),
    ("هجده", Word::Num(18)),
    ("نوزده", Word::Num(19)),
    ("بیست", Word::Num(20)),
    ("سی", Word::Num(30)),
    ("چهل", Word::Num(40)),
    ("پنجاه", Word::Num(50)),
    ("شصت", Word::Num(60)),
    ("هفتاد", Word::Num(70)),
    ("هشتاد", Word::Num(80)),
    ("نود", Word::Num(90)),
    ("صد", Word::Num(100)),
    ("یکصد", Word::Num(100)),
    ("دویست", Word::Num(200)),
    ("سیصد", Word::Num(300)),
    ("چهارصد", Word::Num(400)),
    ("پانصد", Word::Num(500)),
    ("ششصد", Word::Num(600)),
    ("هفتصد", Word::Num(700)),
    ("هشتصد", Word::Num(800)),
    ("نهصد", Word::Num(900)),
    ("هزار", Word::Thousand),
    ("و", Word::And),
];

fn dict() -> &'static Vec<(String, Word)> {
    static D: OnceLock<Vec<(String, Word)>> = OnceLock::new();
    D.get_or_init(|| {
        let mut v: Vec<(String, Word)> = WORDS.iter().map(|(s, w)| (normalize(s), *w)).collect();
        // longest first so that greedy prefix matching prefers e.g. "سیصد" over "سی"
        v.sort_by_key(|(s, _)| std::cmp::Reverse(s.chars().count()));
        v
    })
}

/// Split a glued Persian number phrase into words (backtracking).
fn segment(s: &str) -> Option<Vec<Word>> {
    if s.is_empty() {
        return Some(vec![]);
    }
    for (w, word) in dict() {
        if let Some(rest) = s.strip_prefix(w.as_str()) {
            if let Some(mut tail) = segment(rest) {
                let mut out = vec![*word];
                out.append(&mut tail);
                return Some(out);
            }
        }
    }
    None
}

fn words_value(words: &[Word]) -> Option<u64> {
    let mut total: u64 = 0;
    let mut current: u64 = 0;
    let mut any = false;
    for w in words {
        match w {
            Word::Num(v) => {
                current = current.checked_add(*v)?;
                any = true;
            }
            Word::Thousand => {
                total = total.checked_add(current.max(1).checked_mul(1000)?)?;
                current = 0;
                any = true;
            }
            Word::And => {}
        }
    }
    any.then(|| total + current)
}

/// Seconds per unit word, if `s` (already normalised) is a unit.
pub fn unit_secs(s: &str) -> Option<u64> {
    Some(match s {
        "ثانیه" | "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "دقیقه" | "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "ساعت" | "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
        "روز" | "d" | "day" | "days" => 86_400,
        "هفته" | "w" | "week" | "weeks" => 604_800,
        "ماه" | "mo" | "month" | "months" => 2_592_000,
        "سال" | "y" | "year" | "years" => 31_536_000,
        _ => return None,
    })
}

/// Is this token exactly a unit word (`ساعت`, `h`, ...), with no number glued to it?
pub fn is_unit_token(tok: &str) -> bool {
    unit_secs(&normalize(tok)).is_some()
}

#[derive(Debug, PartialEq)]
enum Piece<'a> {
    Digits(&'a str),
    Text(&'a str),
}

fn pieces(s: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut prev_digit: Option<bool> = None;
    for (i, c) in s.char_indices() {
        let d = c.is_ascii_digit();
        if let Some(p) = prev_digit {
            if p != d {
                let seg = &s[start..i];
                out.push(if p { Piece::Digits(seg) } else { Piece::Text(seg) });
                start = i;
            }
        }
        prev_digit = Some(d);
    }
    if let Some(p) = prev_digit {
        let seg = &s[start..];
        out.push(if p { Piece::Digits(seg) } else { Piece::Text(seg) });
    }
    out
}

/// Parse tokens as a duration. Empty input → `Ok(None)` (no duration given).
pub fn parse_duration<S: AsRef<str>>(tokens: &[S]) -> Result<Option<u64>, BadDuration> {
    if tokens.is_empty() {
        return Ok(None);
    }
    let mut total: u64 = 0;
    let mut pending: Option<u64> = None;
    let mut words: Vec<Word> = Vec::new();

    for tok in tokens {
        let n = normalize(tok.as_ref());
        for p in pieces(&n) {
            match p {
                Piece::Digits(d) => {
                    if pending.is_some() || !words.is_empty() {
                        return Err(BadDuration);
                    }
                    pending = Some(d.parse::<u64>().map_err(|_| BadDuration)?);
                }
                Piece::Text(t) => {
                    if let Some(u) = unit_secs(t) {
                        let value = if let Some(v) = pending.take() {
                            v
                        } else if !words.is_empty() {
                            let v = words_value(&words).ok_or(BadDuration)?;
                            words.clear();
                            v
                        } else {
                            return Err(BadDuration);
                        };
                        total = value
                            .checked_mul(u)
                            .and_then(|x| total.checked_add(x))
                            .ok_or(BadDuration)?;
                    } else if t == "و" {
                        // connector between pairs ("1 ساعت و 30 دقیقه")
                        if pending.is_some() {
                            return Err(BadDuration);
                        }
                        if !words.is_empty() {
                            words.push(Word::And);
                        }
                    } else {
                        if pending.is_some() {
                            return Err(BadDuration);
                        }
                        let mut seg = segment(t).ok_or(BadDuration)?;
                        words.append(&mut seg);
                    }
                }
            }
        }
    }
    if pending.is_some() || !words.is_empty() || total == 0 {
        return Err(BadDuration);
    }
    Ok(Some(total))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Result<Option<u64>, BadDuration> {
        let toks: Vec<&str> = s.split_whitespace().collect();
        parse_duration(&toks)
    }

    #[test]
    fn empty_is_none() {
        assert_eq!(d(""), Ok(None));
    }

    #[test]
    fn digit_units() {
        for (s, v) in [
            ("2 ساعت", 7200),
            ("۲ ساعت", 7200),
            ("٢ ساعت", 7200),
            ("2ساعت", 7200),
            ("30 دقیقه", 1800),
            ("45 ثانیه", 45),
            ("1 روز", 86_400),
            ("2 هفته", 1_209_600),
            ("1 ماه", 2_592_000),
            ("1 سال", 31_536_000),
            ("30m", 1800),
            ("2h", 7200),
            ("1d", 86_400),
            ("10s", 10),
            ("1w", 604_800),
            ("2 hours", 7200),
            ("5 min", 300),
            ("1 day", 86_400),
            ("2H", 7200),
            ("1h30m", 5400),
            ("1 ساعت و 30 دقیقه", 5400),
            ("1 ساعت 30 دقیقه", 5400),
        ] {
            assert_eq!(d(s), Ok(Some(v)), "{s}");
        }
    }

    #[test]
    fn word_numbers() {
        for (s, v) in [
            ("دو ساعت", 7200),
            ("بیست و چهار ساعت", 86_400),
            ("بیست‌وچهار ساعت", 86_400),
            ("بیستوچهار ساعت", 86_400),
            ("سی دقیقه", 1800),
            ("سیصد ثانیه", 300),
            ("یک روز", 86_400),
            ("یه ساعت", 3600),
            ("ده دقیقه", 600),
            ("پانزده دقیقه", 900),
            ("نود دقیقه", 5400),
            ("صد ثانیه", 100),
            ("یکصد و بیست ثانیه", 120),
            ("هزار ثانیه", 1000),
            ("دو هزار ثانیه", 2000),
            ("دو هزار و پانصد ثانیه", 2500),
            ("هفت روز", 604_800),
            ("نه دقیقه", 540),
            ("دوازده ساعت", 43_200),
        ] {
            assert_eq!(d(s), Ok(Some(v)), "{s}");
        }
    }

    #[test]
    fn rejects() {
        for s in [
            "2", "۲", "ساعت", "2 foo", "abc", "0 ساعت", "0m", "2 ساعت x", "1 2 ساعت", "و",
            "بیست", "چهار", "ساعت 2", "2 و", "-5m",
        ] {
            assert_eq!(d(s), Err(BadDuration), "{s}");
        }
    }

    #[test]
    fn overflow_is_rejected() {
        assert_eq!(d("99999999999999999999 d"), Err(BadDuration));
        assert_eq!(d("18446744073709551615 y"), Err(BadDuration));
    }

    #[test]
    fn unit_detection() {
        assert!(is_unit_token("ساعت"));
        assert!(!is_unit_token("2h")); // number glued: not a bare unit
        assert!(is_unit_token("Hours"));
        assert!(!is_unit_token("12345"));
        assert!(!is_unit_token("@user"));
    }
}
