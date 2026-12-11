//! Pure command parser: `parse(text) -> Option<ParsedCommand>`. No I/O.
//!
//! The whole message must fit a command's grammar; a message that merely
//! *starts* with an alias (e.g. "بنده") is not a command.

pub mod aliases;
pub mod duration;
pub mod normalize;
pub mod target;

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
    Ban { duration: Option<u64> },
    Unban,
    Kick,
    Mute { duration: Option<u64> },
    Unmute,
    Warn { reason: Option<String> },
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
    Restrain { kind: LockType, duration: Option<u64> },
    Unrestrain { kind: Option<LockType> },
    RestrainList,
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
    if t.is_empty() || t.chars().count() > MAX_COMMAND_LEN {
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
        Kind::Start => {
            if !toks.is_empty() {
                return None;
            }
            ParsedCommand::new(Command::Start, None)
        }
        Kind::Ban | Kind::Mute => {
            let target = take_target(&mut toks);
            let duration = duration::parse_duration(&toks).ok()?;
            let command = if kind == Kind::Ban {
                Command::Ban { duration }
            } else {
                Command::Mute { duration }
            };
            ParsedCommand::new(command, target)
        }
        Kind::Unban | Kind::Kick | Kind::Unmute | Kind::Unwarn | Kind::ResetWarn | Kind::Demote
        | Kind::DelAll | Kind::SetAdmin | Kind::SetSudo | Kind::SetVip => {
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
        Kind::Pin | Kind::Unpin | Kind::UnpinAll | Kind::LockList | Kind::LockGroup
        | Kind::UnlockGroup => {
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
            let command = if kind == Kind::Lock {
                Command::Lock(ty)
            } else {
                Command::Unlock(ty)
            };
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
            let kind = if toks.is_empty() {
                None
            } else {
                Some(parse_lock_type(&toks.join(" "))?)
            };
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
    let sep = ["تا", "to", "-", "–"]
        .iter()
        .find_map(|s| joined.find(s).map(|i| (i, s.len())))?;
    let (a, b) = (&joined[..sep.0], &joined[sep.0 + sep.1..]);
    let (a, b) = (parse_hhmm(a)?, parse_hhmm(b)?);
    (a != b).then_some(AutoLockArg::Range(a, b))
}

#[cfg(test)]
mod tests;
