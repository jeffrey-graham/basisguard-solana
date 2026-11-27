#!/usr/bin/env node
/**
 * stage2_carry_shadow.mjs — Stage-2 Zero-Spend Live Dual-WebSocket Carry Shadow Recorder.
 *
 * Lightweight (<80 MiB RSS, /proc/self/oom_score_adj = 500, zero external deps, $0 spend,
 * atomic .tmp commit, zero /home/ leaks) mainnet shadow execution verifier for BasisGuard:
 *   1. Hyperliquid WS (wss://api.hyperliquid.xyz/ws):
 *        - l2Book (SOL) + activeAssetCtx (SOL) + 25s {"method":"ping"} heartbeat
 *   2. Pacifica WS (wss://ws.pacifica.fi/ws):
 *        - {"source":"book","symbol":"SOL","agg_level":1} + {"source":"prices"}
 *        - 25s {"method":"ping"} heartbeat + 23h scheduled clean reconnect
 *   3. Periodic (every 20s) live Jupiter USDC <-> JitoSOL $10k round-trip quote via node:https
 *   4. Simulated Post-Only / Chase passive maker queue-fill tracker (measuring empirical fill
 *      probability, fill latency, 5s post-fill adverse selection markout vs $10k/$50k L2 sweep
 *      impact) + live vacuum circuit-breaker monitor (spread > 15 bps or |basis| > 25 bps).
 */

import { createWriteStream, mkdirSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createGzip } from 'node:zlib';

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(__dirname, '..');

export const HL_WS_URL = 'wss://api.hyperliquid.xyz/ws';
export const PAC_WS_URL = 'wss://ws.pacifica.fi/ws';
export const USDC_MINT = 'EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v';
export const JITOSOL_MINT = 'J1toso1uCk3RLmjorhTtrVwY9HJ7X8V9yYac6Y7kGCPn';

export const HEARTBEAT_MS = 25_000;
export const PACIFICA_RECONNECT_MS = 23 * 3_600 * 1000; // 23h clean scheduled reconnect
export const MAX_SPREAD_BPS = 15.0;
export const MAX_BASIS_BPS = 25.0;

function tagOomScore() {
  try {
    writeFileSync('/proc/self/oom_score_adj', '500');
  } catch {
    // Non-fatal in restricted environments
  }
}

export function rssMiB() {
  return Number((process.memoryUsage().rss / (1024 * 1024)).toFixed(2));
}

function roundNum(val, digits = 4) {
  if (!Number.isFinite(val)) return null;
  const f = 10 ** digits;
  return Math.round(val * f) / f;
}

function statsSummary(arr, digits = 4) {
  const nums = arr.filter((x) => Number.isFinite(x));
  if (nums.length === 0) return { count: 0, mean: null, median: null, p95: null, min: null, max: null };
  const sorted = [...nums].sort((a, b) => a - b);
  const sum = sorted.reduce((s, x) => s + x, 0);
  const mid = sorted.length >> 1;
  const median = sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
  const p95Idx = Math.min(sorted.length - 1, Math.floor(sorted.length * 0.95));
  return {
    count: sorted.length,
    mean: roundNum(sum / sorted.length, digits),
    median: roundNum(median, digits),
    p95: roundNum(sorted[p95Idx], digits),
    min: roundNum(sorted[0], digits),
    max: roundNum(sorted[sorted.length - 1], digits),
  };
}

/**
 * Bounded-memory streaming stats collector (exact count/mean/min/max + fixed-cap
 * deterministic reservoir for median/p95) so 24h+ Stage-2 daemons stay strictly <80 MiB RSS.
 */
export class BoundedStats {
  constructor(maxSamples = 4096) {
    this.maxSamples = maxSamples;
    this.count = 0;
    this.sum = 0;
    this.min = Infinity;
    this.max = -Infinity;
    this.samples = [];
  }

  push(val) {
    if (!Number.isFinite(val)) return;
    this.count++;
    this.sum += val;
    if (val < this.min) this.min = val;
    if (val > this.max) this.max = val;
    if (this.samples.length < this.maxSamples) {
      this.samples.push(val);
    } else {
      // Deterministic stride replacement (no RNG state needed, uniform coverage across long soaks)
      const idx = (this.count * 2654435761) >>> 0;
      const slot = idx % this.count;
      if (slot < this.maxSamples) this.samples[slot] = val;
    }
  }

  summary(digits = 4) {
    if (this.count === 0) return { count: 0, mean: null, median: null, p95: null, min: null, max: null };
    const sorted = [...this.samples].sort((a, b) => a - b);
    const mid = sorted.length >> 1;
    const median = sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
    const p95Idx = Math.min(sorted.length - 1, Math.floor(sorted.length * 0.95));
    return {
      count: this.count,
      mean: roundNum(this.sum / this.count, digits),
      median: roundNum(median, digits),
      p95: roundNum(sorted[p95Idx], digits),
      min: roundNum(this.min, digits),
      max: roundNum(this.max, digits),
    };
  }
}

function atomicWriteJson(destPath, obj) {
  mkdirSync(dirname(destPath), { recursive: true });
  const text = `${JSON.stringify(obj, null, 2)}\n`;
  if (text.includes('/home/')) {
    throw new Error('Privacy guard failed: /home/ path leak detected in Stage-2 shadow summary');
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

export function httpsJson(urlStr, { timeoutMs = 10_000 } = {}) {
  return new Promise((resolvePromise, rejectPromise) => {
    const u = new URL(urlStr);
    const transport = u.protocol === 'http:' ? http : https;
    const req = transport.request(
      {
        protocol: u.protocol,
        hostname: u.hostname,
        port: u.port || (u.protocol === 'http:' ? 80 : 443),
        path: `${u.pathname}${u.search}`,
        method: 'GET',
        headers: { 'User-Agent': 'BasisGuardStage2Shadow/1.0' },
        timeout: timeoutMs,
      },
      (res) => {
        const chunks = [];
        res.on('data', (c) => chunks.push(c));
        res.on('end', () => {
          const raw = Buffer.concat(chunks).toString('utf8');
          if ((res.statusCode || 0) < 200 || (res.statusCode || 0) >= 300) {
            return rejectPromise(new Error(`HTTP ${res.statusCode}: ${raw.slice(0, 120)}`));
          }
          try {
            resolvePromise(JSON.parse(raw));
          } catch (err) {
            rejectPromise(err);
          }
        });
      },
    );
    req.on('timeout', () => req.destroy(new Error(`Timeout (${timeoutMs}ms)`)));
    req.on('error', rejectPromise);
    req.end();
  });
}

/**
 * Parses Hyperliquid `l2Book` levels -> normalized `{ bids, asks }` sorted best-first.
 */
export function parseHyperliquidL2Book(msg) {
  const levels = msg?.data?.levels;
  if (!Array.isArray(levels) || levels.length < 2) return null;
  const bids = (levels[0] || [])
    .map((x) => ({ px: Number(x.px), sz: Number(x.sz) }))
    .filter((x) => x.px > 0 && x.sz > 0)
    .sort((a, b) => b.px - a.px);
  const asks = (levels[1] || [])
    .map((x) => ({ px: Number(x.px), sz: Number(x.sz) }))
    .filter((x) => x.px > 0 && x.sz > 0)
    .sort((a, b) => a.px - b.px);
  if (!bids.length || !asks.length) return null;
  return {
    ts: Number(msg.data?.time) || Date.now(),
    bids,
    asks,
    bestBid: bids[0].px,
    bestBidSz: bids[0].sz,
    bestAsk: asks[0].px,
    bestAskSz: asks[0].sz,
    mid: (bids[0].px + asks[0].px) / 2,
  };
}

/**
 * Parses Pacifica `book` levels -> normalized `{ bids, asks }` sorted best-first.
 */
export function parsePacificaBook(msg) {
  const data = msg?.data;
  if (!data || data.s !== 'SOL' || !Array.isArray(data.l) || data.l.length < 2) return null;
  const bids = (data.l[0] || [])
    .map((x) => ({ px: Number(x.p), sz: Number(x.a) }))
    .filter((x) => x.px > 0 && x.sz > 0)
    .sort((a, b) => b.px - a.px);
  const asks = (data.l[1] || [])
    .map((x) => ({ px: Number(x.p), sz: Number(x.a) }))
    .filter((x) => x.px > 0 && x.sz > 0)
    .sort((a, b) => a.px - b.px);
  if (!bids.length || !asks.length) return null;
  return {
    ts: Number(data.t) || Date.now(),
    bids,
    asks,
    bestBid: bids[0].px,
    bestBidSz: bids[0].sz,
    bestAsk: asks[0].px,
    bestAskSz: asks[0].sz,
    mid: (bids[0].px + asks[0].px) / 2,
  };
}

/**
 * Computes exact L2 market sweep VWAP & one-way impact in bps relative to mid price
 * for a given USD notional (e.g. $10k or $50k).
 */
export function computeSweepImpactBps(levels, notionalUsd, midPx, side = 'buy') {
  if (!Array.isArray(levels) || !levels.length || !(notionalUsd > 0) || !(midPx > 0)) {
    return { filled_usd: 0, unfilled_usd: notionalUsd, vwap: null, impact_bps: null, levels_consumed: 0 };
  }
  let remUsd = notionalUsd;
  let totalQty = 0;
  let totalUsd = 0;
  let levelsUsed = 0;

  for (const lvl of levels) {
    if (remUsd <= 1e-9) break;
    const lvlUsd = lvl.px * lvl.sz;
    if (!(lvlUsd > 0)) continue;
    const takeUsd = Math.min(remUsd, lvlUsd);
    totalUsd += takeUsd;
    totalQty += takeUsd / lvl.px;
    remUsd -= takeUsd;
    levelsUsed++;
  }
  if (!(totalQty > 0)) {
    return { filled_usd: 0, unfilled_usd: notionalUsd, vwap: null, impact_bps: null, levels_consumed: 0 };
  }
  const vwap = totalUsd / totalQty;
  const rawImpactBps = side === 'buy' ? ((vwap - midPx) / midPx) * 10_000 : ((midPx - vwap) / midPx) * 10_000;
  return {
    filled_usd: roundNum(totalUsd, 2),
    unfilled_usd: roundNum(Math.max(0, remUsd), 2),
    vwap: roundNum(vwap, 6),
    impact_bps: remUsd <= 1e-6 ? roundNum(rawImpactBps, 4) : null,
    levels_consumed: levelsUsed,
  };
}

/**
 * Simulated Post-Only / Chase passive maker order queue-fill tracker.
 * Places passive BBO orders ($10k notional, alternating SELL ask / BUY bid) on live L2 books
 * and measures empirical fill probability, fill latency, chase requotes, and 5s adverse selection.
 */
export class PassiveMakerQueueTracker {
  constructor(venue, { notionalUsd = 10_000, ttlMs = 15_000, chaseRequoteMs = 6_000, markoutHorizonMs = 5_000 } = {}) {
    this.venue = venue;
    this.notionalUsd = notionalUsd;
    this.ttlMs = ttlMs;
    this.chaseRequoteMs = chaseRequoteMs;
    this.markoutHorizonMs = markoutHorizonMs;
    this.nextSide = 'sell'; // start by simulating entering short SOL-PERP via passive ask
    this.activeOrder = null;
    this.pendingMarkouts = [];
    this.filledCount = 0;
    this.expiredCount = 0;
    this.fillReasonCounts = { price_crossed_through: 0, level_cleared: 0, bbo_queue_depleted: 0 };
    this.latencyStats = new BoundedStats(4096);
    this.captureStats = new BoundedStats(4096);
    this.adverseStats = new BoundedStats(4096);
    this.lastOrderClosedAt = 0;
    this.orderSeq = 0;
  }

  _applySamePriceQueueDelta(o, newSz) {
    if (o.lastSeenBboPx === o.limitPx) {
      const delta = newSz - o.lastSeenBboSz;
      if (delta > 0) {
        // New liquidity joins strictly BEHIND us in FIFO
        o.queueBehindSol += delta;
      } else if (delta < 0) {
        // Conservatively attribute drops to cancels behind us first, then queue ahead, then our own orderQtySol
        let drop = -delta;
        const fromBehind = Math.min(o.queueBehindSol, drop);
        o.queueBehindSol -= fromBehind;
        drop -= fromBehind;
        const fromAhead = Math.min(o.queueAheadSol, drop);
        o.queueAheadSol -= fromAhead;
        drop -= fromAhead;
        if (drop > 0) {
          o.remainingOwnSol = Math.max(0, o.remainingOwnSol - drop);
        }
      }
    }
    if (newSz < o.queueAheadSol) {
      o.queueAheadSol = newSz;
    }
    o.lastSeenBboPx = o.limitPx;
    o.lastSeenBboSz = newSz;
  }

  onBook(book, nowMs, { vacuumTripped = false } = {}) {
    const events = [];

    // 1. Settle matured 5-second post-fill markout / adverse selection checks
    for (let i = this.pendingMarkouts.length - 1; i >= 0; i--) {
      const m = this.pendingMarkouts[i];
      if (nowMs - m.filledAt >= this.markoutHorizonMs) {
        // Positive markout = favorable (price moved in our favor after passive fill);
        // Negative markout = adverse selection (price moved against us after fill).
        const markoutBps =
          m.side === 'sell'
            ? ((m.fillPx - book.mid) / m.fillPx) * 10_000
            : ((book.mid - m.fillPx) / m.fillPx) * 10_000;
        this.adverseStats.push(-markoutBps);
        this.pendingMarkouts.splice(i, 1);
      }
    }

    // 2. Update active passive Post-Only order queue position / fills / chase / expiry
    if (this.activeOrder) {
      const o = this.activeOrder;
      const ageMs = nowMs - o.placedAt;
      let filled = false;
      let fillReason = null;

      if (o.side === 'sell') {
        if (book.bestBid >= o.limitPx) {
          filled = true;
          fillReason = 'price_crossed_through';
        } else if (book.bestAsk > o.limitPx) {
          // Entire ask level at our limitPx was cleared and bestAsk moved strictly above our ask
          filled = true;
          fillReason = 'level_cleared';
        } else if (book.bestAsk === o.limitPx) {
          this._applySamePriceQueueDelta(o, book.bestAskSz);
          if (o.queueAheadSol <= 1e-9 && o.remainingOwnSol <= 1e-9) {
            filled = true;
            fillReason = 'bbo_queue_depleted';
          }
        } else if (book.bestAsk < o.limitPx) {
          // Book moved away (price dropped below our ask) -> track chase requote opportunity
          const driftBps = ((o.limitPx - book.bestAsk) / o.limitPx) * 10_000;
          if (!vacuumTripped && driftBps >= 1.0 && nowMs - o.lastChaseAt >= this.chaseRequoteMs && o.chaseCount < 2) {
            o.limitPx = book.bestAsk;
            o.queueAheadSol = book.bestAskSz;
            o.queueBehindSol = 0;
            o.remainingOwnSol = this.notionalUsd / book.bestAsk;
            o.lastSeenBboPx = book.bestAsk;
            o.lastSeenBboSz = book.bestAskSz;
            o.lastChaseAt = nowMs;
            o.chaseCount++;
          }
        }
      } else {
        // Passive BUY bid
        if (book.bestAsk <= o.limitPx) {
          filled = true;
          fillReason = 'price_crossed_through';
        } else if (book.bestBid < o.limitPx) {
          // Entire bid level at our limitPx was cleared and bestBid moved strictly below our bid
          filled = true;
          fillReason = 'level_cleared';
        } else if (book.bestBid === o.limitPx) {
          this._applySamePriceQueueDelta(o, book.bestBidSz);
          if (o.queueAheadSol <= 1e-9 && o.remainingOwnSol <= 1e-9) {
            filled = true;
            fillReason = 'bbo_queue_depleted';
          }
        } else if (book.bestBid > o.limitPx) {
          const driftBps = ((book.bestBid - o.limitPx) / o.limitPx) * 10_000;
          if (!vacuumTripped && driftBps >= 1.0 && nowMs - o.lastChaseAt >= this.chaseRequoteMs && o.chaseCount < 2) {
            o.limitPx = book.bestBid;
            o.queueAheadSol = book.bestBidSz;
            o.queueBehindSol = 0;
            o.remainingOwnSol = this.notionalUsd / book.bestBid;
            o.lastSeenBboPx = book.bestBid;
            o.lastSeenBboSz = book.bestBidSz;
            o.lastChaseAt = nowMs;
            o.chaseCount++;
          }
        }
      }

      if (filled) {
        // Edge captured vs initial mid at order placement (+half-spread minus any chase drift)
        const captureVsPlaceMidBps =
          o.side === 'sell'
            ? ((o.limitPx - o.midAtPlace) / o.midAtPlace) * 10_000
            : ((o.midAtPlace - o.limitPx) / o.midAtPlace) * 10_000;
        this.filledCount++;
        if (fillReason && fillReason in this.fillReasonCounts) {
          this.fillReasonCounts[fillReason]++;
        }
        this.latencyStats.push(ageMs);
        this.captureStats.push(captureVsPlaceMidBps);
        const rec = {
          id: o.id,
          venue: this.venue,
          side: o.side,
          status: 'FILLED',
          fill_reason: fillReason,
          placed_at: o.placedAt,
          filled_at: nowMs,
          latency_ms: ageMs,
          chase_requotes: o.chaseCount,
          limit_px: roundNum(o.limitPx, 6),
          mid_at_place: roundNum(o.midAtPlace, 6),
          capture_vs_place_mid_bps: roundNum(captureVsPlaceMidBps, 4),
        };
        this.pendingMarkouts.push({ side: o.side, fillPx: o.limitPx, filledAt: nowMs });
        this.activeOrder = null;
        this.lastOrderClosedAt = nowMs;
        events.push({ type: 'maker_fill', ...rec });
      } else if (ageMs >= this.ttlMs) {
        this.expiredCount++;
        const rec = {
          id: o.id,
          venue: this.venue,
          side: o.side,
          status: 'EXPIRED_UNFILLED',
          placed_at: o.placedAt,
          closed_at: nowMs,
          latency_ms: ageMs,
          chase_requotes: o.chaseCount,
          limit_px: roundNum(o.limitPx, 6),
          mid_at_place: roundNum(o.midAtPlace, 6),
        };
        this.activeOrder = null;
        this.lastOrderClosedAt = nowMs;
        events.push({ type: 'maker_expired', ...rec });
      }
    }

    // 3. Place next simulated passive Post-Only order after brief 1.5s cooldown (never during vacuum!)
    if (!this.activeOrder && !vacuumTripped && nowMs - this.lastOrderClosedAt >= 1500) {
      const side = this.nextSide;
      this.nextSide = side === 'sell' ? 'buy' : 'sell';
      const limitPx = side === 'sell' ? book.bestAsk : book.bestBid;
      const queueAheadSol = side === 'sell' ? book.bestAskSz : book.bestBidSz;
      this.orderSeq++;
      this.activeOrder = {
        id: `${this.venue}-${this.orderSeq}`,
        side,
        limitPx,
        midAtPlace: book.mid,
        queueAheadSol,
        queueBehindSol: 0,
        remainingOwnSol: limitPx > 0 ? this.notionalUsd / limitPx : 0,
        lastSeenBboPx: limitPx,
        lastSeenBboSz: queueAheadSol,
        placedAt: nowMs,
        lastChaseAt: nowMs,
        chaseCount: 0,
      };
    }

    return events;
  }

  getSummary(meanSweep10kBps = null) {
    const total = this.filledCount + this.expiredCount;
    const fillRatePct = total > 0 ? roundNum((this.filledCount / total) * 100, 2) : null;
    const latStats = this.latencyStats.summary(1);
    const advStats = this.adverseStats.summary(4);
    const capStats = this.captureStats.summary(4);
    return {
      orders_completed: total,
      orders_filled: this.filledCount,
      orders_expired_unfilled: this.expiredCount,
      active_order_pending: Boolean(this.activeOrder),
      fill_rate_pct: fillRatePct,
      fill_reasons: { ...this.fillReasonCounts },
      fill_latency_ms: latStats,
      capture_vs_place_mid_bps: capStats,
      adverse_selection_5s_bps: advStats,
      est_edge_saved_vs_10k_sweep_bps:
        meanSweep10kBps !== null && capStats.mean !== null
          ? roundNum(meanSweep10kBps + capStats.mean, 4)
          : null,
    };
  }
}

export async function fetchJupiter10kJitoSolQuote() {
  const inUsdcRaw = 10_000 * 1_000_000;
  const qBuy = await httpsJson(
    `https://lite-api.jup.ag/swap/v1/quote?inputMint=${USDC_MINT}&outputMint=${JITOSOL_MINT}&amount=${inUsdcRaw}&slippageBps=50`,
  );
  const outJitoRaw = BigInt(qBuy.outAmount);
  const qSell = await httpsJson(
    `https://lite-api.jup.ag/swap/v1/quote?inputMint=${JITOSOL_MINT}&outputMint=${USDC_MINT}&amount=${outJitoRaw}&slippageBps=50`,
  );
  const backUsdcRaw = Number(qSell.outAmount);
  const rtBps = (1 - backUsdcRaw / inUsdcRaw) * 10_000;
  const impliedJitoPx = (inUsdcRaw / 1e6) / (Number(outJitoRaw) / 1e9);
  return {
    ts: Date.now(),
    notional_usd: 10_000,
    round_trip_cost_bps: roundNum(rtBps, 4),
    one_way_cost_bps: roundNum(rtBps / 2, 4),
    implied_jitosol_usdc: roundNum(impliedJitoPx, 4),
  };
}

export async function runStage2ShadowSoak({
  durationSec = 120,
  summaryOut = join(REPO_ROOT, 'data', 'stage2_shadow_120s.json'),
  ndjsonGzOut = join(REPO_ROOT, 'data', 'stage2_shadow_120s.ndjson.gz'),
  jupPollSec = 20,
  hlWsUrl = HL_WS_URL,
  pacWsUrl = PAC_WS_URL,
  heartbeatMs = HEARTBEAT_MS,
  pacificaReconnectMs = PACIFICA_RECONNECT_MS,
  reconnectBaseMs = 1500,
  jupQuoteFn = fetchJupiter10kJitoSolQuote,
} = {}) {
  tagOomScore();
  const startedAt = Date.now();
  const endAt = startedAt + durationSec * 1000;

  mkdirSync(dirname(ndjsonGzOut), { recursive: true });
  const tmpGzPath = `${ndjsonGzOut}.${process.pid}.tmp`;
  const gzStream = createGzip({ level: 6 });
  const fileStream = createWriteStream(tmpGzPath);
  gzStream.pipe(fileStream);

  let ndjsonRecords = 0;
  const writeEvent = (obj) => {
    const line = `${JSON.stringify(obj)}\n`;
    if (line.includes('/home/')) return;
    gzStream.write(line);
    ndjsonRecords++;
  };

  let peakRss = rssMiB();
  let stopped = false;
  const errors = [];

  const hlState = {
    ws: null,
    connected: false,
    connects: 0,
    reconnects: 0,
    consecutiveDisconnects: 0,
    reconnectTimer: null,
    lastMsgAt: Date.now(),
    pingsSent: 0,
    pongsRecv: 0,
    watchdogResets: 0,
    bookMsgs: 0,
    ctxMsgs: 0,
    lastBook: null,
    lastCtx: null,
    lastSampleLoggedAt: 0,
    spreadsBps: new BoundedStats(4096),
    absBasisBps: new BoundedStats(4096),
    sweep10kBuyBps: new BoundedStats(4096),
    sweep10kSellBps: new BoundedStats(4096),
    sweep50kBuyBps: new BoundedStats(4096),
    sweep50kSellBps: new BoundedStats(4096),
    vacuumTrips: 0,
    tracker: new PassiveMakerQueueTracker('HL'),
  };

  const pacState = {
    ws: null,
    connected: false,
    connects: 0,
    reconnects: 0,
    consecutiveDisconnects: 0,
    reconnectTimer: null,
    lastMsgAt: Date.now(),
    scheduled23hReconnects: 0,
    pingsSent: 0,
    pongsRecv: 0,
    watchdogResets: 0,
    bookMsgs: 0,
    priceMsgs: 0,
    lastBook: null,
    lastPrice: null,
    lastSampleLoggedAt: 0,
    spreadsBps: new BoundedStats(4096),
    absBasisBps: new BoundedStats(4096),
    sweep10kBuyBps: new BoundedStats(4096),
    sweep10kSellBps: new BoundedStats(4096),
    sweep50kBuyBps: new BoundedStats(4096),
    sweep50kSellBps: new BoundedStats(4096),
    vacuumTrips: 0,
    tracker: new PassiveMakerQueueTracker('PAC'),
  };

  const jupRtStats = new BoundedStats(4096);
  const jupOwStats = new BoundedStats(4096);
  let latestJupQuote = null;
  const intervals = [];

  function scheduleReconnect(st, connectFn) {
    if (stopped) return;
    if (st.reconnectTimer) {
      clearTimeout(st.reconnectTimer);
      st.reconnectTimer = null;
    }
    st.reconnects++;
    const delayMs = Math.min(30_000, reconnectBaseMs * 2 ** Math.min(4, st.consecutiveDisconnects));
    st.consecutiveDisconnects++;
    st.reconnectTimer = setTimeout(() => {
      st.reconnectTimer = null;
      connectFn();
    }, delayMs);
  }

  function processVenueBook(venue, st, book, oraclePx, explicitPremDecimal = null, hasOracleCtx = false) {
    const nowMs = Date.now();
    const refPx = hasOracleCtx && oraclePx > 0 ? oraclePx : book.mid;
    const spreadBps = ((book.bestAsk - book.bestBid) / refPx) * 10_000;
    const absBasisBps = hasOracleCtx
      ? explicitPremDecimal !== null
        ? Math.abs(explicitPremDecimal) * 10_000
        : oraclePx > 0
          ? (Math.abs(book.mid - oraclePx) / oraclePx) * 10_000
          : null
      : null;
    const vacuumTripped = spreadBps > MAX_SPREAD_BPS || (absBasisBps !== null && absBasisBps > MAX_BASIS_BPS);
    if (vacuumTripped) st.vacuumTrips++;

    const sw10Buy = computeSweepImpactBps(book.asks, 10_000, book.mid, 'buy');
    const sw10Sell = computeSweepImpactBps(book.bids, 10_000, book.mid, 'sell');
    const sw50Buy = computeSweepImpactBps(book.asks, 50_000, book.mid, 'buy');
    const sw50Sell = computeSweepImpactBps(book.bids, 50_000, book.mid, 'sell');

    st.spreadsBps.push(spreadBps);
    if (absBasisBps !== null) st.absBasisBps.push(absBasisBps);
    if (sw10Buy.impact_bps !== null) st.sweep10kBuyBps.push(sw10Buy.impact_bps);
    if (sw10Sell.impact_bps !== null) st.sweep10kSellBps.push(sw10Sell.impact_bps);
    if (sw50Buy.impact_bps !== null) st.sweep50kBuyBps.push(sw50Buy.impact_bps);
    if (sw50Sell.impact_bps !== null) st.sweep50kSellBps.push(sw50Sell.impact_bps);

    const makerEvents = st.tracker.onBook(book, nowMs, { vacuumTripped });
    for (const ev of makerEvents) {
      writeEvent({ ts: nowMs, ...ev });
    }

    // Throttle full book telemetry snapshots to <= 1/sec per venue (or immediately on vacuum trip)
    if (vacuumTripped || nowMs - st.lastSampleLoggedAt >= 1000) {
      st.lastSampleLoggedAt = nowMs;
      writeEvent({
        ts: nowMs,
        type: 'book_sample',
        venue,
        best_bid: book.bestBid,
        best_ask: book.bestAsk,
        mid: roundNum(book.mid, 6),
        oracle: hasOracleCtx && oraclePx > 0 ? roundNum(oraclePx, 6) : null,
        spread_bps: roundNum(spreadBps, 4),
        abs_basis_bps: absBasisBps !== null ? roundNum(absBasisBps, 4) : null,
        vacuum_tripped: vacuumTripped,
        sweep_10k_buy_bps: sw10Buy.impact_bps,
        sweep_10k_sell_bps: sw10Sell.impact_bps,
        sweep_50k_buy_bps: sw50Buy.impact_bps,
        sweep_50k_sell_bps: sw50Sell.impact_bps,
      });
    }
  }

  function connectHyperliquid() {
    if (stopped) return;
    const ws = new WebSocket(hlWsUrl);
    hlState.ws = ws;
    ws.onopen = () => {
      if (hlState.ws !== ws) return;
      hlState.connected = true;
      hlState.connects++;
      hlState.consecutiveDisconnects = 0;
      hlState.lastMsgAt = Date.now();
      ws.send(JSON.stringify({ method: 'subscribe', subscription: { type: 'l2Book', coin: 'SOL' } }));
      ws.send(JSON.stringify({ method: 'subscribe', subscription: { type: 'activeAssetCtx', coin: 'SOL' } }));
    };
    ws.onmessage = (ev) => {
      if (hlState.ws !== ws) return;
      hlState.lastMsgAt = Date.now();
      try {
        const msg = JSON.parse(typeof ev.data === 'string' ? ev.data : String(ev.data));
        if (msg.channel === 'pong') {
          hlState.pongsRecv++;
          return;
        }
        if (msg.channel === 'activeAssetCtx' && msg.data?.ctx) {
          hlState.ctxMsgs++;
          const ctx = msg.data.ctx;
          hlState.lastCtx = {
            funding: Number(ctx.funding),
            premium: Number(ctx.premium),
            oraclePx: Number(ctx.oraclePx),
            markPx: Number(ctx.markPx),
            midPx: Number(ctx.midPx),
            openInterest: Number(ctx.openInterest),
          };
          return;
        }
        if (msg.channel === 'l2Book') {
          const book = parseHyperliquidL2Book(msg);
          if (!book) return;
          hlState.bookMsgs++;
          hlState.lastBook = book;
          const hasCtx = Boolean(hlState.lastCtx && Number.isFinite(hlState.lastCtx.oraclePx) && hlState.lastCtx.oraclePx > 0);
          processVenueBook(
            'HL',
            hlState,
            book,
            hasCtx ? hlState.lastCtx.oraclePx : book.mid,
            hasCtx && Number.isFinite(hlState.lastCtx.premium) ? hlState.lastCtx.premium : null,
            hasCtx,
          );
        }
      } catch (err) {
        errors.push(`HL parse: ${err.message}`);
      }
    };
    ws.onerror = (err) => {
      if (!stopped && hlState.ws === ws) errors.push(`HL ws error: ${err?.message || 'socket_error'}`);
    };
    ws.onclose = () => {
      if (hlState.ws !== ws) return;
      hlState.connected = false;
      scheduleReconnect(hlState, connectHyperliquid);
    };
  }

  function connectPacifica() {
    if (stopped) return;
    const ws = new WebSocket(pacWsUrl);
    pacState.ws = ws;
    ws.onopen = () => {
      if (pacState.ws !== ws) return;
      pacState.connected = true;
      pacState.connects++;
      pacState.consecutiveDisconnects = 0;
      pacState.lastMsgAt = Date.now();
      ws.send(JSON.stringify({ method: 'subscribe', params: { source: 'book', symbol: 'SOL', agg_level: 1 } }));
      ws.send(JSON.stringify({ method: 'subscribe', params: { source: 'prices' } }));
    };
    ws.onmessage = (ev) => {
      if (pacState.ws !== ws) return;
      pacState.lastMsgAt = Date.now();
      try {
        const msg = JSON.parse(typeof ev.data === 'string' ? ev.data : String(ev.data));
        if (msg.channel === 'pong') {
          pacState.pongsRecv++;
          return;
        }
        if (msg.channel === 'prices' && Array.isArray(msg.data)) {
          const sol = msg.data.find((x) => x.symbol === 'SOL');
          if (sol) {
            pacState.priceMsgs++;
            pacState.lastPrice = {
              funding: Number(sol.funding),
              nextFunding: Number(sol.next_funding),
              oracle: Number(sol.oracle),
              mark: Number(sol.mark),
              mid: Number(sol.mid),
              openInterest: Number(sol.open_interest),
            };
          }
          return;
        }
        if (msg.channel === 'book') {
          const book = parsePacificaBook(msg);
          if (!book) return;
          pacState.bookMsgs++;
          pacState.lastBook = book;
          const hasCtx = Boolean(pacState.lastPrice && Number.isFinite(pacState.lastPrice.oracle) && pacState.lastPrice.oracle > 0);
          processVenueBook('PAC', pacState, book, hasCtx ? pacState.lastPrice.oracle : book.mid, null, hasCtx);
        }
      } catch (err) {
        errors.push(`PAC parse: ${err.message}`);
      }
    };
    ws.onerror = (err) => {
      if (!stopped && pacState.ws === ws) errors.push(`PAC ws error: ${err?.message || 'socket_error'}`);
    };
    ws.onclose = () => {
      if (pacState.ws !== ws) return;
      pacState.connected = false;
      scheduleReconnect(pacState, connectPacifica);
    };
  }

  async function pollJupiter() {
    if (stopped) return;
    try {
      const q = await jupQuoteFn();
      if (q && Number.isFinite(q.round_trip_cost_bps)) {
        jupRtStats.push(q.round_trip_cost_bps);
        jupOwStats.push(q.one_way_cost_bps);
        latestJupQuote = q;
        writeEvent({ type: 'jupiter_quote_10k', ...q });
      }
    } catch (err) {
      errors.push(`Jupiter quote: ${err.message}`);
    }
  }

  connectHyperliquid();
  connectPacifica();
  void pollJupiter();

  // 25s JSON ping heartbeats + dead-socket silence watchdog (2.5x heartbeat interval)
  const silenceLimitMs = Math.max(250, Math.round(heartbeatMs * 2.5));
  const hbTimer = setInterval(() => {
    const now = Date.now();
    for (const st of [hlState, pacState]) {
      if (st.ws && st.ws.readyState === WebSocket.OPEN) {
        if (now - st.lastMsgAt > silenceLimitMs) {
          st.watchdogResets++;
          try {
            st.ws.close(1001, 'heartbeat_timeout');
          } catch {
            // ignore
          }
        } else {
          st.ws.send(JSON.stringify({ method: 'ping' }));
          st.pingsSent++;
        }
      }
    }
  }, heartbeatMs);
  intervals.push(hbTimer);

  // 23h scheduled clean reconnect on Pacifica (for long-horizon 24/7 Stage-2 daemon operation)
  const pac23hTimer = setInterval(() => {
    if (pacState.ws && pacState.ws.readyState === WebSocket.OPEN) {
      pacState.scheduled23hReconnects++;
      pacState.consecutiveDisconnects = 0; // clean refresh uses base delay
      pacState.ws.close(1000, 'scheduled_23h_refresh');
    }
  }, pacificaReconnectMs);
  intervals.push(pac23hTimer);

  // Periodic Jupiter $10k quote poller (every 20s)
  const jupTimer = setInterval(() => {
    void pollJupiter();
  }, jupPollSec * 1000);
  intervals.push(jupTimer);

  // RSS sampler every 2s
  const rssTimer = setInterval(() => {
    const cur = rssMiB();
    if (cur > peakRss) peakRss = cur;
  }, 2000);
  intervals.push(rssTimer);

  try {
    await new Promise((res) => setTimeout(res, Math.max(100, endAt - Date.now())));
  } finally {
    stopped = true;
    for (const t of intervals) clearInterval(t);
    if (hlState.reconnectTimer) clearTimeout(hlState.reconnectTimer);
    if (pacState.reconnectTimer) clearTimeout(pacState.reconnectTimer);
    try {
      hlState.ws?.close(1000, 'soak_complete');
    } catch {
      // ignore
    }
    try {
      pacState.ws?.close(1000, 'soak_complete');
    } catch {
      // ignore
    }
  }

  // Finalize compressed NDJSON stream atomically with error cleanup
  try {
    await new Promise((res, rej) => {
      fileStream.on('finish', res);
      fileStream.on('error', rej);
      gzStream.on('error', rej);
      gzStream.end();
    });
    renameSync(tmpGzPath, ndjsonGzOut);
  } catch (err) {
    try {
      rmSync(tmpGzPath, { force: true });
    } catch {
      // ignore
    }
    throw err;
  }

  const gzBytes = statSync(ndjsonGzOut).size;
  const finalRss = rssMiB();
  if (finalRss > peakRss) peakRss = finalRss;

  const hlSweep10Buy = hlState.sweep10kBuyBps.summary();
  const hlSweep10Sell = hlState.sweep10kSellBps.summary();
  const hlMean10kSweep =
    hlSweep10Buy.mean !== null && hlSweep10Sell.mean !== null
      ? roundNum((hlSweep10Buy.mean + hlSweep10Sell.mean) / 2, 4)
      : null;

  const pacSweep10Buy = pacState.sweep10kBuyBps.summary();
  const pacSweep10Sell = pacState.sweep10kSellBps.summary();
  const pacMean10kSweep =
    pacSweep10Buy.mean !== null && pacSweep10Sell.mean !== null
      ? roundNum((pacSweep10Buy.mean + pacSweep10Sell.mean) / 2, 4)
      : null;

  const summary = {
    schema: 'sol-trading-lab/stage2-carry-shadow/v1',
    started_at_utc: new Date(startedAt).toISOString(),
    ended_at_utc: new Date().toISOString(),
    duration_sec: durationSec,
    wallet_spend_usd: 0,
    peak_rss_mib: peakRss,
    rss_under_80_mib: peakRss < 80,
    crashes: 0,
    error_count: errors.length,
    errors: errors.slice(0, 20),
    ndjson_gz_records: ndjsonRecords,
    ndjson_gz_bytes: gzBytes,
    circuit_breaker_thresholds: {
      max_spread_bps: MAX_SPREAD_BPS,
      max_abs_basis_bps: MAX_BASIS_BPS,
    },
    hyperliquid: {
      ws_url: hlWsUrl,
      connects: hlState.connects,
      reconnects: hlState.reconnects,
      watchdog_resets: hlState.watchdogResets,
      pings_sent: hlState.pingsSent,
      pongs_received: hlState.pongsRecv,
      l2book_messages: hlState.bookMsgs,
      active_asset_ctx_messages: hlState.ctxMsgs,
      last_bbo: hlState.lastBook
        ? {
            bid: hlState.lastBook.bestBid,
            ask: hlState.lastBook.bestAsk,
            mid: roundNum(hlState.lastBook.mid, 6),
          }
        : null,
      last_ctx: hlState.lastCtx,
      spread_bps: hlState.spreadsBps.summary(),
      abs_basis_bps: hlState.absBasisBps.summary(),
      sweep_10k_buy_bps: hlSweep10Buy,
      sweep_10k_sell_bps: hlSweep10Sell,
      sweep_50k_buy_bps: hlState.sweep50kBuyBps.summary(),
      sweep_50k_sell_bps: hlState.sweep50kSellBps.summary(),
      vacuum_trips: hlState.vacuumTrips,
      passive_maker_queue_sim: hlState.tracker.getSummary(hlMean10kSweep),
    },
    pacifica: {
      ws_url: pacWsUrl,
      connects: pacState.connects,
      reconnects: pacState.reconnects,
      scheduled_23h_reconnects: pacState.scheduled23hReconnects,
      watchdog_resets: pacState.watchdogResets,
      pings_sent: pacState.pingsSent,
      pongs_received: pacState.pongsRecv,
      book_messages: pacState.bookMsgs,
      prices_messages: pacState.priceMsgs,
      last_bbo: pacState.lastBook
        ? {
            bid: pacState.lastBook.bestBid,
            ask: pacState.lastBook.bestAsk,
            mid: roundNum(pacState.lastBook.mid, 6),
          }
        : null,
      last_price_ctx: pacState.lastPrice,
      spread_bps: pacState.spreadsBps.summary(),
      abs_basis_bps: pacState.absBasisBps.summary(),
      sweep_10k_buy_bps: pacSweep10Buy,
      sweep_10k_sell_bps: pacSweep10Sell,
      sweep_50k_buy_bps: pacState.sweep50kBuyBps.summary(),
      sweep_50k_sell_bps: pacState.sweep50kSellBps.summary(),
      vacuum_trips: pacState.vacuumTrips,
      passive_maker_queue_sim: pacState.tracker.getSummary(pacMean10kSweep),
    },
    jupiter_jitosol_10k_quotes: {
      samples: jupRtStats.count,
      round_trip_cost_bps: jupRtStats.summary(),
      one_way_cost_bps: jupOwStats.summary(),
      latest: latestJupQuote,
    },
    soak_pass:
      hlState.bookMsgs > 0 &&
      hlState.ctxMsgs > 0 &&
      hlState.pongsRecv > 0 &&
      pacState.bookMsgs > 0 &&
      pacState.priceMsgs > 0 &&
      pacState.pongsRecv > 0 &&
      jupRtStats.count > 0 &&
      peakRss < 80,
  };

  atomicWriteJson(summaryOut, summary);
  return summary;
}

if (resolve(process.argv[1] || '') === fileURLToPath(import.meta.url)) {
  const durIdx = process.argv.indexOf('--duration-sec');
  const durationSec = durIdx >= 0 && Number(process.argv[durIdx + 1]) > 0 ? Number(process.argv[durIdx + 1]) : 120;
  const outIdx = process.argv.indexOf('--out');
  const summaryOut =
    outIdx >= 0 && process.argv[outIdx + 1]
      ? resolve(process.argv[outIdx + 1])
      : join(REPO_ROOT, 'data', `stage2_shadow_${durationSec}s.json`);
  const gzIdx = process.argv.indexOf('--ndjson-out');
  const ndjsonGzOut =
    gzIdx >= 0 && process.argv[gzIdx + 1]
      ? resolve(process.argv[gzIdx + 1])
      : summaryOut.replace(/\.json$/, '.ndjson.gz');

  runStage2ShadowSoak({ durationSec, summaryOut, ndjsonGzOut })
    .then((s) => {
      console.log(
        JSON.stringify(
          {
            soak_pass: s.soak_pass,
            duration_sec: s.duration_sec,
            peak_rss_mib: s.peak_rss_mib,
            ndjson_gz_records: s.ndjson_gz_records,
            ndjson_gz_bytes: s.ndjson_gz_bytes,
            hl: {
              l2book: s.hyperliquid.l2book_messages,
              ctx: s.hyperliquid.active_asset_ctx_messages,
              pongs: s.hyperliquid.pongs_received,
              spread_mean_bps: s.hyperliquid.spread_bps.mean,
              sweep10k_buy_bps: s.hyperliquid.sweep_10k_buy_bps.mean,
              sweep50k_buy_bps: s.hyperliquid.sweep_50k_buy_bps.mean,
              maker_fill_rate_pct: s.hyperliquid.passive_maker_queue_sim.fill_rate_pct,
              maker_filled: s.hyperliquid.passive_maker_queue_sim.orders_filled,
            },
            pac: {
              book: s.pacifica.book_messages,
              prices: s.pacifica.prices_messages,
              pongs: s.pacifica.pongs_received,
              spread_mean_bps: s.pacifica.spread_bps.mean,
              sweep10k_buy_bps: s.pacifica.sweep_10k_buy_bps.mean,
              sweep50k_buy_bps: s.pacifica.sweep_50k_buy_bps.mean,
              maker_fill_rate_pct: s.pacifica.passive_maker_queue_sim.fill_rate_pct,
              maker_filled: s.pacifica.passive_maker_queue_sim.orders_filled,
            },
            jup_10k_rt_mean_bps: s.jupiter_jitosol_10k_quotes.round_trip_cost_bps.mean,
            jup_samples: s.jupiter_jitosol_10k_quotes.samples,
            error_count: s.error_count,
          },
          null,
          2,
        ),
      );
      if (!s.soak_pass) process.exit(1);
    })
    .catch((err) => {
      console.error('[stage2_carry_shadow] FAILED:', err);
      process.exit(1);
    });
}
