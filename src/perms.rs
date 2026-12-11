//! Roles and permission rules.

use crate::parser::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    User = 0,
    Vip = 1,
    Admin = 2,
    Sudo = 3,
    Owner = 4,
}

impl Role {
    pub fn as_i16(self) -> i16 {
        self as i16
    }

    pub fn from_i16(v: i16) -> Role {
        match v {
            4.. => Role::Owner,
            3 => Role::Sudo,
            2 => Role::Admin,
            1 => Role::Vip,
            _ => Role::User,
        }
    }

    pub fn fa(self) -> &'static str {
        match self {
            Role::User => "کاربر",
            Role::Vip => "ویژه",
            Role::Admin => "مدیر",
            Role::Sudo => "سودو",
            Role::Owner => "مالک",
        }
    }

    /// Exempt from content locks (VIP and above).
    pub fn exempt_from_locks(self) -> bool {
        self >= Role::Vip
    }

    /// Exempt from group lock, restrain and enforcement deletion (ADMIN and above).
    pub fn exempt_from_enforcement(self) -> bool {
        self >= Role::Admin
    }
}

/// Minimum role needed to run a command at all.
pub fn min_role(cmd: &Command) -> Role {
    use Command::*;
    match cmd {
        Start => Role::User,
        DelAll | AutoLock(_) => Role::Sudo,
        SetRole(r) => match r {
            Role::Vip => Role::Admin,
            Role::Admin => Role::Sudo,
            _ => Role::Owner,
        },
        _ => Role::Admin,
    }
}

/// Does the command act on another user (so the hierarchy rule applies)?
pub fn targets_user(cmd: &Command) -> bool {
    use Command::*;
    matches!(
        cmd,
        Ban { .. }
            | Unban
            | Kick
            | Mute { .. }
            | Unmute
            | Warn { .. }
            | Unwarn
            | ResetWarn
            | DelAll
            | SetRole(_)
            | Demote
            | Restrain { .. }
            | Unrestrain { .. }
    )
}

#[derive(Debug, PartialEq, Eq)]
pub enum Denied {
    /// Actor's role is too low for the command: stay silent.
    NoAccess,
    /// Target is the same level or higher than the actor.
    TargetTooHigh,
    CannotTargetSelf,
    CannotTargetBot,
}

/// Full authorisation check. `target` is the target's role (if the command has
/// a user target). Returns `Ok(())` when allowed.
pub fn authorize(actor: Role, cmd: &Command, target: Option<Role>, self_target: bool) -> Result<(), Denied> {
    if actor < min_role(cmd) {
        return Err(Denied::NoAccess);
    }
    if !targets_user(cmd) {
        return Ok(());
    }
    if self_target {
        return Err(Denied::CannotTargetSelf);
    }
    if let Some(t) = target {
        // Nobody may act on a role equal to or above their own...
        if t >= actor {
            return Err(Denied::TargetTooHigh);
        }
        // ...and a role can only be granted below the actor's own level.
        if let Command::SetRole(new) = cmd {
            if *new >= actor {
                return Err(Denied::TargetTooHigh);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::Command;

    #[test]
    fn ordering() {
        assert!(Role::User < Role::Vip && Role::Vip < Role::Admin);
        assert!(Role::Admin < Role::Sudo && Role::Sudo < Role::Owner);
    }

    #[test]
    fn i16_round_trip() {
        for r in [Role::User, Role::Vip, Role::Admin, Role::Sudo, Role::Owner] {
            assert_eq!(Role::from_i16(r.as_i16()), r);
        }
        assert_eq!(Role::from_i16(-3), Role::User);
        assert_eq!(Role::from_i16(99), Role::Owner);
    }

    #[test]
    fn exemptions() {
        assert!(!Role::User.exempt_from_locks());
        assert!(Role::Vip.exempt_from_locks());
        assert!(!Role::Vip.exempt_from_enforcement());
        assert!(Role::Admin.exempt_from_enforcement());
    }

    #[test]
    fn basic_access() {
        let ban = Command::Ban { duration: None };
        assert_eq!(authorize(Role::User, &ban, Some(Role::User), false), Err(Denied::NoAccess));
        assert_eq!(authorize(Role::Vip, &ban, Some(Role::User), false), Err(Denied::NoAccess));
        assert_eq!(authorize(Role::Admin, &ban, Some(Role::User), false), Ok(()));
        assert_eq!(authorize(Role::Admin, &ban, Some(Role::Vip), false), Ok(()));
    }

    #[test]
    fn hierarchy() {
        let ban = Command::Ban { duration: None };
        assert_eq!(authorize(Role::Admin, &ban, Some(Role::Admin), false), Err(Denied::TargetTooHigh));
        assert_eq!(authorize(Role::Admin, &ban, Some(Role::Sudo), false), Err(Denied::TargetTooHigh));
        assert_eq!(authorize(Role::Sudo, &ban, Some(Role::Admin), false), Ok(()));
        assert_eq!(authorize(Role::Sudo, &ban, Some(Role::Sudo), false), Err(Denied::TargetTooHigh));
        assert_eq!(authorize(Role::Owner, &ban, Some(Role::Sudo), false), Ok(()));
        assert_eq!(authorize(Role::Owner, &ban, Some(Role::Owner), false), Err(Denied::TargetTooHigh));
        assert_eq!(authorize(Role::Owner, &ban, Some(Role::User), true), Err(Denied::CannotTargetSelf));
    }

    #[test]
    fn set_roles() {
        let vip = Command::SetRole(Role::Vip);
        let adm = Command::SetRole(Role::Admin);
        let sudo = Command::SetRole(Role::Sudo);
        assert_eq!(authorize(Role::Admin, &vip, Some(Role::User), false), Ok(()));
        assert_eq!(authorize(Role::Admin, &adm, Some(Role::User), false), Err(Denied::NoAccess));
        assert_eq!(authorize(Role::Sudo, &adm, Some(Role::User), false), Ok(()));
        assert_eq!(authorize(Role::Sudo, &sudo, Some(Role::User), false), Err(Denied::NoAccess));
        assert_eq!(authorize(Role::Owner, &sudo, Some(Role::User), false), Ok(()));
        assert_eq!(authorize(Role::Owner, &sudo, Some(Role::Admin), false), Ok(()));
    }

    #[test]
    fn demote_rules() {
        let d = Command::Demote;
        // Only the owner can demote a sudo
        assert_eq!(authorize(Role::Sudo, &d, Some(Role::Sudo), false), Err(Denied::TargetTooHigh));
        assert_eq!(authorize(Role::Owner, &d, Some(Role::Sudo), false), Ok(()));
        assert_eq!(authorize(Role::Sudo, &d, Some(Role::Admin), false), Ok(()));
        assert_eq!(authorize(Role::Admin, &d, Some(Role::Vip), false), Ok(()));
        assert_eq!(authorize(Role::Admin, &d, Some(Role::Admin), false), Err(Denied::TargetTooHigh));
        assert_eq!(authorize(Role::User, &d, Some(Role::Vip), false), Err(Denied::NoAccess));
    }

    #[test]
    fn sudo_only_commands() {
        assert_eq!(authorize(Role::Admin, &Command::DelAll, Some(Role::User), false), Err(Denied::NoAccess));
        assert_eq!(authorize(Role::Sudo, &Command::DelAll, Some(Role::User), false), Ok(()));
    }

    #[test]
    fn non_targeted_commands_skip_hierarchy() {
        assert_eq!(authorize(Role::Admin, &Command::Pin, None, false), Ok(()));
        assert_eq!(authorize(Role::Admin, &Command::LockGroup, None, false), Ok(()));
        assert_eq!(authorize(Role::User, &Command::Start, None, false), Ok(()));
    }
}
