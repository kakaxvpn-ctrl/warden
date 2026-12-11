//! Target (user) tokens: `@username` or a numeric id.

use super::normalize::normalize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Lower-cased username without the leading `@`.
    Username(String),
    Id(i64),
}

/// Parse a single token as a target.
pub fn parse_target_token(tok: &str) -> Option<Target> {
    let n = normalize(tok);
    if let Some(name) = n.strip_prefix('@') {
        let len = name.chars().count();
        let ok = (5..=32).contains(&len)
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
        return ok.then(|| Target::Username(name.to_string()));
    }
    if (5..=15).contains(&n.len()) && n.chars().all(|c| c.is_ascii_digit()) {
        return n.parse::<i64>().ok().filter(|v| *v > 0).map(Target::Id);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usernames() {
        assert_eq!(parse_target_token("@Ali_123"), Some(Target::Username("ali_123".into())));
        assert_eq!(parse_target_token("@abcde"), Some(Target::Username("abcde".into())));
        assert_eq!(parse_target_token("@abcd"), None); // too short
        assert_eq!(parse_target_token("@1abcde"), None); // starts with digit
        assert_eq!(parse_target_token("@ab-cde"), None);
        assert_eq!(parse_target_token("@"), None);
        assert_eq!(parse_target_token("user"), None);
    }

    #[test]
    fn ids() {
        assert_eq!(parse_target_token("123456789"), Some(Target::Id(123456789)));
        assert_eq!(parse_target_token("۱۲۳۴۵۶۷۸۹"), Some(Target::Id(123456789)));
        assert_eq!(parse_target_token("1234"), None);
        assert_eq!(parse_target_token("0000000"), None);
        assert_eq!(parse_target_token("1234567890123456"), None);
        assert_eq!(parse_target_token("12a4567"), None);
    }
}
