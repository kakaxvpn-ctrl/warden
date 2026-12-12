//! AI assistant: provider abstraction, Qwen proxy client, history/analysis helpers.

use provider::LlmProvider;
use std::sync::Arc;

pub struct AiService {
    pub provider: Arc<dyn LlmProvider>,
    pub limiter: limiter::RateLimiter,
    pub stops: deliver::StopRegistry,
}

impl AiService {
    pub fn new(provider: Arc<dyn LlmProvider>) -> Self {
        AiService { provider, limiter: limiter::RateLimiter::new(), stops: deliver::StopRegistry::default() }
    }
}

// ---------------------------------------------------------------------------
// ai::analysis
// ---------------------------------------------------------------------------
pub mod analysis {
    //! Multi-step (map → reduce) analysis of a long chat transcript.

    use super::chat::truncate_chars;
    use super::provider::{collect, AiError, ChatMessage, LlmProvider};
    use crate::db::messages::StoredMessage;
    use chrono_tz::Asia::Tehran;
    use futures_util::stream::{self, StreamExt};

    /// "[HH:MM] name: text" lines, times in Asia/Tehran.
    pub fn transcript_lines(history: &[StoredMessage]) -> Vec<String> {
        history
            .iter()
            .map(|m| {
                let t = m.sent_at.with_timezone(&Tehran).format("%H:%M");
                format!(
                    "[{t}] {}: {}",
                    m.name,
                    truncate_chars(&super::strip::strip_all(&m.text).replace('\n', " "), 600)
                )
            })
            .collect()
    }

    /// Group lines into chunks of at most `max_chars` characters (a single longer line is cut).
    pub fn chunk_lines(lines: &[String], max_chars: usize) -> Vec<String> {
        let mut chunks = Vec::new();
        let mut cur = String::new();
        let mut cur_len = 0usize;
        for line in lines {
            let line = truncate_chars(line, max_chars);
            let len = line.chars().count() + 1;
            if cur_len + len > max_chars && !cur.is_empty() {
                chunks.push(std::mem::take(&mut cur));
                cur_len = 0;
            }
            cur.push_str(&line);
            cur.push('\n');
            cur_len += len;
        }
        if !cur.is_empty() {
            chunks.push(cur);
        }
        chunks
    }

    fn map_messages(system: &str, chunk: &str, idx: usize, total: usize, question: &str) -> Vec<ChatMessage> {
        let mut v = Vec::new();
        if !system.trim().is_empty() {
            v.push(ChatMessage::system(system.trim()));
        }
        v.push(ChatMessage::user(format!(
            "بخش {idx} از {total} گفتگوی گروه در ادامه آمده است. {question}\n\
         فقط نکات مهم و واقعیت‌ها را به‌صورت فشرده و بدون حاشیه بنویس.\n\n{chunk}"
        )));
        v
    }

    fn reduce_messages(system: &str, parts: &str, question: &str, final_round: bool) -> Vec<ChatMessage> {
        let mut v = Vec::new();
        if !system.trim().is_empty() {
            v.push(ChatMessage::system(system.trim()));
        }
        let goal = if final_round {
            "با ترکیب این خلاصه‌ها یک پاسخ نهایی منسجم بنویس."
        } else {
            "این خلاصه‌ها را به یک خلاصه‌ی فشرده‌تر تبدیل کن."
        };
        v.push(ChatMessage::user(format!("{question}\n{goal}\n\n{parts}")));
        v
    }

    /// Summarise `lines` (in chunks of ≤ `chunk_chars`, up to 3 chunks in parallel), then merge
    /// the partial summaries (repeatedly if they are still too long) into one answer.
    pub async fn analyze(
        provider: &dyn LlmProvider,
        system: &str,
        lines: &[String],
        chunk_chars: usize,
        question: &str,
    ) -> Result<String, AiError> {
        let chunks = chunk_lines(lines, chunk_chars);
        if chunks.is_empty() {
            return Err(AiError::Empty);
        }
        let total = chunks.len();
        if total == 1 {
            return collect(provider, &reduce_messages(system, &chunks[0], question, true)).await;
        }
        // Build the requests up front (owned messages) so the futures are plainly `Send`.
        let futs: Vec<_> = chunks
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let msgs = map_messages(system, c, i + 1, total, question);
                async move { collect(provider, &msgs).await }
            })
            .collect();
        let results: Vec<Result<String, AiError>> = stream::iter(futs).buffered(3).collect().await;
        let mut summaries = Vec::with_capacity(total);
        for r in results {
            summaries.push(r?);
        }
        // Reduce until everything fits in one request.
        for _ in 0..4 {
            let joined = summaries.join("\n---\n");
            if summaries.len() == 1 || joined.chars().count() <= chunk_chars {
                return collect(provider, &reduce_messages(system, &joined, question, true)).await;
            }
            let groups = chunk_lines(&summaries, chunk_chars);
            let mut next = Vec::with_capacity(groups.len());
            for g in &groups {
                next.push(collect(provider, &reduce_messages(system, g, question, false)).await?);
            }
            summaries = next;
        }
        // Pathological case: stop recursing and merge what we have (truncated).
        let joined = truncate_chars(&summaries.join("\n---\n"), chunk_chars);
        collect(provider, &reduce_messages(system, &joined, question, true)).await
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::ai::provider::ChatStream;
        use async_trait::async_trait;
        use chrono::{TimeZone, Utc};
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[test]
        fn chunking_respects_limit() {
            let lines: Vec<String> = (0..10).map(|i| format!("line-{i:02}-xxxxxxxx")).collect(); // 16 chars + newline
            let chunks = chunk_lines(&lines, 40);
            assert!(chunks.iter().all(|c| c.chars().count() <= 40), "{chunks:?}");
            assert_eq!(chunks.iter().map(|c| c.lines().count()).sum::<usize>(), 10);
            assert!(chunk_lines(&[], 40).is_empty());
            // an over-long line is truncated, not dropped
            let c = chunk_lines(&["y".repeat(100)], 10);
            assert_eq!(c.len(), 1);
            assert!(c[0].chars().count() <= 11);
        }

        #[test]
        fn transcript_uses_tehran_time() {
            let m = StoredMessage {
                message_id: 1,
                user_id: 1,
                name: "Ali".into(),
                text: "a\nb".into(),
                sent_at: Utc.with_ymd_and_hms(2026, 12, 11, 8, 30, 0).unwrap(),
            };
            assert_eq!(transcript_lines(&[m]), vec!["[12:00] Ali: a b"]);
        }

        struct Fake {
            calls: AtomicUsize,
        }

        #[async_trait]
        impl LlmProvider for Fake {
            async fn stream_chat(&self, messages: &[ChatMessage]) -> Result<ChatStream, AiError> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let n = messages.last().map(|m| m.content.chars().count()).unwrap_or(0);
                Ok(ChatStream::plain(Box::pin(stream::iter(vec![Ok(format!("S{}", n % 7))]))))
            }
        }

        #[tokio::test]
        async fn single_chunk_is_one_call() {
            let p = Fake { calls: AtomicUsize::new(0) };
            let r = analyze(&p, "SYS", &["hello".to_string()], 1000, "q").await.unwrap();
            assert!(r.starts_with('S'));
            assert_eq!(p.calls.load(Ordering::SeqCst), 1);
        }

        #[tokio::test]
        async fn many_chunks_map_then_reduce() {
            let p = Fake { calls: AtomicUsize::new(0) };
            let lines: Vec<String> = (0..30).map(|i| format!("line {i} {}", "x".repeat(40))).collect();
            let r = analyze(&p, "", &lines, 300, "q").await.unwrap();
            assert!(r.starts_with('S'));
            let chunks = chunk_lines(&lines, 300).len();
            assert!(chunks > 3);
            // `chunks` map calls plus at least one reduce call.
            assert!(p.calls.load(Ordering::SeqCst) > chunks);
        }

        #[tokio::test]
        async fn empty_input_is_an_error() {
            let p = Fake { calls: AtomicUsize::new(0) };
            assert!(matches!(analyze(&p, "", &[], 100, "q").await, Err(AiError::Empty)));
        }
    }
}

// ---------------------------------------------------------------------------
// ai::chat
// ---------------------------------------------------------------------------
pub mod chat {
    //! Builds the message list sent to the model from stored group history.

    use super::provider::ChatMessage;
    use super::strip::{extract_metadata, strip_all};
    use crate::db::messages::StoredMessage;

    /// Longest single history message kept (longer ones are cut).
    const MAX_MESSAGE_CHARS: usize = 2000;

    pub fn truncate_chars(s: &str, max: usize) -> String {
        if s.chars().count() <= max {
            return s.to_string();
        }
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }

    fn push_merged(out: &mut Vec<ChatMessage>, role: &'static str, content: String) {
        match out.last_mut() {
            Some(last) if last.role == role => {
                last.content.push('\n');
                last.content.push_str(&content);
            }
            _ => out.push(ChatMessage { role, content }),
        }
    }

    /// Assistant history text: cut the visible part if needed, but ALWAYS keep the
    /// hidden `<!-- qwen_metadata: ... -->` comment — the qwen-api proxy needs it to
    /// continue the same upstream chat (otherwise every message opens a new chat).
    fn assistant_text(stored: &str) -> String {
        let visible = strip_all(stored);
        let mut t = truncate_chars(visible.trim_end(), MAX_MESSAGE_CHARS);
        if let Some(meta) = extract_metadata(stored) {
            t.push('\n');
            t.push_str(&meta);
        }
        t
    }

    /// `system` + as much recent history as fits in `max_chars` + the current question.
    /// The bot's own earlier messages become `assistant` turns; everyone else is a `user`
    /// turn prefixed with their name. Consecutive turns with the same role are merged.
    pub fn build_messages(
        system: &str,
        history: &[StoredMessage],
        bot_id: i64,
        current_name: &str,
        current_text: &str,
        max_chars: usize,
    ) -> Vec<ChatMessage> {
        let current = format!("{current_name}: {}", truncate_chars(current_text, MAX_MESSAGE_CHARS * 2));
        let mut budget = max_chars.saturating_sub(current.chars().count());

        // Newest → oldest until the budget is used up.
        let mut picked: Vec<(&'static str, String)> = Vec::new();
        for m in history.iter().rev() {
            let (role, text) = if m.user_id == bot_id {
                ("assistant", assistant_text(&m.text))
            } else {
                ("user", format!("{}: {}", m.name, truncate_chars(&m.text, MAX_MESSAGE_CHARS)))
            };
            let cost = text.chars().count() + 1;
            if cost > budget {
                break;
            }
            budget -= cost;
            picked.push((role, text));
        }
        picked.reverse();

        let mut out = Vec::new();
        if !system.trim().is_empty() {
            out.push(ChatMessage::system(system.trim()));
        }
        for (role, text) in picked {
            push_merged(&mut out, role, text);
        }
        push_merged(&mut out, "user", current);
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use chrono::Utc;

        fn m(id: i64, user: i64, name: &str, text: &str) -> StoredMessage {
            StoredMessage { message_id: id, user_id: user, name: name.into(), text: text.into(), sent_at: Utc::now() }
        }

        #[test]
        fn roles_names_and_order() {
            let h = vec![m(1, 5, "Ali", "hi"), m(2, 99, "Bot", "hello Ali"), m(3, 6, "Sara", "me too")];
            let out = build_messages("SYS", &h, 99, "Ali", "and me?", 10_000);
            let roles: Vec<_> = out.iter().map(|x| x.role).collect();
            assert_eq!(roles, ["system", "user", "assistant", "user"]);
            assert_eq!(out[1].content, "Ali: hi");
            assert_eq!(out[2].content, "hello Ali");
            assert_eq!(out[3].content, "Sara: me too\nAli: and me?");
        }

        #[test]
        fn budget_drops_oldest_first() {
            let h: Vec<_> = (0..10).map(|i| m(i, 5, "U", &format!("message number {i}"))).collect();
            let out = build_messages("", &h, 99, "U", "now", 60);
            let all: String = out.iter().map(|x| x.content.clone()).collect::<Vec<_>>().join("|");
            assert!(all.contains("message number 9"));
            assert!(!all.contains("message number 0"));
            assert!(out.last().unwrap().content.ends_with("U: now"));
            assert!(out.iter().all(|x| x.role != "system"));
        }

        #[test]
        fn current_always_present_even_with_zero_budget() {
            let out = build_messages("SYS", &[m(1, 5, "U", "x")], 99, "U", "q", 0);
            assert_eq!(out.len(), 2);
            assert_eq!(out[1].content, "U: q");
        }

        #[test]
        fn truncation() {
            assert_eq!(truncate_chars("abc", 5), "abc");
            assert_eq!(truncate_chars("abcdef", 4), "abc…");
            assert_eq!(truncate_chars("سلام دنیا", 4).chars().count(), 4);
        }

        #[test]
        fn metadata_survives_truncation() {
            let meta = r#"<!-- qwen_metadata: {"response_id":"r1","request_id":"q1"} -->"#;
            let long = format!("{}{}", "x".repeat(5000), meta);
            let h = vec![m(1, 99, "Bot", &long)];
            let out = build_messages("", &h, 99, "U", "next", 100_000);
            let assistant = out.iter().find(|x| x.role == "assistant").unwrap();
            assert!(assistant.content.ends_with(meta));
            assert!(assistant.content.chars().count() < 2200);
        }
    }
}

// ---------------------------------------------------------------------------
// ai::client
// ---------------------------------------------------------------------------
pub mod client {
    //! OpenAI-compatible streaming client for the Qwen web-API proxy
    //! (see github.com/encryptarun/qwen-api).
    //!
    //! Continuation: the proxy appends `<!-- qwen_metadata: {...} -->` to the
    //! assistant content. We strip it from what the user sees, but keep it in
    //! `ChatStream::raw` so the caller can store it and send it back on the next
    //! request. Requests of one conversation also stick to the same API key
    //! (the upstream chat lives on that key's Qwen account).

    use super::keys::{cooldown_for_status, KeyPool, Lease};
    use super::provider::{AiError, ChatMessage, ChatStream, LlmProvider};
    use super::sse::{delta_text, SseDecoder, SseEvent};
    use super::strip::MetadataStripper;
    use async_trait::async_trait;
    use bytes::Bytes;
    use futures_util::stream::{self, Stream, StreamExt};
    use std::collections::{HashMap, VecDeque};
    use std::pin::Pin;
    use std::sync::{Arc, Mutex, RwLock};
    use std::time::{Duration, Instant};

    pub struct QwenProvider {
        http: reqwest::Client,
        base: String,
        model: RwLock<String>,
        keys: Arc<KeyPool>,
        cleanup: bool,
        cleanup_idle: Duration,
        /// conversation (Telegram chat id) -> last key index used successfully.
        affinity: Mutex<HashMap<i64, usize>>,
    }

    impl QwenProvider {
        pub fn new(
            base: &str,
            model: &str,
            keys: Vec<String>,
            cleanup: bool,
            cleanup_idle: Duration,
        ) -> anyhow::Result<Self> {
            let http = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(90)) // max silence between chunks
                .build()?;
            Ok(QwenProvider {
                http,
                base: base.trim_end_matches('/').to_string(),
                model: RwLock::new(model.to_string()),
                keys: KeyPool::new(keys),
                cleanup,
                cleanup_idle,
                affinity: Mutex::new(HashMap::new()),
            })
        }

        fn body(&self, messages: &[ChatMessage]) -> serde_json::Value {
            serde_json::json!({
                "model": self.model.read().unwrap_or_else(|e| e.into_inner()).clone(),
                "messages": messages,
                "stream": true,
                "thinking_mode": "fast",
            })
        }

        fn preferred_key(&self, conversation: Option<i64>) -> Option<usize> {
            let c = conversation?;
            self.affinity.lock().unwrap_or_else(|e| e.into_inner()).get(&c).copied()
        }

        fn remember_key(&self, conversation: Option<i64>, index: usize) {
            if let Some(c) = conversation {
                let mut g = self.affinity.lock().unwrap_or_else(|e| e.into_inner());
                if g.len() > 10_000 {
                    g.clear();
                }
                g.insert(c, index);
            }
        }

        async fn start(&self, conversation: Option<i64>, messages: &[ChatMessage]) -> Result<ChatStream, AiError> {
            let body = self.body(messages);
            let preferred = self.preferred_key(conversation);
            let attempts = self.keys.len().clamp(1, 3);
            let mut last = AiError::Upstream("no attempt made".into());
            for attempt in 0..attempts {
                let acquired = if attempt == 0 { self.keys.acquire_preferred(preferred) } else { self.keys.acquire() };
                let lease = match acquired {
                    Ok(l) => l,
                    Err(wait) => return Err(AiError::KeysBusy(wait)),
                };
                let resp = self
                    .http
                    .post(format!("{}/v1/chat/completions", self.base))
                    .bearer_auth(&lease.key)
                    .json(&body)
                    .send()
                    .await;
                match resp {
                    Ok(r) if r.status().is_success() => {
                        self.remember_key(conversation, lease.index);
                        return Ok(into_text_stream(Box::pin(r.bytes_stream()), lease));
                    }
                    Ok(r) => {
                        let status = r.status().as_u16();
                        let text = r.text().await.unwrap_or_default();
                        if let Some(cd) = cooldown_for_status(status) {
                            self.keys.cool_down(lease.index, cd, Instant::now());
                            tracing::warn!(status, key_index = lease.index, "upstream rejected key, cooling down");
                            last = AiError::Upstream(error_message(status, &text));
                            continue; // try another key
                        }
                        return Err(AiError::Upstream(error_message(status, &text)));
                    }
                    Err(e) => {
                        self.keys.cool_down(lease.index, Duration::from_secs(15), Instant::now());
                        last = AiError::Network(e.without_url().to_string());
                    }
                }
            }
            Err(last)
        }
    }

    type ByteStream = Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>;

    struct State {
        bytes: ByteStream,
        dec: SseDecoder,
        strip: MetadataStripper,
        pending: VecDeque<Result<String, AiError>>,
        done: bool,
        /// Every content delta, before stripping (keeps the metadata comment).
        raw: Arc<Mutex<String>>,
        _lease: Lease, // keeps the key "in flight" until the stream is dropped
    }

    fn into_text_stream(bytes: ByteStream, lease: Lease) -> ChatStream {
        let raw = Arc::new(Mutex::new(String::new()));
        let st = State {
            bytes,
            dec: SseDecoder::new(),
            strip: MetadataStripper::new(),
            pending: VecDeque::new(),
            done: false,
            raw: raw.clone(),
            _lease: lease,
        };
        let text = Box::pin(stream::unfold(st, |mut st| async move {
            loop {
                if let Some(item) = st.pending.pop_front() {
                    return Some((item, st));
                }
                if st.done {
                    let tail = st.strip.finish();
                    if tail.is_empty() {
                        return None;
                    }
                    return Some((Ok(tail), st));
                }
                match st.bytes.next().await {
                    Some(Ok(b)) => {
                        for ev in st.dec.push(&b) {
                            match ev {
                                SseEvent::Done => st.done = true,
                                SseEvent::Data(d) => match delta_text(&d) {
                                    Ok(Some(t)) => {
                                        st.raw.lock().unwrap_or_else(|e| e.into_inner()).push_str(&t);
                                        let clean = st.strip.push(&t);
                                        if !clean.is_empty() {
                                            st.pending.push_back(Ok(clean));
                                        }
                                    }
                                    Ok(None) => {}
                                    Err(e) => {
                                        st.pending.push_back(Err(AiError::Upstream(e)));
                                        st.done = true;
                                    }
                                },
                            }
                        }
                    }
                    Some(Err(e)) => {
                        st.pending.push_back(Err(AiError::Network(e.without_url().to_string())));
                        st.done = true;
                    }
                    None => st.done = true,
                }
            }
        }));
        ChatStream { text, raw }
    }

    /// Best-effort message from an upstream error body.
    fn error_message(status: u16, body: &str) -> String {
        let msg = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .or_else(|| v.get("error"))
                    .or_else(|| v.get("message"))
                    .and_then(|m| m.as_str().map(str::to_string))
            })
            .unwrap_or_else(|| body.chars().take(200).collect());
        format!("HTTP {status}: {msg}")
    }

    #[async_trait]
    impl LlmProvider for QwenProvider {
        async fn stream_chat(&self, messages: &[ChatMessage]) -> Result<ChatStream, AiError> {
            self.start(None, messages).await
        }

        async fn stream_chat_in(&self, conversation: i64, messages: &[ChatMessage]) -> Result<ChatStream, AiError> {
            self.start(Some(conversation), messages).await
        }

        fn model(&self) -> String {
            self.model.read().unwrap_or_else(|e| e.into_inner()).clone()
        }

        fn set_model(&self, model: &str) {
            *self.model.write().unwrap_or_else(|e| e.into_inner()) = model.to_string();
        }

        fn add_key(&self, key: &str) -> bool {
            self.keys.add(key.to_string())
        }

        fn key_count(&self) -> usize {
            self.keys.len()
        }

        async fn cleanup_idle(&self) {
            if !self.cleanup {
                return;
            }
            for (index, key) in self.keys.take_idle_dirty(Instant::now(), self.cleanup_idle) {
                let res = self
                    .http
                    .post(format!("{}/v1/chats/delete", self.base))
                    .bearer_auth(&key)
                    .json(&serde_json::json!({}))
                    .timeout(Duration::from_secs(30))
                    .send()
                    .await;
                match res {
                    Ok(r) if r.status().is_success() => tracing::debug!(key_index = index, "upstream chats deleted"),
                    Ok(r) => {
                        let status = r.status().as_u16();
                        tracing::warn!(status, key_index = index, "chat cleanup rejected");
                        // A revoked/invalid key will never succeed: do not retry it every tick.
                        if !matches!(status, 401 | 403) {
                            self.keys.mark_dirty(index);
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e.without_url(), key_index = index, "chat cleanup failed");
                        self.keys.mark_dirty(index);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use futures_util::StreamExt;

        #[test]
        fn error_messages() {
            assert_eq!(error_message(429, r#"{"error":{"message":"slow down"}}"#), "HTTP 429: slow down");
            assert_eq!(error_message(401, r#"{"error":"bad key"}"#), "HTTP 401: bad key");
            assert_eq!(error_message(502, "<html>oops</html>"), "HTTP 502: <html>oops</html>");
        }

        #[tokio::test]
        async fn stream_decodes_strips_and_finishes() {
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hmm\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"lo \\n<!-- qwen_met\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"adata: {\\\"a\\\":1} -->\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
            let bytes = sse.as_bytes();
            let parts: Vec<reqwest::Result<Bytes>> = bytes.chunks(7).map(|c| Ok(Bytes::copy_from_slice(c))).collect();
            let pool = KeyPool::new(vec!["k".into()]);
            let lease = pool.acquire().unwrap();
            let reply = into_text_stream(Box::pin(stream::iter(parts)), lease);
            let raw = reply.raw.clone();
            let mut s = reply.text;
            let mut out = String::new();
            while let Some(c) = s.next().await {
                out.push_str(&c.unwrap());
            }
            assert_eq!(out.trim(), "Hello");
            // The raw text keeps the metadata comment for the next request.
            let raw = raw.lock().unwrap().clone();
            assert!(raw.contains("qwen_metadata"));
            assert_eq!(super::super::strip::extract_metadata(&raw).unwrap(), "<!-- qwen_metadata: {\"a\":1} -->");
        }

        #[tokio::test]
        async fn upstream_error_chunk_surfaces() {
            let parts: Vec<reqwest::Result<Bytes>> =
                vec![Ok(Bytes::from_static(b"data: {\"error\":{\"message\":\"quota\"}}\n\n"))];
            let pool = KeyPool::new(vec!["k".into()]);
            let mut s = into_text_stream(Box::pin(stream::iter(parts)), pool.acquire().unwrap()).text;
            assert!(matches!(s.next().await, Some(Err(AiError::Upstream(m))) if m == "quota"));
        }
    }
}

// ---------------------------------------------------------------------------
// ai::deliver
// ---------------------------------------------------------------------------
pub mod deliver {
    //! Streams a model answer to Telegram.
    //!
    //! * Private chat: `sendMessageDraft` (animated live preview with a stop button); if the
    //!   server rejects drafts the code transparently falls back to the group strategy.
    //! * Group: one placeholder message that is edited with a throttle (Telegram limits
    //!   messages per group, so edits are spaced out).
    //!
    //! The final answer is sent as a rich message (Markdown) and falls back to plain text.

    use super::provider::{AiError, TextStream};
    use crate::tg::Tg;
    use futures_util::StreamExt;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use tokio::sync::watch;

    /// Max size of a rich message we send (the API allows 32768).
    const RICH_MAX: usize = 30_000;
    /// Max size of a plain message (API limit 4096).
    const PLAIN_MAX: usize = 4_000;
    const GROUP_EDIT_INTERVAL: Duration = Duration::from_millis(2_500);
    const PRIVATE_EDIT_INTERVAL: Duration = Duration::from_millis(1_000);
    const DRAFT_INTERVAL: Duration = Duration::from_millis(350);

    /// Lets a `stopped_message_generation` update cancel the running answer of a chat.
    #[derive(Default)]
    pub struct StopRegistry {
        m: Mutex<HashMap<i64, watch::Sender<bool>>>,
    }

    impl StopRegistry {
        pub fn register(&self, chat: i64) -> watch::Receiver<bool> {
            let (tx, rx) = watch::channel(false);
            self.m.lock().unwrap_or_else(|e| e.into_inner()).insert(chat, tx);
            rx
        }

        /// Returns true when an answer was running in that chat.
        pub fn trigger(&self, chat: i64) -> bool {
            match self.m.lock().unwrap_or_else(|e| e.into_inner()).get(&chat) {
                Some(tx) => tx.send(true).is_ok(),
                None => false,
            }
        }

        pub fn unregister(&self, chat: i64) {
            self.m.lock().unwrap_or_else(|e| e.into_inner()).remove(&chat);
        }
    }

    /// Split at paragraph / line / word boundaries into parts of at most `max` characters.
    pub fn split_text(text: &str, max: usize) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = text.trim();
        while rest.chars().count() > max {
            let hard = rest.char_indices().nth(max).map(|(i, _)| i).unwrap_or(rest.len());
            let window = &rest[..hard];
            let cut = window
                .rfind("\n\n")
                .filter(|&i| i >= hard / 2)
                .or_else(|| window.rfind('\n').filter(|&i| i >= hard / 2))
                .or_else(|| window.rfind(' ').filter(|&i| i >= hard / 2))
                .unwrap_or(hard);
            out.push(rest[..cut].trim_end().to_string());
            rest = rest[cut..].trim_start();
        }
        if !rest.is_empty() {
            out.push(rest.to_string());
        }
        out
    }

    /// The last `max` characters (with a leading ellipsis when cut).
    pub fn display_tail(full: &str, max: usize) -> String {
        let n = full.chars().count();
        if n <= max {
            return full.to_string();
        }
        let skip = n - (max - 1);
        format!("…{}", full.chars().skip(skip).collect::<String>())
    }

    pub struct DeliverOpts {
        pub chat_id: i64,
        pub reply_to: Option<i64>,
        pub private: bool,
        pub rich: bool,
    }

    #[derive(Debug)]
    pub struct Delivered {
        pub text: String,
        pub message_ids: Vec<i64>,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Draft,
        Edit,
    }

    struct Live<'a> {
        tg: &'a Tg,
        opts: &'a DeliverOpts,
        mode: Mode,
        placeholder: Option<i64>,
        draft_id: i64,
        shown: String,
    }

    impl Live<'_> {
        fn interval(&self) -> Duration {
            match (self.mode, self.opts.private) {
                (Mode::Draft, _) => DRAFT_INTERVAL,
                (Mode::Edit, true) => PRIVATE_EDIT_INTERVAL,
                (Mode::Edit, false) => GROUP_EDIT_INTERVAL,
            }
        }

        async fn start(&mut self) {
            if self.mode == Mode::Draft
                && self.tg.send_message_draft(self.opts.chat_id, self.draft_id, "", true).await.is_err()
            {
                tracing::info!("sendMessageDraft not available, falling back to message edits");
                self.mode = Mode::Edit;
            }
            if self.mode == Mode::Edit {
                self.placeholder = self
                    .tg
                    .send_message(self.opts.chat_id, "⏳ …", self.opts.reply_to, None)
                    .await
                    .ok()
                    .map(|m| m.message_id);
            }
        }

        async fn update(&mut self, full: &str) {
            let text = display_tail(full, PLAIN_MAX);
            if text == self.shown || text.trim().is_empty() {
                return;
            }
            if self.mode == Mode::Draft {
                match self.tg.send_message_draft(self.opts.chat_id, self.draft_id, &text, true).await {
                    Ok(_) => {
                        self.shown = text;
                        return;
                    }
                    Err(e) => {
                        tracing::info!(error = %e, "draft update failed, switching to edits");
                        self.mode = Mode::Edit;
                    }
                }
            }
            match self.placeholder {
                Some(id) => {
                    let shown = format!("{text} ▌");
                    if let Err(e) = self.tg.edit_message_text(self.opts.chat_id, id, &shown).await {
                        if !e.is_message_gone() {
                            tracing::debug!(error = %e, "live edit failed");
                        }
                    }
                }
                None => {
                    self.placeholder = self
                        .tg
                        .send_message(self.opts.chat_id, &text, self.opts.reply_to, None)
                        .await
                        .ok()
                        .map(|m| m.message_id);
                }
            }
            self.shown = text;
        }
    }

    /// Consume `stream`, show it live, then post the final answer. `stop` aborts the generation
    /// (the text produced so far is still posted). Generated images are downloaded and
    /// re-uploaded to Telegram (Qwen URLs are temporary and often fail in clients).
    pub async fn deliver(
        tg: &Tg,
        opts: &DeliverOpts,
        mut stream: TextStream,
        mut stop: watch::Receiver<bool>,
    ) -> Result<Delivered, AiError> {
        let draft_id = (chrono::Utc::now().timestamp_millis().unsigned_abs() % 2_000_000_000) as i64 + 1;
        let mut live = Live {
            tg,
            opts,
            mode: if opts.private { Mode::Draft } else { Mode::Edit },
            placeholder: None,
            draft_id,
            shown: String::new(),
        };
        live.start().await;

        let mut full = String::new();
        let mut last_push = Instant::now();
        let mut stream_err: Option<AiError> = None;
        let mut stopped = false;
        let mut stop_open = true;
        loop {
            tokio::select! {
                biased;
                r = stop.changed(), if stop_open => {
                    match r {
                        Ok(()) if *stop.borrow() => { stopped = true; break; }
                        Ok(()) => {}
                        Err(_) => stop_open = false,
                    }
                }
                next = stream.next() => match next {
                    Some(Ok(chunk)) => {
                        full.push_str(&chunk);
                        if last_push.elapsed() >= live.interval() {
                            live.update(&full).await;
                            last_push = Instant::now();
                        }
                    }
                    Some(Err(e)) => { stream_err = Some(e); break; }
                    None => break,
                }
            }
        }
        drop(stream);

        let mut text = full.trim().to_string();
        if text.is_empty() {
            if let Some(id) = live.placeholder {
                let _ = tg.delete_message(opts.chat_id, id).await;
            }
            return Err(stream_err.unwrap_or(AiError::Empty));
        }
        if stopped {
            text.push_str("\n\n⏹ متوقف شد.");
        } else if stream_err.is_some() {
            text.push_str("\n\n⚠️ پاسخ ناقص ماند.");
        }

        // Split generated images out of the answer; they are uploaded separately.
        let (text, images) = super::media::extract_images(&text);
        let mut ids = Vec::new();
        if text.trim().is_empty() {
            if let Some(id) = live.placeholder {
                let _ = tg.delete_message(opts.chat_id, id).await;
            }
            if images.is_empty() {
                return Err(stream_err.unwrap_or(AiError::Empty));
            }
        } else {
            let mut posted_rich = false;
            if opts.rich {
                posted_rich = true;
                for (n, part) in split_text(&text, RICH_MAX).iter().enumerate() {
                    let reply = if n == 0 { opts.reply_to } else { None };
                    match tg.send_rich_message(opts.chat_id, part, reply).await {
                        Ok(m) => ids.push(m.message_id),
                        Err(e) => {
                            tracing::warn!(error = %e, "rich message failed, using plain text");
                            for id in ids.drain(..) {
                                let _ = tg.delete_message(opts.chat_id, id).await;
                            }
                            posted_rich = false;
                            break;
                        }
                    }
                }
            }
            if posted_rich {
                if let Some(id) = live.placeholder {
                    let _ = tg.delete_message(opts.chat_id, id).await;
                }
            } else {
                for (n, part) in split_text(&text, PLAIN_MAX).iter().enumerate() {
                    let mut sent = None;
                    if n == 0 {
                        if let Some(id) = live.placeholder {
                            if tg.edit_message_text(opts.chat_id, id, part).await.is_ok() {
                                sent = Some(id);
                            }
                        }
                    }
                    if sent.is_none() {
                        let reply = if n == 0 { opts.reply_to } else { None };
                        sent = tg.send_message(opts.chat_id, part, reply, None).await.ok().map(|m| m.message_id);
                    }
                    ids.extend(sent);
                }
            }
        }
        ids.extend(super::media::send_images(tg, opts.chat_id, opts.reply_to, &images).await);

        // Keep a non-empty assistant turn in history even for image-only answers,
        // so the continuation metadata still has a message to ride on.
        let history_text = if text.trim().is_empty() { "🖼 (تصویر)".to_string() } else { text };
        Ok(Delivered { text: history_text, message_ids: ids })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn splitting() {
            assert_eq!(split_text("short", 100), vec!["short"]);
            let t = format!("{}\n\n{}", "a".repeat(60), "b".repeat(60));
            assert_eq!(split_text(&t, 100), vec!["a".repeat(60), "b".repeat(60)]);
            let words = "word ".repeat(100);
            let parts = split_text(&words, 50);
            assert!(parts.iter().all(|p| p.chars().count() <= 50));
            assert_eq!(parts.join(" ").split_whitespace().count(), 100);
            // no break opportunity: hard cut, unicode safe
            let parts = split_text(&"سلام".repeat(30), 25);
            assert!(parts.iter().all(|p| p.chars().count() <= 25));
            assert_eq!(parts.concat(), "سلام".repeat(30));
            assert!(split_text("   ", 10).is_empty());
        }

        #[test]
        fn tail() {
            assert_eq!(display_tail("abc", 10), "abc");
            let t = display_tail(&"x".repeat(50), 10);
            assert_eq!(t.chars().count(), 10);
            assert!(t.starts_with('…'));
        }

        #[test]
        fn stop_registry() {
            let r = StopRegistry::default();
            assert!(!r.trigger(1));
            let rx = r.register(1);
            assert!(!*rx.borrow());
            assert!(r.trigger(1));
            assert!(*rx.borrow());
            r.unregister(1);
            assert!(!r.trigger(1));
        }
    }
}

// ---------------------------------------------------------------------------
// ai::media
// ---------------------------------------------------------------------------
pub mod media {
    //! Generated images: Qwen returns signed, short-lived CDN URLs (the qwen-api
    //! README says to download them promptly). Passing those URLs to Telegram
    //! (rich markdown or sendPhoto-by-URL) often fails in clients, so we download
    //! the bytes ourselves and upload them via multipart/form-data.

    use crate::tg::Tg;
    use futures_util::StreamExt;
    use std::time::Duration;

    pub struct ImageRef {
        pub url: String,
        pub alt: String,
    }

    /// Telegram's photo upload limit is 10 MB; also our safety cap for downloads.
    const MAX_BYTES: usize = 10 * 1024 * 1024;
    const MAX_IMAGES: usize = 10;

    fn is_http(url: &str) -> bool {
        url.starts_with("https://") || url.starts_with("http://")
    }

    fn looks_like_image(url: &str) -> bool {
        let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
        [".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp"].iter().any(|e| path.ends_with(e))
    }

    /// Remove `![alt](url)` markdown images and bare image URLs from the answer.
    /// Everything else (including non-image links and code blocks) is kept as-is.
    pub fn extract_images(text: &str) -> (String, Vec<ImageRef>) {
        let mut imgs: Vec<ImageRef> = Vec::new();
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(i) = rest.find("![") {
            out.push_str(&rest[..i]);
            let after = &rest[i + 2..];
            let mut consumed = false;
            if let Some(j) = after.find(']') {
                let alt = after[..j].trim();
                if let Some(inner) = after[j + 1..].strip_prefix('(') {
                    if let Some(k) = inner.find(')') {
                        let url = inner[..k].trim();
                        if is_http(url) && imgs.len() < MAX_IMAGES && !imgs.iter().any(|m| m.url == url) {
                            imgs.push(ImageRef { url: url.to_string(), alt: alt.to_string() });
                            rest = &inner[k + 1..];
                            consumed = true;
                        }
                    }
                }
            }
            if !consumed {
                out.push_str("![");
                rest = after;
            }
        }
        out.push_str(rest);

        // Bare image URLs on their own or inside a line.
        let mut lines: Vec<String> = Vec::new();
        for line in out.lines() {
            if !line.contains("http") {
                lines.push(line.to_string());
                continue;
            }
            let mut removed = false;
            let mut kept: Vec<&str> = Vec::new();
            for tok in line.split_whitespace() {
                let bare = tok.trim_matches(|c| matches!(c, '<' | '>' | '(' | ')' | '"' | '\''));
                if is_http(bare)
                    && looks_like_image(bare)
                    && imgs.len() < MAX_IMAGES
                    && !imgs.iter().any(|m| m.url == bare)
                {
                    imgs.push(ImageRef { url: bare.to_string(), alt: String::new() });
                    removed = true;
                } else {
                    kept.push(tok);
                }
            }
            lines.push(if removed { kept.join(" ") } else { line.to_string() });
        }
        let mut cleaned = lines.join("\n");
        while cleaned.contains("\n\n\n") {
            cleaned = cleaned.replace("\n\n\n", "\n\n");
        }
        (cleaned.trim().to_string(), imgs)
    }

    /// Download immediately (the URL may expire within minutes). Size-capped.
    pub async fn download(url: &str) -> Option<(Vec<u8>, String)> {
        static HTTP: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
        let http = HTTP.get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .timeout(Duration::from_secs(90))
                .user_agent("Mozilla/5.0 (compatible; WardenBot)")
                .build()
                .expect("media http client")
        });
        let resp = http.get(url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        if resp.content_length().is_some_and(|n| n as usize > MAX_BYTES) {
            return None;
        }
        let mut buf: Vec<u8> = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.ok()?;
            if buf.len() + chunk.len() > MAX_BYTES {
                return None;
            }
            buf.extend_from_slice(&chunk);
        }
        if buf.is_empty() {
            return None;
        }
        let name = url
            .split(['?', '#'])
            .next()
            .and_then(|u| u.rsplit('/').next())
            .filter(|n| n.contains('.') && !n.is_empty())
            .unwrap_or("image.jpg")
            .to_string();
        Some((buf, name))
    }

    /// Upload each image (photo, GIFs as animation; fallback: document; last
    /// resort: send the link as text so the user still gets something).
    pub async fn send_images(tg: &Tg, chat: i64, reply_to: Option<i64>, images: &[ImageRef]) -> Vec<i64> {
        let mut ids = Vec::new();
        for img in images {
            let Some((bytes, name)) = download(&img.url).await else {
                tracing::warn!(url = %img.url, "image download failed; sending the link instead");
                if let Ok(m) = tg.send_message(chat, &format!("🖼 {}", img.url), reply_to, None).await {
                    ids.push(m.message_id);
                }
                continue;
            };
            let gif = name.to_ascii_lowercase().ends_with(".gif");
            let (method, field) = if gif { ("sendAnimation", "animation") } else { ("sendPhoto", "photo") };
            let caption: Option<String> = (!img.alt.is_empty()).then(|| img.alt.chars().take(1000).collect());
            let sent = tg.send_media_bytes(method, field, chat, &bytes, &name, caption.as_deref(), reply_to).await;
            match sent {
                Ok(m) => ids.push(m.message_id),
                Err(e) => {
                    tracing::warn!(error = %e, "media upload failed, retrying as document");
                    match tg
                        .send_media_bytes("sendDocument", "document", chat, &bytes, &name, caption.as_deref(), reply_to)
                        .await
                    {
                        Ok(m) => ids.push(m.message_id),
                        Err(e) => {
                            tracing::warn!(error = %e, "document upload failed too");
                            if let Ok(m) = tg.send_message(chat, &format!("🖼 {}", img.url), reply_to, None).await {
                                ids.push(m.message_id);
                            }
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        ids
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn markdown_images_extracted() {
            let t = "بفرما:\n![غروب](https://cdn.example.com/a.png?x=1&sig=abc)\nتمام.";
            let (clean, imgs) = extract_images(t);
            assert_eq!(clean, "بفرما:\n\nتمام.");
            assert_eq!(imgs.len(), 1);
            assert_eq!(imgs[0].url, "https://cdn.example.com/a.png?x=1&sig=abc");
            assert_eq!(imgs[0].alt, "غروب");
        }

        #[test]
        fn bare_urls_and_non_images() {
            let t = "see https://x.io/p.jpg and https://x.io/page.html\n![x](not-a-url)";
            let (clean, imgs) = extract_images(t);
            assert_eq!(imgs.len(), 1);
            assert!(clean.contains("https://x.io/page.html"));
            assert!(clean.contains("![x](not-a-url)"));
        }

        #[test]
        fn duplicates_and_cap() {
            let mut t = String::new();
            for i in 0..15 {
                t.push_str(&format!("![a](https://x.io/{i}.png)\n"));
            }
            t.push_str("![dup](https://x.io/0.png)");
            let (_, imgs) = extract_images(&t);
            assert_eq!(imgs.len(), 10);
        }

        #[test]
        fn plain_text_untouched() {
            let t = "سلام\n\nخوبی؟";
            let (clean, imgs) = extract_images(t);
            assert_eq!(clean, t);
            assert!(imgs.is_empty());
        }
    }
}

// ---------------------------------------------------------------------------
// ai::keys
// ---------------------------------------------------------------------------
pub mod keys {
    //! API key rotation with per-key cooldowns, in-flight accounting and
    //! idle-cleanup bookkeeping.

    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[derive(Debug)]
    struct Slot {
        key: String,
        cooldown_until: Option<Instant>,
        inflight: u32,
        last_used: Option<Instant>,
        /// Used since the last upstream cleanup.
        dirty: bool,
    }

    #[derive(Debug)]
    pub struct KeyPool {
        slots: Mutex<(Vec<Slot>, usize)>, // (slots, round-robin cursor)
    }

    /// A key checked out of the pool. Dropping it ends the in-flight period.
    pub struct Lease {
        pool: Arc<KeyPool>,
        pub index: usize,
        pub key: String,
    }

    impl Drop for Lease {
        fn drop(&mut self) {
            self.pool.release(self.index, Instant::now());
        }
    }

    impl KeyPool {
        pub fn new(keys: Vec<String>) -> Arc<KeyPool> {
            let slots = keys
                .into_iter()
                .map(|key| Slot { key, cooldown_until: None, inflight: 0, last_used: None, dirty: false })
                .collect();
            Arc::new(KeyPool { slots: Mutex::new((slots, 0)) })
        }

        pub fn len(&self) -> usize {
            self.lock().0.len()
        }

        /// Adds a key at runtime. `false` = already in the pool.
        pub fn add(&self, key: String) -> bool {
            let mut g = self.lock();
            if g.0.iter().any(|s| s.key == key) {
                return false;
            }
            g.0.push(Slot { key, cooldown_until: None, inflight: 0, last_used: None, dirty: false });
            true
        }

        fn lock(&self) -> std::sync::MutexGuard<'_, (Vec<Slot>, usize)> {
            self.slots.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// Like `acquire`, but try `preferred` first when that key is usable.
        /// Used to keep one conversation on one upstream account (chat continuity).
        pub fn acquire_preferred(self: &Arc<Self>, preferred: Option<usize>) -> Result<Lease, Duration> {
            if let Some(i) = preferred {
                let now = Instant::now();
                let mut g = self.lock();
                if let Some(s) = g.0.get_mut(i) {
                    if !s.cooldown_until.is_some_and(|t| t > now) {
                        s.cooldown_until = None;
                        s.inflight += 1;
                        s.dirty = true;
                        s.last_used = Some(now);
                        let key = s.key.clone();
                        return Ok(Lease { pool: Arc::clone(self), index: i, key });
                    }
                }
            }
            self.acquire()
        }

        /// Next usable key (round-robin). `Err(wait)` = every key is cooling down.
        pub fn acquire(self: &Arc<Self>) -> Result<Lease, Duration> {
            self.acquire_at(Instant::now())
        }

        pub fn acquire_at(self: &Arc<Self>, now: Instant) -> Result<Lease, Duration> {
            let mut g = self.lock();
            let n = g.0.len();
            if n == 0 {
                return Err(Duration::from_secs(3600));
            }
            let start = g.1;
            for off in 0..n {
                let i = (start + off) % n;
                let s = &mut g.0[i];
                if s.cooldown_until.is_some_and(|t| t > now) {
                    continue;
                }
                s.cooldown_until = None;
                s.inflight += 1;
                s.dirty = true;
                s.last_used = Some(now);
                let key = s.key.clone();
                g.1 = (i + 1) % n;
                return Ok(Lease { pool: Arc::clone(self), index: i, key });
            }
            let earliest = g.0.iter().filter_map(|s| s.cooldown_until).min().unwrap_or(now);
            Err(earliest.saturating_duration_since(now))
        }

        pub fn release(&self, index: usize, now: Instant) {
            let mut g = self.lock();
            if let Some(s) = g.0.get_mut(index) {
                s.inflight = s.inflight.saturating_sub(1);
                s.last_used = Some(now);
            }
        }

        pub fn cool_down(&self, index: usize, dur: Duration, now: Instant) {
            let mut g = self.lock();
            if let Some(s) = g.0.get_mut(index) {
                s.cooldown_until = Some(now + dur);
            }
        }

        /// Keys with no request in flight that have been idle for `idle` since their last use.
        /// Each returned key is marked clean, so it is returned once per burst of usage.
        pub fn take_idle_dirty(&self, now: Instant, idle: Duration) -> Vec<(usize, String)> {
            let mut g = self.lock();
            let mut out = Vec::new();
            for (i, s) in g.0.iter_mut().enumerate() {
                if s.dirty && s.inflight == 0 && s.last_used.is_none_or(|t| now.saturating_duration_since(t) >= idle) {
                    s.dirty = false;
                    out.push((i, s.key.clone()));
                }
            }
            out
        }

        /// Put a key back in the "needs cleanup" state (cleanup call failed).
        pub fn mark_dirty(&self, index: usize) {
            if let Some(s) = self.lock().0.get_mut(index) {
                s.dirty = true;
            }
        }
    }

    /// Cooldown to apply after an upstream HTTP status.
    pub fn cooldown_for_status(status: u16) -> Option<Duration> {
        match status {
            401 | 403 => Some(Duration::from_secs(600)),
            429 => Some(Duration::from_secs(60)),
            500..=599 => Some(Duration::from_secs(15)),
            _ => None,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn pool(n: usize) -> Arc<KeyPool> {
            KeyPool::new((0..n).map(|i| format!("k{i}")).collect())
        }

        #[test]
        fn round_robin() {
            let p = pool(3);
            let now = Instant::now();
            let a: Vec<String> = (0..6).map(|_| p.acquire_at(now).unwrap().key.clone()).collect();
            assert_eq!(a, ["k0", "k1", "k2", "k0", "k1", "k2"]);
        }

        #[test]
        fn cooldown_skips_key_and_expires() {
            let p = pool(2);
            let t0 = Instant::now();
            p.cool_down(0, Duration::from_secs(60), t0);
            assert_eq!(p.acquire_at(t0).unwrap().key, "k1");
            assert_eq!(p.acquire_at(t0).unwrap().key, "k1");
            assert_eq!(p.acquire_at(t0 + Duration::from_secs(61)).unwrap().key, "k0");
        }

        #[test]
        fn keys_can_be_added_at_runtime() {
            let p = pool(1);
            assert!(!p.add("k0".into()));
            assert!(p.add("new".into()));
            assert_eq!(p.len(), 2);
            let t0 = Instant::now();
            p.cool_down(0, Duration::from_secs(60), t0);
            assert_eq!(p.acquire_at(t0).unwrap().key, "new");
        }

        #[test]
        fn all_cooling_reports_wait() {
            let p = pool(2);
            let t0 = Instant::now();
            p.cool_down(0, Duration::from_secs(30), t0);
            p.cool_down(1, Duration::from_secs(10), t0);
            match p.acquire_at(t0) {
                Err(w) => assert_eq!(w, Duration::from_secs(10)),
                Ok(_) => panic!("expected wait"),
            }
            assert!(KeyPool::new(vec![]).acquire().is_err());
        }

        #[test]
        fn idle_cleanup_bookkeeping() {
            let p = pool(2);
            let t0 = Instant::now();
            let lease = p.acquire_at(t0).unwrap(); // k0 in flight
            let idle = Duration::from_secs(300);
            // in flight: never due
            assert!(p.take_idle_dirty(t0 + Duration::from_secs(1000), idle).is_empty());
            p.release(lease.index, t0);
            std::mem::forget(lease); // keep the test's explicit release as the only one
                                     // too soon
            assert!(p.take_idle_dirty(t0 + Duration::from_secs(10), idle).is_empty());
            // idle long enough: due once
            let due = p.take_idle_dirty(t0 + Duration::from_secs(301), idle);
            assert_eq!(due, vec![(0, "k0".to_string())]);
            assert!(p.take_idle_dirty(t0 + Duration::from_secs(900), idle).is_empty());
            // a failed cleanup can be retried
            p.mark_dirty(0);
            assert_eq!(p.take_idle_dirty(t0 + Duration::from_secs(900), idle).len(), 1);
            // never-used keys are never dirty
        }

        #[test]
        fn status_cooldowns() {
            assert_eq!(cooldown_for_status(429), Some(Duration::from_secs(60)));
            assert_eq!(cooldown_for_status(401), Some(Duration::from_secs(600)));
            assert_eq!(cooldown_for_status(503), Some(Duration::from_secs(15)));
            assert_eq!(cooldown_for_status(400), None);
        }
    }
}

// ---------------------------------------------------------------------------
// ai::limiter
// ---------------------------------------------------------------------------
pub mod limiter {
    //! Per-user sliding-window rate limiter for AI requests.

    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    #[derive(Default)]
    pub struct RateLimiter {
        hits: Mutex<HashMap<i64, VecDeque<Instant>>>,
    }

    impl RateLimiter {
        pub fn new() -> Self {
            Self::default()
        }

        /// Records a request. `Err(wait)` when `per_minute` requests were already made in the last minute.
        pub fn check(&self, user: i64, per_minute: u32, now: Instant) -> Result<(), Duration> {
            let window = Duration::from_secs(60);
            let mut g = self.hits.lock().unwrap_or_else(|e| e.into_inner());
            let q = g.entry(user).or_default();
            while q.front().is_some_and(|t| now.saturating_duration_since(*t) >= window) {
                q.pop_front();
            }
            if q.len() as u32 >= per_minute {
                let oldest = q.front().copied().unwrap_or(now);
                return Err(window.saturating_sub(now.saturating_duration_since(oldest)));
            }
            q.push_back(now);
            // keep the map small
            if g.len() > 5000 {
                g.retain(|_, q| q.back().is_some_and(|t| now.saturating_duration_since(*t) < window));
            }
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn limits_and_recovers() {
            let l = RateLimiter::new();
            let t0 = Instant::now();
            for i in 0..3 {
                assert!(l.check(1, 3, t0 + Duration::from_secs(i)).is_ok());
            }
            let wait = l.check(1, 3, t0 + Duration::from_secs(10)).unwrap_err();
            assert_eq!(wait, Duration::from_secs(50));
            assert!(l.check(2, 3, t0).is_ok()); // other users unaffected
            assert!(l.check(1, 3, t0 + Duration::from_secs(61)).is_ok()); // oldest expired
        }
    }
}

// ---------------------------------------------------------------------------
// ai::provider
// ---------------------------------------------------------------------------
pub mod provider {
    //! Provider abstraction so the Qwen proxy can later be swapped for an official API.

    use async_trait::async_trait;
    use futures_util::stream::Stream;
    use serde::Serialize;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[derive(Debug, Clone, Serialize, PartialEq, Eq)]
    pub struct ChatMessage {
        pub role: &'static str, // "system" | "user" | "assistant"
        pub content: String,
    }

    impl ChatMessage {
        pub fn system(c: impl Into<String>) -> Self {
            ChatMessage { role: "system", content: c.into() }
        }
        pub fn user(c: impl Into<String>) -> Self {
            ChatMessage { role: "user", content: c.into() }
        }
        #[allow(dead_code)]
        pub fn assistant(c: impl Into<String>) -> Self {
            ChatMessage { role: "assistant", content: c.into() }
        }
    }

    #[derive(Debug, thiserror::Error)]
    pub enum AiError {
        #[error("all API keys are cooling down (retry in {0:?})")]
        KeysBusy(Duration),
        #[error("upstream error: {0}")]
        Upstream(String),
        #[error("network error: {0}")]
        Network(String),
        #[error("the model returned an empty answer")]
        Empty,
    }

    pub type TextStream = Pin<Box<dyn Stream<Item = Result<String, AiError>> + Send>>;

    /// A streamed answer plus the *raw* upstream text accumulated alongside it.
    /// The raw text keeps the hidden `<!-- qwen_metadata: {...} -->` comment that
    /// the qwen-api proxy needs in the next `messages` array to continue the SAME
    /// upstream chat instead of opening a new one for every message.
    pub struct ChatStream {
        /// Clean text deltas (metadata stripped) — what the user sees.
        pub text: TextStream,
        /// Full upstream content deltas, filled as `text` is consumed.
        pub raw: Arc<Mutex<String>>,
    }

    impl ChatStream {
        /// For providers without continuation metadata.
        pub fn plain(text: TextStream) -> Self {
            ChatStream { text, raw: Arc::new(Mutex::new(String::new())) }
        }

        pub fn raw_text(&self) -> String {
            self.raw.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    #[async_trait]
    pub trait LlmProvider: Send + Sync {
        /// Start a streamed completion. `text` chunks are plain deltas (metadata removed).
        async fn stream_chat(&self, messages: &[ChatMessage]) -> Result<ChatStream, AiError>;

        /// Same, but the provider should keep a stable upstream account/chat for
        /// `conversation` (key affinity), so follow-ups continue the same chat.
        async fn stream_chat_in(&self, conversation: i64, messages: &[ChatMessage]) -> Result<ChatStream, AiError> {
            let _ = conversation;
            self.stream_chat(messages).await
        }

        /// Delete conversations stored upstream for keys that have been idle (no-op by default).
        async fn cleanup_idle(&self) {}

        /// Model name currently used (empty when the provider has no such notion).
        fn model(&self) -> String {
            String::new()
        }

        /// Switch the model at runtime (no-op by default).
        fn set_model(&self, model: &str) {
            let _ = model;
        }

        /// Add an API key at runtime. Returns `false` when it was already known.
        fn add_key(&self, key: &str) -> bool {
            let _ = key;
            false
        }

        /// Number of API keys in rotation.
        fn key_count(&self) -> usize {
            0
        }
    }

    /// Run a completion to the end and return the full clean text.
    pub async fn collect(p: &dyn LlmProvider, messages: &[ChatMessage]) -> Result<String, AiError> {
        use futures_util::StreamExt;
        let mut s = p.stream_chat(messages).await?.text;
        let mut out = String::new();
        while let Some(chunk) = s.next().await {
            out.push_str(&chunk?);
        }
        let out = out.trim().to_string();
        if out.is_empty() {
            return Err(AiError::Empty);
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// ai::sse
// ---------------------------------------------------------------------------
pub mod sse {
    //! Incremental Server-Sent-Events decoder for OpenAI-style streams.

    #[derive(Debug, PartialEq, Eq)]
    pub enum SseEvent {
        Data(String),
        Done,
    }

    #[derive(Default)]
    pub struct SseDecoder {
        buf: Vec<u8>,
    }

    impl SseDecoder {
        pub fn new() -> Self {
            Self::default()
        }

        /// Feed raw bytes; returns every complete `data:` event found so far.
        /// Chunks may split lines (and UTF-8 sequences) anywhere.
        pub fn push(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
            self.buf.extend_from_slice(bytes);
            let mut out = Vec::new();
            while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line);
                let line = line.trim_end_matches(['\r', '\n']);
                if let Some(data) = line.strip_prefix("data:") {
                    let data = data.strip_prefix(' ').unwrap_or(data);
                    if data.trim() == "[DONE]" {
                        out.push(SseEvent::Done);
                    } else if !data.trim().is_empty() {
                        out.push(SseEvent::Data(data.to_string()));
                    }
                }
            }
            out
        }
    }

    /// Text delta of one OpenAI-style chunk. `Err` carries an upstream error message.
    pub fn delta_text(data: &str) -> Result<Option<String>, String> {
        let v: serde_json::Value = serde_json::from_str(data).map_err(|e| format!("bad chunk: {e}"))?;
        if let Some(err) = v.get("error") {
            let msg = err.get("message").and_then(|m| m.as_str()).or_else(|| err.as_str()).unwrap_or("upstream error");
            return Err(msg.to_string());
        }
        Ok(v.pointer("/choices/0/delta/content").and_then(|c| c.as_str()).filter(|s| !s.is_empty()).map(str::to_string))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn decodes_lines_split_anywhere() {
            let stream = "data: {\"a\":1}\r\n\r\ndata: {\"b\":\"سلام\"}\n\ndata: [DONE]\n\n";
            let bytes = stream.as_bytes();
            for cut in 0..bytes.len() {
                let mut d = SseDecoder::new();
                let mut ev = d.push(&bytes[..cut]);
                ev.extend(d.push(&bytes[cut..]));
                assert_eq!(
                    ev,
                    vec![SseEvent::Data("{\"a\":1}".into()), SseEvent::Data("{\"b\":\"سلام\"}".into()), SseEvent::Done],
                    "cut {cut}"
                );
            }
        }

        #[test]
        fn ignores_comments_and_other_fields() {
            let mut d = SseDecoder::new();
            assert!(d.push(b": keep-alive\nevent: ping\n\n").is_empty());
            assert_eq!(d.push(b"data:{\"x\":2}\n"), vec![SseEvent::Data("{\"x\":2}".into())]);
        }

        #[test]
        fn delta_extraction() {
            assert_eq!(delta_text(r#"{"choices":[{"delta":{"content":"hi"}}]}"#), Ok(Some("hi".into())));
            assert_eq!(delta_text(r#"{"choices":[{"delta":{"role":"assistant"}}]}"#), Ok(None));
            assert_eq!(delta_text(r#"{"choices":[{"delta":{"content":""}}]}"#), Ok(None));
            assert_eq!(delta_text(r#"{"choices":[{"delta":{"reasoning_content":"think"}}]}"#), Ok(None));
            assert_eq!(delta_text(r#"{"error":{"message":"rate limit"}}"#), Err("rate limit".into()));
            assert!(delta_text("not json").is_err());
        }
    }
}

// ---------------------------------------------------------------------------
// ai::strip
// ---------------------------------------------------------------------------
pub mod strip {
    //! Removes the hidden `<!-- qwen_metadata: {...} -->` comment the proxy appends
    //! to assistant text, even when it is split across stream chunks.

    const MARK: &str = "<!-- qwen_metadata";
    const OPEN: &str = "<!--";
    /// A never-closed marker longer than this is treated as ordinary text.
    const MAX_PENDING: usize = 4096;

    #[derive(Default)]
    pub struct MetadataStripper {
        buf: String,
    }

    /// Length of the longest suffix of `s` that is a proper prefix of `<!--`.
    fn partial_open_suffix(s: &str) -> usize {
        (1..OPEN.len())
            .rev()
            .find(|&n| s.len() >= n && s.is_char_boundary(s.len() - n) && OPEN.starts_with(&s[s.len() - n..]))
            .unwrap_or(0)
    }

    impl MetadataStripper {
        pub fn new() -> Self {
            Self::default()
        }

        /// Feed a chunk; returns the text that is safe to show.
        pub fn push(&mut self, s: &str) -> String {
            self.buf.push_str(s);
            let mut out = String::new();
            loop {
                match self.buf.find(OPEN) {
                    None => {
                        let keep = partial_open_suffix(&self.buf);
                        let cut = self.buf.len() - keep;
                        out.push_str(&self.buf[..cut]);
                        self.buf.drain(..cut);
                        return out;
                    }
                    Some(i) => {
                        out.push_str(&self.buf[..i]);
                        self.buf.drain(..i);
                        if self.buf.starts_with(MARK) {
                            if let Some(j) = self.buf.find("-->") {
                                self.buf.drain(..j + 3);
                                continue;
                            }
                            if self.buf.len() > MAX_PENDING {
                                out.push_str(&std::mem::take(&mut self.buf));
                            }
                            return out;
                        } else if MARK.starts_with(self.buf.as_str()) {
                            return out; // might still become the marker
                        } else {
                            out.push_str(OPEN);
                            self.buf.drain(..OPEN.len());
                        }
                    }
                }
            }
        }

        /// End of stream: flush whatever is left (an unfinished marker is dropped).
        pub fn finish(&mut self) -> String {
            let rest = std::mem::take(&mut self.buf);
            if rest.starts_with(MARK) || MARK.starts_with(rest.as_str()) && rest.starts_with(OPEN) {
                String::new()
            } else {
                rest
            }
        }
    }

    /// The LAST complete `<!-- qwen_metadata: {...} -->` comment in `s`, verbatim.
    /// Store this together with the bot answer and send it back in the assistant
    /// history so the proxy continues the same upstream Qwen chat.
    pub fn extract_metadata(s: &str) -> Option<String> {
        let mut out = None;
        for (i, _) in s.match_indices(MARK) {
            if let Some(j) = s[i..].find("-->") {
                out = Some(s[i..i + j + 3].to_string());
            }
        }
        out
    }

    /// One-shot helper for complete texts.
    #[allow(dead_code)]
    pub fn strip_all(s: &str) -> String {
        let mut st = MetadataStripper::new();
        let mut out = st.push(s);
        out.push_str(&st.finish());
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const META: &str = r#"<!-- qwen_metadata: {"response_id":"a","request_id":"b"} -->"#;

        #[test]
        fn strips_whole_comment() {
            assert_eq!(strip_all(&format!("hello\n{META}")), "hello\n");
            assert_eq!(strip_all(&format!("a{META}b")), "ab");
            assert_eq!(strip_all("no comment"), "no comment");
        }

        #[test]
        fn other_comments_survive() {
            assert_eq!(strip_all("x <!-- keep me --> y"), "x <!-- keep me --> y");
        }

        #[test]
        fn works_when_split_at_every_position() {
            let text = format!("answer here{META}");
            for cut in 0..=text.len() {
                if !text.is_char_boundary(cut) {
                    continue;
                }
                let mut st = MetadataStripper::new();
                let mut out = st.push(&text[..cut]);
                out.push_str(&st.push(&text[cut..]));
                out.push_str(&st.finish());
                assert_eq!(out, "answer here", "cut at {cut}");
            }
        }

        #[test]
        fn char_by_char_with_unicode() {
            let text = format!("سلام 😀 دنیا{META}");
            let mut st = MetadataStripper::new();
            let mut out = String::new();
            for ch in text.chars() {
                out.push_str(&st.push(&ch.to_string()));
            }
            out.push_str(&st.finish());
            assert_eq!(out, "سلام 😀 دنیا");
        }

        #[test]
        fn partial_lookalikes_are_text() {
            assert_eq!(strip_all("a < b <! c"), "a < b <! c");
            let mut st = MetadataStripper::new();
            let mut out = st.push("x <!");
            out.push_str(&st.push("- not a comment"));
            out.push_str(&st.finish());
            assert_eq!(out, "x <!- not a comment");
        }

        #[test]
        fn dangling_marker_is_dropped_at_end() {
            assert_eq!(strip_all("done <!-- qwen_meta"), "done ");
        }
    }
}
