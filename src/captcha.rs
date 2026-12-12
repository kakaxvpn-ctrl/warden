//! Join captcha: a new member must solve a one-digit sum with an inline button,
//! otherwise they are banned (wrong answer) or removed (no answer in time).

use crate::db;
use crate::perms::Role;
use crate::state::AppState;
use crate::tg::types::{CallbackQuery, User};
use chrono::{Duration, Utc};
use serde_json::{json, Value};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};

pub const FLAG: &str = "captcha_on";
/// Time a new member has to solve the captcha.
pub const TIMEOUT_SECONDS: i64 = 120;

fn rnd() -> u64 {
    RandomState::new().build_hasher().finish()
}

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// `@username` when there is one, otherwise a clickable name (HTML).
pub fn mention_html(u: &User) -> String {
    match &u.username {
        Some(n) if !n.is_empty() => format!("@{}", html_escape(n)),
        _ => {
            let name = if u.first_name.trim().is_empty() { u.id.to_string() } else { u.first_name.clone() };
            format!("<a href=\"tg://user?id={}\">{}</a>", u.id, html_escape(&name))
        }
    }
}

pub struct Challenge {
    pub a: i32,
    pub b: i32,
    pub answer: i32,
    /// Three distinct options (one is correct), shuffled.
    pub options: [i32; 3],
}

/// Two one-digit numbers; two distinct wrong options.
pub fn make_challenge() -> Challenge {
    let a = (rnd() % 9) as i32 + 1;
    let b = (rnd() % 9) as i32 + 1;
    let answer = a + b;
    let mut wrong = Vec::new();
    while wrong.len() < 2 {
        let w = (answer + (rnd() % 7) as i32 - 3).max(2);
        if w != answer && !wrong.contains(&w) {
            wrong.push(w);
        }
    }
    let mut options = [answer, wrong[0], wrong[1]];
    for i in (1..3).rev() {
        options.swap(i, (rnd() % (i as u64 + 1)) as usize);
    }
    Challenge { a, b, answer, options }
}

pub fn callback_data(user: i64, option: i32) -> String {
    format!("cap:{user}:{option}")
}

pub fn parse_callback(data: &str) -> Option<(i64, i32)> {
    let mut it = data.strip_prefix("cap:")?.split(':');
    let user = it.next()?.parse().ok()?;
    let option = it.next()?.parse().ok()?;
    it.next().is_none().then_some((user, option))
}

pub async fn enabled(st: &AppState) -> bool {
    db::flags::get_bool(&st.db, FLAG).await.unwrap_or(false)
}

/// A user joined `chat`: restrict them and post the captcha. Safe to call twice for the same join.
pub async fn on_join(st: &AppState, chat: i64, user: &User) {
    if user.is_bot || user.id == st.bot_id {
        return;
    }
    if !enabled(st).await {
        tracing::debug!(user = user.id, "captcha: off, skipping");
        return;
    }
    if st.role_of(chat, user.id).await >= Role::Vip {
        tracing::info!(user = user.id, "captcha: trusted role, skipping");
        return;
    }
    let ch = make_challenge();
    let expires = Utc::now() + Duration::seconds(TIMEOUT_SECONDS);
    match db::captcha::claim(&st.db, chat, user.id, ch.answer, expires).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(e) => {
            tracing::warn!(error = %e, "captcha claim failed");
            return;
        }
    }
    tracing::info!(chat, user = user.id, "captcha: challenging new member");
    let text = format!(
        "کاربر {} برای اینکه تایید کنید کاربر واقعی هستید باید کپچای زیر را حل کنید\n\nحاصل {} + {} چند میشه؟",
        mention_html(user),
        ch.a,
        ch.b
    );
    let row: Vec<Value> = ch
        .options
        .iter()
        .map(|o| json!({"text": o.to_string(), "callback_data": callback_data(user.id, *o), "style": "primary"}))
        .collect();
    let mut sent = st.tg.send_message_kb(chat, &text, Some("HTML"), &json!([row])).await;
    if sent.is_err() {
        // Retry without the optional colour style, in case the client/API rejects it.
        let plain: Vec<Value> = ch
            .options
            .iter()
            .map(|o| json!({"text": o.to_string(), "callback_data": callback_data(user.id, *o)}))
            .collect();
        sent = st.tg.send_message_kb(chat, &text, Some("HTML"), &json!([plain])).await;
    }
    match sent {
        Ok(m) => {
            let _ = db::captcha::set_message(&st.db, chat, user.id, m.message_id).await;
        }
        Err(e) => {
            tracing::warn!(chat, error = %e, "captcha message failed");
            // Do not leave the user muted without a way out.
            let _ = db::captcha::take(&st.db, chat, user.id).await;
            notify_creator(st, &format!("کپچا اجرا نشد: ارسال پیام ناموفق بود ({}).", e.description())).await;
        }
    }
}

async fn notify_creator(st: &AppState, text: &str) {
    if st.cfg.creator_id != 0 {
        let _ = st.tg.send_message(st.cfg.creator_id, &format!("⚠️ {text}"), None, None).await;
    }
}

/// Handles a press on a captcha button.
pub async fn on_callback(st: &AppState, cb: &CallbackQuery, data: &str) {
    let Some((target, option)) = parse_callback(data) else {
        let _ = st.tg.answer_callback(&cb.id, None, false).await;
        return;
    };
    let Some(chat) = cb.message.as_ref().and_then(|m| m.chat.as_ref()).map(|c| c.id) else {
        let _ = st.tg.answer_callback(&cb.id, None, false).await;
        return;
    };
    if cb.from.id != target {
        let _ = st.tg.answer_callback(&cb.id, Some("این کپچا برای شما نیست."), true).await;
        return;
    }
    let pending = match db::captcha::take(&st.db, chat, target).await {
        Ok(Some(p)) => p,
        Ok(None) => {
            let _ = st.tg.answer_callback(&cb.id, Some("این کپچا منقضی شده است."), true).await;
            return;
        }
        Err(e) => {
            tracing::warn!(error = %e, "captcha lookup failed");
            let _ = st.tg.answer_callback(&cb.id, Some("خطای موقت؛ دوباره امتحان کنید."), true).await;
            return;
        }
    };
    let who = mention_html(&cb.from);
    if pending.message_id != 0 {
        let _ = st.tg.delete_message(chat, pending.message_id).await;
    }
    if option == pending.answer {
        let _ = st.tg.answer_callback(&cb.id, Some("✅ تایید شد"), false).await;
        let _ = st.tg.send_message(chat, &format!("✅ {who} تایید شد. خوش آمدید!"), None, Some("HTML")).await;
    } else {
        let _ = st.tg.ban_chat_member(chat, target, None).await;
        let _ = st.tg.answer_callback(&cb.id, Some("❌ پاسخ اشتباه"), true).await;
        let _ = st.tg.send_message(chat, &format!("⛔️ {who} پاسخ اشتباه داد و بن شد."), None, Some("HTML")).await;
    }
}

pub fn ban_callback_data(user: i64) -> String {
    format!("capban:{user}")
}

pub fn parse_ban_callback(data: &str) -> Option<i64> {
    data.strip_prefix("capban:")?.parse().ok()
}

/// Members who did not answer in time are reported to the admins with a red "ban" button.
pub async fn sweep(st: &AppState) {
    let expired = match db::captcha::take_expired(&st.db).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "captcha sweep failed");
            return;
        }
    };
    for p in expired {
        if p.message_id != 0 {
            let _ = st.tg.delete_message(p.chat_id, p.message_id).await;
        }
        let who = match db::users::get(&st.db, p.user_id).await {
            Ok(Some(u)) => match u.username {
                Some(n) if !n.is_empty() => format!("@{}", html_escape(&n)),
                _ => format!("<a href=\"tg://user?id={}\">{}</a>", p.user_id, html_escape(&u.display())),
            },
            _ => format!("<a href=\"tg://user?id={}\">{}</a>", p.user_id, p.user_id),
        };
        let text = format!("⚠️ کاربر {who} به عنوان اکانت مخرب شناسایی شد (کپچا حل نشد).");
        let kb = json!([[{"text": "🚫 بن کن", "callback_data": ban_callback_data(p.user_id), "style": "danger"}]]);
        if st.tg.send_message_kb(p.chat_id, &text, Some("HTML"), &kb).await.is_err() {
            let kb = json!([[{"text": "🚫 بن کن", "callback_data": ban_callback_data(p.user_id)}]]);
            let _ = st.tg.send_message_kb(p.chat_id, &text, Some("HTML"), &kb).await;
        }
    }
}

/// An admin pressed the red "ban" button under a malicious-account notice.
pub async fn on_ban_callback(st: &AppState, cb: &CallbackQuery, data: &str) {
    let chat = cb.message.as_ref().and_then(|m| m.chat.as_ref()).map(|c| c.id);
    let (Some(target), Some(chat)) = (parse_ban_callback(data), chat) else {
        let _ = st.tg.answer_callback(&cb.id, None, false).await;
        return;
    };
    let is_admin = st.role_of(chat, cb.from.id).await >= Role::Admin || st.tg_admins(chat).await.contains(&cb.from.id);
    if !is_admin {
        let _ = st.tg.answer_callback(&cb.id, Some("فقط ادمین‌ها می‌توانند بن کنند."), true).await;
        return;
    }
    match st.tg.ban_chat_member(chat, target, None).await {
        Ok(_) => {
            let _ = st.tg.answer_callback(&cb.id, Some("بن شد"), false).await;
            if let Some(m) = cb.message.as_ref() {
                let _ = st
                    .tg
                    .edit_message_kb(chat, m.message_id, &format!("⛔️ کاربر {target} توسط ادمین بن شد."), &json!([]))
                    .await;
            }
        }
        Err(e) => {
            let _ = st.tg.answer_callback(&cb.id, Some(&format!("ناموفق: {}", e.description())), true).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenge_is_simple_and_unique() {
        for _ in 0..500 {
            let c = make_challenge();
            assert!((1..=9).contains(&c.a) && (1..=9).contains(&c.b));
            assert_eq!(c.answer, c.a + c.b);
            assert_eq!(c.options.iter().filter(|o| **o == c.answer).count(), 1);
            let mut o = c.options;
            o.sort_unstable();
            assert!(o[0] != o[1] && o[1] != o[2]);
            assert!(o[0] >= 2);
        }
    }

    #[test]
    fn callback_roundtrip() {
        assert_eq!(parse_callback(&callback_data(123, 10)), Some((123, 10)));
        assert_eq!(parse_callback("cap:1"), None);
        assert_eq!(parse_callback("cap:1:2:3"), None);
        assert_eq!(parse_callback("p:home"), None);
    }

    #[test]
    fn ban_callback_roundtrip() {
        assert_eq!(parse_ban_callback(&ban_callback_data(42)), Some(42));
        assert_eq!(parse_ban_callback("cap:1:2"), None);
        assert_eq!(parse_callback("capban:5"), None);
    }

    #[test]
    fn mentions() {
        let u = |name: &str, un: Option<&str>| User {
            id: 5,
            is_bot: false,
            first_name: name.into(),
            last_name: None,
            username: un.map(str::to_string),
        };
        assert_eq!(mention_html(&u("A", Some("AMIRKRC"))), "@AMIRKRC");
        assert_eq!(mention_html(&u("<b>", None)), "<a href=\"tg://user?id=5\">&lt;b&gt;</a>");
    }
}
