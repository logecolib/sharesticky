-- Devices linked to accounts by proving their iroh identity (ADR 0001,
-- decision 2), and the one-time challenges that proof answers.

CREATE TABLE device_challenges (
    nonce       TEXT PRIMARY KEY,
    account_id  UUID NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    created_at  TIMESTAMPTZ NOT NULL,
    expires_at  TIMESTAMPTZ NOT NULL,
    used_at     TIMESTAMPTZ
);

-- An endpoint belongs to at most one account; removing a device
-- (revoked_at) frees it.
CREATE TABLE devices (
    id           UUID PRIMARY KEY,
    account_id   UUID NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    endpoint_id  TEXT NOT NULL UNIQUE,
    name         TEXT NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL,
    revoked_at   TIMESTAMPTZ
);
CREATE INDEX devices_by_account ON devices (account_id) WHERE revoked_at IS NULL;
