-- Daily AI usage per user (day = calendar day in Asia/Tehran).
CREATE TABLE ai_usage (
    user_id BIGINT NOT NULL,
    day     DATE   NOT NULL,
    count   INT    NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, day)
);

-- Pending join captchas. One row per (chat, user) until solved / failed / expired.
CREATE TABLE captchas (
    chat_id    BIGINT      NOT NULL,
    user_id    BIGINT      NOT NULL,
    message_id BIGINT      NOT NULL DEFAULT 0,
    answer     INT         NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (chat_id, user_id)
);
CREATE INDEX captchas_expires_idx ON captchas (expires_at);

-- Words saved with /list: posted as replies when their owner replies to someone in the group.
CREATE TABLE reply_lists (
    user_id    BIGINT PRIMARY KEY,
    words      TEXT[]      NOT NULL DEFAULT '{}',
    enabled    BOOLEAN     NOT NULL DEFAULT TRUE,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
