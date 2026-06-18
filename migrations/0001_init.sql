-- Postgres schema for the Pump.fun bot.
-- Applied automatically on start when storage.run_migrations_on_start = true.

-- A launch session: one row per token the bot tracks/launches.
CREATE TABLE IF NOT EXISTS launches (
    id              BIGSERIAL PRIMARY KEY,
    mint            TEXT        NOT NULL UNIQUE,
    dev_wallet      TEXT        NOT NULL,
    bonding_curve   TEXT,
    name            TEXT,
    symbol          TEXT,
    metadata_uri    TEXT,
    mode            TEXT        NOT NULL,            -- live|dry_run|replay
    created_slot    BIGINT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    launch_sig      TEXT,                            -- create+dev-buy bundle/tx sig
    dev_buy_sol     NUMERIC(20,9),
    dev_tokens      NUMERIC(30,0),                   -- raw token units (6 decimals)
    exited_at       TIMESTAMPTZ,
    exit_sig        TEXT,
    exit_reason     TEXT,
    realized_pnl_sol NUMERIC(20,9)
);

-- Every classified buy/sell touching our bonding curve.
CREATE TABLE IF NOT EXISTS trade_events (
    id              BIGSERIAL PRIMARY KEY,
    mint            TEXT        NOT NULL,
    signature       TEXT        NOT NULL,
    slot            BIGINT      NOT NULL,
    block_time      TIMESTAMPTZ,
    ingested_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    side            TEXT        NOT NULL,            -- buy|sell
    trader          TEXT        NOT NULL,
    sol_lamports    BIGINT      NOT NULL,
    token_amount    NUMERIC(30,0) NOT NULL,         -- raw token units
    -- post-trade bonding-curve reserves (for price reconstruction / replay)
    virtual_sol_reserves   BIGINT,
    virtual_token_reserves BIGINT,
    real_sol_reserves      BIGINT,
    real_token_reserves    BIGINT,
    price_sol       NUMERIC(40,18),                 -- SOL per whole token at this event
    is_sniper       BOOLEAN     NOT NULL DEFAULT false,
    sniper_reason   TEXT,
    is_dev          BOOLEAN     NOT NULL DEFAULT false,
    UNIQUE (signature, trader, side, token_amount)
);
CREATE INDEX IF NOT EXISTS idx_trade_events_mint_slot ON trade_events (mint, slot);
CREATE INDEX IF NOT EXISTS idx_trade_events_trader     ON trade_events (trader);

-- Cross-token wallet behavior, for serial-sniper detection.
CREATE TABLE IF NOT EXISTS wallet_stats (
    wallet          TEXT PRIMARY KEY,
    tokens_sniped   INTEGER NOT NULL DEFAULT 0,
    total_buys      INTEGER NOT NULL DEFAULT 0,
    first_seen      TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen       TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_label      TEXT
);

-- Audit trail: every decision the exit engine makes (fired or not).
CREATE TABLE IF NOT EXISTS decisions (
    id              BIGSERIAL PRIMARY KEY,
    mint            TEXT        NOT NULL,
    at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    slot            BIGINT,
    trigger         TEXT,                            -- price|mcap|net_inflow|trailing|time|none
    fired           BOOLEAN     NOT NULL,
    price_sol       NUMERIC(40,18),
    mcap            NUMERIC(30,4),
    net_inflow_sol  NUMERIC(20,9),
    peak_price_sol  NUMERIC(40,18),
    position_tokens NUMERIC(30,0),
    unrealized_pnl_sol NUMERIC(20,9),
    detail          TEXT
);
CREATE INDEX IF NOT EXISTS idx_decisions_mint_at ON decisions (mint, at);
