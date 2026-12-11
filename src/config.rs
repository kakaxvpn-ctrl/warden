//! Configuration, read from environment variables only.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarnAction {
    Mute,
    Ban,
}

#[derive(Clone)]
pub struct Config {
    pub bot_token: String,
    pub database_url: String,
    pub owner_id: i64,
    /// The bot's creator: the only one who can use /kkk and AI analysis. Not a sudo by default.
    pub creator_id: i64,
    pub sudo_ids: BTreeSet<i64>,
    pub qwen_keys: Vec<String>,
    pub qwen_base_url: String,
    pub qwen_model: String,
    pub group_chat_id: i64,
    pub port: u16,
    pub warn_limit: i32,
    pub warn_action: WarnAction,
    /// Seconds a warn-triggered mute lasts (0 = until manually removed).
    pub warn_mute_secs: u64,
    pub ai_rate_per_min: u32,
    pub ai_history_messages: usize,
    pub ai_history_chars: usize,
    /// Send final AI answers as rich messages (falls back to plain text).
    pub ai_rich_messages: bool,
    pub ai_cleanup: bool,
    pub ai_cleanup_idle_secs: u64,
    pub retention_days: i64,
}

impl std::fmt::Debug for Config {
    // Never print secrets.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("owner_id", &self.owner_id)
            .field("sudo_ids", &self.sudo_ids)
            .field("group_chat_id", &self.group_chat_id)
            .field("qwen_keys", &format_args!("<{} keys>", self.qwen_keys.len()))
            .field("qwen_base_url", &self.qwen_base_url)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

fn parse_num<T: std::str::FromStr>(name: &str, v: &str) -> Result<T> {
    v.trim().parse::<T>().map_err(|_| anyhow!("{name} must be a number, got {v:?}"))
}

fn parse_bool(name: &str, v: &str) -> Result<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => bail!("{name} must be true/false, got {v:?}"),
    }
}

impl Config {
    pub fn from_env() -> Result<Config> {
        Config::from_lookup(|k| std::env::var(k).ok())
    }

    /// Build from any key lookup (used by tests).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Config> {
        let get = |k: &str| get(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let req = |k: &str| get(k).with_context(|| format!("missing required env var {k}"));

        let bot_token = req("BOT_TOKEN")?;
        if !bot_token.contains(':') {
            bail!("BOT_TOKEN does not look like a Telegram bot token");
        }
        let database_url = req("DATABASE_URL")?;
        // 0 = not set: the Telegram group creator is then the owner.
        let owner_id: i64 = get("OWNER_ID").map(|v| parse_num("OWNER_ID", &v)).transpose()?.unwrap_or(0);
        // 0 = nobody can use /kkk and AI analysis as the creator.
        let creator_id: i64 = get("CREATOR_ID").map(|v| parse_num("CREATOR_ID", &v)).transpose()?.unwrap_or(0);
        let group_chat_id: i64 = parse_num("GROUP_CHAT_ID", &req("GROUP_CHAT_ID")?)?;

        let mut sudo_ids = BTreeSet::new();
        if let Some(s) = get("SUDO_IDS") {
            for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                let id: i64 = parse_num("SUDO_IDS", part)?;
                if id != owner_id {
                    sudo_ids.insert(id);
                }
            }
        }

        let qwen_keys: Vec<String> = get("QWEN_KEYS")
            .map(|s| s.split(',').map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect())
            .unwrap_or_default();
        if qwen_keys.is_empty() {
            bail!("QWEN_KEYS must contain at least one key (comma separated)");
        }
        let qwen_base_url = req("QWEN_BASE_URL")?.trim_end_matches('/').to_string();
        if !(qwen_base_url.starts_with("http://") || qwen_base_url.starts_with("https://")) {
            bail!("QWEN_BASE_URL must start with http:// or https://");
        }

        let warn_action = match get("WARN_ACTION").as_deref().map(str::to_ascii_lowercase).as_deref() {
            None | Some("mute") => WarnAction::Mute,
            Some("ban") => WarnAction::Ban,
            Some(other) => bail!("WARN_ACTION must be mute or ban, got {other:?}"),
        };
        let warn_limit: i32 = get("WARN_LIMIT").map(|v| parse_num("WARN_LIMIT", &v)).transpose()?.unwrap_or(3);
        if !(1..=100).contains(&warn_limit) {
            bail!("WARN_LIMIT must be between 1 and 100");
        }

        Ok(Config {
            bot_token,
            database_url,
            owner_id,
            creator_id,
            sudo_ids,
            qwen_keys,
            qwen_base_url,
            qwen_model: get("QWEN_MODEL").unwrap_or_else(|| "qwen3.7-plus".to_string()),
            group_chat_id,
            port: get("PORT").map(|v| parse_num("PORT", &v)).transpose()?.unwrap_or(8080),
            warn_limit,
            warn_action,
            warn_mute_secs: get("WARN_MUTE_SECS")
                .map(|v| parse_num("WARN_MUTE_SECS", &v))
                .transpose()?
                .unwrap_or(86_400),
            ai_rate_per_min: get("AI_RATE_PER_MIN").map(|v| parse_num("AI_RATE_PER_MIN", &v)).transpose()?.unwrap_or(6),
            ai_history_messages: get("AI_HISTORY_MESSAGES")
                .map(|v| parse_num("AI_HISTORY_MESSAGES", &v))
                .transpose()?
                .unwrap_or(20),
            ai_history_chars: get("AI_HISTORY_CHARS")
                .map(|v| parse_num("AI_HISTORY_CHARS", &v))
                .transpose()?
                .unwrap_or(12_000),
            ai_rich_messages: get("AI_RICH_MESSAGES")
                .map(|v| parse_bool("AI_RICH_MESSAGES", &v))
                .transpose()?
                .unwrap_or(true),
            ai_cleanup: get("QWEN_CLEANUP").map(|v| parse_bool("QWEN_CLEANUP", &v)).transpose()?.unwrap_or(true),
            ai_cleanup_idle_secs: get("QWEN_CLEANUP_IDLE_SECS")
                .map(|v| parse_num("QWEN_CLEANUP_IDLE_SECS", &v))
                .transpose()?
                .unwrap_or(300),
            retention_days: get("MESSAGE_RETENTION_DAYS")
                .map(|v| parse_num("MESSAGE_RETENTION_DAYS", &v))
                .transpose()?
                .unwrap_or(30),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn base() -> HashMap<&'static str, &'static str> {
        HashMap::from([
            ("BOT_TOKEN", "123456:ABC-test"),
            ("DATABASE_URL", "postgres://u:p@h/db"),
            ("OWNER_ID", "111"),
            ("CREATOR_ID", "999"),
            ("GROUP_CHAT_ID", "-1001234567890"),
            ("QWEN_KEYS", "k1, k2 ,,k3"),
            ("QWEN_BASE_URL", "https://qwen.example.com/"),
        ])
    }

    fn load(m: &HashMap<&'static str, &'static str>) -> Result<Config> {
        Config::from_lookup(|k| m.get(k).map(|v| v.to_string()))
    }

    #[test]
    fn defaults() {
        let c = load(&base()).unwrap();
        assert_eq!(c.qwen_keys, vec!["k1", "k2", "k3"]);
        assert_eq!(c.qwen_base_url, "https://qwen.example.com");
        assert_eq!(c.warn_limit, 3);
        assert_eq!(c.warn_action, WarnAction::Mute);
        assert_eq!(c.port, 8080);
        assert!(c.ai_cleanup);
        assert!(c.sudo_ids.is_empty());
        assert!(c.ai_rich_messages);
    }

    #[test]
    fn owner_and_creator_are_optional() {
        let mut m = base();
        m.remove("OWNER_ID");
        m.remove("CREATOR_ID");
        let c = load(&m).unwrap();
        assert_eq!((c.owner_id, c.creator_id), (0, 0));
    }

    #[test]
    fn sudo_list_skips_owner_and_blanks() {
        let mut m = base();
        m.insert("SUDO_IDS", "5, 6,,111");
        let c = load(&m).unwrap();
        assert_eq!(c.sudo_ids.into_iter().collect::<Vec<_>>(), vec![5, 6]);
    }

    #[test]
    fn missing_and_invalid() {
        for k in ["BOT_TOKEN", "DATABASE_URL", "GROUP_CHAT_ID", "QWEN_KEYS", "QWEN_BASE_URL"] {
            let mut m = base();
            m.remove(k);
            assert!(load(&m).is_err(), "{k}");
        }
        let mut m = base();
        m.insert("OWNER_ID", "abc");
        assert!(load(&m).is_err());
        let mut m = base();
        m.insert("BOT_TOKEN", "nocolon");
        assert!(load(&m).is_err());
        let mut m = base();
        m.insert("QWEN_BASE_URL", "ftp://x");
        assert!(load(&m).is_err());
        let mut m = base();
        m.insert("WARN_ACTION", "explode");
        assert!(load(&m).is_err());
        let mut m = base();
        m.insert("WARN_LIMIT", "0");
        assert!(load(&m).is_err());
    }

    #[test]
    fn overrides() {
        let mut m = base();
        m.insert("WARN_ACTION", "BAN");
        m.insert("WARN_LIMIT", "5");
        m.insert("QWEN_CLEANUP", "off");
        m.insert("PORT", "9000");
        let c = load(&m).unwrap();
        assert_eq!(c.warn_action, WarnAction::Ban);
        assert_eq!(c.warn_limit, 5);
        assert!(!c.ai_cleanup);
        assert_eq!(c.port, 9000);
    }

    #[test]
    fn debug_hides_secrets() {
        let c = load(&base()).unwrap();
        let s = format!("{c:?}");
        assert!(!s.contains("ABC-test") && !s.contains("k1") && !s.contains("postgres://"));
    }
}
