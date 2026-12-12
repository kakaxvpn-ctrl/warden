//! Warden: Telegram group moderation bot with an AI assistant.
//!
//! Entry point plus the small runtime modules: `state` (shared application state and
//! caches), `scheduler` (periodic jobs) and `health` (the `/health` endpoint).

mod ai;
mod captcha;
mod commands;
mod config;
mod db;
mod handlers;
mod panel;
mod parser;
mod perms;
mod tg;

use anyhow::{Context, Result};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, Semaphore};

// ---------------------------------------------------------------------------
// state
// ---------------------------------------------------------------------------
pub mod state {
    //! Shared state: configuration, DB pool, Telegram client, AI service and small caches.

    use crate::ai::AiService;
    use crate::config::Config;
    use crate::db::{self, messages::NewMessage, settings::Settings};
    use crate::panel::Awaiting;
    use crate::perms::Role;
    use crate::tg::{client::Tg, types::User};
    use moka::future::Cache;
    use sqlx::PgPool;
    use std::collections::HashSet;
    use std::hash::{Hash, Hasher};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::mpsc;

    /// Telegram administrators of a chat.
    #[derive(Debug, Default)]
    pub struct TgAdmins {
        ids: HashSet<i64>,
        creator: Option<i64>,
    }

    impl TgAdmins {
        pub fn contains(&self, id: &i64) -> bool {
            self.ids.contains(id)
        }
    }

    pub struct AppState {
        pub cfg: Config,
        pub db: PgPool,
        pub tg: Tg,
        pub ai: AiService,
        pub bot_id: i64,
        pub bot_username: String,
        /// System prompts are configured on the API side, so nothing is sent from here.
        pub prompt_chat: String,
        pub prompt_analysis: String,
        /// "You may not send this" notices already shown recently, per (chat, user).
        pub notice: Cache<(i64, i64), ()>,
        roles: Cache<(i64, i64), Role>,
        settings: Cache<i64, Settings>,
        admins: Cache<i64, Arc<TgAdmins>>,
        seen: Cache<(i64, u64), ()>,
        /// Private-chat input a user was asked for (panel / `/list`).
        pub awaiting: Cache<i64, Awaiting>,
        /// Error kinds already reported to the creator recently.
        pub alerts: Cache<String, ()>,
        /// `/list` words per user (empty = feature off).
        pub lists: Cache<i64, Arc<Vec<String>>>,
        any_group: AtomicBool,
        queue: mpsc::UnboundedSender<NewMessage>,
    }

    impl AppState {
        /// Returns the state and the receiving end of the message-store queue.
        pub fn new(
            cfg: Config,
            db: PgPool,
            tg: Tg,
            ai: AiService,
            bot_id: i64,
            bot_username: String,
            any_group: bool,
        ) -> (AppState, mpsc::UnboundedReceiver<NewMessage>) {
            let (queue, rx) = mpsc::unbounded_channel();
            let ttl = |s: u64| Duration::from_secs(s);
            let st = AppState {
                cfg,
                db,
                tg,
                ai,
                bot_id,
                bot_username,
                prompt_chat: String::new(),
                prompt_analysis: String::new(),
                notice: Cache::builder().max_capacity(10_000).time_to_live(ttl(180)).build(),
                roles: Cache::builder().max_capacity(20_000).time_to_live(ttl(120)).build(),
                settings: Cache::builder().max_capacity(256).time_to_live(ttl(60)).build(),
                admins: Cache::builder().max_capacity(256).time_to_live(ttl(300)).build(),
                seen: Cache::builder().max_capacity(50_000).time_to_live(ttl(600)).build(),
                awaiting: Cache::builder().max_capacity(100).time_to_live(ttl(300)).build(),
                alerts: Cache::builder().max_capacity(16).time_to_live(ttl(600)).build(),
                lists: Cache::builder().max_capacity(100).time_to_live(ttl(300)).build(),
                any_group: AtomicBool::new(any_group),
                queue,
            };
            (st, rx)
        }

        /// May the bot work in this chat? The main group always; any group in `/kkk` mode.
        pub fn allows_chat(&self, chat: i64) -> bool {
            chat == self.cfg.group_chat_id || self.any_group.load(Ordering::Relaxed)
        }

        pub fn set_any_group(&self, on: bool) {
            self.any_group.store(on, Ordering::Relaxed);
        }

        pub fn use_rich(&self) -> bool {
            self.cfg.ai_rich_messages
        }

        /// Queue a message for the batched writer (never blocks, never fails the pipeline).
        pub fn store(&self, m: NewMessage) {
            if self.queue.send(m).is_err() {
                tracing::debug!("message queue closed (shutting down)");
            }
        }

        /// Record/refresh a user, at most once per 10 minutes unless their name changed.
        pub async fn see_user(&self, u: &User) {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (&u.username, &u.first_name, &u.last_name, u.is_bot).hash(&mut h);
            let key = (u.id, h.finish());
            if self.seen.get(&key).await.is_some() {
                return;
            }
            match db::users::upsert(
                &self.db,
                u.id,
                u.username.as_deref(),
                &u.first_name,
                u.last_name.as_deref(),
                u.is_bot,
            )
            .await
            {
                Ok(()) => self.seen.insert(key, ()).await,
                Err(e) => tracing::warn!(error = %e, "saving user failed"),
            }
        }

        /// Telegram administrators (cached). On API failure returns an empty set without caching.
        pub async fn tg_admins(&self, chat: i64) -> Arc<TgAdmins> {
            if let Some(a) = self.admins.get(&chat).await {
                return a;
            }
            match self.tg.get_chat_administrators(chat).await {
                Ok(list) => {
                    let a = Arc::new(TgAdmins {
                        ids: list.iter().map(|m| m.user.id).collect(),
                        creator: list.iter().find(|m| m.status == "creator").map(|m| m.user.id),
                    });
                    self.admins.insert(chat, a.clone()).await;
                    a
                }
                Err(e) => {
                    tracing::debug!(chat, error = %e, "admin list unavailable");
                    Arc::new(TgAdmins::default())
                }
            }
        }

        pub async fn forget_tg_admins(&self, chat: i64) {
            self.admins.invalidate(&chat).await;
        }

        /// Effective role. Owner and sudo come from the environment; everyone else from the database.
        /// If `OWNER_ID` is not set, the Telegram group creator is the owner.
        pub async fn role_of(&self, chat: i64, user: i64) -> Role {
            if self.cfg.owner_id != 0 && user == self.cfg.owner_id {
                return Role::Owner;
            }
            if self.cfg.sudo_ids.contains(&user) {
                return Role::Sudo;
            }
            if self.cfg.owner_id == 0 && chat < 0 && self.tg_admins(chat).await.creator == Some(user) {
                return Role::Owner;
            }
            if let Some(r) = self.roles.get(&(chat, user)).await {
                return r;
            }
            match db::roles::get(&self.db, chat, user).await {
                Ok(r) => {
                    self.roles.insert((chat, user), r).await;
                    r
                }
                Err(e) => {
                    tracing::warn!(error = %e, "role lookup failed; treating as a normal user");
                    Role::User
                }
            }
        }

        pub async fn forget_role(&self, chat: i64, user: i64) {
            self.roles.invalidate(&(chat, user)).await;
        }

        pub async fn settings(&self, chat: i64) -> anyhow::Result<Settings> {
            if let Some(s) = self.settings.get(&chat).await {
                return Ok(s);
            }
            let s = db::settings::get(&self.db, chat).await?;
            self.settings.insert(chat, s.clone()).await;
            Ok(s)
        }

        pub async fn forget_settings(&self, chat: i64) {
            self.settings.invalidate(&chat).await;
        }
    }
}

// ---------------------------------------------------------------------------
// health
// ---------------------------------------------------------------------------
mod health {
    //! `GET /health` for the Railway healthcheck.

    use axum::{routing::get, Router};
    use tokio::sync::watch;

    pub async fn serve(port: u16, mut shutdown: watch::Receiver<bool>) -> anyhow::Result<()> {
        let app = Router::new().route("/health", get(|| async { "ok" })).route("/", get(|| async { "ok" }));
        let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
        tracing::info!(port, "health endpoint listening");
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown.wait_for(|v| *v).await;
            })
            .await?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// scheduler
// ---------------------------------------------------------------------------
mod scheduler {
    //! Periodic jobs: group lock / auto-lock sync (every 30 s), expired restrains,
    //! message retention (hourly) and idle AI-chat cleanup.

    use crate::{commands::locks, db, state::AppState};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::watch;

    pub async fn run(st: Arc<AppState>, mut shutdown: watch::Receiver<bool>) {
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut n: u64 = 0;
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                _ = shutdown.wait_for(|v| *v) => return,
            }
            // Keep each job isolated: one failure must not stop the others.
            sync_locks(&st).await;
            match db::restrictions::purge_expired(&st.db).await {
                Ok(0) => {}
                Ok(k) => tracing::debug!(removed = k, "expired restrains purged"),
                Err(e) => tracing::warn!(error = %e, "restrain purge failed"),
            }
            if n % 120 == 0 {
                match db::messages::purge_older_than(&st.db, st.cfg.retention_days).await {
                    Ok(k) => tracing::info!(removed = k, days = st.cfg.retention_days, "old messages purged"),
                    Err(e) => tracing::warn!(error = %e, "message purge failed"),
                }
                if let Err(e) = db::usage::purge_old(&st.db).await {
                    tracing::warn!(error = %e, "usage purge failed");
                }
            }
            crate::captcha::sweep(&st).await;
            st.ai.provider.cleanup_idle().await;
            n = n.wrapping_add(1);
        }
    }

    async fn sync_locks(st: &AppState) {
        let chats = match db::settings::sync_chats(&st.db).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "listing chats for lock sync failed");
                return;
            }
        };
        for chat in chats.into_iter().filter(|c| st.allows_chat(*c)) {
            if let Err(e) = locks::sync_group_perms(st, chat).await {
                tracing::warn!(chat, error = %e, "lock sync failed");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// message writer
// ---------------------------------------------------------------------------

/// Write queued messages in batches (every second or 200 items).
async fn message_writer(pool: sqlx::PgPool, mut rx: tokio::sync::mpsc::UnboundedReceiver<db::messages::NewMessage>) {
    let mut buf = Vec::with_capacity(200);
    loop {
        let open = match tokio::time::timeout(Duration::from_secs(1), rx.recv()).await {
            Ok(Some(m)) => {
                buf.push(m);
                true
            }
            Ok(None) => false, // all senders gone: flush and stop
            Err(_) => true,
        };
        while buf.len() < 200 {
            match rx.try_recv() {
                Ok(m) => buf.push(m),
                Err(_) => break,
            }
        }
        if !buf.is_empty() && (buf.len() >= 200 || !open || rx.is_empty()) {
            if let Err(e) = db::messages::insert_batch(&pool, &buf).await {
                tracing::warn!(error = %e, count = buf.len(), "storing messages failed");
            }
            buf.clear();
        }
        if !open {
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warden=info,warn")),
        )
        .init();

    let cfg = config::Config::from_env().context("invalid configuration")?;
    tracing::info!(?cfg, "starting warden {}", env!("CARGO_PKG_VERSION"));

    let pool = db::connect(&cfg.database_url).await?;
    let tg = tg::client::Tg::new(&cfg.bot_token)?;

    // Telegram may be briefly unreachable at boot: retry a few times before giving up.
    let me = {
        let mut attempt = 0u32;
        loop {
            match tg.get_me().await {
                Ok(m) => break m,
                Err(e) if attempt < 6 => {
                    attempt += 1;
                    tracing::warn!(error = %e, attempt, "getMe failed, retrying");
                    tokio::time::sleep(Duration::from_secs(2u64.pow(attempt.min(5)))).await;
                }
                Err(e) => return Err(anyhow::anyhow!("getMe failed: {e}")),
            }
        }
    };
    let bot_username = me.username.clone().unwrap_or_default();
    tracing::info!(bot_id = me.id, %bot_username, "connected to Telegram");
    // Long polling cannot be combined with a webhook.
    if let Err(e) = tg.delete_webhook().await {
        tracing::warn!(error = %e, "deleteWebhook failed");
    }

    // The bot's own messages are stored in the history, so it needs a users row.
    db::users::upsert(&pool, me.id, me.username.as_deref(), "Warden", None, true).await?;
    // Seed owner and sudo roles for the main group (does not override existing roles).
    if cfg.owner_id != 0 {
        db::roles::seed(&pool, cfg.group_chat_id, cfg.owner_id, perms::Role::Owner).await?;
    }
    for id in &cfg.sudo_ids {
        db::roles::seed(&pool, cfg.group_chat_id, *id, perms::Role::Sudo).await?;
    }
    let any_group = db::flags::get_bool(&pool, "any_group").await.unwrap_or(false);

    let provider = ai::client::QwenProvider::new(
        &cfg.qwen_base_url,
        &cfg.qwen_model,
        cfg.qwen_keys.clone(),
        cfg.ai_cleanup,
        Duration::from_secs(cfg.ai_cleanup_idle_secs),
    )?;
    // Settings changed from /panel survive restarts.
    if let Ok(Some(m)) = db::kv::get(&pool, panel::MODEL_KEY).await {
        ai::provider::LlmProvider::set_model(&provider, &m);
    }
    if let Ok(Some(extra)) = db::kv::get(&pool, panel::KEYS_KEY).await {
        for k in extra.lines().map(str::trim).filter(|k| !k.is_empty()) {
            ai::provider::LlmProvider::add_key(&provider, k);
        }
    }
    let ai = ai::AiService::new(Arc::new(provider));

    let port = cfg.port;
    let (st, rx) = state::AppState::new(cfg, pool.clone(), tg, ai, me.id, bot_username, any_group);
    let st = Arc::new(st);

    let (stop_tx, stop_rx) = watch::channel(false);
    let writer = tokio::spawn(message_writer(pool.clone(), rx));
    let sched = tokio::spawn(scheduler::run(st.clone(), stop_rx.clone()));
    let health = tokio::spawn(health::serve(port, stop_rx.clone()));
    tokio::spawn(async move {
        wait_for_signal().await;
        tracing::info!("shutdown requested");
        let _ = stop_tx.send(true);
    });

    poll(st.clone(), stop_rx).await;

    // Graceful shutdown: stop the jobs, flush queued messages, close the pool.
    let _ = sched.await;
    if let Ok(Err(e)) = health.await {
        tracing::warn!(error = %e, "health server stopped with an error");
    }
    drop(st); // closes the message queue once the last handler finishes
    let _ = tokio::time::timeout(Duration::from_secs(10), writer).await;
    pool.close().await;
    tracing::info!("bye");
    Ok(())
}

/// Long-polling loop. Handlers run concurrently (an AI answer must not block the
/// polling loop, and "stop generating" arrives while an answer is still streaming).
async fn poll(st: Arc<state::AppState>, mut stop: watch::Receiver<bool>) {
    let limit = Arc::new(Semaphore::new(128));
    let mut offset = 0i64;
    let mut failures = 0u32;
    loop {
        let res = tokio::select! {
            _ = stop.wait_for(|v| *v) => break,
            r = st.tg.get_updates(offset, 30) => r,
        };
        match res {
            Ok(updates) => {
                failures = 0;
                for up in updates {
                    offset = offset.max(up.update_id + 1);
                    let Ok(permit) = limit.clone().acquire_owned().await else { return };
                    let st = st.clone();
                    tokio::spawn(async move {
                        handlers::pipeline::handle_update(st, up).await;
                        drop(permit);
                    });
                }
            }
            Err(e) => {
                failures = failures.saturating_add(1);
                let wait = if e.is_conflict() {
                    tracing::error!("409 Conflict: another instance is polling with this token (keep replicas at 1)");
                    Duration::from_secs(10)
                } else {
                    tracing::warn!(error = %e, failures, "getUpdates failed");
                    Duration::from_secs(u64::from(failures.min(6)) * 2)
                };
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = stop.wait_for(|v| *v) => break,
                }
            }
        }
    }
    tracing::info!("polling stopped");
}
