//! CLI entry point.
//!
//!   pumpfun-bot detect    # read-only: classify the stream -> Redis/Postgres
//!   pumpfun-bot monitor   # price/state tracker + exit engine
//!   pumpfun-bot watch     # detect + monitor together (single process)
//!   pumpfun-bot replay    # simulate the strategy over stored history
//!   pumpfun-bot launch    # create token + dev buy (LAST; spends SOL in live)
//!   pumpfun-bot doctor    # check config + connectivity

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use pumpfun_bot::config::{self, Config, Mode, Secrets};
use pumpfun_bot::detector::Detector;
use pumpfun_bot::jito::JitoClient;
use pumpfun_bot::storage::{RedisStore, Store};
use pumpfun_bot::tx::TxSender;
use pumpfun_bot::{api, launcher, monitor, replay};

#[derive(Parser)]
#[command(name = "pumpfun-bot", version, about = "Solana Pump.fun launch-and-exit bot")]
struct Cli {
    /// Path to the config TOML.
    #[arg(short, long, env = "PUMPBOT_CONFIG", default_value = "config.toml")]
    config: PathBuf,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Read-only: subscribe, classify buys/sells + snipers, stream to Redis/Postgres.
    Detect,
    /// Track price/position/PnL and run the exit engine.
    Monitor,
    /// Run detect + monitor in one process.
    Watch,
    /// Replay the strategy against stored history (no network).
    Replay,
    /// Create the token + dev buy. Spends SOL in live mode.
    Launch,
    /// Serve the web dashboard (read-only over Redis/Postgres + WS live feed).
    Serve {
        /// Address to bind, e.g. 127.0.0.1:3030 or 0.0.0.0:3030.
        #[arg(long, default_value = "127.0.0.1:3030")]
        addr: String,
        /// Directory containing the static dashboard files.
        #[arg(long, default_value = "web")]
        web_dir: String,
    },
    /// Validate config and connectivity.
    Doctor,
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();
    let cli = Cli::parse();
    let mut cfg = Config::load(&cli.config)
        .with_context(|| format!("loading config {}", cli.config.display()))?;

    init_tracing(&cfg);
    let secrets = Secrets::from_env()?;
    // Helius RPC + LaserStream gRPC endpoints come from the environment.
    cfg.apply_endpoint_overrides(&secrets);

    info!(mode = ?cfg.general.mode, cmd = command_name(&cli.command), "starting pumpfun-bot");
    if cfg.general.mode == Mode::Live {
        warn!("LIVE MODE — transactions will be broadcast and SOL spent");
    }

    match cli.command {
        Command::Detect => {
            let (store, redis) = connect(&cfg, &secrets).await?;
            let detector = Detector::new(cfg, &secrets, store, redis).await?;
            detector.run(&secrets).await?;
        }
        Command::Monitor => {
            let (store, redis) = connect(&cfg, &secrets).await?;
            monitor::run(cfg, &secrets, store, redis).await?;
        }
        Command::Watch => {
            let (store, redis) = connect(&cfg, &secrets).await?;
            let det_cfg = cfg.clone();
            let det_store = store.clone();
            let det_redis = redis.clone();
            let det_secrets = Secrets::from_env()?;
            let detector_task = tokio::spawn(async move {
                match Detector::new(det_cfg, &det_secrets, det_store, det_redis).await {
                    Ok(d) => {
                        if let Err(e) = d.run(&det_secrets).await {
                            warn!(error = %e, "detector exited");
                        }
                    }
                    Err(e) => warn!(error = %e, "detector failed to start"),
                }
            });
            let monitor_res = monitor::run(cfg, &secrets, store, redis).await;
            detector_task.abort();
            monitor_res?;
        }
        Command::Replay => {
            let store = Store::connect(&secrets.database_url, cfg.storage.run_migrations_on_start).await?;
            replay::run(&cfg, &store).await?;
        }
        Command::Launch => {
            let (store, redis) = connect(&cfg, &secrets).await?;
            let dev = config::load_dev_keypair()?;
            let sender = TxSender::new(cfg.rpc.sender_url(), cfg.rpc.commitment_config());
            let jito = if cfg.jito.enabled { Some(JitoClient::new(&cfg.jito.block_engine_url)) } else { None };
            let result = launcher::launch(&cfg, &secrets, &dev, &sender, jito.as_ref(), &store, &redis).await?;
            println!("\n=== launch result ===");
            println!("mint          : {}", result.mint);
            println!("bonding curve : {}", result.bonding_curve);
            println!("dev tokens    : {}", result.dev_tokens);
            println!("dev buy       : {} SOL", result.dev_buy_sol);
            println!("simulated     : {}", result.simulated);
            if let Some(sig) = result.signature {
                println!("signature     : {sig}");
            }
            println!("\n>>> set token.mint = \"{}\" in config.toml, then run `monitor`.", result.mint);
        }
        Command::Serve { addr, web_dir } => {
            let (store, redis) = connect(&cfg, &secrets).await?;
            let socket: std::net::SocketAddr = addr
                .parse()
                .with_context(|| format!("invalid --addr {addr}"))?;
            api::serve(cfg, store, redis, socket, web_dir).await?;
        }
        Command::Doctor => doctor(&cfg, &secrets).await?,
    }
    Ok(())
}

fn command_name(c: &Command) -> &'static str {
    match c {
        Command::Detect => "detect",
        Command::Monitor => "monitor",
        Command::Watch => "watch",
        Command::Replay => "replay",
        Command::Launch => "launch",
        Command::Serve { .. } => "serve",
        Command::Doctor => "doctor",
    }
}

fn init_tracing(cfg: &Config) {
    let default = format!("info,pumpfun_bot={}", cfg.general.log_level);
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
}

async fn connect(cfg: &Config, secrets: &Secrets) -> Result<(Store, RedisStore)> {
    let store = Store::connect(&secrets.database_url, cfg.storage.run_migrations_on_start)
        .await
        .context("Postgres")?;
    let redis = RedisStore::connect(&secrets.redis_url, &cfg.storage.redis_prefix, &cfg.storage.redis_event_stream)
        .await
        .context("Redis")?;
    Ok((store, redis))
}

async fn doctor(cfg: &Config, secrets: &Secrets) -> Result<()> {
    println!("config            : OK (mode = {:?})", cfg.general.mode);
    if cfg.no_exit_armed() {
        println!("⚠ exit triggers   : NONE armed (monitor would never sell)");
    } else {
        println!("exit triggers     : armed");
    }

    match Store::connect(&secrets.database_url, false).await {
        Ok(_) => println!("postgres          : OK"),
        Err(e) => println!("postgres          : FAIL — {e}"),
    }
    match RedisStore::connect(&secrets.redis_url, &cfg.storage.redis_prefix, &cfg.storage.redis_event_stream).await {
        Ok(_) => println!("redis             : OK"),
        Err(e) => println!("redis             : FAIL — {e}"),
    }
    let sender = TxSender::new(cfg.rpc.sender_url(), cfg.rpc.commitment_config());
    match sender.latest_blockhash().await {
        Ok(h) => println!("rpc               : OK (blockhash {h})"),
        Err(e) => println!("rpc               : FAIL — {e}"),
    }
    match config::load_dev_keypair() {
        Ok(kp) => {
            use solana_sdk::signer::Signer;
            println!("dev keypair       : OK ({})", kp.pubkey());
        }
        Err(e) => println!("dev keypair       : not loaded — {e} (only needed for monitor/launch)"),
    }
    if std::path::Path::new(&cfg.general.kill_switch_file).exists() {
        println!("kill switch       : PRESENT ({}) — sends are blocked", cfg.general.kill_switch_file);
    } else {
        println!("kill switch       : absent");
    }
    Ok(())
}
