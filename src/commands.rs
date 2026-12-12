//! Command execution. Parsing is pure (`crate::parser`); this module resolves the
//! target, checks permissions and performs the Telegram / database actions.

use crate::db;
use crate::parser::{Command, ParsedCommand, Target};
use crate::perms::{self, Denied, Role};
use crate::state::AppState;
use crate::tg::types::Message;
use crate::tg::ApiError;

/// Everything a command handler needs.
pub struct Ctx<'a> {
    pub st: &'a AppState,
    pub chat: i64,
    pub msg: &'a Message,
    pub actor: i64,
    pub actor_role: Role,
}

#[derive(Debug, Clone)]
pub struct TargetUser {
    pub id: i64,
    pub name: String,
    pub role: Role,
}

impl Ctx<'_> {
    /// Reply to the command message. Errors are logged, never propagated.
    pub async fn reply(&self, text: &str) {
        if let Err(e) = self.st.tg.send_message(self.chat, text, Some(self.msg.message_id), None).await {
            tracing::warn!(error = %e, "reply failed");
        }
    }

    /// Standard reply for a failed Telegram action.
    pub async fn reply_api_error(&self, e: &ApiError) {
        if e.is_permission() {
            self.reply("⛔️ این کار ممکن نیست: یا ربات دسترسی لازم را ندارد، یا کاربر ادمین/مالک گروه است.").await;
        } else {
            tracing::warn!(error = %e, "telegram action failed");
            self.reply("⚠️ خطا در انجام دستور. بعداً دوباره امتحان کنید.").await;
        }
    }

    pub fn reply_to_id(&self) -> Option<i64> {
        self.msg.reply_to_message.as_ref().map(|m| m.message_id)
    }
}

/// Persian digits for user-facing numbers.
pub fn fa_num(n: impl ToString) -> String {
    n.to_string()
        .chars()
        .map(|c| match c {
            '0'..='9' => char::from_u32('۰' as u32 + (c as u32 - '0' as u32)).unwrap_or(c),
            _ => c,
        })
        .collect()
}

/// "۲ ساعت و ۳۰ دقیقه" style duration.
pub fn fa_duration(secs: u64) -> String {
    let units = [(86_400, "روز"), (3_600, "ساعت"), (60, "دقیقه"), (1, "ثانیه")];
    let mut rest = secs;
    let mut parts = Vec::new();
    for (size, name) in units {
        if rest >= size {
            parts.push(format!("{} {name}", fa_num(rest / size)));
            rest %= size;
        }
        if parts.len() == 2 {
            break;
        }
    }
    if parts.is_empty() {
        "۰ ثانیه".to_string()
    } else {
        parts.join(" و ")
    }
}

pub(super) async fn display_name(st: &AppState, user_id: i64) -> String {
    match db::users::get(&st.db, user_id).await {
        Ok(Some(u)) => u.display(),
        _ => user_id.to_string(),
    }
}

/// Resolve the target: explicit `@username`/id, else the replied-to user.
pub(super) async fn resolve_target(ctx: &Ctx<'_>, target: &Option<Target>) -> Result<Option<TargetUser>, &'static str> {
    let (id, name) = match target {
        Some(Target::Id(id)) => (*id, display_name(ctx.st, *id).await),
        Some(Target::Username(u)) => match db::users::find_by_username(&ctx.st.db, u).await {
            Ok(Some(row)) => (row.user_id, row.display()),
            Ok(None) => {
                return Err("❓ این یوزرنیم را تا حالا در گروه ندیده‌ام. روی پیامش ریپلای کنید یا آیدی عددی بدهید.")
            }
            Err(e) => {
                tracing::warn!(error = %e, "username lookup failed");
                return Err("⚠️ خطای دیتابیس.");
            }
        },
        None => match ctx.msg.reply_to_message.as_ref().and_then(|m| m.from.as_ref()) {
            Some(u) => {
                let name = if u.first_name.trim().is_empty() { u.id.to_string() } else { u.first_name.clone() };
                (u.id, name)
            }
            None => return Ok(None),
        },
    };
    let role = ctx.st.role_of(ctx.chat, id).await;
    Ok(Some(TargetUser { id, name, role }))
}

fn denied_text(d: &Denied) -> Option<&'static str> {
    match d {
        Denied::NoAccess => None,
        Denied::TargetTooHigh => Some("⛔️ روی هم‌سطح یا بالاتر از خودتان نمی‌توانید این کار را بکنید."),
        Denied::CannotTargetSelf => Some("⛔️ روی خودتان نمی‌شود."),
        Denied::CannotTargetBot => Some("⛔️ روی خود ربات نمی‌شود."),
    }
}

/// `/kkk` and `/offkkk` (private chat): switch between "every group" and "main group only".
async fn set_any_group(ctx: &Ctx<'_>, on: bool) {
    if let Err(e) = db::flags::set_bool(&ctx.st.db, "any_group", on).await {
        tracing::warn!(error = %e, "saving the any_group flag failed");
        ctx.reply("⚠️ خطای دیتابیس.").await;
        return;
    }
    ctx.st.set_any_group(on);
    if on {
        tracing::info!(actor = ctx.actor, "any-group mode ON");
        ctx.reply(
            "🌐 حالا ربات در هر گروهی که اضافه شود کار می‌کند.\n\
             در گروه‌های دیگر فقط مالک و سودوها دستور دارند؛ بقیه را با «تنظیم مدیر» بسازید.\n\
             بازگشت به گروه اصلی: /offkkk",
        )
        .await;
        return;
    }
    tracing::info!(actor = ctx.actor, "any-group mode OFF");
    // Groups the bot closed (lock / auto-lock) must be reopened, because the bot stops managing them.
    let main = ctx.st.cfg.group_chat_id;
    match db::settings::sync_chats(&ctx.st.db).await {
        Ok(chats) => {
            for chat in chats.into_iter().filter(|c| *c != main) {
                let _ = db::settings::set_group_locked(&ctx.st.db, chat, false).await;
                let _ = db::settings::set_autolock(&ctx.st.db, chat, false, None).await;
                if let Err(e) = locks::sync_group_perms(ctx.st, chat).await {
                    tracing::warn!(chat, error = %e, "reopening a group failed");
                }
                // The bot no longer manages this group: leave right away.
                let _ = ctx.st.tg.leave_chat(chat).await;
            }
        }
        Err(e) => tracing::warn!(error = %e, "listing chats failed"),
    }
    ctx.reply(
        "🔒 حالا ربات فقط در گروه اصلی (پانیک) کار می‌کند.\n\
         از هر گروه دیگری که پیام بیاید، ربات از آن خارج می‌شود.\n\
         فعال‌سازی دوباره: /kkk",
    )
    .await;
}

/// `/onbot` and `/offbot` (ADMIN+): temporarily silence / restore the AI answers
/// in this chat. Moderation commands and group protection keep working.
async fn bot_switch(ctx: &Ctx<'_>, on: bool) {
    let key = format!("ai_off_{}", ctx.chat);
    if let Err(e) = db::flags::set_bool(&ctx.st.db, &key, !on).await {
        tracing::warn!(error = %e, "saving the ai_off flag failed");
        ctx.reply("⚠️ خطای دیتابیس.").await;
        return;
    }
    if on {
        ctx.reply("🔊 هوش مصنوعی ربات در این چت دوباره روشن شد.").await;
    } else {
        ctx.reply(
            "🔇 هوش مصنوعی ربات در این چت موقتاً خاموش شد.\n\
             دستورات مدیریتی و محافظت گروه همچنان فعال‌اند.\n\
             روشن کردن دوباره: /onbot",
        )
        .await;
    }
}

/// Check permissions and run a parsed command. Returns `true` when the message was
/// consumed as a command (even if it was silently refused).
pub async fn execute(ctx: &Ctx<'_>, parsed: &ParsedCommand) -> bool {
    let cmd = &parsed.command;
    // /kkk and /offkkk: the creator only (everyone else is ignored silently).
    if matches!(cmd, Command::AnyGroupOn | Command::AnyGroupOff) && ctx.actor != ctx.st.cfg.creator_id {
        return true;
    }
    // Silent refusal for users without access (before any lookup).
    if perms::authorize(ctx.actor_role, cmd, None, false) == Err(Denied::NoAccess) {
        return true;
    }

    let mut target = None;
    if perms::targets_user(cmd) {
        match resolve_target(ctx, &parsed.target).await {
            Ok(Some(t)) => target = Some(t),
            Ok(None) => {
                ctx.reply("↩️ روی پیام کاربر ریپلای کنید یا یوزرنیم/آیدی عددی‌اش را بنویسید.").await;
                return true;
            }
            Err(msg) => {
                ctx.reply(msg).await;
                return true;
            }
        }
    }
    if let Some(t) = &target {
        let check = if t.id == ctx.st.bot_id {
            Err(Denied::CannotTargetBot)
        } else {
            perms::authorize(ctx.actor_role, cmd, Some(t.role), t.id == ctx.actor)
        };
        if let Err(d) = check {
            if let Some(text) = denied_text(&d) {
                ctx.reply(text).await;
            }
            return true;
        }
    }

    use Command::*;
    match (cmd, target.as_ref()) {
        (Start, _) => {
            ctx.reply("سلام! من Warden هستم، ربات مدیریت این گروه. 🛡").await;
        }
        (AnyGroupOn, _) => set_any_group(ctx, true).await,
        (AnyGroupOff, _) => set_any_group(ctx, false).await,
        (BotOn, _) => bot_switch(ctx, true).await,
        (BotOff, _) => bot_switch(ctx, false).await,
        (List(payload), _) => messages::list_slides(ctx, payload).await,
        (Ban { duration }, Some(t)) => moderation::ban(ctx, t, *duration).await,
        (Unban, Some(t)) => moderation::unban(ctx, t).await,
        (Kick, Some(t)) => moderation::kick(ctx, t).await,
        (Mute { duration }, Some(t)) => moderation::mute(ctx, t, *duration).await,
        (Unmute, Some(t)) => moderation::unmute(ctx, t).await,
        (Warn { reason }, Some(t)) => warns::warn(ctx, t, reason.as_deref()).await,
        (Unwarn, Some(t)) => warns::unwarn(ctx, t).await,
        (ResetWarn, Some(t)) => warns::reset(ctx, t).await,
        (DelReply, _) => messages::del_reply(ctx).await,
        (DelN(n), _) => messages::del_n(ctx, *n).await,
        (DelAll, Some(t)) => messages::del_all(ctx, t).await,
        (Pin, _) => pins::pin(ctx).await,
        (Unpin, _) => pins::unpin(ctx).await,
        (UnpinAll, _) => pins::unpin_all(ctx).await,
        (SetRole(r), Some(t)) => roles::set_role(ctx, t, *r).await,
        (Demote, Some(t)) => roles::demote(ctx, t).await,
        (Lock(ty), _) => locks::lock(ctx, *ty, true).await,
        (Unlock(ty), _) => locks::lock(ctx, *ty, false).await,
        (LockList, _) => locks::list(ctx).await,
        (LockGroup, _) => locks::group(ctx, true).await,
        (UnlockGroup, _) => locks::group(ctx, false).await,
        (AutoLock(arg), _) => locks::autolock(ctx, arg).await,
        (Restrain { kind, duration }, Some(t)) => restrain::restrain(ctx, t, *kind, *duration).await,
        (Unrestrain { kind }, Some(t)) => restrain::unrestrain(ctx, t, *kind).await,
        (RestrainList, _) => restrain::list(ctx, &parsed.target).await,
        // Target-taking commands always have a target here.
        _ => {}
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persian_numbers() {
        assert_eq!(fa_num(2026), "۲۰۲۶");
        assert_eq!(fa_num(-5), "-۵");
    }

    #[test]
    fn durations() {
        assert_eq!(fa_duration(0), "۰ ثانیه");
        assert_eq!(fa_duration(90), "۱ دقیقه و ۳۰ ثانیه");
        assert_eq!(fa_duration(7_200), "۲ ساعت");
        assert_eq!(fa_duration(86_400 + 3_600 + 60), "۱ روز و ۱ ساعت");
    }
}

// ---------------------------------------------------------------------------
// commands::locks
// ---------------------------------------------------------------------------
pub mod locks {
    //! Content locks, group lock and scheduled auto-lock.
    //!
    //! The group lock is enforced primarily with `setChatPermissions` (members cannot
    //! send at all); deleting messages in the enforcement step is only a backup.

    use super::{fa_num, Ctx};
    use crate::db::{self, settings::Settings};
    use crate::parser::{AutoLockArg, LockType, DEFAULT_AUTOLOCK};
    use crate::state::AppState;
    use crate::tg::client::{closed_permissions, open_permissions};
    use chrono::Timelike;

    pub const TZ: chrono_tz::Tz = chrono_tz::Asia::Tehran;

    /// Is `now` (minutes since midnight) inside `[start, end)`? Handles windows that
    /// cross midnight (`now >= start || now < end`).
    pub fn in_window(now: u16, start: u16, end: u16) -> bool {
        if start == end {
            false
        } else if start < end {
            now >= start && now < end
        } else {
            now >= start || now < end
        }
    }

    pub fn tehran_minutes() -> u16 {
        let t = chrono::Utc::now().with_timezone(&TZ);
        (t.hour() * 60 + t.minute()) as u16
    }

    pub fn hhmm(m: u16) -> String {
        fa_num(format!("{:02}:{:02}", m / 60, m % 60))
    }

    /// Should the group be closed right now?
    pub fn should_close(s: &Settings, now_min: u16) -> bool {
        s.group_locked || (s.autolock_on && in_window(now_min, s.autolock_start, s.autolock_end))
    }

    /// Bring the group's Telegram permissions in line with the stored settings.
    /// Returns whether the group is closed afterwards.
    pub async fn sync_group_perms(st: &AppState, chat: i64) -> anyhow::Result<bool> {
        st.forget_settings(chat).await;
        let s = db::settings::get(&st.db, chat).await?;
        let want = should_close(&s, tehran_minutes());
        if want == s.perms_closed {
            return Ok(want);
        }
        if want {
            // Remember the current default permissions so they can be restored exactly.
            let saved = st.tg.get_chat(chat).await.ok().and_then(|c| c.get("permissions").cloned());
            st.tg.set_chat_permissions(chat, &closed_permissions()).await?;
            db::settings::set_perms_state(&st.db, chat, true, saved.as_ref()).await?;
            tracing::info!(chat, "group closed");
        } else {
            let perms = s.saved_permissions.clone().unwrap_or_else(open_permissions);
            st.tg.set_chat_permissions(chat, &perms).await?;
            db::settings::set_perms_state(&st.db, chat, false, None).await?;
            tracing::info!(chat, "group opened");
        }
        st.forget_settings(chat).await;
        Ok(want)
    }

    async fn db_fail(ctx: &Ctx<'_>, e: anyhow::Error) {
        tracing::warn!(error = %e, "settings update failed");
        ctx.reply("⚠️ خطای دیتابیس.").await;
    }

    pub async fn lock(ctx: &Ctx<'_>, ty: LockType, on: bool) {
        let res = db::settings::set_lock(&ctx.st.db, ctx.chat, ty, on).await;
        ctx.st.forget_settings(ctx.chat).await;
        match res {
            Ok(()) if on => ctx.reply(&format!("🔒 {} قفل شد.", ty.fa())).await,
            Ok(()) => ctx.reply(&format!("🔓 {} باز شد.", ty.fa())).await,
            Err(e) => db_fail(ctx, e).await,
        }
    }

    pub async fn list(ctx: &Ctx<'_>) {
        let s = match db::settings::get(&ctx.st.db, ctx.chat).await {
            Ok(s) => s,
            Err(e) => return db_fail(ctx, e).await,
        };
        let mut out = String::from("🔐 وضعیت قفل‌ها:\n");
        for ty in LockType::ALL {
            let icon = if s.locked_types.contains(&ty) { "🔒" } else { "🔓" };
            out.push_str(&format!("{icon} {}\n", ty.fa()));
        }
        out.push_str(&format!("\nقفل گروه: {}\n", if s.group_locked { "روشن" } else { "خاموش" }));
        if s.autolock_on {
            out.push_str(&format!("قفل خودکار: {} تا {} (به وقت تهران)", hhmm(s.autolock_start), hhmm(s.autolock_end)));
        } else {
            out.push_str("قفل خودکار: خاموش");
        }
        ctx.reply(&out).await;
    }

    pub async fn group(ctx: &Ctx<'_>, on: bool) {
        if let Err(e) = db::settings::set_group_locked(&ctx.st.db, ctx.chat, on).await {
            return db_fail(ctx, e).await;
        }
        match sync_group_perms(ctx.st, ctx.chat).await {
            Ok(true) if on => ctx.reply("🔒 گروه قفل شد؛ فقط مدیران می‌توانند پیام بدهند.").await,
            Ok(true) => {
                ctx.reply("ℹ️ قفل دستی برداشته شد، ولی الان داخل بازه‌ی قفل خودکار هستیم و گروه بسته می‌ماند.").await
            }
            Ok(false) if on => ctx.reply("⚠️ قفل ثبت شد ولی اعمال نشد.").await,
            Ok(false) => ctx.reply("🔓 گروه باز شد.").await,
            Err(e) => {
                tracing::warn!(error = %e, "group permission sync failed");
                ctx.reply("⚠️ تغییر مجوزهای گروه ناموفق بود؛ ربات باید دسترسی «Ban users» داشته باشد. حذف پیام‌ها به‌عنوان پشتیبان فعال است.").await;
            }
        }
    }

    pub async fn autolock(ctx: &Ctx<'_>, arg: &AutoLockArg) {
        let (on, window) = match arg {
            AutoLockArg::Default => (true, Some(DEFAULT_AUTOLOCK)),
            AutoLockArg::Range(s, e) => (true, Some((*s, *e))),
            AutoLockArg::Off => (false, None),
        };
        if let Err(e) = db::settings::set_autolock(&ctx.st.db, ctx.chat, on, window).await {
            return db_fail(ctx, e).await;
        }
        if let Err(e) = sync_group_perms(ctx.st, ctx.chat).await {
            tracing::warn!(error = %e, "group permission sync failed");
        }
        match window {
            Some((s, e)) => {
                ctx.reply(&format!("⏰ قفل خودکار هر روز از {} تا {} (وقت تهران) فعال شد.", hhmm(s), hhmm(e))).await
            }
            None => ctx.reply("⏰ قفل خودکار خاموش شد.").await,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn s(group_locked: bool, autolock_on: bool, start: u16, end: u16) -> Settings {
            Settings {
                locked_types: vec![],
                group_locked,
                warn_limit: None,
                warn_action: None,
                autolock_on,
                autolock_start: start,
                autolock_end: end,
                perms_closed: false,
                saved_permissions: None,
            }
        }

        #[test]
        fn window_across_midnight() {
            let (a, b) = DEFAULT_AUTOLOCK; // 22:30 – 07:30
            assert!(in_window(22 * 60 + 30, a, b));
            assert!(in_window(23 * 60 + 59, a, b));
            assert!(in_window(0, a, b));
            assert!(in_window(7 * 60 + 29, a, b));
            assert!(!in_window(7 * 60 + 30, a, b));
            assert!(!in_window(12 * 60, a, b));
            assert!(!in_window(22 * 60 + 29, a, b));
        }

        #[test]
        fn window_same_day_and_empty() {
            assert!(in_window(13 * 60, 12 * 60, 14 * 60));
            assert!(!in_window(14 * 60, 12 * 60, 14 * 60));
            assert!(!in_window(500, 500, 500));
        }

        #[test]
        fn close_decision() {
            assert!(should_close(&s(true, false, 0, 0), 600));
            assert!(should_close(&s(false, true, 1350, 450), 100));
            assert!(!should_close(&s(false, true, 1350, 450), 600));
            assert!(!should_close(&s(false, false, 1350, 450), 100));
        }

        #[test]
        fn time_format() {
            assert_eq!(hhmm(1350), "۲۲:۳۰");
            assert_eq!(hhmm(450), "۰۷:۳۰");
        }
    }
}

// ---------------------------------------------------------------------------
// commands::messages
// ---------------------------------------------------------------------------
pub mod messages {
    //! del (reply) / del N / delall.

    use super::{fa_num, Ctx, TargetUser};
    use crate::db;
    use chrono::{Duration, Utc};

    /// Bots can only delete messages younger than 48 hours.
    const DELETE_WINDOW_HOURS: i64 = 48;

    /// Ids for `حذف N`: the N messages before the command plus the command itself.
    pub fn del_n_ids(command_id: i64, n: u32) -> Vec<i64> {
        let start = (command_id - n as i64).max(1);
        (start..=command_id).collect()
    }

    async fn forget(ctx: &Ctx<'_>, ids: &[i64]) {
        if let Err(e) = db::messages::delete_ids(&ctx.st.db, ctx.chat, ids).await {
            tracing::warn!(error = %e, "deleting stored messages failed");
        }
    }

    pub async fn del_reply(ctx: &Ctx<'_>) {
        let Some(target) = ctx.reply_to_id() else {
            ctx.reply("↩️ روی پیامی که باید حذف شود ریپلای کنید.").await;
            return;
        };
        let ids = [target, ctx.msg.message_id];
        ctx.st.tg.delete_messages(ctx.chat, &ids).await;
        forget(ctx, &ids).await;
    }

    pub async fn del_n(ctx: &Ctx<'_>, n: u32) {
        let ids = del_n_ids(ctx.msg.message_id, n);
        // deleteMessages takes at most 100 ids per call; Tg::delete_messages batches.
        ctx.st.tg.delete_messages(ctx.chat, &ids).await;
        forget(ctx, &ids).await;
    }

    /// Maximum slides per `/list` invocation (anti-flood / anti-spam).
    const MAX_SLIDES: usize = 20;

    /// Split a `/list` payload at blank lines. Newlines inside a slide are kept.
    pub fn split_slides(payload: &str) -> Vec<String> {
        let mut slides = Vec::new();
        let mut cur: Vec<&str> = Vec::new();
        for line in payload.lines() {
            if line.trim().is_empty() {
                if !cur.is_empty() {
                    slides.push(cur.join("\n").trim().to_string());
                    cur.clear();
                }
            } else {
                cur.push(line);
            }
        }
        if !cur.is_empty() {
            slides.push(cur.join("\n").trim().to_string());
        }
        slides.retain(|s| !s.is_empty());
        slides
    }

    /// `/list`: every blank-line separated block is sent as its own message,
    /// immediately one after another, each one replying to the replied-to
    /// message (fallback: the command message itself).
    pub async fn list_slides(ctx: &Ctx<'_>, payload: &str) {
        let slides = split_slides(payload);
        if slides.is_empty() {
            ctx.reply(
                "↩️ روی پیام یک نفر ریپلای کنید و زیرش بنویسید:\n\
                 /list\nمتن اول\n\nمتن دوم\n\nمتن سوم\n\
                 هر بخش با یک خط خالی جدا می‌شود و جداگانه، ریپلای روی همان پیام، ارسال می‌شود.",
            )
            .await;
            return;
        }
        let target = ctx.reply_to_id().unwrap_or(ctx.msg.message_id);
        let total = slides.len();
        for slide in slides.iter().take(MAX_SLIDES) {
            for part in crate::ai::deliver::split_text(slide, 4_000) {
                if let Err(e) = ctx.st.tg.send_message(ctx.chat, &part, Some(target), None).await {
                    tracing::warn!(error = %e, "list slide send failed");
                    ctx.reply("⚠️ ارسال بعضی بخش‌ها ناموفق بود.").await;
                    return;
                }
                // Small gap; Tg::call also retries on 429 flood-wait automatically.
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        }
        if total > MAX_SLIDES {
            ctx.reply(&format!("⚠️ فقط {} بخش اول ارسال شد (سقف هر دستور).", fa_num(MAX_SLIDES))).await;
        }
    }

    pub async fn del_all(ctx: &Ctx<'_>, t: &TargetUser) {
        let since = Utc::now() - Duration::hours(DELETE_WINDOW_HOURS);
        let ids = match db::messages::user_message_ids_since(&ctx.st.db, ctx.chat, t.id, since).await {
            Ok(ids) => ids,
            Err(e) => {
                tracing::warn!(error = %e, "delall lookup failed");
                ctx.reply("⚠️ خطای دیتابیس.").await;
                return;
            }
        };
        if ids.is_empty() {
            ctx.reply(&format!("ℹ️ از {} پیامی در ۴۸ ساعت اخیر ثبت نشده.", t.name)).await;
            return;
        }
        let done = ctx.st.tg.delete_messages(ctx.chat, &ids).await;
        forget(ctx, &ids).await;
        ctx.reply(&format!(
        "🧹 {} پیام از {} حذف شد.\nتلگرام فقط اجازه‌ی حذف پیام‌های ۴۸ ساعت اخیر را می‌دهد؛ پیام‌های قدیمی‌تر باقی می‌مانند.",
        fa_num(done),
        t.name
    ))
        .await;
    }

    #[cfg(test)]
    mod tests {
        use super::del_n_ids;

        #[test]
        fn del_n_range() {
            assert_eq!(del_n_ids(10, 3), vec![7, 8, 9, 10]);
            assert_eq!(del_n_ids(3, 10), vec![1, 2, 3]);
            assert_eq!(del_n_ids(500, 100).len(), 101);
        }
    }
}

// ---------------------------------------------------------------------------
// commands::moderation
// ---------------------------------------------------------------------------
pub mod moderation {
    //! ban / unban / kick / mute / unmute.

    use super::{fa_duration, Ctx, TargetUser};
    use crate::tg::client::{closed_permissions, open_permissions};

    /// Telegram treats `until_date` < 30 s or > 366 days from now as "forever".
    const MIN_TEMP_SECS: u64 = 60;
    const MAX_TEMP_SECS: u64 = 366 * 86_400;

    /// Turn a requested duration into an `until_date`. Returns (until, effective secs, note).
    pub fn until_for(duration: Option<u64>, now: i64) -> (Option<i64>, Option<u64>, Option<&'static str>) {
        match duration {
            None => (None, None, None),
            Some(d) if d > MAX_TEMP_SECS => (None, None, Some("(بیشتر از ۳۶۶ روز در تلگرام دائمی حساب می‌شود)")),
            Some(d) => {
                let d = d.max(MIN_TEMP_SECS);
                (Some(now + d as i64), Some(d), None)
            }
        }
    }

    fn now() -> i64 {
        chrono::Utc::now().timestamp()
    }

    fn span(secs: Option<u64>) -> String {
        match secs {
            Some(s) => format!("به مدت {}", fa_duration(s)),
            None => "برای همیشه".to_string(),
        }
    }

    pub async fn ban(ctx: &Ctx<'_>, t: &TargetUser, duration: Option<u64>) {
        let (until, secs, note) = until_for(duration, now());
        match ctx.st.tg.ban_chat_member(ctx.chat, t.id, until).await {
            Ok(_) => {
                let mut text = format!("🚫 {} {} بن شد.", t.name, span(secs));
                if let Some(n) = note {
                    text = format!("{text}\n{n}");
                }
                ctx.reply(&text).await;
            }
            Err(e) => ctx.reply_api_error(&e).await,
        }
    }

    pub async fn unban(ctx: &Ctx<'_>, t: &TargetUser) {
        match ctx.st.tg.unban_chat_member(ctx.chat, t.id).await {
            Ok(_) => ctx.reply(&format!("✅ بن {} برداشته شد.", t.name)).await,
            Err(e) => ctx.reply_api_error(&e).await,
        }
    }

    pub async fn kick(ctx: &Ctx<'_>, t: &TargetUser) {
        if let Err(e) = ctx.st.tg.ban_chat_member(ctx.chat, t.id, None).await {
            ctx.reply_api_error(&e).await;
            return;
        }
        if let Err(e) = ctx.st.tg.unban_chat_member(ctx.chat, t.id).await {
            tracing::warn!(error = %e, "unban after kick failed");
            ctx.reply(&format!("👢 {} اخراج شد، ولی برداشتن بن ناموفق بود؛ «حذف بن» را بزنید.", t.name)).await;
            return;
        }
        ctx.reply(&format!("👢 {} از گروه اخراج شد.", t.name)).await;
    }

    pub async fn mute(ctx: &Ctx<'_>, t: &TargetUser, duration: Option<u64>) {
        let (until, secs, note) = until_for(duration, now());
        match ctx.st.tg.restrict_chat_member(ctx.chat, t.id, &closed_permissions(), until).await {
            Ok(_) => {
                let mut text = format!("🔇 {} {} ساکت شد.", t.name, span(secs));
                if let Some(n) = note {
                    text = format!("{text}\n{n}");
                }
                ctx.reply(&text).await;
            }
            Err(e) => ctx.reply_api_error(&e).await,
        }
    }

    /// Lifts the Telegram mute only; bot-side restrains stay (see `حذف محدودیت`).
    pub async fn unmute(ctx: &Ctx<'_>, t: &TargetUser) {
        match ctx.st.tg.restrict_chat_member(ctx.chat, t.id, &open_permissions(), None).await {
            Ok(_) => ctx.reply(&format!("🔊 سکوت {} برداشته شد.", t.name)).await,
            Err(e) => ctx.reply_api_error(&e).await,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn until_rules() {
            assert_eq!(until_for(None, 1000), (None, None, None));
            assert_eq!(until_for(Some(10), 1000), (Some(1060), Some(60), None));
            assert_eq!(until_for(Some(3600), 1000), (Some(4600), Some(3600), None));
            let (u, s, n) = until_for(Some(400 * 86_400), 1000);
            assert!(u.is_none() && s.is_none() && n.is_some());
            assert_eq!(until_for(Some(366 * 86_400), 0).0, Some(366 * 86_400));
        }
    }
}

// ---------------------------------------------------------------------------
// commands::pins
// ---------------------------------------------------------------------------
pub mod pins {
    //! pin / unpin / unpinall.

    use super::Ctx;

    pub async fn pin(ctx: &Ctx<'_>) {
        let Some(id) = ctx.reply_to_id() else {
            ctx.reply("↩️ روی پیامی که باید سنجاق شود ریپلای کنید.").await;
            return;
        };
        match ctx.st.tg.pin_message(ctx.chat, id).await {
            Ok(_) => ctx.reply("📌 سنجاق شد.").await,
            Err(e) => ctx.reply_api_error(&e).await,
        }
    }

    /// With a reply: unpin that message; without: unpin the most recent pin.
    pub async fn unpin(ctx: &Ctx<'_>) {
        match ctx.st.tg.unpin_message(ctx.chat, ctx.reply_to_id()).await {
            Ok(_) => ctx.reply("📍 سنجاق برداشته شد.").await,
            Err(e) => ctx.reply_api_error(&e).await,
        }
    }

    pub async fn unpin_all(ctx: &Ctx<'_>) {
        match ctx.st.tg.unpin_all(ctx.chat).await {
            Ok(_) => ctx.reply("📍 همه‌ی سنجاق‌ها برداشته شد.").await,
            Err(e) => ctx.reply_api_error(&e).await,
        }
    }
}

// ---------------------------------------------------------------------------
// commands::restrain
// ---------------------------------------------------------------------------
pub mod restrain {
    //! Per-user content restrictions ("restrain"). Telegram cannot block GIFs or
    //! stickers separately, so the bot detects the content type itself and deletes.

    use super::{display_name, fa_duration, resolve_target, Ctx, TargetUser};
    use crate::db;
    use crate::parser::{LockType, Target};
    use chrono::{DateTime, Utc};

    fn left(until: Option<DateTime<Utc>>) -> String {
        match until {
            None => "دائمی".to_string(),
            Some(u) => {
                let secs = (u - Utc::now()).num_seconds().max(0) as u64;
                format!("{} مانده", fa_duration(secs))
            }
        }
    }

    pub async fn restrain(ctx: &Ctx<'_>, t: &TargetUser, kind: LockType, duration: Option<u64>) {
        let until = duration.map(|d| Utc::now() + chrono::Duration::seconds(d.min(10 * 365 * 86_400) as i64));
        match db::restrictions::upsert(&ctx.st.db, ctx.chat, t.id, kind, until, ctx.actor).await {
            Ok(()) => {
                let span =
                    duration.map(|d| format!("به مدت {}", fa_duration(d))).unwrap_or_else(|| "تا اطلاع ثانوی".into());
                ctx.reply(&format!("🚧 {} {} از ارسال «{}» محروم شد.", t.name, span, kind.fa())).await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "restrain failed");
                ctx.reply("⚠️ خطای دیتابیس.").await;
            }
        }
    }

    pub async fn unrestrain(ctx: &Ctx<'_>, t: &TargetUser, kind: Option<LockType>) {
        match db::restrictions::remove(&ctx.st.db, ctx.chat, t.id, kind).await {
            Ok(0) => ctx.reply(&format!("ℹ️ {} محدودیتی ندارد.", t.name)).await,
            Ok(_) => {
                let what = kind.map(|k| format!("«{}»", k.fa())).unwrap_or_else(|| "همه‌ی محدودیت‌های".into());
                ctx.reply(&format!("✅ {what} {} برداشته شد.", t.name)).await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "unrestrain failed");
                ctx.reply("⚠️ خطای دیتابیس.").await;
            }
        }
    }

    /// With a target: that user's restrictions; without: everyone's in the chat.
    pub async fn list(ctx: &Ctx<'_>, target: &Option<Target>) {
        let has_target = target.is_some() || ctx.msg.reply_to_message.is_some();
        if has_target {
            let t = match resolve_target(ctx, target).await {
                Ok(Some(t)) => t,
                Ok(None) => return,
                Err(m) => return ctx.reply(m).await,
            };
            match db::restrictions::active(&ctx.st.db, ctx.chat, t.id).await {
                Ok(rows) if rows.is_empty() => ctx.reply(&format!("ℹ️ {} محدودیتی ندارد.", t.name)).await,
                Ok(rows) => {
                    let mut out = format!("🚧 محدودیت‌های {}:\n", t.name);
                    for (k, u) in rows {
                        out.push_str(&format!("• {} ({})\n", k.fa(), left(u)));
                    }
                    ctx.reply(&out).await;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "restrain list failed");
                    ctx.reply("⚠️ خطای دیتابیس.").await;
                }
            }
            return;
        }
        match db::restrictions::list_chat(&ctx.st.db, ctx.chat).await {
            Ok(rows) if rows.is_empty() => ctx.reply("ℹ️ هیچ محدودیت فعالی وجود ندارد.").await,
            Ok(rows) => {
                let mut out = String::from("🚧 محدودیت‌های فعال:\n");
                let mut last = None;
                for (uid, k, u) in rows {
                    if last != Some(uid) {
                        out.push_str(&format!("\n👤 {}\n", display_name(ctx.st, uid).await));
                        last = Some(uid);
                    }
                    out.push_str(&format!("• {} ({})\n", k.fa(), left(u)));
                }
                ctx.reply(&out).await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "restrain list failed");
                ctx.reply("⚠️ خطای دیتابیس.").await;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// commands::roles
// ---------------------------------------------------------------------------
pub mod roles {
    //! set admin / sudo / vip, demote.

    use super::{Ctx, TargetUser};
    use crate::db;
    use crate::perms::Role;

    pub async fn set_role(ctx: &Ctx<'_>, t: &TargetUser, role: Role) {
        if t.role == role {
            ctx.reply(&format!("ℹ️ {} همین الان {} است.", t.name, role.fa())).await;
            return;
        }
        match db::roles::set(&ctx.st.db, ctx.chat, t.id, role, ctx.actor).await {
            Ok(()) => {
                ctx.st.forget_role(ctx.chat, t.id).await;
                ctx.reply(&format!("✅ {} حالا {} است.", t.name, role.fa())).await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "set role failed");
                ctx.reply("⚠️ خطای دیتابیس.").await;
            }
        }
    }

    pub async fn demote(ctx: &Ctx<'_>, t: &TargetUser) {
        if t.role == Role::User {
            ctx.reply(&format!("ℹ️ {} نقشی ندارد.", t.name)).await;
            return;
        }
        if ctx.st.cfg.sudo_ids.contains(&t.id) {
            ctx.reply("⛔️ این نقش قابل عزل نیست.").await;
            return;
        }
        match db::roles::remove(&ctx.st.db, ctx.chat, t.id).await {
            Ok(()) => {
                ctx.st.forget_role(ctx.chat, t.id).await;
                ctx.reply(&format!("✅ {} عزل شد ({} ← کاربر عادی).", t.name, t.role.fa())).await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "demote failed");
                ctx.reply("⚠️ خطای دیتابیس.").await;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// commands::warns
// ---------------------------------------------------------------------------
pub mod warns {
    //! warn / unwarn / resetwarn, with the automatic action at the limit.

    use super::{fa_duration, fa_num, Ctx, TargetUser};
    use crate::config::WarnAction;
    use crate::db;
    use crate::tg::client::closed_permissions;

    pub async fn warn(ctx: &Ctx<'_>, t: &TargetUser, reason: Option<&str>) {
        let pool = &ctx.st.db;
        let reason = reason.map(|r| r.chars().take(300).collect::<String>());
        let count = match db::warns::add(pool, ctx.chat, t.id, reason.as_deref(), ctx.actor).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "warn insert failed");
                ctx.reply("⚠️ خطای دیتابیس.").await;
                return;
            }
        };
        let settings = db::settings::get(pool, ctx.chat).await.ok();
        let limit = settings.as_ref().and_then(|s| s.warn_limit).unwrap_or(ctx.st.cfg.warn_limit) as i64;
        let action = match settings.as_ref().and_then(|s| s.warn_action.as_deref()) {
            Some("ban") => WarnAction::Ban,
            Some("mute") => WarnAction::Mute,
            _ => ctx.st.cfg.warn_action,
        };

        let why = reason.map(|r| format!("\nدلیل: {r}")).unwrap_or_default();
        if count < limit {
            ctx.reply(&format!("⚠️ {} اخطار گرفت ({}/{}).{why}", t.name, fa_num(count), fa_num(limit))).await;
            return;
        }

        // Limit reached: act, then reset the counter.
        let result = match action {
            WarnAction::Ban => ctx.st.tg.ban_chat_member(ctx.chat, t.id, None).await.map(|_| "بن شد".to_string()),
            WarnAction::Mute => {
                let secs = ctx.st.cfg.warn_mute_secs;
                let until = (secs >= 60).then(|| chrono::Utc::now().timestamp() + secs as i64);
                ctx.st.tg.restrict_chat_member(ctx.chat, t.id, &closed_permissions(), until).await.map(|_| {
                    if secs >= 60 {
                        format!("به مدت {} ساکت شد", fa_duration(secs))
                    } else {
                        "ساکت شد".to_string()
                    }
                })
            }
        };
        match result {
            Ok(done) => {
                if let Err(e) = db::warns::reset(pool, ctx.chat, t.id).await {
                    tracing::warn!(error = %e, "warn reset failed");
                }
                ctx.reply(&format!("⛔️ {} به سقف اخطار ({}) رسید و {done}.{why}", t.name, fa_num(limit))).await;
            }
            Err(e) => ctx.reply_api_error(&e).await,
        }
    }

    pub async fn unwarn(ctx: &Ctx<'_>, t: &TargetUser) {
        match db::warns::remove_last(&ctx.st.db, ctx.chat, t.id).await {
            Ok(Some(left)) => {
                ctx.reply(&format!("✅ یک اخطار {} برداشته شد (باقی‌مانده: {}).", t.name, fa_num(left))).await
            }
            Ok(None) => ctx.reply(&format!("ℹ️ {} اخطاری ندارد.", t.name)).await,
            Err(e) => {
                tracing::warn!(error = %e, "unwarn failed");
                ctx.reply("⚠️ خطای دیتابیس.").await;
            }
        }
    }

    pub async fn reset(ctx: &Ctx<'_>, t: &TargetUser) {
        match db::warns::reset(&ctx.st.db, ctx.chat, t.id).await {
            Ok(_) => ctx.reply(&format!("✅ اخطارهای {} صفر شد.", t.name)).await,
            Err(e) => {
                tracing::warn!(error = %e, "warn reset failed");
                ctx.reply("⚠️ خطای دیتابیس.").await;
            }
        }
    }
}
