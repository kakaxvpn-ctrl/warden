-- Warden initial schema.

CREATE TABLE users (
    user_id     BIGINT PRIMARY KEY,
    username    TEXT,
    first_name  TEXT NOT NULL DEFAULT '',
    last_name   TEXT,
    is_bot      BOOLEAN NOT NULL DEFAULT FALSE,
    first_seen  TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen   TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX users_username_idx ON users (lower(username)) WHERE username IS NOT NULL;

CREATE TABLE roles (
    chat_id     BIGINT NOT NULL,
    user_id     BIGINT NOT NULL,
    role        SMALLINT NOT NULL,
    set_by      BIGINT,
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (chat_id, user_id)
);

CREATE TABLE messages (
    chat_id     BIGINT NOT NULL,
    message_id  BIGINT NOT NULL,
    user_id     BIGINT NOT NULL,
    reply_to    BIGINT,
    text        TEXT,
    sent_at     TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (chat_id, message_id)
);
CREATE INDEX messages_sent_at_idx ON messages (chat_id, sent_at);
CREATE INDEX messages_user_idx ON messages (chat_id, user_id, sent_at);

CREATE TABLE warns (
    id          BIGSERIAL PRIMARY KEY,
    chat_id     BIGINT NOT NULL,
    user_id     BIGINT NOT NULL,
    reason      TEXT,
    set_by      BIGINT NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX warns_user_idx ON warns (chat_id, user_id, id);

CREATE TABLE settings (
    chat_id          BIGINT PRIMARY KEY,
    locked_types     TEXT[] NOT NULL DEFAULT '{}',
    group_locked     BOOLEAN NOT NULL DEFAULT FALSE,
    warn_limit       INT,
    warn_action      TEXT,
    autolock_on      BOOLEAN NOT NULL DEFAULT FALSE,
    autolock_start   SMALLINT NOT NULL DEFAULT 1350,  -- 22:30, minutes since midnight (Asia/Tehran)
    autolock_end     SMALLINT NOT NULL DEFAULT 450,   -- 07:30
    perms_closed     BOOLEAN NOT NULL DEFAULT FALSE,  -- group send-permissions currently closed by the bot
    saved_permissions JSONB                           -- permissions to restore when reopening
);

CREATE TABLE restrictions (
    chat_id     BIGINT NOT NULL,
    user_id     BIGINT NOT NULL,
    type        TEXT NOT NULL,
    until       TIMESTAMPTZ,            -- NULL = permanent
    set_by      BIGINT NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (chat_id, user_id, type)
);
CREATE INDEX restrictions_until_idx ON restrictions (until) WHERE until IS NOT NULL;
