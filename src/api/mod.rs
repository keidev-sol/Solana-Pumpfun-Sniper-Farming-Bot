//! Web dashboard backend: a small axum server exposing the bot's live state.
//!
//! Read-only over the pipeline — it reads the hot state the detector/monitor
//! write to Redis and the history they persist to Postgres. The only mutation
//! is the kill-switch toggle (creating/removing the kill file).
//!
//! Endpoints:
//!   GET  /api/state      live snapshot (price, position, PnL, peak, inflow)
//!   GET  /api/summary    mode + thresholds + kill-switch status
//!   GET  /api/trades     recent classified trades
//!   GET  /api/snipers    flagged wallets
//!   GET  /api/decisions  exit-engine decision log
//!   POST /api/kill       { "on": bool } toggle the kill switch
//!   GET  /ws             WebSocket: live classified-trade + state push
//!   GET  /*              static dashboard (web/)

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};
use tracing::{info, warn};

use crate::config::Config;
use crate::pumpfun::bonding_curve::LAMPORTS_PER_SOL;
use crate::storage::{RedisStore, Store};

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    store: Store,
    redis: RedisStore,
    /// Broadcast of live classified trades (JSON strings) tailing the stream.
    live: broadcast::Sender<String>,
}

/// Start the dashboard server. Spawns a background task tailing the Redis event
/// stream and broadcasting to connected WebSocket clients.
pub async fn serve(
    cfg: Config,
    store: Store,
    redis: RedisStore,
    addr: SocketAddr,
    web_dir: String,
) -> Result<()> {
    let (live, _) = broadcast::channel::<String>(1024);

    // Background: tail the stream from "now" and fan out to WS subscribers.
    {
        let redis = redis.clone();
        let live = live.clone();
        tokio::spawn(async move {
            let mut last_id = "$".to_string();
            loop {
                match redis.read_trades(&last_id, 5000, 64).await {
                    Ok(batch) => {
                        for (id, trade) in batch {
                            last_id = id;
                            if let Ok(s) = serde_json::to_string(&json!({ "type": "trade", "trade": trade })) {
                                let _ = live.send(s);
                            }
                        }
                    }
                    Err(e) => {
                        warn!(error = %e, "dashboard stream tail error");
                        tokio::time::sleep(Duration::from_millis(1000)).await;
                    }
                }
            }
        });
    }

    let state = AppState {
        cfg: Arc::new(cfg),
        store,
        redis,
        live,
    };

    let index = format!("{web_dir}/index.html");
    let app = Router::new()
        .route("/api/state", get(get_state))
        .route("/api/summary", get(get_summary))
        .route("/api/trades", get(get_trades))
        .route("/api/snipers", get(get_snipers))
        .route("/api/decisions", get(get_decisions))
        .route("/api/kill", post(post_kill))
        .route("/ws", get(ws_handler))
        .fallback_service(ServeDir::new(&web_dir).fallback(ServeFile::new(index)))
        .layer(CorsLayer::permissive())
        .with_state(state);

    info!(%addr, "dashboard listening — open http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

/// Compute the live snapshot from Redis hot state.
async fn compute_state(app: &AppState) -> Value {
    let mint = app.cfg.token.mint.clone();
    if mint.is_empty() {
        return json!({ "error": "token.mint not set" });
    }
    let decimals = app.cfg.price.token_decimals;
    let position = app.redis.load_position(&mint).await.ok().flatten();
    let curve = app.redis.load_curve(&mint).await.ok().flatten();

    let price = curve.map(|c| c.price_sol_per_token(decimals)).unwrap_or(0.0);
    let mcap_sol = curve.map(|c| c.market_cap_sol(decimals)).unwrap_or(0.0);
    let mcap_quote = if app.cfg.price.sol_usd_price > 0.0 {
        mcap_sol * app.cfg.price.sol_usd_price
    } else {
        mcap_sol
    };

    let (tokens, cost_sol, realized_sol, peak, inflow, entered, pnl) = match &position {
        Some(p) => (
            p.tokens,
            p.cost_lamports as f64 / LAMPORTS_PER_SOL as f64,
            p.realized_lamports as f64 / LAMPORTS_PER_SOL as f64,
            p.peak_price_sol,
            p.others_inflow_lamports as f64 / LAMPORTS_PER_SOL as f64,
            p.entered_at,
            p.unrealized_pnl_sol(price, decimals),
        ),
        None => (0, 0.0, 0.0, 0.0, 0.0, 0, 0.0),
    };
    let cost_basis = position.as_ref().map(|p| p.cost_basis_sol(decimals)).unwrap_or(0.0);
    let pnl_pct = if cost_sol > 0.0 { pnl / cost_sol * 100.0 } else { 0.0 };

    json!({
        "mint": mint,
        "mode": format!("{:?}", app.cfg.general.mode).to_lowercase(),
        "price_sol": price,
        "mcap_sol": mcap_sol,
        "mcap_quote": mcap_quote,
        "position_tokens": tokens.to_string(),
        "position_tokens_whole": tokens as f64 / 10f64.powi(decimals as i32),
        "cost_basis_sol": cost_basis,
        "cost_sol": cost_sol,
        "realized_sol": realized_sol,
        "unrealized_pnl_sol": pnl,
        "unrealized_pnl_pct": pnl_pct,
        "peak_price_sol": peak,
        "net_inflow_sol": inflow,
        "entered_at": entered,
        "has_position": tokens > 0,
    })
}

async fn get_state(State(app): State<AppState>) -> Json<Value> {
    Json(compute_state(&app).await)
}

async fn get_summary(State(app): State<AppState>) -> Json<Value> {
    let kill = std::path::Path::new(&app.cfg.general.kill_switch_file).exists();
    Json(json!({
        "mode": format!("{:?}", app.cfg.general.mode).to_lowercase(),
        "mint": app.cfg.token.mint,
        "kill_switch": kill,
        "kill_switch_file": app.cfg.general.kill_switch_file,
        "no_exit_armed": app.cfg.no_exit_armed(),
        "exit": {
            "price_target_sol": app.cfg.exit.price_target_sol,
            "mcap_target": app.cfg.exit.mcap_target,
            "net_inflow_target_sol": app.cfg.exit.net_inflow_target_sol,
            "trailing_stop_pct": app.cfg.exit.trailing_stop_pct,
            "trailing_arm_min_gain_pct": app.cfg.exit.trailing_arm_min_gain_pct,
            "max_hold_seconds": app.cfg.exit.max_hold_seconds,
        },
        "sell": {
            "min_sol_out_pct": app.cfg.sell.min_sol_out_pct,
            "max_slippage_pct": app.cfg.sell.max_slippage_pct,
        },
        "jito_enabled": app.cfg.jito.enabled,
    }))
}

#[derive(Deserialize)]
struct LimitQuery {
    limit: Option<i64>,
}

async fn get_trades(State(app): State<AppState>, Query(q): Query<LimitQuery>) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(100).clamp(1, 1000);
    match app.store.recent_trades(&app.cfg.token.mint, limit).await {
        Ok(v) => Json(json!({ "trades": v })).into_response(),
        Err(e) => err(e),
    }
}

async fn get_snipers(State(app): State<AppState>, Query(q): Query<LimitQuery>) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(100).clamp(1, 1000);
    match app
        .store
        .flagged_wallets(app.cfg.detector.serial_sniper_min_tokens.max(1), limit)
        .await
    {
        Ok(v) => Json(json!({ "snipers": v })).into_response(),
        Err(e) => err(e),
    }
}

async fn get_decisions(State(app): State<AppState>, Query(q): Query<LimitQuery>) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(100).clamp(1, 1000);
    match app.store.recent_decisions(&app.cfg.token.mint, limit).await {
        Ok(v) => Json(json!({ "decisions": v })).into_response(),
        Err(e) => err(e),
    }
}

#[derive(Deserialize)]
struct KillBody {
    on: bool,
}

async fn post_kill(State(app): State<AppState>, Json(body): Json<KillBody>) -> impl IntoResponse {
    let path = &app.cfg.general.kill_switch_file;
    let result = if body.on {
        std::fs::write(path, b"engaged by dashboard\n").map(|_| ())
    } else if std::path::Path::new(path).exists() {
        std::fs::remove_file(path)
    } else {
        Ok(())
    };
    match result {
        Ok(()) => {
            warn!(on = body.on, "kill switch toggled via dashboard");
            Json(json!({ "kill_switch": body.on })).into_response()
        }
        Err(e) => err(anyhow::anyhow!("toggling kill switch: {e}")),
    }
}

fn err(e: anyhow::Error) -> axum::response::Response {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))).into_response()
}

async fn ws_handler(State(app): State<AppState>, ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, app))
}

async fn handle_socket(socket: WebSocket, app: AppState) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = app.live.subscribe();

    // Send an initial state snapshot immediately on connect.
    if let Ok(s) = serde_json::to_string(&json!({ "type": "state", "state": compute_state(&app).await })) {
        let _ = sender.send(Message::Text(s)).await;
    }

    // Periodically push fresh state alongside live trade events.
    let app2 = app.clone();
    let push = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(1500));
        loop {
            tokio::select! {
                msg = rx.recv() => match msg {
                    Ok(text) => { if sender.send(Message::Text(text)).await.is_err() { break; } }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                },
                _ = ticker.tick() => {
                    if let Ok(s) = serde_json::to_string(&json!({ "type": "state", "state": compute_state(&app2).await })) {
                        if sender.send(Message::Text(s)).await.is_err() { break; }
                    }
                }
            }
        }
    });

    // Drain inbound (ignore content; just detect close).
    while let Some(Ok(msg)) = receiver.next().await {
        if matches!(msg, Message::Close(_)) {
            break;
        }
    }
    push.abort();
}
