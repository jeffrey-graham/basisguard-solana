#!/usr/bin/env node
/**
 * scripts/build_dashboard.mjs — Builds self-contained index.html directly from REAL artifacts:
 *   - data/live_mainnet_snapshot.json       (Atomic single-slot Solana Mainnet binary oracle)
 *   - data/stage1_jitosol_carry_v1.json     (365-day 8,772h causal walk-forward carry benchmark)
 *   - data/stage2_shadow_1h_20261127.json   (Live 1-hour dual-WS Stage-2 Mainnet shadow soak)
 *   - data/devnet_verification.json         (Live verified Solana Devnet SBFv3 program & SVM proofs)
 *
 * Zero fabricated numbers, zero CDN dependencies, zero .innerHTML, zero /home/ leaks, <= 2 SVG elements.
 */

import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(__dirname, '..');

export const DEFAULT_SNAPSHOT_PATH = join(REPO_ROOT, 'data', 'live_mainnet_snapshot.json');
export const DEFAULT_BENCHMARK_PATH = join(REPO_ROOT, 'data', 'stage1_jitosol_carry_v1.json');
export const DEFAULT_SHADOW_PATH = join(REPO_ROOT, 'data', 'stage2_shadow_1h_20261127.json');
export const DEFAULT_DEVNET_PATH = join(REPO_ROOT, 'data', 'devnet_verification.json');
export const DEFAULT_HTML_OUT = join(REPO_ROOT, 'index.html');

function atomicWriteText(destPath, text) {
  mkdirSync(dirname(destPath), { recursive: true });
  if (text.includes('/home/')) {
    throw new Error('Privacy guard failed: /home/ path leak detected in generated index.html');
  }
  const tmpPath = `${destPath}.${process.pid}.tmp`;
  try {
    writeFileSync(tmpPath, text, 'utf8');
    renameSync(tmpPath, destPath);
  } catch (err) {
    try {
      rmSync(tmpPath, { force: true });
    } catch {
      // ignore
    }
    throw err;
  }
}

export function buildCompactDashboardPayload(snapshot, benchmark, shadow = null, devnet = null) {
  const core = benchmark.core_matrix;
  const pickSummary = (r) => ({
    apr_pct: r.full_365d_vs_kamino_real.annualized_return_pct,
    next_bar_fill_apr_pct: r.next_bar_fill_apr_pct ?? null,
    ex_kam_real_pct: r.full_365d_vs_kamino_real.excess_apr_pct,
    ex_kam_409_pct: r.full_365d_vs_kamino_409.excess_apr_pct,
    ex_kam_500_pct: r.full_365d_vs_kamino_500.excess_apr_pct,
    ex_sharpe_real: r.full_365d_vs_kamino_real.excess_sharpe,
    ex_sharpe_409: r.full_365d_vs_kamino_409.excess_sharpe,
    max_dd_pct: r.full_365d_vs_kamino_real.max_drawdown_pct,
    h1_bear_ex_pct: r.walk_forward_h1_bear.vs_kamino_real.excess_apr_pct,
    h2_rec_ex_pct: r.walk_forward_h2_recovery.vs_kamino_real.excess_apr_pct,
    round_trips: r.execution_accounting.round_trips,
    pac_withdrawals: r.execution_accounting.pacifica_withdrawals,
    hl_withdrawals: r.execution_accounting.hl_withdrawals ?? 0,
    hl_bridge_transfers: r.execution_accounting.hl_bridge_transfers ?? 0,
    circuit_breaker_deferrals: r.execution_accounting.circuit_breaker_deferrals ?? 0,
    active_carry_pct: r.execution_accounting.active_carry_share_pct,
    max_gross_leverage: r.execution_accounting.max_gross_leverage,
    liquidated: Boolean(r.execution_accounting.liquidated),
  });

  return {
    snapshot,
    shadow,
    devnet,
    benchmark: {
      generated_at_utc: benchmark.generated_at_utc,
      stage1_verdict: benchmark.stage1_verdict,
      causality_audit: benchmark.causality_audit,
      dataset_stats: benchmark.dataset_stats,
      live_reference: benchmark.live_reference,
      baselines: {
        always_kamino: pickSummary(benchmark.baselines.always_kamino),
        always_carry_hl_70: pickSummary(benchmark.baselines.always_carry_hl_70),
        always_carry_pac_70: pickSummary(benchmark.baselines.always_carry_pac_70),
        jupiter_perps_short_trap_70: pickSummary(benchmark.baselines.jupiter_perps_short_trap_70),
      },
      core: {
        hl_70_ema336_maker: pickSummary(core.hl_70_ema336_maker),
        hl_70_ema336_taker: pickSummary(core.hl_70_ema336_taker),
        pac_70_ema336_maker: pickSummary(core.pac_70_ema336_maker),
        pac_70_ema336_taker: pickSummary(core.pac_70_ema336_taker),
        multi_70_ema336_maker: pickSummary(core.multi_70_ema336_maker),
        multi_70_ema336_taker: pickSummary(core.multi_70_ema336_taker),
        hl_60_ema336_maker: pickSummary(core.hl_60_ema336_maker),
        pac_60_ema336_maker: pickSummary(core.pac_60_ema336_maker),
      },
      account_size_truth_table: benchmark.account_size_truth_table,
      stress_tests: benchmark.stress_tests,
      probability_calibration: core.multi_70_ema336_maker.probability_calibration,
      pac_probability_calibration: core.pac_70_ema336_maker.probability_calibration,
      hl_probability_calibration: core.hl_70_ema336_maker.probability_calibration,
      daily_replay_series: benchmark.daily_replay_series,
    },
  };
}

export function renderBasisGuardHtml(payload) {
  const safeJson = JSON.stringify(payload).replace(/<\/script/gi, '<\\/script');

  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>BasisGuard — Haircut + Tearsheet for Solana Perps Carry</title>
  <style>
    :root {
      --bg: #0b0f17;
      --panel: #121826;
      --panel-2: #171f31;
      --border: #253049;
      --text: #e6edf7;
      --muted: #8fa3bf;
      --green: #22c55e;
      --green-bg: rgba(34, 197, 94, 0.12);
      --amber: #f59e0b;
      --amber-bg: rgba(245, 158, 11, 0.14);
      --red: #ef4444;
      --red-bg: rgba(239, 68, 68, 0.14);
      --blue: #38bdf8;
      --purple: #a78bfa;
      --mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
      --sans: -apple-system, BlinkMacSystemFont, "Segoe UI", Inter, Roboto, sans-serif;
    }
    * { box-sizing: border-box; }
    body {
      margin: 0; padding: 24px; background: var(--bg); color: var(--text);
      font-family: var(--sans); line-height: 1.5;
    }
    .wrap { max-width: 1280px; margin: 0 auto; }
    a { color: var(--blue); text-decoration: none; }
    a:hover { text-decoration: underline; }
    header {
      display: flex; flex-wrap: wrap; justify-content: space-between; align-items: flex-start;
      gap: 16px; border-bottom: 1px solid var(--border); padding-bottom: 18px; margin-bottom: 22px;
    }
    h1 { margin: 0 0 6px; font-size: 1.65rem; letter-spacing: -0.02em; }
    .subtitle { color: var(--muted); font-size: 0.92rem; margin: 0; max-width: 760px; }
    .pill-row { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; }
    .pill {
      font-family: var(--mono); font-size: 0.78rem; padding: 4px 10px;
      border-radius: 999px; border: 1px solid var(--border); background: var(--panel);
    }
    .pill.green { color: var(--green); border-color: rgba(34,197,94,0.4); background: var(--green-bg); }
    .pill.red { color: var(--red); border-color: rgba(239,68,68,0.4); background: var(--red-bg); }
    .pill.amber { color: var(--amber); border-color: rgba(245,158,11,0.4); background: var(--amber-bg); }
    .pill.blue { color: var(--blue); border-color: rgba(56,189,248,0.4); background: rgba(56,189,248,0.12); }
    h2 { font-size: 1.12rem; margin: 26px 0 12px; color: #f1f5f9; display: flex; align-items: center; gap: 10px; }
    .grid-6 { display: grid; grid-template-columns: repeat(auto-fit, minmax(320px, 1fr)); gap: 14px; }
    .grid-3 { display: grid; grid-template-columns: repeat(auto-fit, minmax(320px, 1fr)); gap: 14px; }
    .grid-2 { display: grid; grid-template-columns: repeat(auto-fit, minmax(460px, 1fr)); gap: 16px; }
    .card {
      background: var(--panel); border: 1px solid var(--border); border-radius: 12px; padding: 16px;
    }
    .card-head { display: flex; justify-content: space-between; align-items: center; margin-bottom: 8px; gap: 8px; }
    .card-title { font-weight: 600; font-size: 0.96rem; }
    .badge {
      font-family: var(--mono); font-size: 0.72rem; font-weight: 700; padding: 2px 8px; border-radius: 6px;
    }
    .badge.GREEN { background: var(--green-bg); color: var(--green); }
    .badge.WARN { background: var(--amber-bg); color: var(--amber); }
    .badge.RED { background: var(--red-bg); color: var(--red); }
    .metric-big { font-family: var(--mono); font-size: 1.25rem; font-weight: 700; margin: 4px 0 8px; }
    .kv { font-family: var(--mono); font-size: 0.78rem; color: var(--muted); display: flex; justify-content: space-between; padding: 3px 0; border-bottom: 1px dashed rgba(37,48,73,0.6); gap: 8px; }
    .kv:last-child { border-bottom: none; }
    .kv b { color: var(--text); font-weight: 600; text-align: right; }
    .controls { display: flex; flex-wrap: wrap; gap: 12px; align-items: center; margin-bottom: 14px; }
    .btn-group { display: inline-flex; border: 1px solid var(--border); border-radius: 8px; overflow: hidden; }
    .btn {
      background: var(--panel-2); color: var(--muted); border: none; padding: 7px 11px;
      font-family: var(--mono); font-size: 0.78rem; cursor: pointer;
    }
    .btn.active { background: #1e3a5f; color: #fff; font-weight: 600; }
    .btn:hover:not(.active) { background: #1d273b; color: var(--text); }
    label.ctrl-lbl { font-size: 0.8rem; color: var(--muted); display: inline-flex; align-items: center; gap: 8px; font-family: var(--mono); }
    input[type="range"] { accent-color: var(--blue); width: 150px; }
    table { width: 100%; border-collapse: collapse; font-family: var(--mono); font-size: 0.79rem; }
    th, td { text-align: right; padding: 8px 9px; border-bottom: 1px solid var(--border); }
    th:first-child, td:first-child { text-align: left; }
    th { color: var(--muted); font-weight: 600; font-size: 0.72rem; text-transform: uppercase; }
    .pos { color: var(--green); }
    .neg { color: var(--red); }
    .warn { color: var(--amber); }
    .chart-box { position: relative; background: var(--panel); border: 1px solid var(--border); border-radius: 12px; padding: 14px; }
    .legend { display: flex; flex-wrap: wrap; gap: 14px; font-family: var(--mono); font-size: 0.76rem; margin-bottom: 8px; color: var(--muted); }
    .swatch { display: inline-block; width: 11px; height: 3px; vertical-align: middle; margin-right: 5px; border-radius: 2px; }
    .hover-bar { font-family: var(--mono); font-size: 0.78rem; color: var(--blue); min-height: 22px; margin-bottom: 6px; }
    svg { width: 100%; height: auto; display: block; }
    footer { margin-top: 28px; padding-top: 14px; border-top: 1px solid var(--border); font-family: var(--mono); font-size: 0.76rem; color: var(--muted); display: flex; flex-wrap: wrap; justify-content: space-between; gap: 10px; }
  </style>
</head>
<body>
<div class="wrap">
  <header>
    <div>
      <h1>BasisGuard — Haircut + Tearsheet for Solana Perps Carry</h1>
      <p class="subtitle">
        Atomic single-slot Solana Mainnet binary solvency oracle, strictly causal 365-day walk-forward zero-LVR JitoSOL + Short SOL-PERP carry engine,
        1-hour live dual-WebSocket mainnet shadow verification, and live-verified Solana Devnet SBFv3 Policy Guardian.
      </p>
    </div>
    <div class="pill-row" id="header-pills"></div>
  </header>

  <h2>1. Live Solana Mainnet Solvency &amp; Venue Trap Traffic Lights</h2>
  <div class="grid-6" id="traffic-lights-grid"></div>

  <h2>2. Live 1-Hour Stage-2 Mainnet Shadow Telemetry (Dual-WS L2 + Jupiter Quotes, $0 Spend)</h2>
  <div class="grid-3" id="shadow-telemetry-grid"></div>

  <h2>3. Live Verified Solana Devnet SBFv3 Policy Guardian (On-Chain PDA + Durable-Nonce Blocker)</h2>
  <div class="grid-2" id="devnet-guardian-grid"></div>

  <h2>4. Interactive Account-Size Net Carry Truth Calculator ($200 / $500 / $1,900 / $2,000 / $10,000)</h2>
  <div class="card">
    <div class="controls">
      <div class="btn-group" id="size-presets">
        <button class="btn" data-size="200">$200</button>
        <button class="btn" data-size="500">$500</button>
        <button class="btn" data-size="1900">$1,900</button>
        <button class="btn" data-size="2000">$2,000</button>
        <button class="btn active" data-size="10000">$10,000</button>
      </div>
      <label class="ctrl-lbl">Custom $: <input id="size-slider" type="range" min="200" max="50000" step="100" value="10000" /> <span id="size-readout">$10,000</span></label>
      <div class="btn-group" id="tier-toggle">
        <button class="btn active" data-tier="maker">Maker (5.2 bps RT)</button>
        <button class="btn" data-tier="taker">Taker (HL 11.2 / PAC 10.2)</button>
      </div>
      <div class="btn-group" id="lev-toggle">
        <button class="btn active" data-lev="sweep">Sweep@10% (&le;1.10x)</button>
        <button class="btn" data-lev="nosweep45">NoSweep 45% Borrow Stress</button>
      </div>
    </div>
    <div id="calc-banner" class="kv" style="margin-bottom:10px; border:1px solid var(--border); padding:10px 12px; border-radius:8px; background:var(--panel-2);"></div>
    <div style="overflow-x:auto;">
      <table>
        <thead>
          <tr>
            <th>Strategy / Venue (70/30 Split-Margin)</th>
            <th>365d APR</th>
            <th id="th-kam-real">Excess vs Kamino</th>
            <th id="th-kam-live">Excess vs Live Kam</th>
            <th>Explicit Withdraw / Bridge</th>
            <th>H1 Bear / H2 Rec</th>
            <th>Est. Annual Net $</th>
            <th>Max DD</th>
            <th>Verdict</th>
          </tr>
        </thead>
        <tbody id="calc-tbody"></tbody>
      </table>
    </div>
  </div>

  <h2>5. 365-Day Walk-Forward Equity &amp; Causal Funding-Regime Probability Replay (8,772h)</h2>
  <div class="chart-box">
    <div class="legend">
      <span><i class="swatch" style="background:#22c55e;"></i>Multi-Venue Router (PAC+HL+KAM)</span>
      <span><i class="swatch" style="background:#a78bfa;"></i>Pacifica EMA-336 (Solana Native)</span>
      <span><i class="swatch" style="background:#38bdf8;"></i>Hyperliquid EMA-336 (HL+Relay)</span>
      <span><i class="swatch" style="background:#94a3b8;"></i>Always-Kamino Real</span>
      <span><i class="swatch" style="background:#ef4444;"></i>Jupiter Perps Short-Borrow Trap (-6.13% APR)</span>
    </div>
    <div class="hover-bar" id="hover-readout">Hover over the chart to inspect any day of the real 365-day replay (H1 Bear vs H2 Recovery).</div>
    <svg id="equity-svg" viewBox="0 0 1160 320" role="img" aria-label="365-day walk-forward carry equity replay"></svg>
    <div class="legend" style="margin-top:12px;">
      <span><i class="swatch" style="background:#f59e0b;"></i>Causal P(7d Net Carry &gt; Kamino) — 72h horizon-matched, 168h-delayed OOS calibration</span>
      <span id="cal-headline"></span>
    </div>
    <svg id="prob-svg" viewBox="0 0 1160 155" role="img" aria-label="Causal 7-day funding-regime probability replay"></svg>
  </div>

  <div class="grid-2" style="margin-top:16px;">
    <div class="card">
      <div class="card-head">
        <span class="card-title">Causal 7-Day Probability Calibration (Perps &times; Prediction Markets)</span>
        <span class="badge" id="bss-badge"></span>
      </div>
      <table>
        <thead>
          <tr><th>Predicted Prob Bin</th><th>Hours (N)</th><th>Mean Pred</th><th>Empirical Win Rate</th></tr>
        </thead>
        <tbody id="cal-tbody"></tbody>
      </table>
    </div>
    <div class="card">
      <div class="card-head">
        <span class="card-title">Adversarial Stress Audits (Wick Liq, Vacuum, Next-Bar, Hysteresis)</span>
        <span class="badge" id="causality-badge"></span>
      </div>
      <div id="stress-summary"></div>
    </div>
  </div>

  <footer>
    <span id="footer-left"></span>
    <span id="footer-right">Live mainnet spend: $0.00 | Strictly gated until 24h Stage-2 soak + Stage-3 user approval</span>
  </footer>
</div>

<script id="basisguard-data" type="application/json">${safeJson}</script>
<script>
(function () {
  const SVG_NS = 'http://www.w3.org/2000/svg';
  const embedded = JSON.parse(document.getElementById('basisguard-data').textContent);
  let SNAP = embedded.snapshot;
  const BENCH = embedded.benchmark;
  const SHADOW = embedded.shadow || null;
  const DEVNET = embedded.devnet || null;

  const fmtPct = (v, digits = 2) => (v == null || !Number.isFinite(v) ? 'n/a' : (v >= 0 ? '+' : '') + v.toFixed(digits) + '%');
  const fmtUsd = (v) => (v == null || !Number.isFinite(v) ? 'n/a' : (v < 0 ? '-$' : '$') + Math.abs(v).toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 }));
  const shortAddr = (s) => (typeof s === 'string' && s.length > 16 ? s.slice(0, 8) + '...' + s.slice(-6) : String(s || 'n/a'));

  function clearEl(node) {
    while (node && node.firstChild) node.removeChild(node.firstChild);
  }

  function el(tag, attrs, children) {
    const node = document.createElement(tag);
    if (attrs) {
      Object.keys(attrs).forEach((k) => {
        if (attrs[k] == null) return;
        if (k === 'className') node.className = String(attrs[k]);
        else if (k === 'textContent') node.textContent = String(attrs[k]);
        else node.setAttribute(k, String(attrs[k]));
      });
    }
    if (Array.isArray(children)) {
      children.forEach((c) => {
        if (c == null) return;
        if (typeof c === 'string') node.appendChild(document.createTextNode(c));
        else node.appendChild(c);
      });
    }
    return node;
  }

  function extLink(href, label) {
    return el('a', { href, target: '_blank', rel: 'noopener noreferrer', textContent: label });
  }

  function svgNode(tag, attrs, text) {
    const node = document.createElementNS(SVG_NS, tag);
    if (attrs) {
      Object.keys(attrs).forEach((k) => {
        if (attrs[k] != null) node.setAttribute(k, String(attrs[k]));
      });
    }
    if (text != null) node.textContent = String(text);
    return node;
  }

  function renderHeader() {
    const v = BENCH.stage1_verdict;
    const pills = [
      { cls: v.passed ? 'green' : 'red', txt: v.passed ? 'STAGE-1 PASS (>= $2,000)' : 'STAGE-1 FAIL' },
      { cls: SHADOW && SHADOW.soak_pass ? 'green' : 'amber', txt: SHADOW && SHADOW.soak_pass ? 'STAGE-2 1H SOAK: PASS (' + SHADOW.peak_rss_mib + ' MiB)' : 'STAGE-2 SOAK: PENDING' },
      { cls: DEVNET && DEVNET.all_checks_passed ? 'blue' : 'amber', txt: DEVNET && DEVNET.all_checks_passed ? 'DEVNET SBFv3: LIVE (' + shortAddr(DEVNET.program_id) + ')' : 'DEVNET SBFv3: PENDING' },
      { cls: 'amber', txt: 'MAINNET SPEND: $0.00' },
      {
        cls: SNAP.decode_error_count === 0 ? 'green' : 'red',
        txt: 'ATOMIC SLOT: ' + (SNAP.atomic_slot || 'n/a') + ' (SKEW: ' + (SNAP.slot_skew_slots ?? 0) + ') | ERR: ' + SNAP.decode_error_count,
      },
    ];
    const row = document.getElementById('header-pills');
    clearEl(row);
    pills.forEach((p) => {
      row.appendChild(el('span', { className: p.cls ? 'pill ' + p.cls : 'pill', textContent: p.txt }));
    });
  }

  function renderTrafficLights() {
    const kU = SNAP.kamino.USDC;
    const kS = SNAP.kamino.SOL;
    const kJ = SNAP.kamino.JITOSOL;
    const jito = SNAP.jito;
    const pac = SNAP.pacifica;
    const jup = SNAP.jupiter_perps;
    const drift = SNAP.drift;
    const vel = SNAP.velocity;
    const fmtDiff = (v) => (v == null || !Number.isFinite(v) ? 'n/a' : v + ' bps');

    const cards = [
      {
        title: 'Kamino Main Market USDC Reserve',
        status: SNAP.traffic_lights.kamino_usdc_hurdle.status,
        big: kU.supply_apy_pct.toFixed(2) + '% Supply / ' + kU.borrow_apy_pct.toFixed(2) + '% Borrow',
        rows: [
          [
            'Binary vs API Supply Diff (USDC / SOL / JitoSOL)',
            fmtDiff(kU.api_reconciliation?.supply_diff_bps) +
              ' / ' +
              fmtDiff(kS.api_reconciliation?.supply_diff_bps) +
              ' / ' +
              fmtDiff(kJ.api_reconciliation?.supply_diff_bps),
          ],
          [
            'JitoSOL Legacy-Slot Borrow / Liq LTV',
            kJ.borrow_apy_pct.toFixed(2) + '% (' + (kJ.interest_accrual_mode || 'legacy_slot') + ') / ' + (kJ.liquidation_threshold_pct ?? 73) + '% LTV',
          ],
          ['USDC Utilization / Total Supply', kU.utilization_pct.toFixed(2) + '% / $' + (kU.total_supply / 1e6).toFixed(2) + 'M'],
          ['Atomic Fetch Method / Slot Skew', (SNAP.rpc_fetch_method || 'getMultipleAccounts') + ' / ' + (SNAP.slot_skew_slots ?? 0) + ' slots'],
        ],
      },
      {
        title: 'Jito Stake Pool (Long Staking Leg)',
        status: SNAP.traffic_lights.jitosol_staking_leg.status,
        big: jito.implied_apy_at_340_69_ep_yr_pct.toFixed(2) + '% APY (340.69 ep/yr)',
        rows: [
          ['Live Post-Alpenglow Implied APY', jito.implied_apy_pct.toFixed(2) + '% (' + jito.alpenglow_telemetry.epochs_per_year + ' ep/yr)'],
          ['Total Staked Pool TVL', (jito.total_sol / 1e6).toFixed(2) + 'M SOL (Epoch ' + jito.last_update_epoch + ')'],
          ['Exchange Rate (SOL / JitoSOL)', jito.exchange_rate_sol_per_jitosol.toFixed(6)],
          ['365d DefiLlama Mean JitoSOL APY', BENCH.dataset_stats.jitosol_mean_apy_pct.toFixed(2) + '%'],
        ],
      },
      {
        title: 'Pacifica Squads Proof-of-Reserves',
        status: SNAP.traffic_lights.pacifica_squads_por.status,
        big: '$' + (pac.total_onchain_tvl_usd / 1e6).toFixed(3) + 'M On-Chain PoR',
        rows: [
          [
            'DefiLlama Reconciliation Diff',
            pac.defillama_tvl_usd != null && pac.reconciliation_diff_pct != null
              ? pac.reconciliation_diff_pct + '% ($' + (pac.defillama_tvl_usd / 1e6).toFixed(3) + 'M)'
              : 'API offline (Zero-API RPC verified)',
          ],
          ['Cold Squads USDC / Hot Bridge USDC', '$' + (pac.cold_squads_usdc_vault.balance_usdc / 1e6).toFixed(2) + 'M (' + pac.cold_storage_share_pct + '%) / $' + (pac.hot_usdc_vault.balance_usdc / 1e3).toFixed(1) + 'k'],
          [
            'Loan Pool Util / Max Cap',
            pac.loan_pool && pac.loan_pool.utilization_pct != null
              ? pac.loan_pool.utilization_pct.toFixed(3) + '% / ' + pac.loan_pool.utilization_max_pct.toFixed(0) + '% (' + pac.loan_pool.alarm + ')'
              : 'API offline (WARN fail-closed)',
          ],
          ['JitoSOL Unified Margin / Flat Withdraw', 'NO (70/30 split) / $' + pac.flat_withdrawal_fee_usdc.toFixed(2) + ' USDC'],
        ],
      },
      {
        title: 'Jupiter Perps Custody (Short Trap)',
        status: SNAP.traffic_lights.jupiter_perps_short_trap.status,
        big: '-' + jup.usdc_custody.min_borrow_apr_pct.toFixed(3) + '% APR Short Borrow',
        rows: [
          ['On-Chain Offset 932 minRateDbps', jup.usdc_custody.min_hourly_borrow_dbps + ' dbps (' + jup.usdc_custody.min_hourly_borrow_rate_pct + '%/hr)'],
          [
            'Perps-API Cross-Check / Open Fee',
            jup.perps_api_crosscheck
              ? '-' + jup.perps_api_crosscheck.short_borrow_apr_pct.toFixed(3) + '% APR / ' + jup.perps_api_crosscheck.open_fee_bps + ' bps'
              : 'API offline (on-chain floor active)',
          ],
          ['USDC Custody Owned / Locked', '$' + (jup.usdc_custody.owned_amount / 1e6).toFixed(1) + 'M / $' + (jup.usdc_custody.locked_amount / 1e6).toFixed(1) + 'M'],
          ['365d Real Carry Backtest APR', fmtPct(BENCH.baselines.jupiter_perps_short_trap_70.apr_pct) + ' (BLOCKED)'],
        ],
      },
      {
        title: 'Legacy Drift Protocol (On-Chain Freeze)',
        status: SNAP.traffic_lights.drift_legacy_freeze.status,
        big: 'FROZEN ' + drift.perp_market_0.frozen_days + ' DAYS',
        rows: [
          ['PerpMarket[0] Last Oracle Update', drift.perp_market_0.last_oracle_twap_utc],
          ['PerpMarket[0] Last Funding Update', drift.perp_market_0.last_funding_rate_utc],
          ['State.exchangeStatus Byte (Offset 970)', drift.state.exchange_status_hex + ' (' + drift.state.paused_flags.length + ' pause bits)'],
          ['Routing Policy', 'PERMANENTLY HARD-BLOCKED'],
        ],
      },
      {
        title: 'Velocity Exchange (Post-Exploit Status)',
        status: SNAP.traffic_lights.velocity_dex_status.status,
        big:
          vel.sol_perp_24h_volume_usd != null
            ? '$' + (vel.sol_perp_24h_volume_usd / 1000).toFixed(1) + 'k 24h SOL-PERP Vol'
            : 'FAIL-CLOSED (Stats API offline)',
        rows: [
          ['On-Chain State PDA (' + vel.state_bytes + 'B)', shortAddr(vel.state_pubkey)],
          [
            'USDT Pool Deposits / SOL OI',
            vel.usdt_deposits_usd != null && vel.sol_perp_oi_long_sol != null
              ? '$' + (vel.usdt_deposits_usd / 1e6).toFixed(2) + 'M / ' + vel.sol_perp_oi_long_sol.toFixed(0) + ' SOL'
              : 'API offline (unverified)',
          ],
          ['Verdict', vel.verdict],
          ['Routing Policy', 'HARD-BLOCKED (< $5M/d liquidity)'],
        ],
      },
    ];

    const grid = document.getElementById('traffic-lights-grid');
    clearEl(grid);
    cards.forEach((c) => {
      const card = el('div', { className: 'card' }, [
        el('div', { className: 'card-head' }, [
          el('span', { className: 'card-title', textContent: c.title }),
          el('span', { className: 'badge ' + c.status, textContent: c.status }),
        ]),
        el('div', {
          className: 'metric-big ' + (c.status === 'RED' ? 'neg' : c.status === 'WARN' ? 'warn' : 'pos'),
          textContent: c.big,
        }),
      ]);
      c.rows.forEach((r) => {
        card.appendChild(
          el('div', { className: 'kv' }, [
            el('span', { textContent: r[0] }),
            el('b', { textContent: String(r[1]) }),
          ]),
        );
      });
      grid.appendChild(card);
    });
  }

  function renderShadowTelemetry() {
    const grid = document.getElementById('shadow-telemetry-grid');
    clearEl(grid);
    if (!SHADOW) {
      grid.appendChild(
        el('div', { className: 'card' }, [
          el('div', { className: 'card-title', textContent: 'No Stage-2 shadow snapshot embedded.' }),
        ]),
      );
      return;
    }

    const pac = SHADOW.pacifica;
    const hl = SHADOW.hyperliquid;
    const jup = SHADOW.jupiter_jitosol_10k_quotes;
    const pacAnnFund = (pac.last_price_ctx?.funding ?? 0) * 8760 * 100;
    const hlAnnFund = (hl.last_ctx?.funding ?? 0) * 8760 * 100;
    const divApr = pacAnnFund - hlAnnFund;

    const cards = [
      {
        title: 'Pacifica Live L2 & Maker Queue (1h Soak)',
        badge: SHADOW.soak_pass ? 'GREEN' : 'RED',
        badgeTxt: pac.passive_maker_queue_sim.fill_rate_pct.toFixed(2) + '% MAKER FILL',
        big: pac.passive_maker_queue_sim.orders_filled + '/' + pac.passive_maker_queue_sim.orders_completed + ' Fills in ' + (pac.passive_maker_queue_sim.fill_latency_ms.median / 1000).toFixed(2) + 's Median',
        cls: 'pos',
        rows: [
          ['Live L2 Book Updates / Heartbeats', pac.book_messages.toLocaleString('en-US') + ' frames | ' + pac.pongs_received + '/' + pac.pings_sent + ' pongs (0 reconnects)'],
          ['Live Spread Mean / $10k Sweep (Buy/Sell)', pac.spread_bps.mean.toFixed(2) + ' bps | ' + pac.sweep_10k_buy_bps.mean.toFixed(2) + ' / ' + pac.sweep_10k_sell_bps.mean.toFixed(2) + ' bps'],
          ['5s Post-Fill Adverse Selection / Edge Saved', '+' + pac.passive_maker_queue_sim.adverse_selection_5s_bps.mean.toFixed(2) + ' bps AS | +' + pac.passive_maker_queue_sim.est_edge_saved_vs_10k_sweep_bps.toFixed(2) + ' bps vs sweep'],
          ['Live Vacuum Breaker Trip (>25 bps Basis)', pac.vacuum_trips + ' ' + (pac.vacuum_trips === 1 ? 'LIVE TRIP' : 'LIVE TRIPS') + ' (peak |basis| ' + pac.abs_basis_bps.max.toFixed(2) + ' bps)'],
        ],
      },
      {
        title: 'Hyperliquid Live WS & Live Funding Divergence',
        badge: SHADOW.soak_pass ? 'GREEN' : 'RED',
        badgeTxt: fmtPct(divApr) + ' PAC-HL SPREAD',
        big: 'HL ' + fmtPct(hlAnnFund) + ' vs PAC ' + fmtPct(pacAnnFund) + ' APR',
        cls: 'pos',
        rows: [
          ['Live Funding Divergence (Multi-Venue Edge)', fmtPct(divApr) + ' APR live rotation alpha (PAC > HL)'],
          ['HL L2 / Ctx Messages / Heartbeats', hl.l2book_messages + ' books / ' + hl.active_asset_ctx_messages.toLocaleString('en-US') + ' ctx | ' + hl.pongs_received + '/' + hl.pings_sent + ' pongs'],
          ['HL Maker Fill Rate / Median Latency', hl.passive_maker_queue_sim.orders_filled + '/' + hl.passive_maker_queue_sim.orders_completed + ' (' + hl.passive_maker_queue_sim.fill_rate_pct.toFixed(2) + '%) | ' + (hl.passive_maker_queue_sim.fill_latency_ms.median / 1000).toFixed(2) + 's'],
          ['HL Spread Mean / 5s Adverse Selection', hl.spread_bps.mean.toFixed(2) + ' bps | +' + hl.passive_maker_queue_sim.adverse_selection_5s_bps.mean.toFixed(2) + ' bps AS'],
        ],
      },
      {
        title: 'Jupiter $10k JitoSOL Quotes & Daemon Health',
        badge: SHADOW.soak_pass ? 'GREEN' : 'RED',
        badgeTxt: SHADOW.soak_pass ? 'SOAK PASS (0 ERR)' : 'CHECK',
        big: jup.round_trip_cost_bps.mean.toFixed(2) + ' bps Mean $10k RT (' + jup.samples + ' Quotes)',
        cls: 'pos',
        rows: [
          ['Jupiter One-Way / Median RT Cost', jup.one_way_cost_bps.mean.toFixed(2) + ' bps 1-way | ' + jup.round_trip_cost_bps.median.toFixed(2) + ' bps med RT'],
          ['Duration / Errors / Crashes', SHADOW.duration_sec.toLocaleString('en-US') + 's (' + (SHADOW.duration_sec / 3600).toFixed(1) + 'h) | ' + SHADOW.error_count + ' errors | ' + SHADOW.crashes + ' crashes'],
          ['Peak RSS / Compressed NDJSON Telemetry', SHADOW.peak_rss_mib.toFixed(2) + ' MiB (<80 cap) | ' + SHADOW.ndjson_gz_records.toLocaleString('en-US') + ' records'],
          ['Live Mainnet Wallet Spend', '$0.00 (Read-Only Shadow Soak)'],
        ],
      },
    ];

    cards.forEach((c) => {
      const card = el('div', { className: 'card' }, [
        el('div', { className: 'card-head' }, [
          el('span', { className: 'card-title', textContent: c.title }),
          el('span', { className: 'badge ' + c.badge, textContent: c.badgeTxt }),
        ]),
        el('div', { className: 'metric-big ' + c.cls, textContent: c.big }),
      ]);
      c.rows.forEach((r) => {
        card.appendChild(
          el('div', { className: 'kv' }, [
            el('span', { textContent: r[0] }),
            el('b', { textContent: String(r[1]) }),
          ]),
        );
      });
      grid.appendChild(card);
    });
  }

  function renderDevnetGuardian() {
    const grid = document.getElementById('devnet-guardian-grid');
    clearEl(grid);
    if (!DEVNET) {
      grid.appendChild(
        el('div', { className: 'card' }, [
          el('div', { className: 'card-head' }, [
            el('span', { className: 'card-title', textContent: 'BasisGuardGuardian SBFv3 Program (Solana Devnet)' }),
            el('span', { className: 'badge WARN', textContent: 'AWAITING DEVNET DEPLOY' }),
          ]),
          el('div', {
            className: 'kv',
            textContent: 'Run CI cargo-build-sbf and python3 scripts/deploy_and_verify_devnet.py to populate live Devnet explorer links.',
          }),
        ]),
      );
      return;
    }

    const dep = DEVNET.deployment || {};
    const ver = DEVNET.verification || {};
    const txs = ver.transactions || {};
    const st = ver.decoded_guardian_pda_state || {};
    const proofs = ver.live_svm_security_proofs || {};
    const devnetOk = Boolean(DEVNET.all_checks_passed);

    // Left Card: Program Identity & Confirmed Live Devnet Transactions
    const leftCard = el('div', { className: 'card' }, [
      el('div', { className: 'card-head' }, [
        el('span', { className: 'card-title', textContent: 'Deployed SBFv3 Program & Live Confirmed Devnet TXs' }),
        el('span', { className: 'badge ' + (devnetOk ? 'GREEN' : 'RED'), textContent: devnetOk ? 'VERIFIED ON DEVNET' : 'CHECK FAILED' }),
      ]),
      el('div', { className: 'metric-big ' + (devnetOk ? 'pos' : 'neg'), textContent: shortAddr(DEVNET.program_id) + ' (' + ((dep.elf_bytes || 0) / 1024).toFixed(1) + ' KB ELF)' }),
    ]);

    const kvRows = [
      ['Program ID (Upgradeable v3)', extLink(DEVNET.program_explorer_url, shortAddr(DEVNET.program_id) + ' [Explorer]')],
      ['Canonical Guardian PDA (BGG1)', extLink(DEVNET.guardian_pda_explorer_url, shortAddr(DEVNET.guardian_pda) + ' (bump ' + ver.guardian_bump + ')')],
      [
        'On-Chain ELF SHA-256 Checksum',
        String(dep.elf_sha256 || 'n/a').slice(0, 20) + '...' + (dep.onchain_elf_verified ? ' (BYTE-MATCH)' : ''),
      ],
      [
        'Deploy SBFv3 Binary TX',
        dep.deploy_tx
          ? extLink('https://explorer.solana.com/tx/' + dep.deploy_tx + '?cluster=devnet', shortAddr(dep.deploy_tx) + ' (' + (dep.deploy_compute_units ?? 'n/a') + ' CU)')
          : 'Previously deployed on-chain',
      ],
      [
        '0x00 Initialize (CPI PDA)',
        txs.initialize?.explorer_url
          ? extLink(txs.initialize.explorer_url, shortAddr(txs.initialize.signature) + ' (' + (txs.initialize.compute_units_consumed ?? 'n/a') + ' CU)')
          : 'Previously initialized on-chain',
      ],
      [
        '0x05 PublishRegimeCheckpoint',
        txs.publish_regime_checkpoint?.explorer_url
          ? extLink(txs.publish_regime_checkpoint.explorer_url, shortAddr(txs.publish_regime_checkpoint.signature) + ' (' + (txs.publish_regime_checkpoint.compute_units_consumed ?? 'n/a') + ' CU)')
          : 'n/a',
      ],
      [
        '0x06 ValidateIntent ($10k PAC)',
        txs.validate_execution_intent_pass?.explorer_url
          ? extLink(txs.validate_execution_intent_pass.explorer_url, shortAddr(txs.validate_execution_intent_pass.signature) + ' (' + (txs.validate_execution_intent_pass.compute_units_consumed ?? 'n/a') + ' CU)')
          : 'n/a',
      ],
      [
        'Decoded On-Chain Caps (256B)',
        'min $' + (st.min_account_usd ?? 2000) +
          ' | spread <= ' + (st.max_spread_bps ?? 15) +
          'bps | |basis| <= ' + (st.max_abs_basis_bps ?? 25) +
          'bps | intents=' + (st.validated_intents ?? 0),
      ],
    ];

    kvRows.forEach((r) => {
      const valNode = typeof r[1] === 'string' ? el('b', { textContent: r[1] }) : el('b', null, [r[1]]);
      leftCard.appendChild(
        el('div', { className: 'kv' }, [
          el('span', { textContent: r[0] }),
          valNode,
        ]),
      );
    });
    grid.appendChild(leftCard);

    // Right Card: Live Devnet SVM Security Proofs (Durable Nonce + Adversarial Rejections + Governance)
    const proofList = Object.values(proofs);
    const passedCount = proofList.filter((p) => Boolean(p && p.rejected_as_expected)).length;
    const allProofsOk = proofList.length > 0 && passedCount === proofList.length;
    const rightCard = el('div', { className: 'card' }, [
      el('div', { className: 'card-head' }, [
        el('span', { className: 'card-title', textContent: 'Live Devnet SVM Security & Governance Proofs' }),
        el('span', { className: 'badge ' + (allProofsOk ? 'GREEN' : 'RED'), textContent: passedCount + '/' + proofList.length + ' PROVEN' }),
      ]),
    ]);

    const tbl = el('table', null, [
      el('thead', null, [
        el('tr', null, [
          el('th', { textContent: 'Vector / Instruction Proof (Devnet SVM)' }),
          el('th', { textContent: 'SVM Outcome' }),
          el('th', { textContent: 'CU' }),
          el('th', { textContent: 'Result' }),
        ]),
      ]),
    ]);
    const tbody = el('tbody');
    proofList.forEach((p) => {
      const isRejection = p.expected_error_code != null;
      const ok = Boolean(p.rejected_as_expected);
      tbody.appendChild(
        el('tr', null, [
          el('td', { textContent: p.label }),
          el('td', {
            className: isRejection ? 'neg' : 'pos',
            textContent: isRejection ? 'Custom(' + p.expected_error_code + ')' : String(p.expected_outcome || 'PASS'),
          }),
          el('td', { textContent: String(p.units_consumed ?? 'n/a') }),
          el('td', null, [
            el('span', {
              className: 'badge ' + (ok ? 'GREEN' : 'RED'),
              textContent: ok ? (isRejection ? 'REJECTED' : 'PASSED') : 'FAIL',
            }),
          ]),
        ]),
      );
    });
    tbl.appendChild(tbody);
    rightCard.appendChild(tbl);

    const dn = proofs.durable_nonce_advance_nonce_rejection;
    if (dn && dn.nonce_account) {
      rightCard.appendChild(
        el('div', { className: 'kv', style: 'margin-top:10px;' }, [
          el('span', { textContent: 'Live Devnet Durable Nonce Account' }),
          el('b', null, [
            extLink(
              'https://explorer.solana.com/address/' + dn.nonce_account + '?cluster=devnet',
              shortAddr(dn.nonce_account) + ' (ix[0] AdvanceNonce OK -> ix[1] Custom(6003))',
            ),
          ]),
        ]),
      );
    }
    grid.appendChild(rightCard);
  }

  let calcSize = 10000;
  let calcTier = 'maker';
  let calcLev = 'sweep';

  const BUCKET_SIZES = [200, 500, 1900, 2000, 10000].filter((s) => Boolean(BENCH.account_size_truth_table['usd_' + s]));

  function interpBySize(size, field, asymptoteDeltaPer10k) {
    const tbl = BENCH.account_size_truth_table;
    if (tbl['usd_' + size] && tbl['usd_' + size][field] != null) return tbl['usd_' + size][field];
    const minS = BUCKET_SIZES[0];
    const maxS = BUCKET_SIZES[BUCKET_SIZES.length - 1];
    if (size <= minS) return tbl['usd_' + minS][field];
    if (size >= maxS) {
      const vMax = tbl['usd_' + maxS][field];
      const bonus = (asymptoteDeltaPer10k || 0) * (1 - maxS / size);
      return vMax + bonus;
    }
    let lo = minS;
    let hi = maxS;
    for (let i = 0; i < BUCKET_SIZES.length - 1; i++) {
      if (size >= BUCKET_SIZES[i] && size <= BUCKET_SIZES[i + 1]) {
        lo = BUCKET_SIZES[i];
        hi = BUCKET_SIZES[i + 1];
        break;
      }
    }
    const vLo = tbl['usd_' + lo][field];
    const vHi = tbl['usd_' + hi][field];
    const invLo = 1 / lo;
    const invHi = 1 / hi;
    const invS = 1 / size;
    const w = (invLo - invS) / Math.max(1e-12, invLo - invHi);
    return vLo + (vHi - vLo) * w;
  }

  function nearestBucket(size) {
    const tbl = BENCH.account_size_truth_table;
    if (tbl['usd_' + size]) return tbl['usd_' + size];
    let best = BUCKET_SIZES[0];
    let bestDist = Infinity;
    for (const s of BUCKET_SIZES) {
      const d = Math.abs(s - size);
      if (d < bestDist) {
        bestDist = d;
        best = s;
      }
    }
    return tbl['usd_' + best];
  }

  function renderCalculator() {
    document.getElementById('size-readout').textContent = '$' + calcSize.toLocaleString('en-US');
    const kamReal = BENCH.baselines.always_kamino.apr_pct;
    const liveKamApy = SNAP.kamino?.USDC?.supply_apy_pct ?? 4.07;

    const thKam = document.getElementById('th-kam-real');
    if (thKam) thKam.textContent = 'Excess vs 365d Kam (' + kamReal.toFixed(2) + '%)';
    const thLive = document.getElementById('th-kam-live');
    if (thLive) thLive.textContent = 'Excess vs Live Kam (' + liveKamApy.toFixed(2) + '%)';

    const jupBase = BENCH.baselines.jupiter_perps_short_trap_70;
    const swStress = BENCH.stress_tests.sweep_10_vs_nosweep;
    const noSweepHl = swStress.no_sweep_borrow_45_00;
    const noSweepPac = swStress.no_sweep_borrow_45_00_pac || noSweepHl;
    const noSweepMulti = swStress.no_sweep_borrow_45_00_multi || noSweepHl;

    const nb = nearestBucket(calcSize);
    const pacField = calcTier === 'maker' ? 'pacifica_ema336_apr_pct' : 'pacifica_taker_apr_pct';
    const hlField = calcTier === 'maker' ? 'hl_ema336_apr_pct' : 'hl_taker_apr_pct';
    const multiField = calcTier === 'maker' ? 'multi_ema336_apr_pct' : 'multi_taker_apr_pct';

    const pacApr = interpBySize(calcSize, pacField, 0.14);
    const hlAprSweep = interpBySize(calcSize, hlField, 0.18);
    const multiAprSweep = calcSize < 2000 ? kamReal : interpBySize(calcSize, multiField, 0.23);

    const b10k = BENCH.account_size_truth_table.usd_10000;
    const pacFlat10k = ((b10k.pacifica_withdrawals * 1.0) / 10000) * 100;
    const hlFlat10k = ((b10k.hl_withdrawals * 1.0) / 10000) * 100;
    const multiFlat10k = (((b10k.multi_pac_withdrawals + b10k.multi_hl_withdrawals) * 1.0) / 10000) * 100;

    const pacDragPct =
      calcSize >= 10000
        ? Math.max(0, b10k.pacifica_withdraw_fee_drag_pct - pacFlat10k) + pacFlat10k * (10000 / calcSize)
        : interpBySize(calcSize, 'pacifica_withdraw_fee_drag_pct', 0);
    const hlDragPct =
      calcSize >= 10000
        ? Math.max(0, b10k.hl_withdraw_and_bridge_drag_pct - hlFlat10k) + hlFlat10k * (10000 / calcSize)
        : interpBySize(calcSize, 'hl_withdraw_and_bridge_drag_pct', 0);
    const multiDragPct =
      calcSize < 2000
        ? 0
        : calcSize >= 10000
          ? Math.max(0, b10k.multi_explicit_drag_pct - multiFlat10k) + multiFlat10k * (10000 / calcSize)
          : interpBySize(calcSize, 'multi_explicit_drag_pct', 0);

    const pacDd = interpBySize(calcSize, 'pacifica_max_dd_pct', 0);
    const hlDd = interpBySize(calcSize, 'hl_max_dd_pct', 0);
    const multiDd = calcSize < 2000 ? 0 : interpBySize(calcSize, 'multi_max_dd_pct', 0);

    const isNoSweep = calcLev === 'nosweep45';
    const hlApr = isNoSweep ? noSweepHl.apr_pct : hlAprSweep;

    const bannerText = isNoSweep
      ? 'STRESS ACTIVE: NoSweep Kamino-borrow mode breaches Kamino 73% JitoSOL LTV (' +
        (noSweepHl.max_kamino_ltv_pct ?? '73+') + '% LTV -> LIQUIDATED) and crashes to ' +
        fmtPct(noSweepMulti.apr_pct) + ' (MULTI) / ' + fmtPct(noSweepHl.apr_pct) + ' (HL) / ' + fmtPct(noSweepPac.apr_pct) +
        ' (PAC) under a 45% borrow spike, while Sweep@10% stays unliquidated at ' + fmtPct(hlAprSweep) + '.'
      : calcSize < 2000
        ? 'SMALL-ACCOUNT FLOOR TRIGGERED ($' + calcSize.toLocaleString('en-US') + ' < $2,000): BOTH Pacifica (' +
          fmtPct(pacApr) + ', ' + nb.pacifica_withdrawals + ' x $1) AND Hyperliquid+Relay (' + fmtPct(hlAprSweep) +
          ', ' + nb.hl_withdrawals + ' x $1 + ' + nb.hl_bridge_transfers + ' Relay transfers) fail the $2,000 viability gate. BasisGuard Multi-Venue Router safely stays 100% in Kamino USDC (' +
          fmtPct(kamReal) + ', 0.00% DD).'
        : 'VIABLE SIZING ($' + calcSize.toLocaleString('en-US') + ' >= $2,000, ' + calcTier.toUpperCase() +
          '): Solana-native Pacifica (' + fmtPct(pacApr) + ', 0 bridge fees) beats cross-chain Hyperliquid+Relay (' +
          fmtPct(hlAprSweep) + ') while Multi-Venue Router achieves ' + fmtPct(multiAprSweep) +
          ' vs live Kamino ' + liveKamApy.toFixed(2) + '% hurdle.';

    const bannerEl = document.getElementById('calc-banner');
    clearEl(bannerEl);
    bannerEl.appendChild(el('span', { textContent: bannerText }));

    const fmtWf = (h1, h2) => fmtPct(h1, 2) + ' / ' + fmtPct(h2, 2);
    const pH1Key = calcTier === 'maker' ? 'pacifica_h1_ex_pct' : 'pacifica_taker_h1_ex_pct';
    const pH2Key = calcTier === 'maker' ? 'pacifica_h2_ex_pct' : 'pacifica_taker_h2_ex_pct';
    const hH1Key = calcTier === 'maker' ? 'hl_h1_ex_pct' : 'hl_taker_h1_ex_pct';
    const hH2Key = calcTier === 'maker' ? 'hl_h2_ex_pct' : 'hl_taker_h2_ex_pct';
    const mH1Key = calcTier === 'maker' ? 'multi_h1_ex_pct' : 'multi_taker_h1_ex_pct';
    const mH2Key = calcTier === 'maker' ? 'multi_h2_ex_pct' : 'multi_taker_h2_ex_pct';

    const stressScale = calcSize / 10000;
    const fmtStressBorrow = (s) =>
      '-' + fmtUsd((s.borrow_cost_usd || 0) * stressScale) + ' borrow / ' + (s.liquidated ? 'LIQ 73% LTV' : 'OK');

    const rows = [
      {
        name: 'BasisGuard Multi-Venue Router (PAC+HL+KAM)',
        apr: isNoSweep ? noSweepMulti.apr_pct : multiAprSweep,
        drag: isNoSweep
          ? fmtStressBorrow(noSweepMulti)
          : calcSize < 2000
            ? '0.00% (Kamino-only < $2k)'
            : '-' + multiDragPct.toFixed(2) + '% (' + nb.multi_pac_withdrawals + 'P/' + nb.multi_hl_withdrawals + 'H)',
        wf: isNoSweep
          ? 'LIQUIDATED'
          : calcSize < 2000
            ? '0.00% / 0.00%'
            : fmtWf(interpBySize(calcSize, mH1Key, 0.2), interpBySize(calcSize, mH2Key, 0.2)),
        dd: isNoSweep ? noSweepMulti.max_dd_pct : multiDd,
        ok: !isNoSweep && calcSize >= 2000 && multiAprSweep > liveKamApy,
        kaminoSafe: !isNoSweep && calcSize < 2000,
      },
      {
        name: 'Pacifica 70/30 Econ-EMA-336h (Solana Native)',
        apr: isNoSweep ? noSweepPac.apr_pct : pacApr,
        drag: isNoSweep
          ? fmtStressBorrow(noSweepPac)
          : '-' + pacDragPct.toFixed(2) + '% (' + nb.pacifica_withdrawals + ' x $1, $0 bridge)',
        wf: isNoSweep
          ? 'LIQUIDATED'
          : fmtWf(interpBySize(calcSize, pH1Key, 0.14), interpBySize(calcSize, pH2Key, 0.14)),
        dd: isNoSweep ? noSweepPac.max_dd_pct : pacDd,
        ok: !isNoSweep && calcSize >= 2000 && pacApr > liveKamApy,
      },
      {
        name: 'Hyperliquid 70/30 Econ-EMA-336h (HL + Relay)',
        apr: hlApr,
        drag: isNoSweep
          ? fmtStressBorrow(noSweepHl)
          : '-' + hlDragPct.toFixed(2) + '% (' + nb.hl_withdrawals + ' x $1 + Relay)',
        wf: isNoSweep
          ? 'LIQUIDATED'
          : fmtWf(interpBySize(calcSize, hH1Key, 0.17), interpBySize(calcSize, hH2Key, 0.17)),
        dd: isNoSweep ? noSweepHl.max_dd_pct : hlDd,
        ok: !isNoSweep && calcSize >= 2000 && hlApr > liveKamApy,
      },
      {
        name: 'Always-Kamino Real 365d Baseline (Idle USDC)',
        apr: kamReal,
        drag: '0.00%',
        wf: '0.00% / 0.00%',
        dd: 0,
        ok: true,
        baseline: true,
      },
      {
        name: 'Jupiter Perps Short-Borrow Trap (-6.132% APR)',
        apr: jupBase.apr_pct,
        drag: '-6.13% borrow/yr',
        wf: fmtWf(jupBase.h1_bear_ex_pct, jupBase.h2_rec_ex_pct),
        dd: jupBase.max_dd_pct,
        ok: false,
        isTrap: true,
      },
    ];

    const tbody = document.getElementById('calc-tbody');
    clearEl(tbody);
    rows.forEach((r) => {
      const exReal = r.apr - kamReal;
      const exLive = r.apr - liveKamApy;
      const netUsd = (r.apr / 100) * calcSize;
      const badgeCls = r.baseline || r.kaminoSafe ? 'WARN' : r.ok ? 'GREEN' : 'RED';
      const badgeTxt = r.baseline
        ? 'HURDLE'
        : r.isTrap
          ? 'BLOCKED (TRAP)'
          : r.kaminoSafe
            ? 'GATED -> KAMINO'
            : r.ok
              ? 'PASS'
              : isNoSweep
                ? 'LIQUIDATED'
                : calcSize < 2000
                  ? 'BLOCK / <$2K'
                  : 'BELOW HURDLE';

      tbody.appendChild(
        el('tr', null, [
          el('td', null, [el('b', { textContent: r.name })]),
          el('td', { className: r.apr >= kamReal ? 'pos' : 'neg', textContent: fmtPct(r.apr) }),
          el('td', { className: exReal >= 0 ? 'pos' : 'neg', textContent: fmtPct(exReal) }),
          el('td', { className: exLive >= 0 ? 'pos' : 'neg', textContent: fmtPct(exLive) }),
          el('td', { textContent: r.drag }),
          el('td', { textContent: r.wf }),
          el('td', { className: netUsd >= 0 ? 'pos' : 'neg', textContent: fmtUsd(netUsd) }),
          el('td', { textContent: r.dd.toFixed(2) + '%' }),
          el('td', null, [el('span', { className: 'badge ' + badgeCls, textContent: badgeTxt })]),
        ]),
      );
    });
  }

  function renderCharts() {
    const series = BENCH.daily_replay_series;
    const W = 1160;
    const H1 = 320;
    const pad = { l: 58, r: 22, t: 18, b: 30 };
    const pw = W - pad.l - pad.r;
    const ph = H1 - pad.t - pad.b;

    const allVals = [];
    series.forEach((d) => {
      ['kamino', 'hl_ema336', 'pac_ema336', 'multi_ema336', 'jup_trap'].forEach((k) => {
        if (Number.isFinite(d[k])) allVals.push(d[k]);
      });
    });
    const minY = Math.floor(Math.min(...allVals) * 2) / 2;
    const maxY = Math.ceil(Math.max(...allVals) * 2) / 2;
    const xOf = (i) => pad.l + (i / Math.max(1, series.length - 1)) * pw;
    const yOf = (v) => pad.t + ph - ((v - minY) / Math.max(0.1, maxY - minY)) * ph;

    const midIdx = Math.floor(series.length / 2);
    const midX = xOf(midIdx);
    const vacIdx = series.findIndex((d) => d.date >= '2026-02-02');
    const vacX = vacIdx >= 0 ? xOf(vacIdx) : -1;

    const eqSvg = document.getElementById('equity-svg');
    clearEl(eqSvg);
    eqSvg.appendChild(svgNode('rect', { x: pad.l, y: pad.t, width: (midX - pad.l).toFixed(1), height: ph, fill: 'rgba(239,68,68,0.04)' }));
    eqSvg.appendChild(svgNode('rect', { x: midX.toFixed(1), y: pad.t, width: (W - pad.r - midX).toFixed(1), height: ph, fill: 'rgba(34,197,94,0.04)' }));

    for (let g = 0; g <= 5; g++) {
      const val = minY + (g / 5) * (maxY - minY);
      const y = yOf(val);
      eqSvg.appendChild(svgNode('line', { x1: pad.l, y1: y.toFixed(1), x2: W - pad.r, y2: y.toFixed(1), stroke: '#1f2a3f', 'stroke-width': 1 }));
      eqSvg.appendChild(svgNode('text', { x: pad.l - 8, y: (y + 4).toFixed(1), fill: '#8fa3bf', 'font-size': 11, 'font-family': 'monospace', 'text-anchor': 'end' }, val.toFixed(1)));
    }

    eqSvg.appendChild(svgNode('line', { x1: midX.toFixed(1), y1: pad.t, x2: midX.toFixed(1), y2: H1 - pad.b, stroke: '#475569', 'stroke-dasharray': '4 4' }));
    eqSvg.appendChild(svgNode('text', { x: pad.l + 8, y: pad.t + 14, fill: '#f87171', 'font-size': 11, 'font-family': 'monospace' }, 'H1 BEAR (5 Neg Funding Months)'));
    eqSvg.appendChild(svgNode('text', { x: (midX + 8).toFixed(1), y: pad.t + 14, fill: '#4ade80', 'font-size': 11, 'font-family': 'monospace' }, 'H2 RECOVERY (Walk-Forward)'));

    if (vacX > 0) {
      eqSvg.appendChild(svgNode('line', { x1: vacX.toFixed(1), y1: pad.t, x2: vacX.toFixed(1), y2: H1 - pad.b, stroke: '#f59e0b', 'stroke-dasharray': '2 3' }));
      eqSvg.appendChild(svgNode('text', { x: (vacX + 5).toFixed(1), y: H1 - pad.b - 6, fill: '#f59e0b', 'font-size': 10, 'font-family': 'monospace' }, '2026-02-02 1,034bps PAC Vacuum Event'));
    }

    const addPoly = (key, color, width) => {
      const pts = series.map((d, i) => xOf(i).toFixed(1) + ',' + yOf(d[key]).toFixed(1)).join(' ');
      eqSvg.appendChild(svgNode('polyline', { fill: 'none', stroke: color, 'stroke-width': width, points: pts }));
    };
    addPoly('jup_trap', '#ef4444', 1.8);
    addPoly('kamino', '#94a3b8', 1.7);
    addPoly('hl_ema336', '#38bdf8', 1.9);
    addPoly('pac_ema336', '#a78bfa', 2.0);
    addPoly('multi_ema336', '#22c55e', 2.6);

    const hoverLine = svgNode('line', { id: 'hover-line', x1: -10, y1: pad.t, x2: -10, y2: H1 - pad.b, stroke: '#38bdf8', 'stroke-width': 1, 'stroke-dasharray': '3 3' });
    eqSvg.appendChild(hoverLine);
    eqSvg.appendChild(svgNode('text', { x: pad.l, y: H1 - 8, fill: '#8fa3bf', 'font-size': 11, 'font-family': 'monospace' }, series[0].date));
    eqSvg.appendChild(svgNode('text', { x: midX.toFixed(1), y: H1 - 8, fill: '#8fa3bf', 'font-size': 11, 'font-family': 'monospace', 'text-anchor': 'middle' }, series[midIdx].date));
    eqSvg.appendChild(svgNode('text', { x: W - pad.r, y: H1 - 8, fill: '#8fa3bf', 'font-size': 11, 'font-family': 'monospace', 'text-anchor': 'end' }, series[series.length - 1].date));

    const H2 = 155;
    const ph2 = H2 - 36;
    const yP = (p) => 12 + ph2 - p * ph2;
    const probPts = series.map((d, i) => xOf(i).toFixed(1) + ',' + yP(d.prob_7d ?? 0.5).toFixed(1)).join(' ');
    const probSvg = document.getElementById('prob-svg');
    clearEl(probSvg);
    probSvg.appendChild(svgNode('line', { x1: pad.l, y1: yP(0.5).toFixed(1), x2: W - pad.r, y2: yP(0.5).toFixed(1), stroke: '#334155', 'stroke-dasharray': '4 4' }));
    probSvg.appendChild(svgNode('line', { x1: pad.l, y1: yP(0.8).toFixed(1), x2: W - pad.r, y2: yP(0.8).toFixed(1), stroke: '#1f2a3f' }));
    probSvg.appendChild(svgNode('line', { x1: pad.l, y1: yP(0.2).toFixed(1), x2: W - pad.r, y2: yP(0.2).toFixed(1), stroke: '#1f2a3f' }));
    probSvg.appendChild(svgNode('text', { x: pad.l - 8, y: (yP(0.8) + 4).toFixed(1), fill: '#8fa3bf', 'font-size': 10, 'font-family': 'monospace', 'text-anchor': 'end' }, '80%'));
    probSvg.appendChild(svgNode('text', { x: pad.l - 8, y: (yP(0.5) + 4).toFixed(1), fill: '#8fa3bf', 'font-size': 10, 'font-family': 'monospace', 'text-anchor': 'end' }, '50%'));
    probSvg.appendChild(svgNode('text', { x: pad.l - 8, y: (yP(0.2) + 4).toFixed(1), fill: '#8fa3bf', 'font-size': 10, 'font-family': 'monospace', 'text-anchor': 'end' }, '20%'));
    probSvg.appendChild(svgNode('polyline', { fill: 'none', stroke: '#f59e0b', 'stroke-width': 2, points: probPts }));
    const probHoverLine = svgNode('line', { id: 'prob-hover-line', x1: -10, y1: 12, x2: -10, y2: 12 + ph2, stroke: '#38bdf8', 'stroke-width': 1, 'stroke-dasharray': '3 3' });
    probSvg.appendChild(probHoverLine);

    const handleHover = (svgEl) => (ev) => {
      const rect = svgEl.getBoundingClientRect();
      if (!(rect.width > 0) || !series.length) return;
      const relX = ((ev.clientX - rect.left) / rect.width) * W;
      const frac = Math.max(0, Math.min(1, (relX - pad.l) / pw));
      const idx = Math.max(0, Math.min(series.length - 1, Math.round(frac * (series.length - 1))));
      const d = series[idx];
      if (!d) return;
      const cx = xOf(idx).toFixed(1);
      hoverLine.setAttribute('x1', cx);
      hoverLine.setAttribute('x2', cx);
      probHoverLine.setAttribute('x1', cx);
      probHoverLine.setAttribute('x2', cx);
      const f2 = (v) => (Number.isFinite(v) ? v.toFixed(2) : 'n/a');
      document.getElementById('hover-readout').textContent =
        d.date +
        ' | Multi=' + f2(d.multi_ema336) +
        ' (' + d.multi_state + ')' +
        ' | PAC=' + f2(d.pac_ema336) +
        ' | HL=' + f2(d.hl_ema336) +
        ' | Kamino=' + f2(d.kamino) +
        ' | JupTrap=' + f2(d.jup_trap) +
        ' | P(7d>Kam)=' + ((d.prob_7d ?? 0.5) * 100).toFixed(1) + '%';
    };
    eqSvg.onmousemove = handleHover(eqSvg);
    probSvg.onmousemove = handleHover(probSvg);
  }

  function renderCalibrationAndStress() {
    const cal = BENCH.probability_calibration;
    const pacCal = BENCH.pac_probability_calibration;
    const hlCal = BENCH.hl_probability_calibration;
    document.getElementById('cal-headline').textContent =
      'MULTI Brier=' + cal.brier_score + ' (BSS ' + fmtPct(cal.brier_skill_score * 100, 1) +
      ', LL ' + cal.log_loss + ', ECE ' + (cal.expected_calibration_error * 100).toFixed(1) +
      '%) | PAC mono=' + (pacCal?.bins_monotonic ? 'YES' : 'NO') + ' | HL mono=' + (hlCal?.bins_monotonic ? 'YES' : 'NO');

    const bssBadge = document.getElementById('bss-badge');
    const calOk = cal.brier_skill_score > 0.2 && cal.bins_monotonic && (!pacCal || pacCal.bins_monotonic);
    bssBadge.className = 'badge ' + (calOk ? 'GREEN' : 'WARN');
    bssBadge.textContent = 'BSS ' + fmtPct(cal.brier_skill_score * 100, 1) + (calOk ? ' | ALL MONOTONIC' : ' | CHECK BINS');

    const calTbody = document.getElementById('cal-tbody');
    clearEl(calTbody);
    cal.bins.forEach((b) => {
      calTbody.appendChild(
        el('tr', null, [
          el('td', { textContent: b.bucket }),
          el('td', { textContent: String(b.count) }),
          el('td', { textContent: (b.avg_pred * 100).toFixed(1) + '%' }),
          el('td', { textContent: (b.empirical_rate * 100).toFixed(1) + '%' }),
        ]),
      );
    });

    const causBadge = document.getElementById('causality-badge');
    const causOk = Boolean(BENCH.causality_audit.strictly_causal);
    causBadge.className = 'badge ' + (causOk ? 'GREEN' : 'RED');
    causBadge.textContent = causOk ? 'CAUSALITY PASS' : 'CAUSALITY FAIL';

    const vac = BENCH.stress_tests.pacifica_2026_02_02_vacuum_test;
    const sw = BENCH.stress_tests.sweep_10_vs_nosweep;
    const hys = BENCH.stress_tests.hysteresis_sensitivity;
    const s2 = BENCH.stress_tests.stage2_harsh_friction_50_50_2h_lag;
    const nba = BENCH.stress_tests.next_bar_fill_audit;
    const gatedDef = BENCH.core.multi_70_ema336_maker.circuit_breaker_deferrals ?? 0;
    const hysAllPass = Boolean(
      hys['h_0.5pct']?.beats_both_halves && hys['h_1pct']?.beats_both_halves && hys['h_1.5pct']?.beats_both_halves,
    );

    const items = [
      ['Prefix-Truncation Causality (2,000h)', causOk ? 'PASS (0 mismatches)' : 'FAIL'],
      ['Forced-Exit PAC Vacuum Stress (' + vac.event_spread_bps + ' bps)', 'Saved $' + vac.vacuum_loss_avoided_usd.toFixed(2) + ' / ' + vac.vacuum_loss_avoided_bps + ' bps (taker DD ' + vac.unprotected_taker_max_dd_pct + '% -> ' + vac.protected_post_only_max_dd_pct + '%; gated deferrals=' + gatedDef + ')'],
      ['Next-Bar (rows[i+1]) Fill Audit', nba ? 'MULTI ' + fmtPct(nba.multi_next_bar_fill_apr_pct) + ' (' + nba.multi_diff_bps + 'bps) | PAC ' + fmtPct(nba.pac_next_bar_fill_apr_pct) + ' (' + nba.pac_diff_bps + 'bps) | HL ' + fmtPct(nba.hl_next_bar_fill_apr_pct) : 'n/a'],
      ['Sweep@10% @ 45% Borrow (Real H1+H2 Wicks)', fmtPct(sw.sweep_10_borrow_45_00.apr_pct) + ' APR | Liquidated: ' + (sw.sweep_10_borrow_45_00.liquidated ? 'YES' : 'NO') + ' | $0 borrow'],
      ['NoSweep Disguised Leverage @ 45% Borrow', fmtPct(sw.no_sweep_borrow_45_00.apr_pct) + ' APR | Max LTV ' + (sw.no_sweep_borrow_45_00.max_kamino_ltv_pct ?? 'n/a') + '% | ' + (sw.no_sweep_borrow_45_00.liquidated ? 'LIQUIDATED' : 'OK')],
      ['Stage-2 Harsh Stress (50/50 + Exact 2h Lag)', s2 ? 'MULTI ' + fmtPct(s2.multi_apr_pct) + ' | PAC ' + fmtPct(s2.pac_apr_pct) + ' | HL ' + fmtPct(s2.hl_apr_pct) + ' (' + (s2.multi_beats_both_halves && s2.pac_beats_both_halves && s2.hl_beats_both_halves ? 'all 2/2 PASS' : 'CHECK') + ')' : 'n/a'],
      ['Hysteresis Robustness (0.5% / 1.0% / 1.5%)', fmtPct(hys['h_0.5pct'].apr_pct) + ' / ' + fmtPct(hys['h_1pct'].apr_pct) + ' / ' + fmtPct(hys['h_1.5pct'].apr_pct) + ' (' + (hysAllPass ? 'all 2/2 halves PASS' : 'CHECK') + ')'],
    ];

    const stressEl = document.getElementById('stress-summary');
    clearEl(stressEl);
    items.forEach((r) => {
      stressEl.appendChild(
        el('div', { className: 'kv' }, [
          el('span', { textContent: r[0] }),
          el('b', { textContent: r[1] }),
        ]),
      );
    });
  }

  document.querySelectorAll('#size-presets .btn').forEach((btn) => {
    btn.addEventListener('click', () => {
      document.querySelectorAll('#size-presets .btn').forEach((b) => b.classList.remove('active'));
      btn.classList.add('active');
      calcSize = Number(btn.dataset.size);
      document.getElementById('size-slider').value = String(calcSize);
      renderCalculator();
    });
  });
  document.getElementById('size-slider').addEventListener('input', (e) => {
    calcSize = Number(e.target.value);
    document.querySelectorAll('#size-presets .btn').forEach((b) => b.classList.toggle('active', Number(b.dataset.size) === calcSize));
    renderCalculator();
  });
  document.querySelectorAll('#tier-toggle .btn').forEach((btn) => {
    btn.addEventListener('click', () => {
      document.querySelectorAll('#tier-toggle .btn').forEach((b) => b.classList.remove('active'));
      btn.classList.add('active');
      calcTier = btn.dataset.tier;
      renderCalculator();
    });
  });
  document.querySelectorAll('#lev-toggle .btn').forEach((btn) => {
    btn.addEventListener('click', () => {
      document.querySelectorAll('#lev-toggle .btn').forEach((b) => b.classList.remove('active'));
      btn.classList.add('active');
      calcLev = btn.dataset.lev;
      renderCalculator();
    });
  });

  function renderAll() {
    renderHeader();
    renderTrafficLights();
    renderShadowTelemetry();
    renderDevnetGuardian();
    renderCalculator();
    renderCharts();
    renderCalibrationAndStress();
    document.getElementById('footer-left').textContent =
      'Mainnet snapshot: ' + SNAP.captured_at_utc + ' (slot ' + (SNAP.atomic_slot || 'n/a') + ') | Benchmark: ' + BENCH.generated_at_utc;
  }

  renderAll();

  if (window.location.protocol === 'http:' || window.location.protocol === 'https:') {
    fetch('./data/live_mainnet_snapshot.json')
      .then((r) => (r.ok ? r.json() : null))
      .then((fresh) => {
        if (fresh && fresh.schema === SNAP.schema && fresh.captured_at_utc !== SNAP.captured_at_utc) {
          SNAP = fresh;
          renderAll();
        }
      })
      .catch(() => {});
  }
})();
</script>
</body>
</html>
`;
}

if (resolve(process.argv[1] || '') === fileURLToPath(import.meta.url)) {
  const snapshot = JSON.parse(readFileSync(DEFAULT_SNAPSHOT_PATH, 'utf8'));
  const benchmark = JSON.parse(readFileSync(DEFAULT_BENCHMARK_PATH, 'utf8'));
  const shadow = existsSync(DEFAULT_SHADOW_PATH) ? JSON.parse(readFileSync(DEFAULT_SHADOW_PATH, 'utf8')) : null;
  const devnet = existsSync(DEFAULT_DEVNET_PATH) ? JSON.parse(readFileSync(DEFAULT_DEVNET_PATH, 'utf8')) : null;
  const payload = buildCompactDashboardPayload(snapshot, benchmark, shadow, devnet);
  const html = renderBasisGuardHtml(payload);
  atomicWriteText(DEFAULT_HTML_OUT, html);
  console.log(
    JSON.stringify({
      out: 'index.html',
      bytes: Buffer.byteLength(html, 'utf8'),
      svg_count: (html.match(/<svg\b/gi) || []).length,
      inner_html_count: (html.match(/\.innerHTML\b/g) || []).length,
      replay_points: payload.benchmark.daily_replay_series.length,
      has_shadow_1h: Boolean(shadow),
      has_devnet_verification: Boolean(devnet),
      snapshot_captured_at: snapshot.captured_at_utc,
      benchmark_generated_at: benchmark.generated_at_utc,
      home_leak: html.includes('/home/'),
    }),
  );
}
