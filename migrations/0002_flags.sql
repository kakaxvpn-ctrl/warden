-- Global bot flags (e.g. "any_group": the bot may work in every group, not only GROUP_CHAT_ID).
CREATE TABLE bot_flags (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
