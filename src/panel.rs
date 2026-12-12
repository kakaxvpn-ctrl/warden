//! Private-chat control panel (`/panel`), the `/list` word-list flow and
//! error alerts to the bot creator.

use crate::ai::provider::AiError;
use crate::captcha;
use crate::db;
use crate::state::AppState;
use crate::tg::types::{CallbackQuery, Message, User};
use serde_json::{json, Value};

pub const AI_OFF_FLAG: &str = "ai_global_off";
pub const LIMIT_KEY: &str = "ai_daily_limit";
pub const MODEL_KEY: &str = "qwen_model";
pub const KEYS_KEY: &str = "qwen_extra_keys";
pub const MAX_WORDS: usize = 20;
const MAX_WORD_CHARS: usize = 500;

/// What the next private text message of a user is expected to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Awaiting {
    Key,
    Model,
    Limit,
    ResetUser,
    BanUser,
    UnbanUser,
    ListWords,
}

/// The creator (`CREATOR_ID`) and owner/sudo may use the panel.
pub async fn is_boss(st: &AppState, user: i64) -> bool {
    (st.cfg.creator_id != 0 && user == st.cfg.creator_id)
        || st.role_of(st.cfg.group_chat_id, user).await >= crate::perms::Role::Sudo
}

fn btn(text: &str, data: &str, style: Option<&str>) -> Value {
    let mut b = json!({"text": text, "callback_data": data});
    if let Some(s) = style {
        b["style"] = json!(s);
    }
    b
}

fn on_off(on: bool) -> (&'static str, &'static str) {
    if on {
        ("روشن", "success")
    } else {
        ("خاموش", "danger")
    }
}

/// Persian digits for display.
fn fa(n: impl ToString) -> String {
    crate::commands::fa_num(n)
}

/// Current settings, as stored.
pub struct Snapshot {
    pub ai_on: bool,
    pub captcha_on: bool,
    pub model: String,
    pub keys: usize,
    pub limit: i64,
    pub list_on: bool,
    pub list_words: usize,
}

pub async fn snapshot(st: &AppState, user: i64) -> Snapshot {
    let list = db::reply_lists::get(&st.db, user).await.unwrap_or_default();
    Snapshot {
        ai_on: !db::flags::get_bool(&st.db, AI_OFF_FLAG).await.unwrap_or(false),
        captcha_on: captcha::enabled(st).await,
        model: st.ai.provider.model(),
        keys: st.ai.provider.key_count(),
        limit: db::kv::get_i64(&st.db, LIMIT_KEY, 0).await,
        list_on: list.enabled && !list.words.is_empty(),
        list_words: list.words.len(),
    }
}

pub fn home_text(s: &Snapshot) -> String {
    let limit =
        if s.limit > 0 { format!("{} پیام در روز", fa(s.limit)) } else { "نامحدود".to_string() };
    format!(
        "🛡 پنل مدیریت Warden\n\n\
         🤖 هوش مصنوعی: {}\n🧠 مدل: {}\n🔑 تعداد کلید: {}\n📊 سقف روزانه‌ی هر کاربر: {}\n\
         🧩 کپچا: {}\n📝 لیست پاسخ: {} ({} کلمه)",
        on_off(s.ai_on).0,
        if s.model.is_empty() { "—" } else { &s.model },
        fa(s.keys),
        limit,
        if s.captcha_on { "فعال" } else { "خاموش" },
        on_off(s.list_on).0,
        fa(s.list_words)
    )
}

pub fn home_keyboard(s: &Snapshot) -> Value {
    let (ai_t, ai_s) = on_off(s.ai_on);
    let (cap_t, cap_s) = if s.captcha_on { ("فعال", "success") } else { ("خاموش", "danger") };
    json!([
        [btn(&format!("🤖 ربات: {ai_t}"), "p:ai", Some(ai_s)), btn(&format!("🧩 کپچا: {cap_t}"), "p:cap", Some(cap_s))],
        [btn("🔑 کلید جدید", "p:key", Some("primary")), btn("🧠 تنظیم مدل", "p:model", Some("primary"))],
        [btn("📊 سقف روزانه", "p:limit", None), btn("♻️ ریست مصرف کاربر", "p:reset", None)],
        [btn("🚫 بن از هوش مصنوعی", "p:ban", Some("danger")), btn("✅ رفع بن هوش مصنوعی", "p:unban", Some("success"))],
        [btn("📝 لیست پاسخ‌ها", "p:list", None), btn("🔄 تازه‌سازی", "p:home", None)]
    ])
}

pub async fn send_home(st: &AppState, chat: i64, user: i64) {
    let s = snapshot(st, user).await;
    if let Err(e) = st.tg.send_message_kb(chat, &home_text(&s), None, &home_keyboard(&s)).await {
        tracing::warn!(error = %e, "panel send failed");
    }
}

async fn show_home(st: &AppState, chat: i64, message_id: i64, user: i64) {
    let s = snapshot(st, user).await;
    let _ = st.tg.edit_message_kb(chat, message_id, &home_text(&s), &home_keyboard(&s)).await;
}

fn cancel_kb() -> Value {
    json!([[btn("❌ انصراف", "p:home", Some("danger"))]])
}

fn prompt(a: Awaiting) -> &'static str {
    match a {
        Awaiting::Key => "🔑 کلید جدید Qwen را همین‌جا بفرستید.\n(پیام شما بعد از ذخیره پاک می‌شود.)",
        Awaiting::Model => "🧠 نام مدل را بفرستید. مثال: qwen3.7-plus",
        Awaiting::Limit => "📊 سقف پیام روزانه‌ی هر کاربر را به صورت عدد بفرستید.\n۰ یعنی نامحدود.",
        Awaiting::ResetUser => "♻️ آیدی عددی یا @یوزرنیم کاربر را بفرستید تا مصرف امروزش صفر شود.",
        Awaiting::BanUser => "🚫 آیدی عددی یا @یوزرنیم کاربر را بفرستید تا از استفاده از هوش مصنوعی محروم شود.",
        Awaiting::UnbanUser => "✅ آیدی عددی یا @یوزرنیم کاربر را بفرستید تا دوباره بتواند از هوش مصنوعی استفاده کند.",
        Awaiting::ListWords => list_prompt(),
    }
}

fn list_prompt() -> &'static str {
    "📝 کلمه‌ها یا جمله‌ها را بفرستید؛ هر خط یک مورد (حداکثر ۲۰ مورد).\n\
     بعد از ذخیره، هر وقت داخل گروه روی کسی (یا ربات) ریپلای بزنید و فقط بنویسید «پاچشو بگیر»، ربات این موارد را یکی‌یکی روی همان پیام ریپلای می‌کند."
}

/// Entry point for private messages of an authorised user. Returns `true` when consumed.
pub async fn on_private_text(st: &AppState, msg: &Message, from: &User) -> bool {
    let Some(text) = msg.text.as_deref().map(str::trim) else { return false };
    let chat = from.id;
    let cmd = text.strip_prefix('/').map(|c| c.split(['@', ' ', '\n']).next().unwrap_or("").to_ascii_lowercase());
    match cmd.as_deref() {
        Some("panel") => {
            st.awaiting.invalidate(&from.id).await;
            send_home(st, chat, from.id).await;
            return true;
        }
        Some("list") => {
            start_list(st, chat, from.id).await;
            return true;
        }
        Some("cancel") => {
            st.awaiting.invalidate(&from.id).await;
            let _ = st.tg.send_message(chat, "↩️ لغو شد.", None, None).await;
            return true;
        }
        Some(_) => return false,
        None => {}
    }
    let Some(a) = st.awaiting.get(&from.id).await else { return false };
    st.awaiting.invalidate(&from.id).await;
    let reply = apply_input(st, a, from.id, text).await;
    if a == Awaiting::Key {
        // Never leave a key lying in the chat history.
        let _ = st.tg.delete_message(chat, msg.message_id).await;
    }
    match reply {
        Ok(ok) => {
            let _ = st.tg.send_message(chat, &ok, None, None).await;
            send_home(st, chat, from.id).await;
        }
        Err(e) => {
            // Keep waiting so the user can simply retry.
            st.awaiting.insert(from.id, a).await;
            let _ = st.tg.send_message_kb(chat, &format!("⚠️ {e}"), None, &cancel_kb()).await;
        }
    }
    true
}

async fn start_list(st: &AppState, chat: i64, user: i64) {
    let l = db::reply_lists::get(&st.db, user).await.unwrap_or_default();
    st.awaiting.insert(user, Awaiting::ListWords).await;
    let mut text = String::from(list_prompt());
    if !l.words.is_empty() {
        text.push_str(&format!("\n\nلیست فعلی ({}):\n", if l.enabled { "روشن" } else { "خاموش" }));
        for (i, w) in l.words.iter().enumerate() {
            text.push_str(&format!("{}. {}\n", fa(i + 1), w));
        }
    }
    let kb = json!([
        [
            btn(if l.enabled { "⏸ خاموش کردن" } else { "▶️ روشن کردن" }, "p:listtoggle", None),
            btn("🗑 پاک کردن لیست", "p:listclear", Some("danger"))
        ],
        [btn("❌ انصراف", "p:home", None)]
    ]);
    let _ = st.tg.send_message_kb(chat, &text, None, &kb).await;
}

/// Parses `/list` input: one entry per line, blanks dropped, limited.
pub fn parse_words(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.chars().take(MAX_WORD_CHARS).collect::<String>())
        .take(MAX_WORDS)
        .collect()
}

/// `123456` or `@name` (looked up among users the bot has seen).
async fn resolve_user(st: &AppState, input: &str) -> Result<i64, String> {
    let t = input.trim();
    if let Ok(id) = t.parse::<i64>() {
        return Ok(id);
    }
    let name = t.trim_start_matches('@').to_ascii_lowercase();
    if name.is_empty() || name.contains(char::is_whitespace) {
        return Err("آیدی عددی یا @یوزرنیم معتبر بفرستید.".into());
    }
    match db::users::find_by_username(&st.db, &name).await {
        Ok(Some(u)) => Ok(u.user_id),
        Ok(None) => Err("این یوزرنیم را نمی‌شناسم؛ آیدی عددی بفرستید.".into()),
        Err(_) => Err("خطای دیتابیس.".into()),
    }
}

async fn apply_input(st: &AppState, a: Awaiting, user: i64, text: &str) -> Result<String, String> {
    let db_err = |e: anyhow::Error| {
        tracing::warn!(error = %e, "panel db error");
        "خطای دیتابیس.".to_string()
    };
    match a {
        Awaiting::Key => {
            let k = text.trim();
            if k.len() < 20 || k.len() > 4096 || k.contains(char::is_whitespace) {
                return Err("این شبیه یک کلید معتبر نیست. دوباره بفرستید.".into());
            }
            if st.ai.provider.add_key(k) {
                let mut all = db::kv::get(&st.db, KEYS_KEY).await.map_err(db_err)?.unwrap_or_default();
                if !all.is_empty() {
                    all.push('\n');
                }
                all.push_str(k);
                db::kv::set(&st.db, KEYS_KEY, &all).await.map_err(db_err)?;
                Ok(format!("✅ کلید اضافه شد. تعداد کلیدها: {}", fa(st.ai.provider.key_count())))
            } else {
                Ok("ℹ️ این کلید از قبل وجود دارد.".into())
            }
        }
        Awaiting::Model => {
            let m = text.trim();
            if m.is_empty() || m.chars().count() > 64 || m.contains(char::is_whitespace) {
                return Err("نام مدل نامعتبر است.".into());
            }
            st.ai.provider.set_model(m);
            db::kv::set(&st.db, MODEL_KEY, m).await.map_err(db_err)?;
            Ok(format!("✅ مدل روی {m} تنظیم شد."))
        }
        Awaiting::Limit => {
            let n: i64 = text
                .trim()
                .chars()
                .map(|c| c.to_digit(10).map(|d| char::from(b'0' + d as u8)).unwrap_or(c))
                .collect::<String>()
                .parse()
                .map_err(|_| "یک عدد بفرستید.".to_string())?;
            if !(0..=1_000_000).contains(&n) {
                return Err("عدد باید بین ۰ و ۱٬۰۰۰٬۰۰۰ باشد.".into());
            }
            db::kv::set(&st.db, LIMIT_KEY, &n.to_string()).await.map_err(db_err)?;
            Ok(if n == 0 {
                "✅ سقف روزانه برداشته شد.".into()
            } else {
                format!("✅ سقف روزانه: {} پیام.", fa(n))
            })
        }
        Awaiting::ResetUser => {
            let id = resolve_user(st, text).await?;
            db::usage::reset(&st.db, id).await.map_err(db_err)?;
            Ok(format!("✅ مصرف امروز کاربر {} صفر شد.", id))
        }
        Awaiting::BanUser | Awaiting::UnbanUser => {
            let id = resolve_user(st, text).await?;
            if id == user || id == st.cfg.creator_id || id == st.cfg.owner_id || id == st.bot_id {
                return Err("این کاربر قابل بن شدن نیست.".into());
            }
            let on = a == Awaiting::BanUser;
            db::flags::set_bool(&st.db, &ai_ban_key(id), on).await.map_err(db_err)?;
            Ok(if on {
                format!("🚫 کاربر {id} از هوش مصنوعی محروم شد.")
            } else {
                format!("✅ محرومیت کاربر {id} از هوش مصنوعی برداشته شد.")
            })
        }
        Awaiting::ListWords => {
            let words = parse_words(text);
            if words.is_empty() {
                return Err("حداقل یک خط متن بفرستید.".into());
            }
            db::reply_lists::set_words(&st.db, user, &words).await.map_err(db_err)?;
            st.lists.invalidate(&user).await;
            Ok(format!(
                "✅ {} مورد ذخیره شد. از این پس با ریپلای روی کسی و نوشتن «پاچشو بگیر» ارسال می‌شود.",
                fa(words.len())
            ))
        }
    }
}

/// Inline-button presses (`p:*` panel, `cap:*` captcha).
pub async fn on_callback(st: &AppState, cb: CallbackQuery) {
    let data = cb.data.clone().unwrap_or_default();
    if data.starts_with("capban:") {
        captcha::on_ban_callback(st, &cb, &data).await;
        return;
    }
    if data.starts_with("cap:") {
        captcha::on_callback(st, &cb, &data).await;
        return;
    }
    let Some(action) = data.strip_prefix("p:") else {
        let _ = st.tg.answer_callback(&cb.id, None, false).await;
        return;
    };
    if !is_boss(st, cb.from.id).await {
        let _ = st.tg.answer_callback(&cb.id, Some("دسترسی ندارید."), true).await;
        return;
    }
    let Some(m) = cb.message.as_ref() else {
        let _ = st.tg.answer_callback(&cb.id, None, false).await;
        return;
    };
    let Some(chat) = m.chat.as_ref().map(|c| c.id) else { return };
    let mid = m.message_id;
    let user = cb.from.id;
    let mut toast: Option<String> = None;
    match action {
        "home" => {
            st.awaiting.invalidate(&user).await;
        }
        "ai" => {
            let off = db::flags::get_bool(&st.db, AI_OFF_FLAG).await.unwrap_or(false);
            let _ = db::flags::set_bool(&st.db, AI_OFF_FLAG, !off).await;
            toast = Some(if off { "ربات روشن شد" } else { "ربات خاموش شد" }.into());
        }
        "cap" => {
            let on = captcha::enabled(st).await;
            let _ = db::flags::set_bool(&st.db, captcha::FLAG, !on).await;
            toast = Some(if on { "کپچا خاموش شد" } else { "کپچا فعال شد" }.into());
        }
        "listtoggle" => {
            let l = db::reply_lists::get(&st.db, user).await.unwrap_or_default();
            let _ = db::reply_lists::set_enabled(&st.db, user, !l.enabled).await;
            st.lists.invalidate(&user).await;
            toast = Some(if l.enabled { "لیست خاموش شد" } else { "لیست روشن شد" }.into());
        }
        "listclear" => {
            let _ = db::reply_lists::set_words(&st.db, user, &[]).await;
            st.lists.invalidate(&user).await;
            toast = Some("لیست پاک شد".into());
        }
        "list" => {
            let _ = st.tg.answer_callback(&cb.id, None, false).await;
            start_list(st, chat, user).await;
            return;
        }
        other => {
            let a = match other {
                "key" => Awaiting::Key,
                "model" => Awaiting::Model,
                "limit" => Awaiting::Limit,
                "reset" => Awaiting::ResetUser,
                "ban" => Awaiting::BanUser,
                "unban" => Awaiting::UnbanUser,
                _ => {
                    let _ = st.tg.answer_callback(&cb.id, None, false).await;
                    return;
                }
            };
            st.awaiting.insert(user, a).await;
            let _ = st.tg.answer_callback(&cb.id, None, false).await;
            let _ = st.tg.edit_message_kb(chat, mid, prompt(a), &cancel_kb()).await;
            return;
        }
    }
    let _ = st.tg.answer_callback(&cb.id, toast.as_deref(), false).await;
    show_home(st, chat, mid, user).await;
}

/// `captcha on/off` text commands (group admins). `None` = not such a command.
pub fn captcha_command(text: &str) -> Option<bool> {
    let t = text.trim().replace('\u{200c}', " ");
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    match t.as_str() {
        "کپچا فعال" | "کپچا روشن" | "فعال کردن کپچا" => Some(true),
        "کپچا خاموش" | "کپچا غیرفعال" | "خاموش کردن کپچا" => Some(false),
        _ => None,
    }
}

/// The only text that triggers the saved `/list` words (sent as a reply to someone).
pub fn is_attack_trigger(text: &str) -> bool {
    let t: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{200c}' && !c.is_ascii_punctuation() && !"!؟?.،٫…".contains(*c))
        .collect();
    matches!(t.as_str(), "پاچشوبگیر" | "پاچهشوبگیر" | "پاچهاشوبگیر")
}

/// Words to post for a reply by `user` (empty when the feature is off).
pub async fn reply_words(st: &AppState, user: i64) -> std::sync::Arc<Vec<String>> {
    if let Some(w) = st.lists.get(&user).await {
        return w;
    }
    let w = match db::reply_lists::get(&st.db, user).await {
        Ok(l) if l.enabled => std::sync::Arc::new(l.words),
        _ => std::sync::Arc::new(Vec::new()),
    };
    st.lists.insert(user, w.clone()).await;
    w
}

/// Post every saved word as a reply to `target`.
pub async fn post_words(st: &AppState, chat: i64, target: i64, words: &[String]) {
    for w in words {
        if let Err(e) = st.tg.send_message(chat, w, Some(target), None).await {
            tracing::warn!(error = %e, "reply-list send failed");
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
    }
}

// ---- gating and alerts for the AI ----

pub fn ai_ban_key(user: i64) -> String {
    format!("ai_ban_{user}")
}

/// `Err(text)` when this user may not use the AI right now. Counts the request otherwise.
pub async fn ai_gate(st: &AppState, user: i64) -> Result<(), String> {
    if db::flags::get_bool(&st.db, AI_OFF_FLAG).await.unwrap_or(false) {
        return Err("🔕 هوش مصنوعی موقتاً خاموش است.".into());
    }
    if st.cfg.creator_id != 0 && user == st.cfg.creator_id {
        return Ok(());
    }
    if db::flags::get_bool(&st.db, &ai_ban_key(user)).await.unwrap_or(false) {
        return Err("⛔️ شما از استفاده از هوش مصنوعی محروم شده‌اید.".into());
    }
    let limit = db::kv::get_i64(&st.db, LIMIT_KEY, 0).await;
    if limit > 0 {
        let used = db::usage::today(&st.db, user).await.unwrap_or(0);
        if used >= limit {
            return Err(format!("📊 سهمیه‌ی امروز شما ({} پیام) تمام شده؛ فردا دوباره امتحان کنید.", fa(limit)));
        }
    }
    let _ = db::usage::add(&st.db, user).await;
    Ok(())
}

/// Tells the creator in private that the AI is failing (at most once per 10 minutes per kind).
pub async fn alert_creator(st: &AppState, e: &AiError) {
    if st.cfg.creator_id == 0 || matches!(e, AiError::Empty) {
        return;
    }
    let (kind, detail) = match e {
        AiError::KeysBusy(_) => ("همه‌ی کلیدها در حالت استراحت (محدودیت مصرف)", e.to_string()),
        AiError::Upstream(m) => {
            let l = m.to_ascii_lowercase();
            let kind = if l.contains("quota") || l.contains("limit") || l.contains("429") || l.contains("exceed") {
                "محدودیت مصرف روزانه یا مدل"
            } else if l.contains("401") || l.contains("403") || l.contains("token") || l.contains("auth") {
                "مشکل کلید (منقضی یا نامعتبر)"
            } else {
                "خطای سرویس هوش مصنوعی"
            };
            (kind, m.clone())
        }
        AiError::Network(m) => ("خطای شبکه به سرویس هوش مصنوعی", m.clone()),
        AiError::Empty => return,
    };
    if st.alerts.get(kind).await.is_some() {
        return;
    }
    st.alerts.insert(kind.to_string(), ()).await;
    let detail: String = detail.chars().take(300).collect();
    let text =
        format!("⚠️ ربات به مشکل خورد\nنوع: {kind}\nجزئیات: {detail}\n\nاز /panel می‌توانید کلید یا مدل را عوض کنید.");
    if let Err(err) = st.tg.send_message(st.cfg.creator_id, &text, None, None).await {
        tracing::debug!(error = %err, "creator alert failed (has the creator started the bot?)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_parsing() {
        assert_eq!(parse_words(" a \n\n b\n"), vec!["a", "b"]);
        let many: String = (0..50).map(|i| format!("w{i}\n")).collect();
        assert_eq!(parse_words(&many).len(), MAX_WORDS);
        assert!(parse_words("  \n ").is_empty());
        assert_eq!(parse_words(&"x".repeat(900))[0].chars().count(), MAX_WORD_CHARS);
    }

    #[test]
    fn attack_trigger_is_exact() {
        assert!(is_attack_trigger("پاچشو بگیر"));
        assert!(is_attack_trigger("  پاچشو  بگیر! "));
        assert!(is_attack_trigger("پاچه‌شو بگیر"));
        assert!(!is_attack_trigger("سلام"));
        assert!(!is_attack_trigger("پاچشو بگیر لطفا"));
        assert!(!is_attack_trigger("بگیر"));
    }

    #[test]
    fn captcha_commands() {
        assert_eq!(captcha_command("کپچا فعال"), Some(true));
        assert_eq!(captcha_command("  کپچا   خاموش "), Some(false));
        assert_eq!(captcha_command("کپچا"), None);
        assert_eq!(captcha_command("سلام"), None);
    }

    #[test]
    fn keyboard_shapes() {
        let s = Snapshot {
            ai_on: true,
            captcha_on: false,
            model: "m".into(),
            keys: 2,
            limit: 0,
            list_on: false,
            list_words: 0,
        };
        let kb = home_keyboard(&s);
        for row in kb.as_array().unwrap() {
            for b in row.as_array().unwrap() {
                assert!(b["callback_data"].as_str().unwrap().len() <= 64);
            }
        }
        assert!(home_text(&s).contains("نامحدود"));
    }
}
