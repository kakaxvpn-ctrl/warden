//! Command alias table. Aliases are written naturally and normalised at
//! start-up; matching tries the longest alias first.

use super::normalize::normalize;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Ban,
    Unban,
    Kick,
    Mute,
    Unmute,
    Warn,
    Unwarn,
    ResetWarn,
    Del,
    DelAll,
    Pin,
    Unpin,
    UnpinAll,
    SetAdmin,
    SetSudo,
    SetVip,
    Demote,
    Lock,
    Unlock,
    LockList,
    LockGroup,
    UnlockGroup,
    AutoLock,
    Restrain,
    Unrestrain,
    RestrainList,
    Start,
}

/// (kind, aliases, slash_only)
const TABLE: &[(Kind, &[&str], bool)] = &[
    (Kind::Ban, &["بن", "ban", "سیک", "sik"], false),
    (Kind::Unban, &["حذف بن", "hazf ban", "unban", "آنبن", "انبن"], false),
    (Kind::Kick, &["اخراج", "kick"], false),
    (Kind::Mute, &["سکوت", "mute", "خفه"], false),
    (Kind::Unmute, &["حذف سکوت", "unmute"], false),
    (Kind::Warn, &["اخطار", "warn"], false),
    (Kind::Unwarn, &["حذف اخطار", "unwarn"], false),
    (Kind::ResetWarn, &["ریست اخطار", "reset warn", "resetwarn", "resetwarns"], false),
    (Kind::Del, &["حذف", "del", "delete"], false),
    (Kind::DelAll, &["حذف همه", "delall"], false),
    (Kind::Pin, &["سنجاق", "pin"], false),
    (Kind::Unpin, &["حذف پین", "حذف سنجاق", "unpin"], false),
    (
        Kind::UnpinAll,
        &["برداشتن همه پین ها", "حذف همه پین ها", "unpinall", "unpin all"],
        false,
    ),
    (Kind::SetAdmin, &["تنظیم مدیر", "تنظیم ادمین", "set admin", "setadmin"], false),
    (Kind::SetSudo, &["تنظیم سودو", "set sudo", "setsudo"], false),
    (Kind::SetVip, &["تنظیم ویژه", "set vip", "setvip"], false),
    (Kind::Demote, &["عزل", "demote"], false),
    (Kind::Lock, &["قفل", "lock"], false),
    (Kind::Unlock, &["بازکردن", "باز کردن", "unlock"], false),
    (Kind::LockList, &["لیست قفل ها", "قفل لیست", "lock list", "locklist", "locks"], false),
    (Kind::LockGroup, &["قفل گروه", "lock group", "lockgroup"], false),
    (Kind::UnlockGroup, &["بازکردن گروه", "باز کردن گروه", "unlock group", "unlockgroup"], false),
    (Kind::AutoLock, &["قفل خودکار", "auto lock", "autolock"], false),
    (Kind::Restrain, &["محدود", "restrain"], false),
    (Kind::Unrestrain, &["حذف محدودیت", "unrestrain"], false),
    (
        Kind::RestrainList,
        &["لیست محدودیت", "لیست محدودیت ها", "restrain list", "restrainlist", "restrains"],
        false,
    ),
    (Kind::Start, &["start"], true),
];

pub struct AliasEntry {
    pub chars: Vec<char>,
    pub kind: Kind,
    pub slash_only: bool,
}

/// All aliases, normalised, longest first.
pub fn table() -> &'static [AliasEntry] {
    static T: OnceLock<Vec<AliasEntry>> = OnceLock::new();
    T.get_or_init(|| {
        let mut v = Vec::new();
        for (kind, aliases, slash_only) in TABLE {
            for a in *aliases {
                v.push(AliasEntry {
                    chars: normalize(a).chars().collect(),
                    kind: *kind,
                    slash_only: *slash_only,
                });
            }
        }
        v.sort_by_key(|e| std::cmp::Reverse(e.chars.len()));
        v
    })
}

/// Lock / restrain content types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LockType {
    Link,
    Forward,
    Photo,
    Video,
    Gif,
    Sticker,
    Voice,
    File,
    Poll,
    Mention,
}

impl LockType {
    pub const ALL: [LockType; 10] = [
        LockType::Link,
        LockType::Forward,
        LockType::Photo,
        LockType::Video,
        LockType::Gif,
        LockType::Sticker,
        LockType::Voice,
        LockType::File,
        LockType::Poll,
        LockType::Mention,
    ];

    /// Stable key stored in the database.
    pub fn key(self) -> &'static str {
        match self {
            LockType::Link => "link",
            LockType::Forward => "forward",
            LockType::Photo => "photo",
            LockType::Video => "video",
            LockType::Gif => "gif",
            LockType::Sticker => "sticker",
            LockType::Voice => "voice",
            LockType::File => "file",
            LockType::Poll => "poll",
            LockType::Mention => "mention",
        }
    }

    pub fn from_key(k: &str) -> Option<LockType> {
        LockType::ALL.into_iter().find(|t| t.key() == k)
    }

    /// Persian display name.
    pub fn fa(self) -> &'static str {
        match self {
            LockType::Link => "لینک",
            LockType::Forward => "فوروارد",
            LockType::Photo => "عکس",
            LockType::Video => "ویدیو",
            LockType::Gif => "گیف",
            LockType::Sticker => "استیکر",
            LockType::Voice => "ویس",
            LockType::File => "فایل",
            LockType::Poll => "نظرسنجی",
            LockType::Mention => "منشن",
        }
    }
}

const LOCK_NAMES: &[(LockType, &[&str])] = &[
    (LockType::Link, &["link", "links", "url", "لینک", "لینکها", "لینک ها"]),
    (LockType::Forward, &["forward", "fwd", "فوروارد", "فورواردی"]),
    (LockType::Photo, &["photo", "photos", "pic", "عکس", "تصویر", "عکسها"]),
    (LockType::Video, &["video", "videos", "ویدیو", "ویدئو", "فیلم"]),
    (LockType::Gif, &["gif", "gifs", "گیف", "انیمیشن"]),
    (LockType::Sticker, &["sticker", "stickers", "استیکر", "استیکرها"]),
    (
        LockType::Voice,
        &["voice", "vm", "ویس", "ویس و ویدیو مسیج", "ویدیو مسیج", "ویدیومسیج", "ویدئو مسیج"],
    ),
    (LockType::File, &["file", "document", "doc", "فایل", "سند"]),
    (LockType::Poll, &["poll", "polls", "نظرسنجی", "نظر سنجی"]),
    (LockType::Mention, &["mention", "mentions", "tag", "منشن", "تگ", "تگ کردن"]),
];

/// Parse a (possibly multi-word) lock type name.
pub fn parse_lock_type(s: &str) -> Option<LockType> {
    let n = normalize(s);
    if n.is_empty() {
        return None;
    }
    LOCK_NAMES
        .iter()
        .find(|(_, names)| names.iter().any(|x| normalize(x) == n))
        .map(|(t, _)| *t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_sorted_longest_first() {
        let t = table();
        assert!(t.windows(2).all(|w| w[0].chars.len() >= w[1].chars.len()));
    }

    #[test]
    fn lock_type_names() {
        assert_eq!(parse_lock_type("لینک"), Some(LockType::Link));
        assert_eq!(parse_lock_type("LINK"), Some(LockType::Link));
        assert_eq!(parse_lock_type("ویس"), Some(LockType::Voice));
        assert_eq!(parse_lock_type("ویس و ویدیو مسیج"), Some(LockType::Voice));
        assert_eq!(parse_lock_type("تگ"), Some(LockType::Mention));
        assert_eq!(parse_lock_type("گروه"), None);
        assert_eq!(parse_lock_type(""), None);
    }

    #[test]
    fn lock_type_keys_round_trip() {
        for t in LockType::ALL {
            assert_eq!(LockType::from_key(t.key()), Some(t));
            assert_eq!(parse_lock_type(t.key()), Some(t));
            assert_eq!(parse_lock_type(t.fa()), Some(t));
        }
    }
}
