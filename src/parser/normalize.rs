//! Text normalisation for command matching.
//!
//! Matching ignores case, whitespace, ZWNJ, tatweel and diacritics, maps the
//! Arabic forms of yeh/kaf to the Persian ones and converts Persian/Arabic
//! digits to ASCII.

/// One normalised character together with its byte span in the source text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NChar {
    pub c: char,
    pub start: usize,
    pub end: usize,
}

/// Normalise a single char. `None` means "skip this char entirely".
pub fn norm_char(c: char) -> Option<char> {
    if c.is_whitespace() {
        return None;
    }
    match c {
        // ZWNJ, ZWJ, LRM, RLM, tatweel, BOM
        '\u{200c}' | '\u{200d}' | '\u{200e}' | '\u{200f}' | '\u{0640}' | '\u{feff}' => None,
        // Arabic diacritics and small marks
        '\u{064b}'..='\u{065f}' | '\u{0670}' | '\u{06d6}'..='\u{06ed}' => None,
        'ي' | 'ى' | 'ئ' => Some('ی'),
        'ك' => Some('ک'),
        'ة' | 'ۀ' => Some('ه'),
        'أ' | 'إ' | 'ٱ' | 'آ' => Some('ا'),
        'ؤ' => Some('و'),
        '۰'..='۹' => Some(((c as u32 - '۰' as u32) as u8 + b'0') as char),
        '٠'..='٩' => Some(((c as u32 - '٠' as u32) as u8 + b'0') as char),
        _ => c.to_lowercase().next(),
    }
}

/// Normalised characters with byte offsets into `s`.
pub fn stream(s: &str) -> Vec<NChar> {
    s.char_indices()
        .filter_map(|(i, c)| {
            norm_char(c).map(|n| NChar {
                c: n,
                start: i,
                end: i + c.len_utf8(),
            })
        })
        .collect()
}

/// Fully normalised string (whitespace removed).
pub fn normalize(s: &str) -> String {
    s.chars().filter_map(norm_char).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits() {
        assert_eq!(normalize("۱۲۳"), "123");
        assert_eq!(normalize("٤٥٦"), "456");
        assert_eq!(normalize("۰٩"), "09");
    }

    #[test]
    fn letters_and_spaces() {
        assert_eq!(normalize("حذف بن"), "حذفبن");
        assert_eq!(normalize("حذف\u{200c}بن"), "حذفبن");
        assert_eq!(normalize("HazfBan"), "hazfban");
        assert_eq!(normalize("كيك"), "کیک");
        assert_eq!(normalize("سکــوت"), "سکوت");
        assert_eq!(normalize("آیدی"), "ایدی");
    }

    #[test]
    fn diacritics_removed() {
        assert_eq!(normalize("بَن"), "بن");
    }

    #[test]
    fn stream_offsets() {
        let s = stream("a b");
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].start, 2);
    }
}
