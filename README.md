<p align="center">
  <img src="assets/banner.svg" alt="pumpfun-bot" width="100%" />
</p>

<p align="center">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-2021-000000?logo=rust&logoColor=white" />
  <img alt="Solana" src="https://img.shields.io/badge/Solana-mainnet-14F195?logo=solana&logoColor=white" />
  <img alt="Yellowstone" src="https://img.shields.io/badge/Yellowstone-gRPC-9945FF" />
  <img alt="Redis" src="https://img.shields.io/badge/Redis-hot%20state-DC382D?logo=redis&logoColor=white" />
  <img alt="Postgres" src="https://img.shields.io/badge/Postgres-history-4169E1?logo=postgresql&logoColor=white" />
  <img alt="Jito" src="https://img.shields.io/badge/Jito-bundles-00D18C" />
</p>

<p align="center">
  <b>Launch a Pump.fun token, watch every buy/sell (and snipers) in real time, and exit the dev position programmatically when a target is hit.</b><br/>
  <sub>Yellowstone gRPC → detector → Redis → price/state tracker → exit engine → Postgres — with a live web dashboard.</sub>
</p>

---

## 🖥️ Dashboard

Run `pumpfun-bot serve` and open <http://127.0.0.1:3030> — live price chart, position & PnL, a streaming trade feed with sniper flags, the exit-engine decision log, and a one-click kill switch.

<p align="center">
  <img src="assets/dashboard.svg" alt="pumpfun-bot dashboard" width="100%" />
</p>

> The dashboard is **read-only** over the pipeline (it reads the hot state the detector/monitor write to Redis and the history in Postgres). The only write it can make is toggling the kill switch.

---

## 🏗️ Architecture

```mermaid
flowchart LR
    subgraph chain["⛓️  Solana"]
        BC["Bonding curve\naccount"]
    end

    BC -->|tx stream| GEY["Yellowstone\ngRPC / Geyser"]

    subgraph bot["🤖  pumpfun-bot"]
        direction TB
        DET["detector\nclassify buy/sell\nflag snipers"]
        TRK["state tracker\nprice · position · PnL"]
        EXE["exit engine\ntriggers + sell"]
        API["web API\nREST + WebSocket"]
    end

    GEY --> DET
    DET -->|XADD| REDIS[("Redis\nhot stream + state")]
    DET -->|persist| PG[("Postgres\nhistory + audit")]
    REDIS -->|XREAD| TRK
    TRK --> EXE
    EXE -->|sell + tip| JITO["Jito\nblock engine"]
    JITO --> chain
    REDIS --> API
    PG --> API
    API --> UI["🖥️ dashboard"]

    classDef store fill:#161d2b,stroke:#9945ff,color:#e6edf3;
    classDef ext fill:#111722,stroke:#14f195,color:#e6edf3;
    class REDIS,PG store;
    class GEY,JITO,chain ext;
```

**Build order is deliberate, by blast radius:**

| Stage | Module | Safety |
|------:|--------|--------|
| 1 | **detector + state tracker** | 🟢 read-only — safe to run against a live launch |
| 2 | **exit engine** | 🟡 only ever *sells* your own position, simulates first |
| 3 | **launcher** | 🔴 spends SOL — built last, runs last |

---

## 🔁 Launch flow (atomic create + dev buy)

```mermaid
sequenceDiagram
    participant L as launcher
    participant J as Jito block engine
    participant P as Pump.fun program
    participant S as public snipers

    L->>L: upload metadata · derive mint
    L->>L: build [create, create-ATA, dev buy, tip]
    L->>J: submit as ONE atomic bundle
    J->>P: create + dev buy land together
    Note over P: dev buy occupies first position
    S--xP: snipers arrive in the next slots
    P-->>L: bonding curve live, dev position set
```

Because `create` and the dev `buy` share one bundle, the dev buy can't be front-run by snipers watching the mempool for new launches.

---

## 🎯 Exit decision logic

```mermaid
flowchart TD
    A[new classified trade] --> B{hold a position?}
    B -- no --> H[hold]
    B -- yes --> C{price ≥ target?}
    C -- yes --> FIRE
    C -- no --> D{market cap ≥ target?}
    D -- yes --> FIRE
    D -- no --> E{others' net inflow ≥ target?}
    E -- yes --> FIRE
    E -- no --> F{trailing stop armed\nand price retraced?}
    F -- yes --> FIRE
    F -- no --> G{held ≥ max hold?}
    G -- yes --> FIRE
    G -- no --> H

    FIRE["🔴 EXIT"] --> Q[quote sell off live curve]
    Q --> SL{price impact > max slippage?}
    SL -- yes --> AB["abort · log decision"]
    SL -- no --> TX["sell ALL + priority fee + Jito tip"]

    classDef fire fill:#2a1115,stroke:#f85149,color:#f85149;
    class FIRE,TX fire;
```

Every evaluation — fired or not — is written to the `decisions` table for post-launch analysis.

---

## ⚠️ Read this before going live

This code is structured, unit-tested on its core logic, and documented — but it has **not** been run against mainnet from this repo, and the Pump.fun program changes over time.

1. **Verify the on-chain constants.** [`src/pumpfun/constants.rs`](src/pumpfun/constants.rs) holds the program id, fee recipient, and Anchor discriminators; the **account ordering** in [`src/pumpfun/instructions.rs`](src/pumpfun/instructions.rs) follows the common layout (incl. `creator_vault`). Pull the current IDL and reconcile — a wrong ordering fails simulation, which is why every send simulates first.
2. **Run `dry_run` end-to-end** against a token you launched manually, then `replay` to confirm your expected exit.
3. **Start small** — tiny `dev_buy_sol`, conservative `max_slippage_pct`, kill switch within reach.

---

## 📂 Layout

```
pumpfun-bot/
├─ config.toml              # all thresholds (secrets live in .env)
├─ migrations/              # Postgres schema
├─ web/                     # dashboard frontend (no build step)
│  ├─ index.html · style.css · app.js
├─ assets/                  # README banner + dashboard mockup (SVG)
└─ src/
   ├─ pumpfun/              # constants · PDAs · curve math · ix + event decode
   ├─ detector/             # Yellowstone subscribe · classify · sniper heuristics
   ├─ state/                # live price · position · cost-basis · PnL
   ├─ exit/                 # trigger eval (engine.rs) + slippage-protected sell
   ├─ launcher/             # atomic create + dev-buy Jito bundle · metadata upload
   ├─ tx/ · jito/           # tx build/sim/send · Jito tip + bundle submit
   ├─ storage/              # Postgres persistence + Redis hot state
   ├─ api/                  # axum web dashboard (REST + WebSocket)
   ├─ monitor.rs            # live loop: stream → tracker → exit engine
   └─ replay.rs             # offline strategy simulation over stored history
```

---

## 🚀 Setup

```bash
cp .env.example .env
#   RPC_ENDPOINT          -> Helius Pro JSON-RPC URL (keep the ?api-key=…)
#   LASERSTREAM_ENDPOINT  -> Helius LaserStream gRPC URL (key auto-becomes x-token)
#   DATABASE_URL, REDIS_URL, dev keypair
# edit config.toml: token.mint, exit thresholds (endpoints come from .env)

cargo build --release
./target/release/pumpfun-bot doctor      # validate config + connectivity
```

Requires Postgres, Redis, and a Helius Pro account (JSON-RPC + LaserStream gRPC).
**LaserStream is Yellowstone-compatible**, so it plugs straight into the detector —
the api-key in `LASERSTREAM_ENDPOINT` is stripped and sent as the gRPC `x-token`,
while `RPC_ENDPOINT` keeps its `?api-key=` query string for HTTP RPC auth.
Migrations run on start (toggle in `[storage]`).

## 🕹️ Usage

```bash
pumpfun-bot detect      # read-only: classify the stream → Redis + Postgres
pumpfun-bot monitor     # price/state tracker + exit engine (sells the dev position)
pumpfun-bot watch       # detect + monitor in one process
pumpfun-bot serve       # web dashboard at http://127.0.0.1:3030
pumpfun-bot replay      # simulate the strategy over stored history (no network)
pumpfun-bot launch      # create token + dev buy (spends SOL in live mode)
```

Typical flow: `launch` (or launch manually) → set `token.mint` in `config.toml` → `watch` + `serve`.

---

## 🧯 Modes & safety (`[general].mode`)

| Mode | Behavior |
|------|----------|
| `dry_run` *(default)* | Everything is built and **simulated** via RPC; nothing is broadcast. |
| `live` | Transactions are signed and sent. SOL is spent. |
| `replay` | Feeds historical `trade_events` through the exact tracker + trigger logic. |

- **Kill switch** — create the file named by `general.kill_switch_file` (default `./KILL`), or hit the dashboard button. While present, the launcher refuses to launch and the monitor pauses without selling.
- **Slippage protection** — `min_sol_out_pct` becomes the on-chain `min_sol_out` guard; `max_slippage_pct` aborts the sell entirely if price impact exceeds it.
- **Decision audit** — every exit evaluation with a live position is persisted with trigger, fired?, price, mcap, net inflow, peak, position, and unrealized PnL.

---

## 🌐 Dashboard API

| Method | Path | Purpose |
|--------|------|---------|
| `GET`  | `/api/state` | live snapshot (price, position, PnL, peak, inflow) |
| `GET`  | `/api/summary` | mode + armed thresholds + kill-switch status |
| `GET`  | `/api/trades?limit=` | recent classified trades |
| `GET`  | `/api/snipers?limit=` | flagged wallets |
| `GET`  | `/api/decisions?limit=` | exit-engine decision log |
| `POST` | `/api/kill` | `{ "on": bool }` toggle the kill switch |
| `WS`   | `/ws` | live trade + state push |

---

## 🧪 Tests

```bash
cargo test     # curve math, sniper classification, exit triggers, state folding
```

Pure logic is unit-tested and needs no external services.

## 📝 Dependency note

Solana / Yellowstone crates move fast. Pin `solana-sdk`, `solana-client`, and `yellowstone-grpc-{client,proto}` to match your existing pipeline and Geyser plugin — mismatched `yellowstone-grpc-proto` is the most common build conflict. A few `solana_sdk` re-export paths shift between minor versions; adjust imports if the compiler complains.

---

<p align="center"><sub>For authorized trading automation on your own wallet. Trading is risky; you are responsible for how you use this.</sub></p>
