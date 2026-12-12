//! Update handling: the fixed per-message pipeline, enforcement and AI replies.

// ---------------------------------------------------------------------------
// handlers::ai_chat
// ---------------------------------------------------------------------------
pub mod ai_chat {
    //! AI replies: triggered by a reply to the bot or a mention (groups), or any text
    //! from the owner/sudo in a private chat.

    use crate::ai::chat::build_messages;
    use crate::ai::deliver::{deliver, DeliverOpts};
    use crate::ai::provider::AiError;
    use crate::commands::fa_num;
    use crate::db::{self, messages::NewMessage};
    use crate::state::AppState;
    use crate::tg::types::Message;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// Time allowed to open the upstream stream / to finish the whole answer.
    const CONNECT_TIMEOUT: Duration = Duration::from_secs(40);
    const ANSWER_TIMEOUT: Duration = Duration::from_secs(240);

    /// Remove `@botname` from the question.
    pub fn strip_mention(text: &str, bot_username: &str) -> String {
        let lower = text.to_lowercase();
        let needle = format!("@{}", bot_username.to_lowercase());
        match lower.find(&needle) {
            // Lower-casing can change byte lengths for non-ASCII; only cut when aligned.
            Some(i) if text.is_char_boundary(i) && text.is_char_boundary(i + needle.len()) => {
                format!("{}{}", &text[..i], &text[i + needle.len()..]).trim().to_string()
            }
            _ => text.trim().to_string(),
        }
    }

    pub fn ai_error_text(e: &AiError) -> String {
        match e {
            AiError::KeysBusy(d) => {
                format!("⏳ سرویس هوش مصنوعی شلوغ است؛ {} ثانیه‌ی دیگر امتحان کنید.", fa_num(d.as_secs().max(1)))
            }
            AiError::Empty => "🤔 پاسخی دریافت نشد. دوباره بپرسید.".to_string(),
            _ => "⚠️ سرویس هوش مصنوعی الان در دسترس نیست.".to_string(),
        }
    }

    pub async fn respond(st: Arc<AppState>, msg: Message, chat: i64, private: bool) {
        let Some(from) = msg.from.clone() else { return };
        if let Err(wait) = st.ai.limiter.check(from.id, st.cfg.ai_rate_per_min, Instant::now()) {
            let text = format!("⏳ کمی صبر کنید ({} ثانیه).", fa_num(wait.as_secs().max(1)));
            let _ = st.tg.send_message(chat, &text, Some(msg.message_id), None).await;
            return;
        }
        let question = strip_mention(msg.any_text().unwrap_or(""), &st.bot_username);
        if question.is_empty() {
            return;
        }
        if let Err(text) = crate::panel::ai_gate(&st, from.id).await {
            let _ = st.tg.send_message(chat, &text, Some(msg.message_id), None).await;
            return;
        }

        let history = match db::messages::recent(&st.db, chat, msg.message_id, st.cfg.ai_history_messages as i64).await
        {
            Ok(h) => h,
            Err(e) => {
                tracing::warn!(error = %e, "history load failed");
                Vec::new()
            }
        };
        let name = if from.first_name.trim().is_empty() { from.id.to_string() } else { from.first_name.clone() };
        let messages = build_messages(&st.prompt_chat, &history, st.bot_id, &name, &question, st.cfg.ai_history_chars);

        // `stream_chat_in` keeps this chat on the same upstream account (key affinity).
        let reply = match tokio::time::timeout(CONNECT_TIMEOUT, st.ai.provider.stream_chat_in(chat, &messages)).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "AI request failed");
                crate::panel::alert_creator(&st, &e).await;
                let _ = st.tg.send_message(chat, &ai_error_text(&e), Some(msg.message_id), None).await;
                return;
            }
            Err(_) => {
                let _ = st
                    .tg
                    .send_message(chat, &ai_error_text(&AiError::Network("timeout".into())), Some(msg.message_id), None)
                    .await;
                return;
            }
        };
        let raw = reply.raw.clone();
        let stream = reply.text;

        let stop = st.ai.stops.register(chat);
        let opts = DeliverOpts { chat_id: chat, reply_to: Some(msg.message_id), private, rich: st.use_rich() };
        let result = tokio::time::timeout(ANSWER_TIMEOUT, deliver(&st.tg, &opts, stream, stop)).await;
        st.ai.stops.unregister(chat);

        match result {
            Ok(Ok(done)) => {
                // Keep the answer in history so follow-up questions have context.
                // IMPORTANT: re-attach the hidden qwen_metadata comment. The proxy
                // reads it from the assistant history and continues the SAME upstream
                // chat; without it every message would open a brand-new chat.
                if let Some(first) = done.message_ids.first() {
                    let mut store_text = done.text;
                    let raw_text = raw.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    if let Some(meta) = crate::ai::strip::extract_metadata(&raw_text) {
                        store_text.push('\n');
                        store_text.push_str(&meta);
                    }
                    st.store(NewMessage {
                        chat_id: chat,
                        message_id: *first,
                        user_id: st.bot_id,
                        reply_to: Some(msg.message_id),
                        text: Some(store_text),
                        sent_at: chrono::Utc::now(),
                    });
                }
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "AI stream failed");
                crate::panel::alert_creator(&st, &e).await;
                let _ = st.tg.send_message(chat, &ai_error_text(&e), Some(msg.message_id), None).await;
            }
            Err(_) => {
                tracing::warn!("AI answer timed out");
                let _ =
                    st.tg.send_message(chat, "⌛️ پاسخ بیش از حد طول کشید و لغو شد.", Some(msg.message_id), None).await;
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::strip_mention;

        #[test]
        fn mention_removed() {
            assert_eq!(strip_mention("@WardenBot سلام", "wardenbot"), "سلام");
            assert_eq!(strip_mention("سلام @wardenbot چطوری", "WardenBot"), "سلام  چطوری");
            assert_eq!(strip_mention("بدون منشن", "wardenbot"), "بدون منشن");
        }
    }
}

// ---------------------------------------------------------------------------
// handlers::analysis
// ---------------------------------------------------------------------------
pub mod analysis {
    //! Group summary / analysis (ADMIN+): "@bot خلاصه ..." or "@bot تحلیل ...".
    //! Multi-stage: chunk the transcript, summarise chunks, merge.

    use super::ai_chat::{ai_error_text, strip_mention};
    use crate::ai::analysis::{analyze, transcript_lines};
    use crate::ai::deliver::split_text;
    use crate::db;
    use crate::parser::normalize::normalize;
    use crate::state::AppState;
    use crate::tg::types::Message;
    use std::sync::Arc;
    use std::time::Duration;

    const MAX_MESSAGES: i64 = 600;
    const CHUNK_CHARS: usize = 12_000;
    const TIMEOUT: Duration = Duration::from_secs(300);

    /// Does the (mention-stripped) question ask for a summary/analysis?
    pub fn is_analysis_request(question: &str) -> bool {
        let n = normalize(question);
        ["خلاصه", "تحلیل", "summary", "summarize", "analyze", "analysis"].iter().any(|k| n.contains(&normalize(k)))
    }

    pub async fn run(st: Arc<AppState>, msg: Message, chat: i64) {
        let question = strip_mention(msg.any_text().unwrap_or(""), &st.bot_username);
        let placeholder =
            st.tg.send_message(chat, "⏳ در حال خواندن و تحلیل پیام‌ها…", Some(msg.message_id), None).await.ok();

        let history = match db::messages::recent(&st.db, chat, msg.message_id, MAX_MESSAGES).await {
            Ok(h) => h,
            Err(e) => {
                tracing::warn!(error = %e, "history load failed");
                Vec::new()
            }
        };
        let lines = transcript_lines(&history);
        let outcome = tokio::time::timeout(
            TIMEOUT,
            analyze(st.ai.provider.as_ref(), &st.prompt_analysis, &lines, CHUNK_CHARS, &question),
        )
        .await;
        let text = match outcome {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => ai_error_text(&e),
            Err(_) => "⌛️ تحلیل بیش از حد طول کشید و لغو شد.".to_string(),
        };

        for (i, part) in split_text(&text, 4_000).iter().enumerate() {
            let edited = match (i, &placeholder) {
                (0, Some(p)) => st.tg.edit_message_text(chat, p.message_id, part).await.is_ok(),
                _ => false,
            };
            if !edited {
                let _ = st.tg.send_message(chat, part, Some(msg.message_id), None).await;
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::is_analysis_request;

        #[test]
        fn triggers() {
            assert!(is_analysis_request("خلاصه‌ی بحث امروز"));
            assert!(is_analysis_request("یه تحلیل بده"));
            assert!(is_analysis_request("Summary please"));
            assert!(!is_analysis_request("سلام خوبی"));
        }
    }
}

// ---------------------------------------------------------------------------
// handlers::enforce
// ---------------------------------------------------------------------------
pub mod enforce {
    //! Enforcement step: group lock (backup to `setChatPermissions`), content locks and
    //! per-user restrains. Messages of ADMIN+ and Telegram admins are never deleted.

    use super::super::commands::fa_duration;
    use crate::db;
    use crate::parser::LockType;
    use crate::perms::Role;
    use crate::state::AppState;
    use crate::tg::types::Message;

    #[derive(Debug, PartialEq, Eq)]
    pub enum Verdict {
        Allow,
        GroupClosed,
        Locked(LockType),
    }

    /// Pure part of the decision (group lock and content locks).
    pub fn check_locks(role: Role, group_closed: bool, locked: &[LockType], kinds: &[LockType]) -> Verdict {
        if role.exempt_from_enforcement() {
            return Verdict::Allow;
        }
        if group_closed {
            return Verdict::GroupClosed;
        }
        if !role.exempt_from_locks() {
            if let Some(k) = kinds.iter().find(|k| locked.contains(k)) {
                return Verdict::Locked(*k);
            }
        }
        Verdict::Allow
    }

    /// Returns `true` when the message was deleted.
    pub async fn enforce(st: &AppState, msg: &Message, chat: i64, user_id: i64, role: Role) -> bool {
        if role.exempt_from_enforcement() || st.tg_admins(chat).await.contains(&user_id) {
            return false;
        }
        let kinds = msg.kinds(&st.bot_username);
        let settings = match st.settings(chat).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "settings load failed; skipping enforcement");
                return false;
            }
        };
        let closed = settings.group_locked || settings.perms_closed;
        match check_locks(role, closed, &settings.locked_types, &kinds) {
            Verdict::Allow => {}
            v => {
                tracing::debug!(?v, "deleting message");
                delete(st, chat, msg.message_id).await;
                return true;
            }
        }

        // Restrains apply only to typed content, so plain text never costs a query.
        if kinds.is_empty() {
            return false;
        }
        let active = match db::restrictions::active(&st.db, chat, user_id).await {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(error = %e, "restriction lookup failed");
                return false;
            }
        };
        let Some((kind, until)) = active.into_iter().find(|(t, _)| kinds.contains(t)) else {
            return false;
        };
        delete(st, chat, msg.message_id).await;

        // Warn at most once per few minutes per user.
        if st.notice.get(&(chat, user_id)).await.is_none() {
            st.notice.insert((chat, user_id), ()).await;
            let name = msg.from.as_ref().map(|u| u.first_name.clone()).unwrap_or_default();
            let span = until
                .map(|u| format!(" ({} دیگر)", fa_duration((u - chrono::Utc::now()).num_seconds().max(0) as u64)))
                .unwrap_or_default();
            let text = format!("🚧 {name}، شما اجازه‌ی ارسال «{}» را ندارید{span}.", kind.fa());
            if let Err(e) = st.tg.send_message(chat, &text, None, None).await {
                tracing::debug!(error = %e, "restrain notice failed");
            }
        }
        true
    }

    async fn delete(st: &AppState, chat: i64, id: i64) {
        if let Err(e) = st.tg.delete_message(chat, id).await {
            if !e.is_message_gone() {
                tracing::warn!(error = %e, "enforcement delete failed");
            }
        }
        if let Err(e) = db::messages::delete_ids(&st.db, chat, &[id]).await {
            tracing::debug!(error = %e, "stored message delete failed");
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use LockType::*;

        #[test]
        fn admins_always_pass() {
            assert_eq!(check_locks(Role::Admin, true, &[Link], &[Link]), Verdict::Allow);
            assert_eq!(check_locks(Role::Owner, true, &[], &[]), Verdict::Allow);
        }

        #[test]
        fn vip_exempt_from_locks_not_group_lock() {
            assert_eq!(check_locks(Role::Vip, false, &[Sticker], &[Sticker]), Verdict::Allow);
            assert_eq!(check_locks(Role::Vip, true, &[], &[]), Verdict::GroupClosed);
        }

        #[test]
        fn user_locks() {
            assert_eq!(check_locks(Role::User, false, &[Gif, Link], &[Link]), Verdict::Locked(Link));
            assert_eq!(check_locks(Role::User, false, &[Gif], &[Sticker]), Verdict::Allow);
            assert_eq!(check_locks(Role::User, false, &[], &[]), Verdict::Allow);
            assert_eq!(check_locks(Role::User, true, &[], &[]), Verdict::GroupClosed);
        }
    }
}

// ---------------------------------------------------------------------------
// handlers::pipeline
// ---------------------------------------------------------------------------
pub mod pipeline {
    //! Fixed per-message pipeline:
    //! 1. chat filter  2. store  3. role  4. command  5. enforce  6. AI.

    use super::{ai_chat, analysis, enforce};
    use crate::commands::{self, Ctx};
    use crate::db::messages::NewMessage;
    use crate::parser;
    use crate::perms::Role;
    use crate::state::AppState;
    use crate::tg::types::{stopped_generation_chat, ChatMemberUpdated, Message, Update};
    use chrono::{TimeZone, Utc};
    use std::sync::Arc;

    pub async fn handle_update(st: Arc<AppState>, up: Update) {
        if let Some(v) = &up.stopped_message_generation {
            if let Some(chat) = stopped_generation_chat(v) {
                st.ai.stops.trigger(chat);
            }
            return;
        }
        if let Some(cb) = up.callback_query {
            crate::panel::on_callback(&st, cb).await;
            return;
        }
        if let Some(m) = &up.my_chat_member {
            on_my_member(&st, m).await;
            return;
        }
        if let Some(m) = &up.chat_member {
            on_member(&st, m).await;
            return;
        }
        if let Some(m) = up.message {
            handle_message(st, m, false).await;
        } else if let Some(m) = up.edited_message {
            handle_message(st, m, true).await;
        }
    }

    /// The bot itself was added to / changed in a chat.
    async fn on_my_member(st: &AppState, m: &ChatMemberUpdated) {
        let active = matches!(m.new_chat_member.status.as_str(), "member" | "administrator");
        if m.chat.is_group() && !st.allows_chat(m.chat.id) && active {
            tracing::info!(chat = m.chat.id, "added to a foreign group, leaving");
            let _ = st.tg.leave_chat(m.chat.id).await;
        }
        if st.allows_chat(m.chat.id) {
            st.forget_tg_admins(m.chat.id).await;
        }
    }

    /// Someone joined/left/was promoted in the managed group.
    async fn on_member(st: &AppState, m: &ChatMemberUpdated) {
        if !st.allows_chat(m.chat.id) {
            return;
        }
        st.see_user(&m.new_chat_member.user).await;
        st.forget_tg_admins(m.chat.id).await;
        let was_out = m.old_chat_member.as_ref().is_some_and(|o| matches!(o.status.as_str(), "left" | "kicked"));
        if was_out && m.new_chat_member.status == "member" {
            crate::captcha::on_join(st, m.chat.id, &m.new_chat_member.user).await;
        }
    }

    async fn handle_message(st: Arc<AppState>, msg: Message, edited: bool) {
        let Some(chat) = msg.chat.clone() else { return };

        // 1. Chat filter.
        let private = chat.is_private();
        if chat.is_group() && !st.allows_chat(chat.id) {
            tracing::info!(chat = chat.id, "message from a foreign group, leaving");
            let _ = st.tg.leave_chat(chat.id).await;
            return;
        }
        if !chat.is_group() && !private {
            return; // channels etc.
        }
        let Some(from) = msg.from.clone() else { return };

        // In private chats only the owner/sudo may talk to the bot (roles live in the group).
        let role_chat = if private { st.cfg.group_chat_id } else { chat.id };
        let mut role = st.role_of(role_chat, from.id).await;
        let creator = st.cfg.creator_id != 0 && from.id == st.cfg.creator_id;
        if private && role < Role::Sudo && !creator {
            if msg.text.as_deref().map(str::trim) == Some("/start") {
                let _ = st.tg.send_message(chat.id, "سلام! من ربات مدیریت گروه هستم. 🛡", None, None).await;
            }
            return;
        }

        // Private panel / `/list` flows. Handled before storing, so keys never reach the message table.
        if private && !edited && !from.is_bot && crate::panel::on_private_text(&st, &msg, &from).await {
            return;
        }

        // 2. Store users and the message.
        st.see_user(&from).await;
        for u in msg.new_chat_members.iter().flatten() {
            st.see_user(u).await;
        }
        if edited {
            if let Err(e) = crate::db::messages::update_text(&st.db, chat.id, msg.message_id, msg.any_text()).await {
                tracing::debug!(error = %e, "edit update failed");
            }
        } else {
            st.store(NewMessage {
                chat_id: chat.id,
                message_id: msg.message_id,
                user_id: from.id,
                reply_to: msg.reply_to_message.as_ref().map(|r| r.message_id),
                text: msg.any_text().map(str::to_string),
                sent_at: Utc.timestamp_opt(msg.date, 0).single().unwrap_or_else(Utc::now),
            });
        }

        // Anonymous admins post as the group itself; linked-channel posts arrive as automatic forwards.
        let as_group = msg.sender_chat.as_ref().is_some_and(|c| c.id == chat.id);
        if as_group {
            role = role.max(Role::Admin);
        }
        if msg.is_automatic_forward == Some(true) {
            return;
        }

        // Captcha for new members (the chat_member update may arrive too; claims are de-duplicated).
        if !private {
            for u in msg.new_chat_members.iter().flatten() {
                crate::captcha::on_join(&st, chat.id, u).await;
            }
        }

        // 4. Commands (never from bots, never on edits).
        if !edited && !from.is_bot && !private && role >= Role::Admin {
            if let Some(on) = msg.text.as_deref().and_then(crate::panel::captcha_command) {
                match crate::db::flags::set_bool(&st.db, crate::captcha::FLAG, on).await {
                    Ok(()) => {
                        let t = if on { "🧩 کپچا فعال شد." } else { "🧩 کپچا خاموش شد." };
                        let _ = st.tg.send_message(chat.id, t, Some(msg.message_id), None).await;
                    }
                    Err(e) => tracing::warn!(error = %e, "captcha flag failed"),
                }
                return;
            }
        }
        if !edited && !from.is_bot {
            if let Some(parsed) = msg.text.as_deref().and_then(parser::parse) {
                let allowed_here = if private {
                    matches!(
                        parsed.command,
                        parser::Command::Start
                            | parser::Command::AnyGroupOn
                            | parser::Command::AnyGroupOff
                            | parser::Command::BotOn
                            | parser::Command::BotOff
                    )
                } else {
                    !parsed.command.private_only()
                };
                if allowed_here && !as_group {
                    let ctx = Ctx { st: &st, chat: chat.id, msg: &msg, actor: from.id, actor_role: role };
                    if commands::execute(&ctx, &parsed).await {
                        return;
                    }
                }
            }
        }

        // 5. Enforcement (groups only; edited messages too).
        if !private && !as_group && enforce::enforce(&st, &msg, chat.id, from.id, role).await {
            return;
        }

        // 5b. "پاچشو بگیر" as a reply: post the saved `/list` words as replies to that message (bots included).
        if !private
            && !edited
            && !from.is_bot
            && !as_group
            && msg.text.as_deref().is_some_and(crate::panel::is_attack_trigger)
        {
            if let Some(r) = msg.reply_to_message.as_ref() {
                if r.from.as_ref().is_some_and(|u| u.id != from.id) {
                    let words = crate::panel::reply_words(&st, from.id).await;
                    if !words.is_empty() {
                        crate::panel::post_words(&st, chat.id, r.message_id, &words).await;
                        return;
                    }
                }
            }
        }

        // 6. AI chat.
        if edited || from.is_bot || msg.any_text().is_none() {
            return;
        }
        let to_bot = private
            || msg.reply_to_message.as_ref().and_then(|r| r.from.as_ref()).is_some_and(|u| u.id == st.bot_id)
            || msg.mentions_bot(&st.bot_username);
        if !to_bot {
            return;
        }
        // /offbot: AI answers are temporarily disabled in this chat (moderation stays on).
        if crate::db::flags::get_bool(&st.db, &format!("ai_off_{}", chat.id)).await.unwrap_or(false) {
            return;
        }
        let question = ai_chat::strip_mention(msg.any_text().unwrap_or(""), &st.bot_username);
        // AI analysis: only the creator and the group owner.
        let can_analyze = from.id == st.cfg.creator_id || role == Role::Owner;
        if !private && can_analyze && analysis::is_analysis_request(&question) {
            analysis::run(st, msg, chat.id).await;
        } else {
            ai_chat::respond(st, msg, chat.id, private).await;
        }
    }
}
