// pumpfun-bot dashboard — vanilla JS, no build step.
// Talks to the axum backend: REST for tables, WebSocket for live state + trades.

const $ = (id) => document.getElementById(id);
const fmt = (n, d = 4) => (n == null || isNaN(n) ? "—" : Number(n).toLocaleString(undefined, { maximumFractionDigits: d }));
const fmtSol = (n, d = 6) => (n == null ? "—" : `${fmt(n, d)} ◎`);
const short = (s) => (s && s.length > 12 ? `${s.slice(0, 4)}…${s.slice(-4)}` : s || "—");
const ago = (ts) => {
  if (!ts) return "—";
  const s = Math.max(0, Math.floor(Date.now() / 1000 - ts));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  return `${Math.floor(s / 3600)}h`;
};

// ---- live price series for the chart ----
const MAX_POINTS = 240;
let series = [];

function pushPrice(p) {
  if (!p || p <= 0) return;
  series.push(p);
  if (series.length > MAX_POINTS) series.shift();
  drawChart();
}

function drawChart() {
  const c = $("chart");
  const ctx = c.getContext("2d");
  const dpr = window.devicePixelRatio || 1;
  const w = c.clientWidth, h = c.clientHeight;
  c.width = w * dpr; c.height = h * dpr; ctx.scale(dpr, dpr);
  ctx.clearRect(0, 0, w, h);
  if (series.length < 2) {
    ctx.fillStyle = "#8b98a9"; ctx.font = "13px monospace";
    ctx.fillText("waiting for trades…", 12, h / 2);
    return;
  }
  const min = Math.min(...series), max = Math.max(...series);
  const pad = 12, range = max - min || max || 1;
  const x = (i) => pad + (i / (series.length - 1)) * (w - 2 * pad);
  const y = (v) => h - pad - ((v - min) / range) * (h - 2 * pad);

  // gradient fill under the line
  const grad = ctx.createLinearGradient(0, 0, 0, h);
  grad.addColorStop(0, "rgba(20,241,149,0.25)");
  grad.addColorStop(1, "rgba(20,241,149,0.0)");
  ctx.beginPath();
  ctx.moveTo(x(0), y(series[0]));
  series.forEach((v, i) => ctx.lineTo(x(i), y(v)));
  ctx.lineTo(x(series.length - 1), h - pad);
  ctx.lineTo(x(0), h - pad);
  ctx.closePath();
  ctx.fillStyle = grad; ctx.fill();

  // line
  ctx.beginPath();
  ctx.moveTo(x(0), y(series[0]));
  series.forEach((v, i) => ctx.lineTo(x(i), y(v)));
  ctx.strokeStyle = "#14f195"; ctx.lineWidth = 2; ctx.stroke();

  // last point dot
  const li = series.length - 1;
  ctx.beginPath(); ctx.arc(x(li), y(series[li]), 3.5, 0, Math.PI * 2);
  ctx.fillStyle = "#14f195"; ctx.fill();

  $("chartMeta").textContent = `min ${fmt(min, 10)} · max ${fmt(max, 10)} · ${series.length} pts`;
}

// ---- state rendering ----
function renderState(s) {
  if (!s || s.error) { $("mint").textContent = s?.error || "not set"; return; }
  $("mint").textContent = s.mint || "not set";
  $("price").textContent = fmt(s.price_sol, 10);

  const pnl = $("pnl"), pct = $("pnlPct");
  pnl.textContent = fmtSol(s.unrealized_pnl_sol);
  pct.textContent = `${s.unrealized_pnl_pct >= 0 ? "+" : ""}${fmt(s.unrealized_pnl_pct, 1)}%`;
  const cls = s.unrealized_pnl_sol >= 0 ? "pos" : "neg";
  pnl.className = `kpi-value ${cls}`; pct.className = `kpi-unit ${cls}`;

  $("position").textContent = fmt(s.position_tokens_whole, 2);
  $("costBasis").textContent = `cost ${fmt(s.cost_basis_sol, 10)} ◎`;
  $("inflow").textContent = fmt(s.net_inflow_sol, 4);
  $("mcap").textContent = fmt(s.mcap_quote, 2);
  $("peak").textContent = fmt(s.peak_price_sol, 10);
  pushPrice(s.price_sol);
}

function renderSummary(s) {
  $("mode").textContent = s.mode || "—";
  $("armed").classList.toggle("hidden", !s.no_exit_armed);
  setKill(s.kill_switch);

  const triggers = [
    ["Price target", s.exit.price_target_sol, "◎"],
    ["Market-cap target", s.exit.mcap_target, ""],
    ["Net inflow target", s.exit.net_inflow_target_sol, "◎"],
    ["Trailing stop", s.exit.trailing_stop_pct ? s.exit.trailing_stop_pct * 100 : 0, "%"],
    ["Max hold", s.exit.max_hold_seconds, "s"],
    ["Max slippage", s.sell.max_slippage_pct * 100, "%"],
  ];
  $("thresholds").innerHTML = triggers.map(([name, val, unit]) => {
    const armed = val && val > 0;
    return `<div class="threshold ${armed ? "armed" : "disarmed"}">
      <span class="t-name">${name}</span>
      <span class="t-val">${armed ? fmt(val, 6) + (unit ? " " + unit : "") : "off"}</span>
    </div>`;
  }).join("");
}

function setKill(on) {
  const b = $("killBtn");
  b.textContent = `KILL: ${on ? "ON" : "OFF"}`;
  b.classList.toggle("engaged", !!on);
  b.dataset.on = on ? "1" : "0";
}

// ---- table rendering ----
function tradeRow(t) {
  const flags = [];
  if (t.is_dev) flags.push(`<span class="tag tag-dev">dev</span>`);
  if (t.is_sniper) flags.push(`<span class="tag tag-sniper">⚡ ${t.sniper_reason || "sniper"}</span>`);
  const tokens = Number(t.tokens) / 1e6;
  return `<tr class="flash">
    <td class="side-${t.side}">${t.side.toUpperCase()}</td>
    <td>${fmt(t.sol, 4)}</td>
    <td>${fmt(tokens, 2)}</td>
    <td class="addr" title="${t.trader}">${short(t.trader)}</td>
    <td>${flags.join("") || "—"}</td>
  </tr>`;
}

function prependTrade(t) {
  const tbody = $("trades");
  tbody.insertAdjacentHTML("afterbegin", tradeRow(t));
  while (tbody.children.length > 100) tbody.removeChild(tbody.lastChild);
}

async function loadTables() {
  try {
    const [tr, sn, de] = await Promise.all([
      fetch("/api/trades?limit=80").then((r) => r.json()),
      fetch("/api/snipers?limit=60").then((r) => r.json()),
      fetch("/api/decisions?limit=60").then((r) => r.json()),
    ]);
    $("trades").innerHTML = (tr.trades || []).map(tradeRow).join("");
    // seed chart with historical prices (oldest -> newest)
    series = (tr.trades || []).map((t) => t.price_sol).filter((p) => p > 0).reverse().slice(-MAX_POINTS);
    drawChart();

    $("snipers").innerHTML = (sn.snipers || []).map((w) => `<tr>
      <td class="addr" title="${w.wallet}">${short(w.wallet)}</td>
      <td>${w.tokens_sniped}</td>
      <td>${w.total_buys}</td>
      <td><span class="tag tag-sniper">${w.last_label || "—"}</span></td>
    </tr>`).join("") || `<tr><td colspan="4" class="muted">none flagged yet</td></tr>`;

    $("decisions").innerHTML = (de.decisions || []).map((d) => `<tr>
      <td>${ago(d.ts)}</td>
      <td>${d.trigger || "—"}</td>
      <td class="${d.fired ? "fired-yes" : "fired-no"}">${d.fired ? "✓ FIRED" : "—"}</td>
      <td>${fmt(d.price_sol, 10)}</td>
      <td>${fmt(d.net_inflow_sol, 3)}</td>
      <td class="${d.unrealized_pnl_sol >= 0 ? "pos" : "neg"}">${fmt(d.unrealized_pnl_sol, 4)}</td>
      <td class="muted" title="${d.detail || ""}">${(d.detail || "").slice(0, 60)}</td>
    </tr>`).join("") || `<tr><td colspan="7" class="muted">no decisions logged yet</td></tr>`;
  } catch (e) {
    console.error("loadTables", e);
  }
}

// ---- websocket ----
let ws;
function connectWS() {
  const proto = location.protocol === "https:" ? "wss" : "ws";
  ws = new WebSocket(`${proto}://${location.host}/ws`);
  ws.onopen = () => { $("conn").textContent = "live"; $("conn").className = "pill pill-on dot"; };
  ws.onclose = () => { $("conn").textContent = "offline"; $("conn").className = "pill pill-off"; setTimeout(connectWS, 2000); };
  ws.onerror = () => ws.close();
  ws.onmessage = (ev) => {
    let msg; try { msg = JSON.parse(ev.data); } catch { return; }
    if (msg.type === "state") renderState(msg.state);
    else if (msg.type === "trade") prependTrade(msg.trade && jsonTrade(msg.trade));
  };
}

// The WS trade payload is the serialized ClassifiedTrade (Rust). Normalize it
// to the same shape the REST endpoint returns so tradeRow() is reused.
function jsonTrade(t) {
  return {
    side: t.side,
    sol: (t.sol_lamports || 0) / 1e9,
    tokens: String(t.token_amount || 0),
    trader: t.trader,
    is_sniper: t.label && t.label !== "none",
    sniper_reason: t.label !== "none" ? t.label : null,
    is_dev: t.is_dev,
    price_sol: t.price_sol,
  };
}

$("killBtn").addEventListener("click", async () => {
  const on = $("killBtn").dataset.on !== "1";
  if (on && !confirm("Engage kill switch? The bot will refuse to send transactions and pause selling.")) return;
  try {
    const r = await fetch("/api/kill", {
      method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ on }),
    }).then((r) => r.json());
    setKill(r.kill_switch);
  } catch (e) { alert("kill toggle failed: " + e); }
});

window.addEventListener("resize", drawChart);

async function init() {
  try { renderSummary(await fetch("/api/summary").then((r) => r.json())); } catch {}
  try { renderState(await fetch("/api/state").then((r) => r.json())); } catch {}
  await loadTables();
  connectWS();
  setInterval(loadTables, 8000);
  setInterval(async () => { try { renderSummary(await fetch("/api/summary").then((r) => r.json())); } catch {} }, 5000);
}
init();
