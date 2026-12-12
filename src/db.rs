//! Database layer (PostgreSQL via sqlx, runtime-checked queries).

use anyhow::{Context, Result};
use sqlx::postgres::{PgPool, PgPoolOptions};
use std::time::Duration;

pub async fn connect(url: &str) -> Result<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .acquire_timeout(Duration::from_secs(15))
        .connect(url)
        .await
        .context("connecting to PostgreSQL")?;
    sqlx::migrate!("./migrations").run(&pool).await.context("running migrations")?;
    Ok(pool)
}

#[cfg(test)]
pub mod testutil {
    use super::*;

    /// Connects to `TEST_DATABASE_URL` (fresh schema per call). Returns `None`
    /// (test is skipped) when the variable is not set.
    pub async fn pool() -> Option<PgPool> {
        let url = std::env::var("TEST_DATABASE_URL").ok()?;
        let pool = PgPoolOptions::new().max_connections(4).connect(&url).await.ok()?;
        sqlx::query("DROP SCHEMA public CASCADE").execute(&pool).await.ok()?;
        sqlx::query("CREATE SCHEMA public").execute(&pool).await.ok()?;
        sqlx::migrate!("./migrations").run(&pool).await.ok()?;
        Some(pool)
    }

    /// Serialises DB tests (they share one schema).
    pub async fn lock() -> tokio::sync::MutexGuard<'static, ()> {
        static L: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        L.lock().await
    }
}

// ---------------------------------------------------------------------------
// db::messages
// ---------------------------------------------------------------------------
pub mod messages {
    use anyhow::Result;
    use chrono::{DateTime, Utc};
    use sqlx::PgPool;

    #[derive(Debug, Clone)]
    pub struct NewMessage {
        pub chat_id: i64,
        pub message_id: i64,
        pub user_id: i64,
        pub reply_to: Option<i64>,
        pub text: Option<String>,
        pub sent_at: DateTime<Utc>,
    }

    #[derive(Debug, Clone)]
    pub struct StoredMessage {
        #[allow(dead_code)]
        pub message_id: i64,
        pub user_id: i64,
        pub name: String,
        pub text: String,
        pub sent_at: DateTime<Utc>,
    }

    /// Batched insert (single round trip). Re-inserting an existing message only refreshes its text.
    pub async fn insert_batch(pool: &PgPool, items: &[NewMessage]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let chat: Vec<i64> = items.iter().map(|m| m.chat_id).collect();
        let mid: Vec<i64> = items.iter().map(|m| m.message_id).collect();
        let uid: Vec<i64> = items.iter().map(|m| m.user_id).collect();
        let reply: Vec<Option<i64>> = items.iter().map(|m| m.reply_to).collect();
        let text: Vec<Option<String>> = items.iter().map(|m| m.text.clone()).collect();
        let at: Vec<DateTime<Utc>> = items.iter().map(|m| m.sent_at).collect();
        sqlx::query(
            "INSERT INTO messages (chat_id, message_id, user_id, reply_to, text, sent_at)
         SELECT * FROM UNNEST($1::bigint[], $2::bigint[], $3::bigint[], $4::bigint[], $5::text[], $6::timestamptz[])
         ON CONFLICT (chat_id, message_id) DO UPDATE SET text = EXCLUDED.text",
        )
        .bind(chat)
        .bind(mid)
        .bind(uid)
        .bind(reply)
        .bind(text)
        .bind(at)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn update_text(pool: &PgPool, chat_id: i64, message_id: i64, text: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE messages SET text = $3 WHERE chat_id = $1 AND message_id = $2")
            .bind(chat_id)
            .bind(message_id)
            .bind(text)
            .execute(pool)
            .await?;
        Ok(())
    }

    type RecentRow = (i64, i64, Option<String>, Option<String>, String, DateTime<Utc>);

    /// Most recent text messages (oldest first), with author names.
    pub async fn recent(pool: &PgPool, chat_id: i64, before_message_id: i64, limit: i64) -> Result<Vec<StoredMessage>> {
        let rows: Vec<RecentRow> = sqlx::query_as(
            "SELECT m.message_id, m.user_id, u.first_name, u.username, m.text, m.sent_at
         FROM messages m LEFT JOIN users u ON u.user_id = m.user_id
         WHERE m.chat_id = $1 AND m.message_id < $2 AND m.text IS NOT NULL AND m.text <> ''
         ORDER BY m.message_id DESC LIMIT $3",
        )
        .bind(chat_id)
        .bind(before_message_id)
        .bind(limit)
        .fetch_all(pool)
        .await?;
        let mut out: Vec<StoredMessage> = rows
            .into_iter()
            .map(|(message_id, user_id, first, username, text, sent_at)| StoredMessage {
                message_id,
                user_id,
                name: first
                    .filter(|f| !f.trim().is_empty())
                    .or_else(|| username.map(|u| format!("@{u}")))
                    .unwrap_or_else(|| user_id.to_string()),
                text,
                sent_at,
            })
            .collect();
        out.reverse();
        Ok(out)
    }

    /// Ids of a user's messages newer than `since` (candidates for bulk deletion).
    pub async fn user_message_ids_since(
        pool: &PgPool,
        chat_id: i64,
        user_id: i64,
        since: DateTime<Utc>,
    ) -> Result<Vec<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT message_id FROM messages WHERE chat_id = $1 AND user_id = $2 AND sent_at > $3 ORDER BY message_id",
        )
        .bind(chat_id)
        .bind(user_id)
        .bind(since)
        .fetch_all(pool)
        .await?)
    }

    pub async fn delete_ids(pool: &PgPool, chat_id: i64, ids: &[i64]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        sqlx::query("DELETE FROM messages WHERE chat_id = $1 AND message_id = ANY($2)")
            .bind(chat_id)
            .bind(ids)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn purge_older_than(pool: &PgPool, days: i64) -> Result<u64> {
        Ok(sqlx::query("DELETE FROM messages WHERE sent_at < now() - make_interval(days => $1::int)")
            .bind(days)
            .execute(pool)
            .await?
            .rows_affected())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::db::{testutil, users};

        fn msg(id: i64, uid: i64, text: &str, age_h: i64) -> NewMessage {
            NewMessage {
                chat_id: 1,
                message_id: id,
                user_id: uid,
                reply_to: None,
                text: Some(text.into()),
                sent_at: Utc::now() - chrono::Duration::hours(age_h),
            }
        }

        #[tokio::test]
        async fn store_and_query() {
            let _g = testutil::lock().await;
            let Some(pool) = testutil::pool().await else { return };
            users::upsert(&pool, 7, Some("seven"), "Seven", None, false).await.unwrap();
            insert_batch(&pool, &[msg(1, 7, "a", 100), msg(2, 7, "b", 1), msg(3, 8, "c", 1)]).await.unwrap();
            insert_batch(&pool, &[msg(2, 7, "b2", 1)]).await.unwrap(); // upsert
            let r = recent(&pool, 1, 100, 10).await.unwrap();
            assert_eq!(r.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), vec!["a", "b2", "c"]);
            assert_eq!(r[0].name, "Seven");
            assert_eq!(r[2].name, "8");
            let r = recent(&pool, 1, 3, 1).await.unwrap();
            assert_eq!(r.len(), 1);
            assert_eq!(r[0].message_id, 2);
            update_text(&pool, 1, 3, Some("edited")).await.unwrap();
            let ids = user_message_ids_since(&pool, 1, 7, Utc::now() - chrono::Duration::hours(48)).await.unwrap();
            assert_eq!(ids, vec![2]); // message 1 is older than the window
            delete_ids(&pool, 1, &[2]).await.unwrap();
            assert_eq!(purge_older_than(&pool, 30).await.unwrap(), 0);
            insert_batch(&pool, &[msg(9, 7, "old", 24 * 40)]).await.unwrap();
            assert_eq!(purge_older_than(&pool, 30).await.unwrap(), 1);
        }
    }
}

// ---------------------------------------------------------------------------
// db::restrictions
// ---------------------------------------------------------------------------
pub mod restrictions {
    use crate::parser::LockType;
    use anyhow::Result;
    use chrono::{DateTime, Utc};
    use sqlx::PgPool;

    pub async fn upsert(
        pool: &PgPool,
        chat_id: i64,
        user_id: i64,
        ty: LockType,
        until: Option<DateTime<Utc>>,
        by: i64,
    ) -> Result<()> {
        sqlx::query(
        "INSERT INTO restrictions (chat_id, user_id, type, until, set_by) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (chat_id, user_id, type) DO UPDATE SET until = EXCLUDED.until, set_by = EXCLUDED.set_by, created_at = now()",
    )
    .bind(chat_id)
    .bind(user_id)
    .bind(ty.key())
    .bind(until)
    .bind(by)
    .execute(pool)
    .await?;
        Ok(())
    }

    /// Remove one type, or every restriction of the user when `ty` is `None`.
    pub async fn remove(pool: &PgPool, chat_id: i64, user_id: i64, ty: Option<LockType>) -> Result<u64> {
        let res = match ty {
            Some(t) => {
                sqlx::query("DELETE FROM restrictions WHERE chat_id = $1 AND user_id = $2 AND type = $3")
                    .bind(chat_id)
                    .bind(user_id)
                    .bind(t.key())
                    .execute(pool)
                    .await?
            }
            None => {
                sqlx::query("DELETE FROM restrictions WHERE chat_id = $1 AND user_id = $2")
                    .bind(chat_id)
                    .bind(user_id)
                    .execute(pool)
                    .await?
            }
        };
        Ok(res.rows_affected())
    }

    /// Active (not expired) restrictions of a user.
    pub async fn active(pool: &PgPool, chat_id: i64, user_id: i64) -> Result<Vec<(LockType, Option<DateTime<Utc>>)>> {
        let rows: Vec<(String, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT type, until FROM restrictions
         WHERE chat_id = $1 AND user_id = $2 AND (until IS NULL OR until > now()) ORDER BY type",
        )
        .bind(chat_id)
        .bind(user_id)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().filter_map(|(k, u)| LockType::from_key(&k).map(|t| (t, u))).collect())
    }

    /// Every active restriction in a chat: (user_id, type, until).
    pub async fn list_chat(pool: &PgPool, chat_id: i64) -> Result<Vec<(i64, LockType, Option<DateTime<Utc>>)>> {
        let rows: Vec<(i64, String, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT user_id, type, until FROM restrictions
         WHERE chat_id = $1 AND (until IS NULL OR until > now()) ORDER BY user_id, type LIMIT 200",
        )
        .bind(chat_id)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().filter_map(|(u, k, t)| LockType::from_key(&k).map(|ty| (u, ty, t))).collect())
    }

    pub async fn purge_expired(pool: &PgPool) -> Result<u64> {
        Ok(sqlx::query("DELETE FROM restrictions WHERE until IS NOT NULL AND until <= now()")
            .execute(pool)
            .await?
            .rows_affected())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::db::testutil;

        #[tokio::test]
        async fn restriction_lifecycle() {
            let _g = testutil::lock().await;
            let Some(pool) = testutil::pool().await else { return };
            let soon = Utc::now() + chrono::Duration::hours(2);
            let past = Utc::now() - chrono::Duration::hours(1);
            upsert(&pool, 1, 2, LockType::Gif, Some(soon), 9).await.unwrap();
            upsert(&pool, 1, 2, LockType::Sticker, None, 9).await.unwrap();
            upsert(&pool, 1, 2, LockType::Link, Some(past), 9).await.unwrap();
            let a = active(&pool, 1, 2).await.unwrap();
            assert_eq!(a.iter().map(|x| x.0).collect::<Vec<_>>(), vec![LockType::Gif, LockType::Sticker]);
            assert_eq!(purge_expired(&pool).await.unwrap(), 1);
            assert_eq!(remove(&pool, 1, 2, Some(LockType::Gif)).await.unwrap(), 1);
            assert_eq!(remove(&pool, 1, 2, None).await.unwrap(), 1);
            assert!(active(&pool, 1, 2).await.unwrap().is_empty());
        }
    }
}

// ---------------------------------------------------------------------------
// db::roles
// ---------------------------------------------------------------------------
pub mod roles {
    use crate::perms::Role;
    use anyhow::Result;
    use sqlx::PgPool;

    pub async fn get(pool: &PgPool, chat_id: i64, user_id: i64) -> Result<Role> {
        let v: Option<i16> = sqlx::query_scalar("SELECT role FROM roles WHERE chat_id = $1 AND user_id = $2")
            .bind(chat_id)
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
        Ok(v.map(Role::from_i16).unwrap_or(Role::User))
    }

    pub async fn set(pool: &PgPool, chat_id: i64, user_id: i64, role: Role, by: i64) -> Result<()> {
        if role == Role::User {
            return remove(pool, chat_id, user_id).await;
        }
        sqlx::query(
        "INSERT INTO roles (chat_id, user_id, role, set_by) VALUES ($1, $2, $3, $4)
         ON CONFLICT (chat_id, user_id) DO UPDATE SET role = EXCLUDED.role, set_by = EXCLUDED.set_by, updated_at = now()",
    )
    .bind(chat_id)
    .bind(user_id)
    .bind(role.as_i16())
    .bind(by)
    .execute(pool)
    .await?;
        Ok(())
    }

    pub async fn remove(pool: &PgPool, chat_id: i64, user_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM roles WHERE chat_id = $1 AND user_id = $2")
            .bind(chat_id)
            .bind(user_id)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Insert a role only if the user has none yet (startup seeding).
    pub async fn seed(pool: &PgPool, chat_id: i64, user_id: i64, role: Role) -> Result<()> {
        sqlx::query("INSERT INTO roles (chat_id, user_id, role) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
            .bind(chat_id)
            .bind(user_id)
            .bind(role.as_i16())
            .execute(pool)
            .await?;
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::db::testutil;

        #[tokio::test]
        async fn role_lifecycle() {
            let _g = testutil::lock().await;
            let Some(pool) = testutil::pool().await else { return };
            assert_eq!(get(&pool, 1, 2).await.unwrap(), Role::User);
            set(&pool, 1, 2, Role::Admin, 9).await.unwrap();
            assert_eq!(get(&pool, 1, 2).await.unwrap(), Role::Admin);
            assert_eq!(get(&pool, 5, 2).await.unwrap(), Role::User); // per chat
            seed(&pool, 1, 2, Role::Sudo).await.unwrap(); // does not override
            assert_eq!(get(&pool, 1, 2).await.unwrap(), Role::Admin);
            set(&pool, 1, 2, Role::User, 9).await.unwrap();
            assert_eq!(get(&pool, 1, 2).await.unwrap(), Role::User);
            seed(&pool, 1, 3, Role::Sudo).await.unwrap();
            assert_eq!(get(&pool, 1, 3).await.unwrap(), Role::Sudo);
        }
    }
}

// ---------------------------------------------------------------------------
// db::settings
// ---------------------------------------------------------------------------
pub mod settings {
    use crate::parser::LockType;
    use anyhow::Result;
    use serde_json::Value;
    use sqlx::PgPool;

    #[derive(Debug, Clone)]
    pub struct Settings {
        pub locked_types: Vec<LockType>,
        pub group_locked: bool,
        pub warn_limit: Option<i32>,
        pub warn_action: Option<String>,
        pub autolock_on: bool,
        /// Minutes since midnight (Asia/Tehran).
        pub autolock_start: u16,
        pub autolock_end: u16,
        /// Group send-permissions are currently closed by the bot.
        pub perms_closed: bool,
        pub saved_permissions: Option<Value>,
    }

    type Row = (Vec<String>, bool, Option<i32>, Option<String>, bool, i16, i16, bool, Option<Value>);

    const COLS: &str = "locked_types, group_locked, warn_limit, warn_action, autolock_on, autolock_start, autolock_end, perms_closed, saved_permissions";

    fn from_row(r: Row) -> Settings {
        Settings {
            locked_types: r.0.iter().filter_map(|k| LockType::from_key(k)).collect(),
            group_locked: r.1,
            warn_limit: r.2,
            warn_action: r.3,
            autolock_on: r.4,
            autolock_start: r.5.clamp(0, 1439) as u16,
            autolock_end: r.6.clamp(0, 1439) as u16,
            perms_closed: r.7,
            saved_permissions: r.8,
        }
    }

    pub async fn get(pool: &PgPool, chat_id: i64) -> Result<Settings> {
        sqlx::query("INSERT INTO settings (chat_id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(chat_id)
            .execute(pool)
            .await?;
        let row: Row = sqlx::query_as(&format!("SELECT {COLS} FROM settings WHERE chat_id = $1"))
            .bind(chat_id)
            .fetch_one(pool)
            .await?;
        Ok(from_row(row))
    }

    pub async fn set_lock(pool: &PgPool, chat_id: i64, ty: LockType, on: bool) -> Result<()> {
        get(pool, chat_id).await?;
        let q = if on {
            "UPDATE settings SET locked_types = (SELECT ARRAY(SELECT DISTINCT x FROM unnest(array_append(locked_types, $2)) x ORDER BY x)) WHERE chat_id = $1"
        } else {
            "UPDATE settings SET locked_types = array_remove(locked_types, $2) WHERE chat_id = $1"
        };
        sqlx::query(q).bind(chat_id).bind(ty.key()).execute(pool).await?;
        Ok(())
    }

    pub async fn set_group_locked(pool: &PgPool, chat_id: i64, on: bool) -> Result<()> {
        get(pool, chat_id).await?;
        sqlx::query("UPDATE settings SET group_locked = $2 WHERE chat_id = $1")
            .bind(chat_id)
            .bind(on)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// `window = None` keeps the stored window.
    pub async fn set_autolock(pool: &PgPool, chat_id: i64, on: bool, window: Option<(u16, u16)>) -> Result<()> {
        get(pool, chat_id).await?;
        match window {
            Some((s, e)) => {
                sqlx::query(
                    "UPDATE settings SET autolock_on = $2, autolock_start = $3, autolock_end = $4 WHERE chat_id = $1",
                )
                .bind(chat_id)
                .bind(on)
                .bind(s as i16)
                .bind(e as i16)
                .execute(pool)
                .await?
            }
            None => {
                sqlx::query("UPDATE settings SET autolock_on = $2 WHERE chat_id = $1")
                    .bind(chat_id)
                    .bind(on)
                    .execute(pool)
                    .await?
            }
        };
        Ok(())
    }

    pub async fn set_perms_state(pool: &PgPool, chat_id: i64, closed: bool, saved: Option<&Value>) -> Result<()> {
        get(pool, chat_id).await?;
        sqlx::query("UPDATE settings SET perms_closed = $2, saved_permissions = $3 WHERE chat_id = $1")
            .bind(chat_id)
            .bind(closed)
            .bind(saved)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Chats whose group permissions the scheduler may need to change.
    pub async fn sync_chats(pool: &PgPool) -> Result<Vec<i64>> {
        Ok(sqlx::query_scalar("SELECT chat_id FROM settings WHERE autolock_on OR perms_closed OR group_locked")
            .fetch_all(pool)
            .await?)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::db::testutil;

        #[tokio::test]
        async fn settings_flow() {
            let _g = testutil::lock().await;
            let Some(pool) = testutil::pool().await else { return };
            let s = get(&pool, 1).await.unwrap();
            assert!(s.locked_types.is_empty() && !s.group_locked && !s.autolock_on);
            assert_eq!((s.autolock_start, s.autolock_end), (22 * 60 + 30, 7 * 60 + 30));
            set_lock(&pool, 1, LockType::Link, true).await.unwrap();
            set_lock(&pool, 1, LockType::Gif, true).await.unwrap();
            set_lock(&pool, 1, LockType::Link, true).await.unwrap(); // idempotent
            assert_eq!(get(&pool, 1).await.unwrap().locked_types, vec![LockType::Gif, LockType::Link]);
            set_lock(&pool, 1, LockType::Gif, false).await.unwrap();
            assert_eq!(get(&pool, 1).await.unwrap().locked_types, vec![LockType::Link]);
            set_group_locked(&pool, 1, true).await.unwrap();
            set_autolock(&pool, 1, true, Some((23 * 60, 6 * 60))).await.unwrap();
            let s = get(&pool, 1).await.unwrap();
            assert!(s.group_locked && s.autolock_on);
            assert_eq!((s.autolock_start, s.autolock_end), (1380, 360));
            set_autolock(&pool, 1, false, None).await.unwrap();
            assert_eq!(get(&pool, 1).await.unwrap().autolock_start, 1380);
            let perms = serde_json::json!({"can_send_messages": true});
            set_perms_state(&pool, 1, true, Some(&perms)).await.unwrap();
            let s = get(&pool, 1).await.unwrap();
            assert!(s.perms_closed);
            assert_eq!(s.saved_permissions, Some(perms));
        }
    }
}

// ---------------------------------------------------------------------------
// db::users
// ---------------------------------------------------------------------------
pub mod users {
    use anyhow::Result;
    use sqlx::PgPool;

    #[derive(Debug, Clone)]
    pub struct UserRow {
        pub user_id: i64,
        pub username: Option<String>,
        pub first_name: String,
    }

    impl UserRow {
        pub fn display(&self) -> String {
            if self.first_name.trim().is_empty() {
                self.username.as_ref().map(|u| format!("@{u}")).unwrap_or_else(|| self.user_id.to_string())
            } else {
                self.first_name.clone()
            }
        }
    }

    pub async fn upsert(
        pool: &PgPool,
        user_id: i64,
        username: Option<&str>,
        first_name: &str,
        last_name: Option<&str>,
        is_bot: bool,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO users (user_id, username, first_name, last_name, is_bot)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (user_id) DO UPDATE SET
            username = EXCLUDED.username,
            first_name = EXCLUDED.first_name,
            last_name = EXCLUDED.last_name,
            is_bot = EXCLUDED.is_bot,
            last_seen = now()",
        )
        .bind(user_id)
        .bind(username.map(str::to_ascii_lowercase))
        .bind(first_name)
        .bind(last_name)
        .bind(is_bot)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// `username` must already be lower-case and without `@`.
    pub async fn find_by_username(pool: &PgPool, username: &str) -> Result<Option<UserRow>> {
        let row: Option<(i64, Option<String>, String)> = sqlx::query_as(
        "SELECT user_id, username, first_name FROM users WHERE lower(username) = $1 ORDER BY last_seen DESC LIMIT 1",
    )
    .bind(username)
    .fetch_optional(pool)
    .await?;
        Ok(row.map(|(user_id, username, first_name)| UserRow { user_id, username, first_name }))
    }

    pub async fn get(pool: &PgPool, user_id: i64) -> Result<Option<UserRow>> {
        let row: Option<(i64, Option<String>, String)> =
            sqlx::query_as("SELECT user_id, username, first_name FROM users WHERE user_id = $1")
                .bind(user_id)
                .fetch_optional(pool)
                .await?;
        Ok(row.map(|(user_id, username, first_name)| UserRow { user_id, username, first_name }))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::db::testutil;

        #[tokio::test]
        async fn upsert_and_lookup() {
            let _g = testutil::lock().await;
            let Some(pool) = testutil::pool().await else { return };
            upsert(&pool, 10, Some("Ali_Test"), "Ali", None, false).await.unwrap();
            let u = find_by_username(&pool, "ali_test").await.unwrap().unwrap();
            assert_eq!(u.user_id, 10);
            upsert(&pool, 10, Some("new_name"), "Ali2", None, false).await.unwrap();
            assert!(find_by_username(&pool, "ali_test").await.unwrap().is_none());
            assert_eq!(get(&pool, 10).await.unwrap().unwrap().display(), "Ali2");
            assert!(get(&pool, 11).await.unwrap().is_none());
        }
    }
}

// ---------------------------------------------------------------------------
// db::warns
// ---------------------------------------------------------------------------
pub mod warns {
    use anyhow::Result;
    use sqlx::PgPool;

    /// Adds a warn and returns the new total.
    pub async fn add(pool: &PgPool, chat_id: i64, user_id: i64, reason: Option<&str>, by: i64) -> Result<i64> {
        sqlx::query("INSERT INTO warns (chat_id, user_id, reason, set_by) VALUES ($1, $2, $3, $4)")
            .bind(chat_id)
            .bind(user_id)
            .bind(reason)
            .bind(by)
            .execute(pool)
            .await?;
        count(pool, chat_id, user_id).await
    }

    pub async fn count(pool: &PgPool, chat_id: i64, user_id: i64) -> Result<i64> {
        Ok(sqlx::query_scalar("SELECT count(*) FROM warns WHERE chat_id = $1 AND user_id = $2")
            .bind(chat_id)
            .bind(user_id)
            .fetch_one(pool)
            .await?)
    }

    /// Removes the most recent warn. `None` when the user had none, else the remaining count.
    pub async fn remove_last(pool: &PgPool, chat_id: i64, user_id: i64) -> Result<Option<i64>> {
        let res = sqlx::query(
        "DELETE FROM warns WHERE id = (SELECT id FROM warns WHERE chat_id = $1 AND user_id = $2 ORDER BY id DESC LIMIT 1)",
    )
    .bind(chat_id)
    .bind(user_id)
    .execute(pool)
    .await?;
        if res.rows_affected() == 0 {
            return Ok(None);
        }
        Ok(Some(count(pool, chat_id, user_id).await?))
    }

    pub async fn reset(pool: &PgPool, chat_id: i64, user_id: i64) -> Result<u64> {
        Ok(sqlx::query("DELETE FROM warns WHERE chat_id = $1 AND user_id = $2")
            .bind(chat_id)
            .bind(user_id)
            .execute(pool)
            .await?
            .rows_affected())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::db::testutil;

        #[tokio::test]
        async fn warn_counting() {
            let _g = testutil::lock().await;
            let Some(pool) = testutil::pool().await else { return };
            assert_eq!(add(&pool, 1, 2, Some("spam"), 9).await.unwrap(), 1);
            assert_eq!(add(&pool, 1, 2, None, 9).await.unwrap(), 2);
            assert_eq!(add(&pool, 1, 3, None, 9).await.unwrap(), 1);
            assert_eq!(remove_last(&pool, 1, 2).await.unwrap(), Some(1));
            assert_eq!(remove_last(&pool, 1, 4).await.unwrap(), None);
            assert_eq!(reset(&pool, 1, 2).await.unwrap(), 1);
            assert_eq!(count(&pool, 1, 2).await.unwrap(), 0);
            assert_eq!(count(&pool, 1, 3).await.unwrap(), 1);
        }
    }
}

// ---------------------------------------------------------------------------
// db::flags
// ---------------------------------------------------------------------------
/// Global on/off switches stored in the `bot_flags` table.
pub mod flags {
    use anyhow::Result;
    use sqlx::PgPool;

    /// A missing flag is `false`.
    pub async fn get_bool(pool: &PgPool, key: &str) -> Result<bool> {
        let v: Option<String> =
            sqlx::query_scalar("SELECT value FROM bot_flags WHERE key = $1").bind(key).fetch_optional(pool).await?;
        Ok(v.is_some_and(|v| v == "true"))
    }

    pub async fn set_bool(pool: &PgPool, key: &str, on: bool) -> Result<()> {
        sqlx::query(
            "INSERT INTO bot_flags (key, value) VALUES ($1, $2)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now()",
        )
        .bind(key)
        .bind(if on { "true" } else { "false" })
        .execute(pool)
        .await?;
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::db::testutil;

        #[tokio::test]
        async fn flag_roundtrip() {
            let _g = testutil::lock().await;
            let Some(pool) = testutil::pool().await else { return };
            assert!(!get_bool(&pool, "any_group").await.unwrap());
            set_bool(&pool, "any_group", true).await.unwrap();
            assert!(get_bool(&pool, "any_group").await.unwrap());
            set_bool(&pool, "any_group", false).await.unwrap();
            assert!(!get_bool(&pool, "any_group").await.unwrap());
        }
    }
}

// ---------------------------------------------------------------------------
// db::kv  (text settings kept in `bot_flags`)
// ---------------------------------------------------------------------------
pub mod kv {
    use anyhow::Result;
    use sqlx::PgPool;

    pub async fn get(pool: &PgPool, key: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT value FROM bot_flags WHERE key = $1").bind(key).fetch_optional(pool).await?)
    }

    pub async fn set(pool: &PgPool, key: &str, value: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO bot_flags (key, value) VALUES ($1, $2)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now()",
        )
        .bind(key)
        .bind(value)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Missing or unparsable = `default`.
    pub async fn get_i64(pool: &PgPool, key: &str, default: i64) -> i64 {
        get(pool, key).await.ok().flatten().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::db::testutil;

        #[tokio::test]
        async fn text_roundtrip() {
            let _g = testutil::lock().await;
            let Some(pool) = testutil::pool().await else { return };
            assert_eq!(get(&pool, "m").await.unwrap(), None);
            set(&pool, "m", "qwen3.7-plus").await.unwrap();
            assert_eq!(get(&pool, "m").await.unwrap().as_deref(), Some("qwen3.7-plus"));
            set(&pool, "n", "42").await.unwrap();
            assert_eq!(get_i64(&pool, "n", 0).await, 42);
            assert_eq!(get_i64(&pool, "missing", 7).await, 7);
        }
    }
}

// ---------------------------------------------------------------------------
// db::usage  (daily AI usage)
// ---------------------------------------------------------------------------
pub mod usage {
    use anyhow::Result;
    use sqlx::PgPool;

    const TODAY: &str = "(now() AT TIME ZONE 'Asia/Tehran')::date";

    pub async fn today(pool: &PgPool, user_id: i64) -> Result<i64> {
        let q = format!("SELECT COALESCE(SUM(count), 0)::bigint FROM ai_usage WHERE user_id = $1 AND day = {TODAY}");
        Ok(sqlx::query_scalar(&q).bind(user_id).fetch_one(pool).await?)
    }

    /// Counts one request; returns today's new total.
    pub async fn add(pool: &PgPool, user_id: i64) -> Result<i64> {
        let q = format!(
            "INSERT INTO ai_usage (user_id, day, count) VALUES ($1, {TODAY}, 1)
             ON CONFLICT (user_id, day) DO UPDATE SET count = ai_usage.count + 1
             RETURNING count::bigint"
        );
        Ok(sqlx::query_scalar(&q).bind(user_id).fetch_one(pool).await?)
    }

    /// Resets today's counter of one user.
    pub async fn reset(pool: &PgPool, user_id: i64) -> Result<u64> {
        let q = format!("DELETE FROM ai_usage WHERE user_id = $1 AND day = {TODAY}");
        Ok(sqlx::query(&q).bind(user_id).execute(pool).await?.rows_affected())
    }

    /// Old days are useless; keep the table small.
    pub async fn purge_old(pool: &PgPool) -> Result<u64> {
        let q = format!("DELETE FROM ai_usage WHERE day < {TODAY} - 7");
        Ok(sqlx::query(&q).execute(pool).await?.rows_affected())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::db::testutil;

        #[tokio::test]
        async fn count_and_reset() {
            let _g = testutil::lock().await;
            let Some(pool) = testutil::pool().await else { return };
            assert_eq!(today(&pool, 5).await.unwrap(), 0);
            assert_eq!(add(&pool, 5).await.unwrap(), 1);
            assert_eq!(add(&pool, 5).await.unwrap(), 2);
            assert_eq!(add(&pool, 6).await.unwrap(), 1);
            assert_eq!(today(&pool, 5).await.unwrap(), 2);
            assert_eq!(reset(&pool, 5).await.unwrap(), 1);
            assert_eq!(today(&pool, 5).await.unwrap(), 0);
            assert_eq!(today(&pool, 6).await.unwrap(), 1);
            sqlx::query("INSERT INTO ai_usage VALUES (9, (now() AT TIME ZONE 'Asia/Tehran')::date - 30, 4)")
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(purge_old(&pool).await.unwrap(), 1);
        }
    }
}

// ---------------------------------------------------------------------------
// db::captcha
// ---------------------------------------------------------------------------
pub mod captcha {
    use anyhow::Result;
    use chrono::{DateTime, Utc};
    use sqlx::PgPool;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Pending {
        pub chat_id: i64,
        pub user_id: i64,
        pub message_id: i64,
        pub answer: i32,
    }

    /// Reserve the captcha slot of (chat, user). `false` = one is already pending.
    pub async fn claim(pool: &PgPool, chat_id: i64, user_id: i64, answer: i32, expires: DateTime<Utc>) -> Result<bool> {
        let r = sqlx::query(
            "INSERT INTO captchas (chat_id, user_id, answer, expires_at) VALUES ($1, $2, $3, $4)
             ON CONFLICT (chat_id, user_id) DO NOTHING",
        )
        .bind(chat_id)
        .bind(user_id)
        .bind(answer)
        .bind(expires)
        .execute(pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    pub async fn set_message(pool: &PgPool, chat_id: i64, user_id: i64, message_id: i64) -> Result<()> {
        sqlx::query("UPDATE captchas SET message_id = $3 WHERE chat_id = $1 AND user_id = $2")
            .bind(chat_id)
            .bind(user_id)
            .bind(message_id)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Removes and returns the pending captcha (each captcha can be answered once).
    pub async fn take(pool: &PgPool, chat_id: i64, user_id: i64) -> Result<Option<Pending>> {
        let row: Option<(i64, i64, i64, i32)> = sqlx::query_as(
            "DELETE FROM captchas WHERE chat_id = $1 AND user_id = $2
             RETURNING chat_id, user_id, message_id, answer",
        )
        .bind(chat_id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
        Ok(row.map(|(chat_id, user_id, message_id, answer)| Pending { chat_id, user_id, message_id, answer }))
    }

    /// Removes and returns every captcha whose time is up.
    pub async fn take_expired(pool: &PgPool) -> Result<Vec<Pending>> {
        let rows: Vec<(i64, i64, i64, i32)> = sqlx::query_as(
            "DELETE FROM captchas WHERE expires_at <= now() RETURNING chat_id, user_id, message_id, answer",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(chat_id, user_id, message_id, answer)| Pending { chat_id, user_id, message_id, answer })
            .collect())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::db::testutil;
        use chrono::Duration;

        #[tokio::test]
        async fn claim_take_expire() {
            let _g = testutil::lock().await;
            let Some(pool) = testutil::pool().await else { return };
            let later = Utc::now() + Duration::minutes(5);
            assert!(claim(&pool, 1, 2, 10, later).await.unwrap());
            assert!(!claim(&pool, 1, 2, 11, later).await.unwrap());
            set_message(&pool, 1, 2, 99).await.unwrap();
            let p = take(&pool, 1, 2).await.unwrap().unwrap();
            assert_eq!(p, Pending { chat_id: 1, user_id: 2, message_id: 99, answer: 10 });
            assert!(take(&pool, 1, 2).await.unwrap().is_none());

            assert!(claim(&pool, 1, 3, 4, Utc::now() - Duration::seconds(1)).await.unwrap());
            assert!(claim(&pool, 1, 4, 4, later).await.unwrap());
            let gone = take_expired(&pool).await.unwrap();
            assert_eq!(gone.len(), 1);
            assert_eq!(gone[0].user_id, 3);
            assert!(take(&pool, 1, 4).await.unwrap().is_some());
        }
    }
}

// ---------------------------------------------------------------------------
// db::reply_lists
// ---------------------------------------------------------------------------
pub mod reply_lists {
    use anyhow::Result;
    use sqlx::PgPool;

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct ReplyList {
        pub words: Vec<String>,
        pub enabled: bool,
    }

    pub async fn get(pool: &PgPool, user_id: i64) -> Result<ReplyList> {
        let row: Option<(Vec<String>, bool)> =
            sqlx::query_as("SELECT words, enabled FROM reply_lists WHERE user_id = $1")
                .bind(user_id)
                .fetch_optional(pool)
                .await?;
        Ok(row.map(|(words, enabled)| ReplyList { words, enabled }).unwrap_or_default())
    }

    /// Replaces the words (and turns the feature on).
    pub async fn set_words(pool: &PgPool, user_id: i64, words: &[String]) -> Result<()> {
        sqlx::query(
            "INSERT INTO reply_lists (user_id, words, enabled) VALUES ($1, $2, TRUE)
             ON CONFLICT (user_id) DO UPDATE SET words = EXCLUDED.words, enabled = TRUE, updated_at = now()",
        )
        .bind(user_id)
        .bind(words)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn set_enabled(pool: &PgPool, user_id: i64, on: bool) -> Result<()> {
        sqlx::query(
            "INSERT INTO reply_lists (user_id, enabled) VALUES ($1, $2)
             ON CONFLICT (user_id) DO UPDATE SET enabled = EXCLUDED.enabled, updated_at = now()",
        )
        .bind(user_id)
        .bind(on)
        .execute(pool)
        .await?;
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::db::testutil;

        #[tokio::test]
        async fn save_toggle() {
            let _g = testutil::lock().await;
            let Some(pool) = testutil::pool().await else { return };
            assert_eq!(get(&pool, 1).await.unwrap(), ReplyList::default());
            set_words(&pool, 1, &["الف".to_string(), "ب".to_string()]).await.unwrap();
            let l = get(&pool, 1).await.unwrap();
            assert_eq!(l.words, vec!["الف", "ب"]);
            assert!(l.enabled);
            set_enabled(&pool, 1, false).await.unwrap();
            assert!(!get(&pool, 1).await.unwrap().enabled);
            assert_eq!(get(&pool, 1).await.unwrap().words.len(), 2);
        }
    }
}
