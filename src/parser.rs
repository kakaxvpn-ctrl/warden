//! Pure command parser: `parse(text) -> Option<ParsedCommand>`. No I/O.
//!
//! The whole message must fit a command's grammar; a message that merely
//! *starts* with an alias (e.g. "بنده") is not a command.

use crate::perms::Role;
pub use aliases::LockType;
use aliases::{parse_lock_type, Kind};
pub use target::Target;

/// Messages longer than this are never commands.
const MAX_COMMAND_LEN: usize = 600;
/// Upper bound for `حذف N`.
pub const MAX_DEL_N: u32 = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoLockArg {
    /// Turn on with the default window (22:30–07:30).
    Default,
    /// Minutes since midnight, Asia/Tehran: (start, end).
    Range(u16, u16),
    Off,
}

pub const DEFAULT_AUTOLOCK: (u16, u16) = (22 * 60 + 30, 7 * 60 + 30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Start,
    /// `/kkk` (private chat, SUDO+): the bot works in every group.
    AnyGroupOn,
    /// `/offkkk` (private chat, SUDO+): the bot works only in `GROUP_CHAT_ID`.
    AnyGroupOff,
    Ban {
        duration: Option<u64>,
    },
    Unban,
    Kick,
    Mute {
        duration: Option<u64>,
    },
    Unmute,
    Warn {
        reason: Option<String>,
    },
    Unwarn,
    ResetWarn,
    DelReply,
    DelN(u32),
    DelAll,
    Pin,
    Unpin,
    UnpinAll,
    SetRole(Role),
    Demote,
    Lock(LockType),
    Unlock(LockType),
    LockList,
    LockGroup,
    UnlockGroup,
    AutoLock(AutoLockArg),
    Restrain {
        kind: LockType,
        duration: Option<u64>,
    },
    Unrestrain {
        kind: Option<LockType>,
    },
    RestrainList,
    /// `/onbot` (ADMIN+): AI answers in this chat are turned back on.
    BotOn,
    /// `/offbot` (ADMIN+): AI answers in this chat are temporarily turned off.
    BotOff,
    /// `/list` (ADMIN+): blank-line separated slides, each sent as its own reply.
    List(String),
}

impl Command {
    /// Commands that only make sense in the bot's private chat.
    pub fn private_only(&self) -> bool {
        matches!(self, Command::AnyGroupOn | Command::AnyGroupOff)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    pub command: Command,
    /// `None` means "use the replied-to user" (or no user needed).
    pub target: Option<Target>,
}

impl ParsedCommand {
    fn new(command: Command, target: Option<Target>) -> Option<Self> {
        Some(ParsedCommand { command, target })
    }
}

/// Parse a message text. Returns `None` when it is not a (complete) command.
pub fn parse(text: &str) -> Option<ParsedCommand> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    // `/list` carries a free-form multi-line payload; handle it before the
    // generic grammar (and before the command-length cap).
    if let Some(payload) = list_payload(t) {
        return ParsedCommand::new(Command::List(payload), None);
    }
    if t.chars().count() > MAX_COMMAND_LEN {
        return None;
    }
    let (body, slash) = strip_slash(t);
    let stream = normalize::stream(&body);
    if stream.is_empty() {
        return None;
    }
    for entry in aliases::table() {
        if entry.slash_only && !slash {
            continue;
        }
        let n = entry.chars.len();
        if stream.len() < n || !stream.iter().zip(&entry.chars).all(|(s, c)| s.c == *c) {
            continue;
        }
        let rest = &body[stream[n - 1].end..];
        // Word boundary: the alias must not continue into more letters.
        if rest.chars().next().is_some_and(|c| c.is_alphabetic()) {
            continue;
        }
        if let Some(cmd) = parse_args(entry.kind, rest) {
            return Some(cmd);
        }
    }
    None
}

/// `/list ...` (slash only, optional `@botname`). Keeps the raw payload:
/// newlines and blank lines are meaningful (slide separators).
fn list_payload(t: &str) -> Option<String> {
    let r = t.strip_prefix('/')?;
    let end = r.find(char::is_whitespace).unwrap_or(r.len());
    let word = r[..end].split('@').next().unwrap_or("");
    if !word.eq_ignore_ascii_case("list") {
        return None;
    }
    Some(r[end..].trim().to_string())
}

/// Remove a leading `/` and a `@botname` suffix of the first word.
fn strip_slash(t: &str) -> (String, bool) {
    let Some(r) = t.strip_prefix('/') else {
        return (t.to_string(), false);
    };
    let end = r.find(char::is_whitespace).unwrap_or(r.len());
    let (word, tail) = r.split_at(end);
    let word = word.split('@').next().unwrap_or("");
    (format!("{word}{tail}"), true)
}

fn tokens(rest: &str) -> Vec<String> {
    rest.split_whitespace().map(str::to_string).collect()
}

/// Remove and return the first target token found anywhere in `toks`.
/// A number directly followed by a bare unit word (`12345 ساعت`) is a
/// duration, not an id.
fn take_target(toks: &mut Vec<String>) -> Option<Target> {
    for i in 0..toks.len() {
        if let Some(t) = target::parse_target_token(&toks[i]) {
            let followed_by_unit = toks.get(i + 1).is_some_and(|n| duration::is_unit_token(n));
            if !followed_by_unit {
                toks.remove(i);
                return Some(t);
            }
        }
    }
    None
}

fn parse_args(kind: Kind, rest: &str) -> Option<ParsedCommand> {
    let mut toks = tokens(rest);
    match kind {
        Kind::Start | Kind::AnyGroupOn | Kind::AnyGroupOff | Kind::BotOn | Kind::BotOff => {
            if !toks.is_empty() {
                return None;
            }
            let command = match kind {
                Kind::AnyGroupOn => Command::AnyGroupOn,
                Kind::AnyGroupOff => Command::AnyGroupOff,
                Kind::BotOn => Command::BotOn,
                Kind::BotOff => Command::BotOff,
                _ => Command::Start,
            };
            ParsedCommand::new(command, None)
        }
        Kind::Ban | Kind::Mute => {
            let target = take_target(&mut toks);
            let duration = duration::parse_duration(&toks).ok()?;
            let command = if kind == Kind::Ban { Command::Ban { duration } } else { Command::Mute { duration } };
            ParsedCommand::new(command, target)
        }
        Kind::Unban
        | Kind::Kick
        | Kind::Unmute
        | Kind::Unwarn
        | Kind::ResetWarn
        | Kind::Demote
        | Kind::DelAll
        | Kind::SetAdmin
        | Kind::SetSudo
        | Kind::SetVip => {
            let target = take_target(&mut toks);
            if !toks.is_empty() {
                return None;
            }
            let command = match kind {
                Kind::Unban => Command::Unban,
                Kind::Kick => Command::Kick,
                Kind::Unmute => Command::Unmute,
                Kind::Unwarn => Command::Unwarn,
                Kind::ResetWarn => Command::ResetWarn,
                Kind::Demote => Command::Demote,
                Kind::DelAll => Command::DelAll,
                Kind::SetAdmin => Command::SetRole(Role::Admin),
                Kind::SetSudo => Command::SetRole(Role::Sudo),
                _ => Command::SetRole(Role::Vip),
            };
            ParsedCommand::new(command, target)
        }
        Kind::Warn => {
            let target = match toks.first().and_then(|t| target::parse_target_token(t)) {
                Some(t) => {
                    toks.remove(0);
                    Some(t)
                }
                None => None,
            };
            let reason = (!toks.is_empty()).then(|| toks.join(" "));
            ParsedCommand::new(Command::Warn { reason }, target)
        }
        Kind::Del => match toks.as_slice() {
            [] => ParsedCommand::new(Command::DelReply, None),
            [n] => {
                let n = normalize::normalize(n);
                if !n.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                let v: u32 = n.parse().ok()?;
                (1..=MAX_DEL_N).contains(&v).then_some(())?;
                ParsedCommand::new(Command::DelN(v), None)
            }
            _ => None,
        },
        Kind::Pin | Kind::Unpin | Kind::UnpinAll | Kind::LockList | Kind::LockGroup | Kind::UnlockGroup => {
            if !toks.is_empty() {
                return None;
            }
            let command = match kind {
                Kind::Pin => Command::Pin,
                Kind::Unpin => Command::Unpin,
                Kind::UnpinAll => Command::UnpinAll,
                Kind::LockList => Command::LockList,
                Kind::LockGroup => Command::LockGroup,
                _ => Command::UnlockGroup,
            };
            ParsedCommand::new(command, None)
        }
        Kind::Lock | Kind::Unlock => {
            let ty = parse_lock_type(&toks.join(" "))?;
            let command = if kind == Kind::Lock { Command::Lock(ty) } else { Command::Unlock(ty) };
            ParsedCommand::new(command, None)
        }
        Kind::AutoLock => {
            let arg = parse_autolock(&toks)?;
            ParsedCommand::new(Command::AutoLock(arg), None)
        }
        Kind::Restrain => {
            let target = take_target(&mut toks);
            if toks.is_empty() {
                return None;
            }
            // The type may be one or several words ("ویس و ویدیو مسیج"): take the
            // longest leading run that is a type, the rest must be a duration.
            for take in (1..=toks.len().min(4)).rev() {
                if let Some(ty) = parse_lock_type(&toks[..take].join(" ")) {
                    if let Ok(duration) = duration::parse_duration(&toks[take..]) {
                        return ParsedCommand::new(Command::Restrain { kind: ty, duration }, target);
                    }
                }
            }
            None
        }
        Kind::Unrestrain => {
            let target = take_target(&mut toks);
            let kind = if toks.is_empty() { None } else { Some(parse_lock_type(&toks.join(" "))?) };
            ParsedCommand::new(Command::Unrestrain { kind }, target)
        }
        Kind::RestrainList => {
            let target = take_target(&mut toks);
            if !toks.is_empty() {
                return None;
            }
            ParsedCommand::new(Command::RestrainList, target)
        }
    }
}

/// `HH:MM` (1–2 digit hour) → minutes since midnight.
fn parse_hhmm(s: &str) -> Option<u16> {
    let (h, m) = s.split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 {
        return None;
    }
    if !h.chars().all(|c| c.is_ascii_digit()) || !m.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn parse_autolock(toks: &[String]) -> Option<AutoLockArg> {
    if toks.is_empty() {
        return Some(AutoLockArg::Default);
    }
    let joined = normalize::normalize(&toks.join(" "));
    match joined.as_str() {
        "off" | "خاموش" | "غیرفعال" => return Some(AutoLockArg::Off),
        "on" | "روشن" | "فعال" => return Some(AutoLockArg::Default),
        _ => {}
    }
    let sep = ["تا", "to", "-", "–"].iter().find_map(|s| joined.find(s).map(|i| (i, s.len())))?;
    let (a, b) = (&joined[..sep.0], &joined[sep.0 + sep.1..]);
    let (a, b) = (parse_hhmm(a)?, parse_hhmm(b)?);
    (a != b).then_some(AutoLockArg::Range(a, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Option<ParsedCommand> {
        parse(s)
    }

    fn cmd(s: &str) -> Command {
        p(s).unwrap_or_else(|| panic!("not a command: {s:?}")).command
    }

    fn none(s: &str) {
        assert!(p(s).is_none(), "should NOT parse: {s:?} -> {:?}", p(s));
    }

    fn user(n: &str) -> Option<Target> {
        Some(Target::Username(n.to_string()))
    }

    const SPACINGS: &[&str] = &["", " ", "  ", "\u{200c}", " \u{200c} "];

    #[test]
    fn ban_synonyms_case_and_spacing() {
        for alias in ["بن", "ban", "BAN", "Ban", "سیک", "sik", "SiK"] {
            assert_eq!(cmd(alias), Command::Ban { duration: None });
            assert_eq!(cmd(&format!("/{alias}")), Command::Ban { duration: None });
            assert_eq!(cmd(&format!("  {alias}  ")), Command::Ban { duration: None });
        }
    }

    #[test]
    fn unban_variants_all_equal() {
        for t in [
            "حذف بن",
            "حذفبن",
            "حذف\u{200c}بن",
            "حذف  بن",
            "unban",
            "UnBan",
            "UNBAN",
            "آنبن",
            "انبن",
            "ح ذ ف ب ن",
            "/unban",
        ] {
            assert_eq!(cmd(t), Command::Unban, "{t:?}");
        }
        // Latin transliteration from the spec: same command, case-insensitive.
        for t in ["HazfBan", "hazfban", "HAZF BAN", "hazf ban"] {
            assert_eq!(cmd(t), Command::Unban, "{t:?}");
        }
    }

    #[test]
    fn bande_is_not_ban() {
        for t in ["بنده", "بندر", "بنابراین", "بنر", "banner", "bandit", "banana", "kicker", "mutex"]
        {
            none(t);
        }
    }

    #[test]
    fn whole_message_must_fit() {
        for t in [
            "بن شد",
            "ban please",
            "بن کن همه رو",
            "ban @user and @user2",
            "سکوت کن",
            "kick him",
            "pin this message",
            "قفل کردم",
            "lock the door",
            "بن 2",
            "mute 5",
        ] {
            none(t);
        }
    }

    #[test]
    fn ban_with_duration_and_targets() {
        assert_eq!(p("بن @ali_user").unwrap().target, user("ali_user"));
        assert_eq!(
            p("بن @ali_user 2 ساعت").unwrap(),
            ParsedCommand { command: Command::Ban { duration: Some(7200) }, target: user("ali_user") }
        );
        assert_eq!(
            p("بن 2 ساعت @ali_user").unwrap(),
            ParsedCommand { command: Command::Ban { duration: Some(7200) }, target: user("ali_user") }
        );
        assert_eq!(
            p("ban 123456789 1d").unwrap(),
            ParsedCommand { command: Command::Ban { duration: Some(86_400) }, target: Some(Target::Id(123456789)) }
        );
        assert_eq!(
            p("بن ۱۲۳۴۵۶۷۸۹").unwrap(),
            ParsedCommand { command: Command::Ban { duration: None }, target: Some(Target::Id(123456789)) }
        );
        assert_eq!(cmd("بن بیست و چهار ساعت"), Command::Ban { duration: Some(86_400) });
        assert_eq!(cmd("بن 30m"), Command::Ban { duration: Some(1800) });
        assert_eq!(cmd("بن2h"), Command::Ban { duration: Some(7200) });
        assert_eq!(p("بن").unwrap().target, None);
    }

    #[test]
    fn number_without_unit_is_rejected() {
        for t in ["بن 2", "بن ۲", "سکوت 30", "mute 10", "ban 1h x", "بن ساعت", "بن بیست", "restrain link 5"]
        {
            none(t);
        }
    }

    #[test]
    fn id_that_looks_like_duration() {
        // 12345 followed by a unit is a duration, not an id
        assert_eq!(
            p("بن 12345 ساعت").unwrap(),
            ParsedCommand { command: Command::Ban { duration: Some(12345 * 3600) }, target: None }
        );
    }

    #[test]
    fn mute_unmute() {
        for a in ["سکوت", "mute", "خفه"] {
            assert_eq!(cmd(a), Command::Mute { duration: None });
            assert_eq!(cmd(&format!("{a} 10 دقیقه")), Command::Mute { duration: Some(600) });
            assert_eq!(cmd(&format!("{a} 10m")), Command::Mute { duration: Some(600) });
        }
        for a in ["حذف سکوت", "حذفسکوت", "unmute", "UNMUTE"] {
            assert_eq!(cmd(a), Command::Unmute);
        }
        assert_eq!(p("unmute @sample_u").unwrap().target, user("sample_u"));
    }

    #[test]
    fn kick() {
        for a in ["اخراج", "kick", "KICK", "/kick"] {
            assert_eq!(cmd(a), Command::Kick);
        }
        assert_eq!(p("kick @sample_u").unwrap().target, user("sample_u"));
        none("kick 5 ساعت");
    }

    #[test]
    fn warns() {
        assert_eq!(cmd("اخطار"), Command::Warn { reason: None });
        assert_eq!(cmd("warn spam"), Command::Warn { reason: Some("spam".into()) });
        assert_eq!(cmd("اخطار تبلیغات نکن"), Command::Warn { reason: Some("تبلیغات نکن".into()) });
        let w = p("warn @sample_u تبلیغ").unwrap();
        assert_eq!(w.target, user("sample_u"));
        assert_eq!(w.command, Command::Warn { reason: Some("تبلیغ".into()) });
        assert_eq!(cmd("حذف اخطار"), Command::Unwarn);
        assert_eq!(cmd("unwarn"), Command::Unwarn);
        assert_eq!(cmd("ریست اخطار"), Command::ResetWarn);
        assert_eq!(cmd("ریست‌اخطار"), Command::ResetWarn);
        assert_eq!(cmd("resetwarn"), Command::ResetWarn);
        assert_eq!(cmd("reset warn"), Command::ResetWarn);
    }

    #[test]
    fn deletion() {
        for a in ["حذف", "del", "DEL", "delete"] {
            assert_eq!(cmd(a), Command::DelReply);
            assert_eq!(cmd(&format!("{a} 5")), Command::DelN(5));
            assert_eq!(cmd(&format!("{a} ۱۰")), Command::DelN(10));
            assert_eq!(cmd(&format!("{a}5")), Command::DelN(5));
        }
        assert_eq!(cmd("حذف 1000"), Command::DelN(1000));
        none("حذف 0");
        none("حذف 1001");
        none("حذف 5 6");
        none("حذف -3");
        none("حذف abc");
        assert_eq!(cmd("حذف همه"), Command::DelAll);
        assert_eq!(cmd("delall"), Command::DelAll);
        assert_eq!(p("حذف همه @sample_u").unwrap().target, user("sample_u"));
        assert_eq!(p("delall 987654321").unwrap().target, Some(Target::Id(987654321)));
    }

    #[test]
    fn pins() {
        assert_eq!(cmd("سنجاق"), Command::Pin);
        assert_eq!(cmd("pin"), Command::Pin);
        assert_eq!(cmd("حذف پین"), Command::Unpin);
        assert_eq!(cmd("حذف سنجاق"), Command::Unpin);
        assert_eq!(cmd("unpin"), Command::Unpin);
        for t in
            ["برداشتن همه پین ها", "برداشتن همه پینها", "برداشتن‌همه‌پین‌ها", "unpinall", "unpin all", "حذف همه پین ها"]
        {
            assert_eq!(cmd(t), Command::UnpinAll, "{t}");
        }
        none("pin it");
    }

    #[test]
    fn roles() {
        assert_eq!(cmd("تنظیم مدیر"), Command::SetRole(Role::Admin));
        assert_eq!(cmd("تنظیم ادمین @sample_u"), Command::SetRole(Role::Admin));
        assert_eq!(cmd("set admin"), Command::SetRole(Role::Admin));
        assert_eq!(cmd("تنظیم سودو"), Command::SetRole(Role::Sudo));
        assert_eq!(cmd("setsudo"), Command::SetRole(Role::Sudo));
        assert_eq!(cmd("تنظیم ویژه"), Command::SetRole(Role::Vip));
        assert_eq!(cmd("set vip"), Command::SetRole(Role::Vip));
        assert_eq!(cmd("عزل"), Command::Demote);
        assert_eq!(cmd("demote"), Command::Demote);
        assert_eq!(p("عزل 123456").unwrap().target, Some(Target::Id(123456)));
        none("تنظیم");
        none("تنظیم کاربر");
    }

    #[test]
    fn locks() {
        let cases: &[(&str, LockType)] = &[
            ("لینک", LockType::Link),
            ("link", LockType::Link),
            ("فوروارد", LockType::Forward),
            ("forward", LockType::Forward),
            ("عکس", LockType::Photo),
            ("photo", LockType::Photo),
            ("ویدیو", LockType::Video),
            ("video", LockType::Video),
            ("گیف", LockType::Gif),
            ("gif", LockType::Gif),
            ("استیکر", LockType::Sticker),
            ("sticker", LockType::Sticker),
            ("ویس", LockType::Voice),
            ("voice", LockType::Voice),
            ("ویس و ویدیو مسیج", LockType::Voice),
            ("فایل", LockType::File),
            ("file", LockType::File),
            ("نظرسنجی", LockType::Poll),
            ("poll", LockType::Poll),
            ("منشن", LockType::Mention),
            ("تگ", LockType::Mention),
            ("mention", LockType::Mention),
        ];
        for (name, ty) in cases {
            assert_eq!(cmd(&format!("قفل {name}")), Command::Lock(*ty), "{name}");
            assert_eq!(cmd(&format!("lock {name}")), Command::Lock(*ty), "{name}");
            assert_eq!(cmd(&format!("بازکردن {name}")), Command::Unlock(*ty), "{name}");
            assert_eq!(cmd(&format!("باز کردن {name}")), Command::Unlock(*ty), "{name}");
            assert_eq!(cmd(&format!("unlock {name}")), Command::Unlock(*ty), "{name}");
        }
        none("قفل");
        none("قفل چیزی");
        none("lock");
        none("unlock");
        assert_eq!(cmd("لیست قفل ها"), Command::LockList);
        assert_eq!(cmd("لیست قفل‌ها"), Command::LockList);
        assert_eq!(cmd("lock list"), Command::LockList);
        assert_eq!(cmd("locklist"), Command::LockList);
    }

    #[test]
    fn group_lock() {
        for t in ["قفل گروه", "قفل‌گروه", "lock group", "LOCKGROUP"] {
            assert_eq!(cmd(t), Command::LockGroup, "{t}");
        }
        for t in ["بازکردن گروه", "باز کردن گروه", "unlock group", "unlockgroup"] {
            assert_eq!(cmd(t), Command::UnlockGroup, "{t}");
        }
    }

    #[test]
    fn auto_lock() {
        assert_eq!(cmd("قفل خودکار 22:30 تا 07:30"), Command::AutoLock(AutoLockArg::Range(22 * 60 + 30, 7 * 60 + 30)));
        assert_eq!(cmd("قفل خودکار ۲۲:۳۰ تا ۰۷:۳۰"), Command::AutoLock(AutoLockArg::Range(1350, 450)));
        assert_eq!(cmd("autolock 23:00 to 06:00"), Command::AutoLock(AutoLockArg::Range(1380, 360)));
        assert_eq!(cmd("autolock 1:00-5:00"), Command::AutoLock(AutoLockArg::Range(60, 300)));
        assert_eq!(cmd("قفل خودکار خاموش"), Command::AutoLock(AutoLockArg::Off));
        assert_eq!(cmd("autolock off"), Command::AutoLock(AutoLockArg::Off));
        assert_eq!(cmd("قفل خودکار"), Command::AutoLock(AutoLockArg::Default));
        assert_eq!(cmd("قفل خودکار روشن"), Command::AutoLock(AutoLockArg::Default));
        none("قفل خودکار 25:00 تا 07:00");
        none("قفل خودکار 22:60 تا 07:00");
        none("قفل خودکار 22:30 تا 22:30");
        none("قفل خودکار 22:30");
        none("قفل خودکار سلام");
    }

    #[test]
    fn restrain() {
        assert_eq!(
            p("محدود لینک @sample_u").unwrap(),
            ParsedCommand {
                command: Command::Restrain { kind: LockType::Link, duration: None },
                target: user("sample_u")
            }
        );
        assert_eq!(
            p("restrain sticker 2h").unwrap(),
            ParsedCommand {
                command: Command::Restrain { kind: LockType::Sticker, duration: Some(7200) },
                target: None
            }
        );
        assert_eq!(
            p("محدود گیف @sample_u 3 ساعت").unwrap().command,
            Command::Restrain { kind: LockType::Gif, duration: Some(10_800) }
        );
        assert_eq!(
            p("محدود ویس و ویدیو مسیج 1d").unwrap().command,
            Command::Restrain { kind: LockType::Voice, duration: Some(86_400) }
        );
        none("محدود");
        none("محدود چیزی");
        none("محدود لینک 5");
        assert_eq!(cmd("حذف محدودیت"), Command::Unrestrain { kind: None });
        assert_eq!(cmd("حذف محدودیت لینک"), Command::Unrestrain { kind: Some(LockType::Link) });
        assert_eq!(cmd("unrestrain photo"), Command::Unrestrain { kind: Some(LockType::Photo) });
        assert_eq!(p("unrestrain @sample_u photo").unwrap().target, user("sample_u"));
        none("حذف محدودیت چیزی");
        assert_eq!(cmd("لیست محدودیت"), Command::RestrainList);
        assert_eq!(cmd("لیست محدودیت ها"), Command::RestrainList);
        assert_eq!(cmd("restrain list"), Command::RestrainList);
        assert_eq!(p("لیست محدودیت @sample_u").unwrap().target, user("sample_u"));
    }

    #[test]
    fn start_requires_slash() {
        assert_eq!(cmd("/start"), Command::Start);
        assert_eq!(cmd("/start@WardenBot"), Command::Start);
        assert_eq!(cmd("/START"), Command::Start);
        none("start");
        none("/start now");
    }

    #[test]
    fn any_group_switch() {
        assert_eq!(cmd("/kkk"), Command::AnyGroupOn);
        assert_eq!(cmd("/KKK"), Command::AnyGroupOn);
        assert_eq!(cmd("/kkk@WardenBot"), Command::AnyGroupOn);
        assert_eq!(cmd("/offkkk"), Command::AnyGroupOff);
        assert_eq!(cmd("/offkkk@WardenBot"), Command::AnyGroupOff);
        none("kkk");
        none("offkkk");
        none("/kkkk");
        none("/kkk now");
        none("/offkkkk");
        assert!(Command::AnyGroupOn.private_only() && Command::AnyGroupOff.private_only());
        assert!(!Command::Start.private_only());
    }

    #[test]
    fn slash_with_bot_suffix() {
        assert_eq!(cmd("/ban@WardenBot"), Command::Ban { duration: None });
        assert_eq!(
            p("/mute@WardenBot @sample_u 5m").unwrap(),
            ParsedCommand { command: Command::Mute { duration: Some(300) }, target: user("sample_u") }
        );
        assert_eq!(cmd("/del@WardenBot 7"), Command::DelN(7));
    }

    #[test]
    fn not_commands() {
        for t in [
            "",
            "   ",
            "سلام",
            "hello",
            "hi there",
            "چطوری؟",
            "😀",
            "بن", // last one is a command, removed below
        ] {
            if t == "بن" {
                continue;
            }
            none(t);
        }
        none(&"بن ".repeat(400));
    }

    #[test]
    fn spacing_variants_for_every_alias() {
        // Every multi-word alias must match with any spacing between its letters.
        let words = [
            ("حذف", "بن", Command::Unban),
            ("حذف", "سکوت", Command::Unmute),
            ("حذف", "اخطار", Command::Unwarn),
            ("ریست", "اخطار", Command::ResetWarn),
            ("حذف", "همه", Command::DelAll),
            ("حذف", "پین", Command::Unpin),
            ("قفل", "گروه", Command::LockGroup),
            ("بازکردن", "گروه", Command::UnlockGroup),
        ];
        for (a, b, expect) in words {
            for sp in SPACINGS {
                let text = format!("{a}{sp}{b}");
                assert_eq!(cmd(&text), expect, "{text:?}");
            }
        }
    }

    #[test]
    fn digits_everywhere() {
        for (digits, v) in [("۵", 5u32), ("٥", 5), ("5", 5), ("۱۲", 12), ("۱۰۰", 100)] {
            assert_eq!(cmd(&format!("حذف {digits}")), Command::DelN(v));
        }
    }

    #[test]
    fn target_forms_by_command() {
        for c in ["unban", "kick", "unmute", "unwarn", "resetwarn", "demote", "delall"] {
            assert!(p(&format!("{c} @sample_u")).unwrap().target.is_some(), "{c}");
            assert!(p(&format!("{c} 123456")).unwrap().target.is_some(), "{c}");
            assert!(p(c).unwrap().target.is_none(), "{c}");
            none(&format!("{c} sample_u")); // bare username without @ is rejected
            none(&format!("{c} @ab"));
        }
    }
}

// ---------------------------------------------------------------------------
// parser::aliases
// ---------------------------------------------------------------------------
pub mod aliases {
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
        AnyGroupOn,
        AnyGroupOff,
        BotOn,
        BotOff,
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
        (Kind::UnpinAll, &["برداشتن همه پین ها", "حذف همه پین ها", "unpinall", "unpin all"], false),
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
        (Kind::RestrainList, &["لیست محدودیت", "لیست محدودیت ها", "restrain list", "restrainlist", "restrains"], false),
        (Kind::Start, &["start"], true),
        (Kind::AnyGroupOn, &["kkk"], true),
        (Kind::AnyGroupOff, &["offkkk"], true),
        (Kind::BotOn, &["onbot", "on bot"], true),
        (Kind::BotOff, &["offbot", "off bot"], true),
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
                    v.push(AliasEntry { chars: normalize(a).chars().collect(), kind: *kind, slash_only: *slash_only });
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
        (LockType::Voice, &["voice", "vm", "ویس", "ویس و ویدیو مسیج", "ویدیو مسیج", "ویدیومسیج", "ویدئو مسیج"]),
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
        LOCK_NAMES.iter().find(|(_, names)| names.iter().any(|x| normalize(x) == n)).map(|(t, _)| *t)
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
}

// ---------------------------------------------------------------------------
// parser::duration
// ---------------------------------------------------------------------------
pub mod duration {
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
                            total = value.checked_mul(u).and_then(|x| total.checked_add(x)).ok_or(BadDuration)?;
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
                "2",
                "۲",
                "ساعت",
                "2 foo",
                "abc",
                "0 ساعت",
                "0m",
                "2 ساعت x",
                "1 2 ساعت",
                "و",
                "بیست",
                "چهار",
                "ساعت 2",
                "2 و",
                "-5m",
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
}

// ---------------------------------------------------------------------------
// parser::normalize
// ---------------------------------------------------------------------------
pub mod normalize {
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
            .filter_map(|(i, c)| norm_char(c).map(|n| NChar { c: n, start: i, end: i + c.len_utf8() }))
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
}

// ---------------------------------------------------------------------------
// parser::target
// ---------------------------------------------------------------------------
pub mod target {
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
}
