//! Thin Telegram Bot API layer: lenient serde types plus a small reqwest client.
//!
//! teloxide's stable release lacks `sendMessageDraft` / rich messages and the
//! forks that have them are poorly maintained, so we talk to the Bot API directly.

pub use client::{ApiError, Tg};

// ---------------------------------------------------------------------------
// tg::client
// ---------------------------------------------------------------------------
pub mod client {
    //! Minimal Bot API client. The bot token only ever lives inside `Tg::base`
    //! and is never logged (reqwest errors are stripped of their URL).

    use super::types::{BotInfo, ChatMember, Message, Update};
    use serde::de::DeserializeOwned;
    use serde::Deserialize;
    use serde_json::{json, Value};
    use std::time::Duration;

    #[derive(Debug, thiserror::Error)]
    pub enum ApiError {
        #[error("telegram error {code}: {description}")]
        Api { code: i64, description: String, retry_after: Option<u64> },
        #[error("network error: {0}")]
        Network(String),
        #[error("bad response: {0}")]
        Decode(String),
    }

    impl ApiError {
        pub fn description(&self) -> String {
            match self {
                ApiError::Api { description, .. } => description.clone(),
                other => other.to_string(),
            }
        }
        /// The 409 returned when another instance is polling with the same token.
        pub fn is_conflict(&self) -> bool {
            matches!(self, ApiError::Api { code: 409, .. })
        }
        /// "message to edit not found" style errors that can be ignored.
        pub fn is_message_gone(&self) -> bool {
            let d = self.description().to_ascii_lowercase();
            d.contains("message to delete not found")
                || d.contains("message to edit not found")
                || d.contains("message can't be deleted")
                || d.contains("message is not modified")
        }
        /// The bot lacks a right, or the target cannot be restricted.
        pub fn is_permission(&self) -> bool {
            let d = self.description().to_ascii_lowercase();
            d.contains("not enough rights")
                || d.contains("administrator")
                || d.contains("can't remove chat owner")
                || d.contains("can't restrict")
                || d.contains("user is an administrator")
                || d.contains("have no rights")
                || d.contains("method is available for supergroup")
        }
    }

    #[derive(Deserialize)]
    struct Envelope {
        ok: bool,
        result: Option<Value>,
        description: Option<String>,
        error_code: Option<i64>,
        parameters: Option<Params>,
    }

    #[derive(Deserialize)]
    struct Params {
        retry_after: Option<u64>,
    }

    /// Turn a raw Bot API response body into the `result` value or an [`ApiError`].
    pub fn parse_response(body: &str) -> Result<Value, ApiError> {
        let env: Envelope = serde_json::from_str(body).map_err(|e| ApiError::Decode(e.to_string()))?;
        if env.ok {
            return Ok(env.result.unwrap_or(Value::Null));
        }
        Err(ApiError::Api {
            code: env.error_code.unwrap_or(0),
            description: env.description.unwrap_or_default(),
            retry_after: env.parameters.and_then(|p| p.retry_after),
        })
    }

    #[derive(Clone)]
    pub struct Tg {
        http: reqwest::Client,
        base: String,
    }

    pub const ALLOWED_UPDATES: &[&str] =
        &["message", "edited_message", "chat_member", "my_chat_member", "callback_query", "stopped_message_generation"];

    impl Tg {
        pub fn new(token: &str) -> anyhow::Result<Tg> {
            let http = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(75))
                .pool_idle_timeout(Duration::from_secs(60))
                .build()?;
            Ok(Tg { http, base: format!("https://api.telegram.org/bot{token}") })
        }

        /// Call any method. Retries on flood-wait (429) and on transient network errors.
        pub async fn call<T: DeserializeOwned>(&self, method: &str, body: &Value) -> Result<T, ApiError> {
            let mut attempts = 0u32;
            loop {
                attempts += 1;
                let res = self.http.post(format!("{}/{method}", self.base)).json(body).send().await;
                let outcome = match res {
                    Ok(resp) => match resp.text().await {
                        Ok(text) => parse_response(&text),
                        Err(e) => Err(ApiError::Network(e.without_url().to_string())),
                    },
                    Err(e) => Err(ApiError::Network(e.without_url().to_string())),
                };
                match outcome {
                    Ok(v) => return serde_json::from_value(v).map_err(|e| ApiError::Decode(e.to_string())),
                    Err(ApiError::Api { code: 429, retry_after, .. }) if attempts <= 3 => {
                        let secs = retry_after.unwrap_or(2).clamp(1, 30);
                        tracing::warn!(method, secs, "flood wait");
                        tokio::time::sleep(Duration::from_secs(secs)).await;
                    }
                    Err(ApiError::Network(e)) if attempts <= 3 && method != "getUpdates" => {
                        tracing::warn!(method, error = %e, "network error, retrying");
                        tokio::time::sleep(Duration::from_millis(500 * attempts as u64)).await;
                    }
                    Err(e) => return Err(e),
                }
            }
        }

        // ---- bot / updates ----

        pub async fn get_me(&self) -> Result<BotInfo, ApiError> {
            self.call("getMe", &json!({})).await
        }

        pub async fn get_updates(&self, offset: i64, timeout_secs: u64) -> Result<Vec<Update>, ApiError> {
            self.call(
                "getUpdates",
                &json!({"offset": offset, "timeout": timeout_secs, "allowed_updates": ALLOWED_UPDATES}),
            )
            .await
        }

        pub async fn delete_webhook(&self) -> Result<bool, ApiError> {
            self.call("deleteWebhook", &json!({"drop_pending_updates": false})).await
        }

        // ---- messages ----

        pub async fn send_message(
            &self,
            chat_id: i64,
            text: &str,
            reply_to: Option<i64>,
            parse_mode: Option<&str>,
        ) -> Result<Message, ApiError> {
            let mut b = json!({"chat_id": chat_id, "text": text, "link_preview_options": {"is_disabled": true}});
            if let Some(r) = reply_to {
                b["reply_parameters"] = json!({"message_id": r, "allow_sending_without_reply": true});
            }
            if let Some(p) = parse_mode {
                b["parse_mode"] = json!(p);
            }
            self.call("sendMessage", &b).await
        }

        /// Upload bytes via multipart/form-data (`sendPhoto`, `sendAnimation`,
        /// `sendDocument`). Retries on flood-wait like `call`.
        #[allow(clippy::too_many_arguments)]
        pub async fn send_media_bytes(
            &self,
            method: &str,
            field: &str,
            chat_id: i64,
            bytes: &[u8],
            filename: &str,
            caption: Option<&str>,
            reply_to: Option<i64>,
        ) -> Result<Message, ApiError> {
            let mut attempts = 0u32;
            loop {
                attempts += 1;
                let part = reqwest::multipart::Part::bytes(bytes.to_vec())
                    .file_name(filename.to_string())
                    .mime_str("application/octet-stream")
                    .map_err(|e| ApiError::Decode(e.to_string()))?;
                let mut form =
                    reqwest::multipart::Form::new().text("chat_id", chat_id.to_string()).part(field.to_string(), part);
                if let Some(c) = caption {
                    form = form.text("caption", c.to_string());
                }
                if let Some(r) = reply_to {
                    form = form.text(
                        "reply_parameters",
                        json!({"message_id": r, "allow_sending_without_reply": true}).to_string(),
                    );
                }
                let res = self.http.post(format!("{}/{method}", self.base)).multipart(form).send().await;
                let outcome = match res {
                    Ok(resp) => match resp.text().await {
                        Ok(text) => parse_response(&text),
                        Err(e) => Err(ApiError::Network(e.without_url().to_string())),
                    },
                    Err(e) => Err(ApiError::Network(e.without_url().to_string())),
                };
                match outcome {
                    Ok(v) => return serde_json::from_value(v).map_err(|e| ApiError::Decode(e.to_string())),
                    Err(ApiError::Api { code: 429, retry_after, .. }) if attempts <= 3 => {
                        let secs = retry_after.unwrap_or(2).clamp(1, 30);
                        tracing::warn!(method, secs, "flood wait (upload)");
                        tokio::time::sleep(Duration::from_secs(secs)).await;
                    }
                    Err(e) => return Err(e),
                }
            }
        }

        /// `send_message` with an inline keyboard (`rows` of buttons, see [`button`]).
        pub async fn send_message_kb(
            &self,
            chat_id: i64,
            text: &str,
            parse_mode: Option<&str>,
            keyboard: &Value,
        ) -> Result<Message, ApiError> {
            let mut b = json!({"chat_id": chat_id, "text": text, "link_preview_options": {"is_disabled": true},
                "reply_markup": {"inline_keyboard": keyboard}});
            if let Some(p) = parse_mode {
                b["parse_mode"] = json!(p);
            }
            self.call("sendMessage", &b).await
        }

        /// Replaces the text and keyboard of a message. `keyboard` = `json!([])` removes the buttons.
        pub async fn edit_message_kb(
            &self,
            chat_id: i64,
            message_id: i64,
            text: &str,
            keyboard: &Value,
        ) -> Result<Value, ApiError> {
            self.call(
                "editMessageText",
                &json!({"chat_id": chat_id, "message_id": message_id, "text": text,
                    "link_preview_options": {"is_disabled": true},
                    "reply_markup": {"inline_keyboard": keyboard}}),
            )
            .await
        }

        /// Stops the button spinner; optional toast / alert text.
        pub async fn answer_callback(&self, id: &str, text: Option<&str>, alert: bool) -> Result<bool, ApiError> {
            let mut b = json!({"callback_query_id": id, "show_alert": alert});
            if let Some(t) = text {
                b["text"] = json!(t);
            }
            self.call("answerCallbackQuery", &b).await
        }

        pub async fn edit_message_text(&self, chat_id: i64, message_id: i64, text: &str) -> Result<Value, ApiError> {
            self.call(
                "editMessageText",
                &json!({"chat_id": chat_id, "message_id": message_id, "text": text,
                    "link_preview_options": {"is_disabled": true}}),
            )
            .await
        }

        /// Rich message (Markdown content), see the "Rich messages" page of the Bot API.
        pub async fn send_rich_message(
            &self,
            chat_id: i64,
            markdown: &str,
            reply_to: Option<i64>,
        ) -> Result<Message, ApiError> {
            let mut b = json!({"chat_id": chat_id, "rich_message": {"markdown": markdown}});
            if let Some(r) = reply_to {
                b["reply_parameters"] = json!({"message_id": r, "allow_sending_without_reply": true});
            }
            self.call("sendRichMessage", &b).await
        }

        /// Stream a partial message (private chats only; ephemeral 30 s preview).
        pub async fn send_message_draft(
            &self,
            chat_id: i64,
            draft_id: i64,
            text: &str,
            can_stop: bool,
        ) -> Result<bool, ApiError> {
            self.call(
                "sendMessageDraft",
                &json!({"chat_id": chat_id, "draft_id": draft_id, "text": text, "can_stop": can_stop}),
            )
            .await
        }

        pub async fn delete_message(&self, chat_id: i64, message_id: i64) -> Result<bool, ApiError> {
            self.call("deleteMessage", &json!({"chat_id": chat_id, "message_id": message_id})).await
        }

        /// Deletes in batches of 100. Returns how many ids were submitted successfully.
        pub async fn delete_messages(&self, chat_id: i64, ids: &[i64]) -> usize {
            let mut done = 0;
            for chunk in ids.chunks(100) {
                match self.call::<bool>("deleteMessages", &json!({"chat_id": chat_id, "message_ids": chunk})).await {
                    Ok(_) => done += chunk.len(),
                    Err(e) => tracing::warn!(error = %e, "deleteMessages failed"),
                }
            }
            done
        }

        // ---- moderation ----

        /// `until_date`: unix time; `None` = forever. (Telegram treats <30 s or >366 d as forever.)
        pub async fn ban_chat_member(
            &self,
            chat_id: i64,
            user_id: i64,
            until_date: Option<i64>,
        ) -> Result<bool, ApiError> {
            let mut b = json!({"chat_id": chat_id, "user_id": user_id});
            if let Some(u) = until_date {
                b["until_date"] = json!(u);
            }
            self.call("banChatMember", &b).await
        }

        pub async fn unban_chat_member(&self, chat_id: i64, user_id: i64) -> Result<bool, ApiError> {
            self.call("unbanChatMember", &json!({"chat_id": chat_id, "user_id": user_id, "only_if_banned": true})).await
        }

        pub async fn restrict_chat_member(
            &self,
            chat_id: i64,
            user_id: i64,
            permissions: &Value,
            until_date: Option<i64>,
        ) -> Result<bool, ApiError> {
            let mut b = json!({"chat_id": chat_id, "user_id": user_id, "permissions": permissions,
                           "use_independent_chat_permissions": true});
            if let Some(u) = until_date {
                b["until_date"] = json!(u);
            }
            self.call("restrictChatMember", &b).await
        }

        pub async fn set_chat_permissions(&self, chat_id: i64, permissions: &Value) -> Result<bool, ApiError> {
            self.call(
                "setChatPermissions",
                &json!({"chat_id": chat_id, "permissions": permissions, "use_independent_chat_permissions": true}),
            )
            .await
        }

        pub async fn get_chat(&self, chat_id: i64) -> Result<Value, ApiError> {
            self.call("getChat", &json!({"chat_id": chat_id})).await
        }

        pub async fn get_chat_administrators(&self, chat_id: i64) -> Result<Vec<ChatMember>, ApiError> {
            self.call("getChatAdministrators", &json!({"chat_id": chat_id})).await
        }

        pub async fn leave_chat(&self, chat_id: i64) -> Result<bool, ApiError> {
            self.call("leaveChat", &json!({"chat_id": chat_id})).await
        }

        pub async fn pin_message(&self, chat_id: i64, message_id: i64) -> Result<bool, ApiError> {
            self.call(
                "pinChatMessage",
                &json!({"chat_id": chat_id, "message_id": message_id, "disable_notification": true}),
            )
            .await
        }

        pub async fn unpin_message(&self, chat_id: i64, message_id: Option<i64>) -> Result<bool, ApiError> {
            let mut b = json!({"chat_id": chat_id});
            if let Some(m) = message_id {
                b["message_id"] = json!(m);
            }
            self.call("unpinChatMessage", &b).await
        }

        pub async fn unpin_all(&self, chat_id: i64) -> Result<bool, ApiError> {
            self.call("unpinAllChatMessages", &json!({"chat_id": chat_id})).await
        }
    }

    /// Permissions that forbid everything a normal member can do.
    pub fn closed_permissions() -> Value {
        json!({
            "can_send_messages": false, "can_send_audios": false, "can_send_documents": false,
            "can_send_photos": false, "can_send_videos": false, "can_send_video_notes": false,
            "can_send_voice_notes": false, "can_send_polls": false, "can_send_other_messages": false,
            "can_add_web_page_previews": false, "can_invite_users": false, "can_pin_messages": false,
            "can_change_info": false, "can_manage_topics": false
        })
    }

    /// Sensible default for a normal group when no stored permissions are known.
    pub fn open_permissions() -> Value {
        json!({
            "can_send_messages": true, "can_send_audios": true, "can_send_documents": true,
            "can_send_photos": true, "can_send_videos": true, "can_send_video_notes": true,
            "can_send_voice_notes": true, "can_send_polls": true, "can_send_other_messages": true,
            "can_add_web_page_previews": true, "can_invite_users": true, "can_pin_messages": false,
            "can_change_info": false, "can_manage_topics": false
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_ok_and_errors() {
            let v = parse_response(r#"{"ok":true,"result":{"a":1}}"#).unwrap();
            assert_eq!(v["a"], 1);
            match parse_response(
                r#"{"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":7}}"#,
            ) {
                Err(ApiError::Api { code, retry_after, .. }) => {
                    assert_eq!(code, 429);
                    assert_eq!(retry_after, Some(7));
                }
                other => panic!("{other:?}"),
            }
            assert!(matches!(parse_response("not json"), Err(ApiError::Decode(_))));
        }

        #[test]
        fn error_classification() {
            let e = |d: &str| ApiError::Api { code: 400, description: d.into(), retry_after: None };
            assert!(e("Bad Request: message to delete not found").is_message_gone());
            assert!(e("Bad Request: message is not modified: specified new message content").is_message_gone());
            assert!(e("Bad Request: not enough rights to restrict/unrestrict chat member").is_permission());
            assert!(e("Bad Request: can't remove chat owner").is_permission());
            assert!(e("Bad Request: user is an administrator of the chat").is_permission());
            assert!(!e("Bad Request: chat not found").is_permission());
            assert!(ApiError::Api { code: 409, description: String::new(), retry_after: None }.is_conflict());
        }

        #[test]
        fn permission_templates_cover_same_keys() {
            let (c, o) = (closed_permissions(), open_permissions());
            let ck: Vec<_> = c.as_object().unwrap().keys().collect();
            let ok: Vec<_> = o.as_object().unwrap().keys().collect();
            assert_eq!(ck, ok);
        }
    }
}

// ---------------------------------------------------------------------------
// tg::types
// ---------------------------------------------------------------------------
pub mod types {
    //! Subset of Bot API types used by Warden. Every field the bot does not need is
    //! ignored, and new/unknown fields never break deserialisation.

    use crate::parser::LockType;
    use serde::Deserialize;
    use serde_json::Value;

    #[derive(Debug, Clone, Deserialize)]
    pub struct Update {
        pub update_id: i64,
        pub message: Option<Message>,
        pub edited_message: Option<Message>,
        pub chat_member: Option<ChatMemberUpdated>,
        pub my_chat_member: Option<ChatMemberUpdated>,
        pub callback_query: Option<CallbackQuery>,
        /// Bot API 10.3: the user pressed the "stop" button of a streamed draft.
        /// Kept as raw JSON; see [`stopped_generation_chat`].
        pub stopped_message_generation: Option<Value>,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct User {
        pub id: i64,
        #[serde(default)]
        pub is_bot: bool,
        #[serde(default)]
        pub first_name: String,
        pub last_name: Option<String>,
        pub username: Option<String>,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct Chat {
        pub id: i64,
        #[serde(rename = "type", default)]
        pub kind: String,
        #[allow(dead_code)] // kept for completeness of the API mirror
        pub title: Option<String>,
    }

    impl Chat {
        pub fn is_group(&self) -> bool {
            self.kind == "group" || self.kind == "supergroup"
        }
        pub fn is_private(&self) -> bool {
            self.kind == "private"
        }
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct Entity {
        #[serde(rename = "type")]
        pub kind: String,
        pub offset: usize,
        pub length: usize,
        #[allow(dead_code)] // kept for completeness of the API mirror
        pub user: Option<User>,
    }

    #[derive(Debug, Clone, Default, Deserialize)]
    pub struct Message {
        pub message_id: i64,
        #[serde(default)]
        pub date: i64,
        pub chat: Option<Chat>,
        pub from: Option<User>,
        pub sender_chat: Option<Chat>,
        pub text: Option<String>,
        pub caption: Option<String>,
        #[serde(default)]
        pub entities: Vec<Entity>,
        #[serde(default)]
        pub caption_entities: Vec<Entity>,
        pub reply_to_message: Option<Box<Message>>,
        // forwards
        pub forward_origin: Option<Value>,
        pub forward_date: Option<i64>,
        pub is_automatic_forward: Option<bool>,
        // media
        pub photo: Option<Value>,
        pub video: Option<Value>,
        pub video_note: Option<Value>,
        pub animation: Option<Value>,
        pub sticker: Option<Value>,
        pub voice: Option<Value>,
        pub audio: Option<Value>,
        pub document: Option<Value>,
        pub poll: Option<Value>,
        // service messages
        pub new_chat_members: Option<Vec<User>>,
        #[allow(dead_code)] // kept for completeness of the API mirror
        pub left_chat_member: Option<User>,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct ChatMemberUpdated {
        pub chat: Chat,
        #[allow(dead_code)] // kept for completeness of the API mirror
        pub from: User,
        pub old_chat_member: Option<ChatMember>,
        pub new_chat_member: ChatMember,
    }

    /// A press on an inline-keyboard button.
    #[derive(Debug, Clone, Deserialize)]
    pub struct CallbackQuery {
        pub id: String,
        pub from: User,
        /// The message the button belongs to (absent for very old messages).
        pub message: Option<Message>,
        pub data: Option<String>,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct ChatMember {
        pub status: String,
        pub user: User,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct BotInfo {
        pub id: i64,
        pub username: Option<String>,
    }

    impl Message {
        #[allow(dead_code)] // kept for completeness of the API mirror
        pub fn chat_id(&self) -> Option<i64> {
            self.chat.as_ref().map(|c| c.id)
        }

        /// Text or caption.
        pub fn any_text(&self) -> Option<&str> {
            self.text.as_deref().or(self.caption.as_deref())
        }

        fn all_entities(&self) -> impl Iterator<Item = (&Entity, &str)> {
            let t = self.text.as_deref().unwrap_or("");
            let c = self.caption.as_deref().unwrap_or("");
            self.entities.iter().map(move |e| (e, t)).chain(self.caption_entities.iter().map(move |e| (e, c)))
        }

        /// Does the message mention `@bot_username`? (case-insensitive)
        pub fn mentions_bot(&self, bot_username: &str) -> bool {
            let want = format!("@{}", bot_username.to_ascii_lowercase());
            self.all_entities()
                .filter(|(e, _)| e.kind == "mention")
                .any(|(e, text)| entity_text(text, e).is_some_and(|s| s.to_ascii_lowercase() == want))
        }

        /// Content types of the message, as lock types. A mention of the bot itself
        /// does not count as a `Mention`.
        pub fn kinds(&self, bot_username: &str) -> Vec<LockType> {
            let mut k = Vec::new();
            let want = format!("@{}", bot_username.to_ascii_lowercase());
            let mut link = false;
            let mut mention = false;
            for (e, text) in self.all_entities() {
                match e.kind.as_str() {
                    "url" | "text_link" => link = true,
                    "text_mention" => mention = true,
                    "mention" => {
                        let is_bot = entity_text(text, e).is_some_and(|s| s.to_ascii_lowercase() == want);
                        if !is_bot {
                            mention = true;
                        }
                    }
                    _ => {}
                }
            }
            if link {
                k.push(LockType::Link);
            }
            if mention {
                k.push(LockType::Mention);
            }
            if self.forward_origin.is_some() || self.forward_date.is_some() {
                k.push(LockType::Forward);
            }
            if self.photo.is_some() {
                k.push(LockType::Photo);
            }
            if self.video.is_some() {
                k.push(LockType::Video);
            }
            if self.animation.is_some() {
                k.push(LockType::Gif);
            }
            if self.sticker.is_some() {
                k.push(LockType::Sticker);
            }
            if self.voice.is_some() || self.video_note.is_some() {
                k.push(LockType::Voice);
            }
            // Telegram also fills `document` for animations: those are GIFs, not files.
            if (self.document.is_some() && self.animation.is_none()) || self.audio.is_some() {
                k.push(LockType::File);
            }
            if self.poll.is_some() {
                k.push(LockType::Poll);
            }
            k
        }
    }

    /// Slice `text` by a Telegram entity (offsets are in UTF-16 code units).
    pub fn entity_text(text: &str, e: &Entity) -> Option<String> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let end = e.offset.checked_add(e.length)?;
        if end > units.len() {
            return None;
        }
        String::from_utf16(&units[e.offset..end]).ok()
    }

    /// Chat id of a `stopped_message_generation` update. The exact shape of
    /// `MessageGenerationStopped` is read leniently (several plausible field names).
    pub fn stopped_generation_chat(v: &Value) -> Option<i64> {
        v.pointer("/chat/id")
            .or_else(|| v.get("chat_id"))
            .or_else(|| v.pointer("/user/id"))
            .or_else(|| v.pointer("/from/id"))
            .and_then(Value::as_i64)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use serde_json::json;

        fn msg(v: Value) -> Message {
            serde_json::from_value(v).unwrap()
        }

        #[test]
        fn utf16_entity_slicing() {
            // The emoji takes two UTF-16 units, so the mention starts at offset 3.
            let m = msg(json!({
                "message_id": 1, "date": 1,
                "text": "😀 @Warden_bot hi",
                "entities": [{"type": "mention", "offset": 3, "length": 11}]
            }));
            assert!(m.mentions_bot("warden_bot"));
            assert!(!m.mentions_bot("other_bot"));
            // mentioning the bot is not a "mention" content type
            assert!(m.kinds("warden_bot").is_empty());
            assert_eq!(m.kinds("other_bot"), vec![LockType::Mention]);
        }

        #[test]
        fn content_kinds() {
            let m = msg(json!({"message_id": 1, "animation": {}, "document": {}}));
            assert_eq!(m.kinds("b"), vec![LockType::Gif]);
            let m = msg(json!({"message_id": 1, "document": {}}));
            assert_eq!(m.kinds("b"), vec![LockType::File]);
            let m = msg(json!({"message_id": 1, "video_note": {}}));
            assert_eq!(m.kinds("b"), vec![LockType::Voice]);
            let m = msg(json!({"message_id": 1, "forward_origin": {"type": "user"}, "photo": []}));
            assert_eq!(m.kinds("b"), vec![LockType::Forward, LockType::Photo]);
            let m = msg(json!({
                "message_id": 1, "caption": "see http://x.io",
                "caption_entities": [{"type": "url", "offset": 4, "length": 11}], "photo": []
            }));
            assert_eq!(m.kinds("b"), vec![LockType::Link, LockType::Photo]);
            let m = msg(json!({"message_id": 1, "text": "hello"}));
            assert!(m.kinds("b").is_empty());
        }

        #[test]
        fn stopped_chat_id_shapes() {
            assert_eq!(stopped_generation_chat(&json!({"chat": {"id": 5}})), Some(5));
            assert_eq!(stopped_generation_chat(&json!({"chat_id": 6})), Some(6));
            assert_eq!(stopped_generation_chat(&json!({"user": {"id": 7}})), Some(7));
            assert_eq!(stopped_generation_chat(&json!({})), None);
        }

        #[test]
        fn update_parsing_ignores_unknown() {
            let u: Update = serde_json::from_value(json!({
                "update_id": 9, "something_new": 1,
                "message": {"message_id": 2, "date": 5, "chat": {"id": -100, "type": "supergroup"},
                            "from": {"id": 3, "is_bot": false, "first_name": "A"}, "text": "hi", "future": {}}
            }))
            .unwrap();
            let m = u.message.unwrap();
            assert!(m.chat.unwrap().is_group());
            assert_eq!(m.text.as_deref(), Some("hi"));
        }
    }
}
