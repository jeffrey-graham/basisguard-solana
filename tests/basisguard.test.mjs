#!/usr/bin/env node
/**
 * tests/basisguard.test.mjs — Standalone automated verification suite for BasisGuard:
 *   1. Binary Solana Mainnet RPC decoders + malformed-buffer guards + failover + atomic batching
 *   2. Causal zero-LVR JitoSOL + Short SOL-PERP carry engine, MTM basis, liquidation & vacuum stress
 *   3. Stage-2 dual-WebSocket shadow parser, L2 sweep impact, FIFO maker queue & 1-hour live soak artifact
 *   4. Self-contained index.html dashboard parity, safe DOM (zero .innerHTML), & zero-PII checks
 *   5. Optional Solana Devnet verification artifact schema check (when data/devnet_verification.json exists)
 */

import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import http from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  buildCompactDashboardPayload,
  renderBasisGuardHtml,
} from '../scripts/build_dashboard.mjs';
import {
  DEFAULT_BENCHMARK_OUT,
  DEFAULT_DATASET_PATH,
  loadFrozenCarryDataset,
  simulateCarry,
  verifyStrictCausality,
} from '../src/eval_carry.mjs';
import {
  ACCOUNT_SIZES,
  DISCRIMINATORS,
  computePacificaHealthStatus,
  computePostAlpenglowEpochRate,
  decodeDriftPerpMarketAccount,
  decodeDriftStateAccount,
  decodeJitoStakePoolAccount,
  decodeJupiterPerpsCustodyAccount,
  decodeKaminoReserveAccount,
  decodeSplTokenAccount,
  fetchAccountsAtomic,
  sanitizeRpcUrl,
  solanaRpcWithFailover,
} from '../src/basisguard_onchain_oracle.mjs';
import {
  CausalCarryProbabilityCalibrator,
  DEFAULT_CARRY_CONFIG,
  Stage1JitoSolCarryEngine,
  checkVenueCircuitBreaker,
  shouldParkHlMargin,
} from '../src/stage1_jitosol_carry.ts';
import {
  BoundedStats,
  PassiveMakerQueueTracker,
  computeSweepImpactBps,
  parseHyperliquidL2Book,
  parsePacificaBook,
  runStage2ShadowSoak,
} from '../src/stage2_carry_shadow.mjs';

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(__dirname, '..');

function writeU128LE(buf, offset, valBigInt) {
  const mask = (1n << 64n) - 1n;
  buf.writeBigUInt64LE(valBigInt & mask, offset);
  buf.writeBigUInt64LE((valBigInt >> 64n) & mask, offset + 8);
}

function makeSyntheticKaminoReserve({
  decimals = 6,
  available = 20_000_000,
  borrowed = 140_000_000,
  marketPrice = 1.0,
  hostFixedBps = 50,
  useTimestamp = true,
  takePct = 10,
  ltvPct = 80,
  liqPct = 90,
  curvePoints = [
    [0, 0],
    [9500, 551],
    [10000, 3634],
  ],
} = {}) {
  const buf = Buffer.alloc(ACCOUNT_SIZES.KAMINO_RESERVE);
  DISCRIMINATORS.KAMINO_RESERVE.copy(buf, 0);
  buf.writeBigUInt64LE(474_500_000n, 16);
  const scale = 10 ** decimals;
  buf.writeBigUInt64LE(BigInt(Math.round(available * scale)), 224);
  const sfMul = 1n << 60n;
  writeU128LE(buf, 232, BigInt(Math.round(borrowed * scale)) * sfMul);
  writeU128LE(buf, 248, BigInt(Math.round(marketPrice * 1e6)) * (sfMul / 1_000_000n));
  buf.writeBigUInt64LE(1_795_780_000n, 264);
  buf.writeBigUInt64LE(BigInt(decimals), 272);
  buf.writeUInt16LE(hostFixedBps, 4858);
  buf.writeUInt8(useTimestamp ? 1 : 0, 4865);
  buf.writeUInt8(takePct, 4870);
  buf.writeUInt8(ltvPct, 4872);
  buf.writeUInt8(liqPct, 4873);
  for (let k = 0; k < 11; k++) {
    const pt = curvePoints[Math.min(k, curvePoints.length - 1)];
    buf.writeUInt32LE(pt[0], 4920 + k * 8);
    buf.writeUInt32LE(pt[1], 4920 + k * 8 + 4);
  }
  return buf;
}

// ---------------------------------------------------------------------------
// 1. Strictly Causal Carry Engine & Calibration
// ---------------------------------------------------------------------------
test('Stage1JitoSolCarryEngine + CausalCarryProbabilityCalibrator are strictly causal (zero future leak)', () => {
  const dataset = loadFrozenCarryDataset(DEFAULT_DATASET_PATH);
  const res = verifyStrictCausality(dataset.rows, 2000);
  assert.equal(res.strictly_causal, true);
  assert.equal(res.mismatches, 0);

  const mutated = dataset.rows.slice(0, 900).map((r, idx) =>
    idx >= 500 ? { ...r, hl_fr: -0.05, pac_fr: 0.08, jito_apy: 0.1, kam_apy: 25.0 } : { ...r },
  );
  const eOrig = new Stage1JitoSolCarryEngine({ venueMode: 'MULTI', emaHours: 336 });
  const eMut = new Stage1JitoSolCarryEngine({ venueMode: 'MULTI', emaHours: 336 });
  for (let i = 0; i < 500; i++) {
    assert.deepEqual(eOrig.onHour(dataset.rows[i]), eMut.onHour(mutated[i]), `Future leak at hour ${i}`);
  }
});

test('CausalCarryProbabilityCalibrator updates strictly on 168h-delayed matured outcomes', () => {
  const cal = new CausalCarryProbabilityCalibrator(168);
  for (let i = 0; i < 168; i++) {
    const p = cal.step(0.0001, 0.00005, 0.03, 0.9, 0.02);
    assert.ok(p >= 0.05 && p <= 0.95);
  }
  assert.equal(cal.getSummary().scored_predictions, 0);
  cal.step(0.0001, 0.00005, 0.03, 0.9, 0.02);
  assert.equal(cal.getSummary().scored_predictions, 1);
  assert.equal(cal.getSummary().empirical_win_rate, 1);
});

// ---------------------------------------------------------------------------
// 2. MTM Basis, Circuit Breakers, Wick Liquidations, Sweep@10% & Benchmark
// ---------------------------------------------------------------------------
test('eval_carry models exact HL own-premium basis MTM, circuit breaker & edge cases cleanly', () => {
  const baseRows = [
    { t: 0, pac_fr: 0, pac_oracle: 100, pac_bid: 100, pac_ask: 100, hl_fr: 0, hl_prem: 0.0, sol_c: 100, jito_apy: 0, kam_apy: 0 },
    { t: 3600000, pac_fr: 0, pac_oracle: 100, pac_bid: 100, pac_ask: 100, hl_fr: 0, hl_prem: 0.002, sol_c: 100, jito_apy: 0, kam_apy: 0 },
    { t: 7200000, pac_fr: 0, pac_oracle: 100, pac_bid: 100, pac_ask: 100, hl_fr: 0, hl_prem: 0.0, sol_c: 100, jito_apy: 0, kam_apy: 0 },
  ];
  const simWiden = simulateCarry(baseRows.slice(0, 2), {
    strategyMode: 'always_carry',
    strategyConfig: { venueMode: 'HL', spotWeight: 0.7, accountUsd: 10_000, rebalanceDragApr: 0 },
    rtBps: 0,
  });
  assert.ok(Math.abs(simWiden.execution_accounting.total_basis_mtm_usd - -14.0) < 0.05);

  const simRevert = simulateCarry(baseRows, {
    strategyMode: 'always_carry',
    strategyConfig: { venueMode: 'HL', spotWeight: 0.7, accountUsd: 10_000, rebalanceDragApr: 0 },
    rtBps: 0,
  });
  assert.ok(Math.abs(simRevert.execution_accounting.total_basis_mtm_usd) < 0.05);

  // Vacuum circuit breaker check
  const pacVac = {
    t: 0,
    pac_fr: 0,
    pac_oracle: 100.77884,
    pac_bid: 100.908597,
    pac_ask: 111.333247,
    hl_fr: 0,
    hl_prem: -0.0003,
    sol_c: 100.8,
    jito_apy: 5.5,
    kam_apy: 4.0,
  };
  assert.equal(checkVenueCircuitBreaker(pacVac, 'PAC', DEFAULT_CARRY_CONFIG).tripped, true);
  assert.equal(checkVenueCircuitBreaker({ ...pacVac, hl_prem: 0.004 }, 'HL', DEFAULT_CARRY_CONFIG).tripped, true);

  // Empty & single-bar edge cases
  const empty = simulateCarry([], {});
  assert.equal(empty.full_365d_vs_kamino_real.hours, 0);
  assert.equal(empty.end_equity_usd, 10_000);
  assert.equal(shouldParkHlMargin(600, 0.04), true);
  assert.equal(shouldParkHlMargin(3000, 0.04), false);
});

test('Frozen 365-day benchmark passes Stage-1 walk-forward, $2k floor, Sweep@10% cap & vacuum protection', () => {
  const bench = JSON.parse(readFileSync(DEFAULT_BENCHMARK_OUT, 'utf8'));
  assert.equal(bench.stage1_verdict.passed, true);
  assert.equal(bench.stage1_verdict.live_spend_usd, 0);
  assert.equal(bench.causality_audit.strictly_causal, true);
  assert.ok(bench.dataset_stats.aligned_hours >= 8700);
  assert.equal(bench.dataset_stats.ohlcv_wick_coverage_pct, 100);

  for (const key of ['hl_70_ema336_maker', 'pac_70_ema336_maker', 'multi_70_ema336_maker', 'multi_70_ema336_taker']) {
    const r = bench.core_matrix[key];
    assert.equal(r.beats_kamino_real_both_halves, true);
    assert.ok(r.full_365d_vs_kamino_409.excess_apr_pct > 0);
    assert.ok(r.execution_accounting.max_gross_leverage <= 1.1);
  }
  assert.ok(bench.baselines.jupiter_perps_short_trap_70.full_365d_vs_kamino_real.annualized_return_pct < 0);

  const tbl = bench.account_size_truth_table;
  assert.equal(tbl.usd_200.pacifica_viable, false);
  assert.equal(tbl.usd_500.pacifica_viable, false);
  assert.equal(tbl.usd_1900.multi_routed_to_kamino_only, true);
  assert.equal(tbl.usd_2000.pacifica_viable, true);
  assert.ok(tbl.usd_2000.pacifica_ema336_apr_pct > tbl.usd_2000.hl_ema336_apr_pct);
  assert.ok(tbl.usd_10000.pacifica_ema336_apr_pct > tbl.usd_10000.hl_ema336_apr_pct);

  for (const key of ['multi_70_ema336_maker', 'pac_70_ema336_maker', 'hl_70_ema336_maker']) {
    const cal = bench.core_matrix[key].probability_calibration;
    assert.ok(cal.brier_skill_score > 0.2);
    assert.equal(cal.bins_monotonic, true);
  }
});

// ---------------------------------------------------------------------------
// 3. Binary On-Chain Decoders, Failover & Live Mainnet Snapshot
// ---------------------------------------------------------------------------
test('Binary decoders parse Kamino, Jito, SPL Token, Jupiter Custody & Drift and reject corrupted inputs', () => {
  const kUsdc = decodeKaminoReserveAccount(makeSyntheticKaminoReserve({ decimals: 6, useTimestamp: true }), { label: 'USDC' });
  assert.equal(kUsdc.interest_accrual_mode, 'timestamp');
  assert.ok(Math.abs(kUsdc.supply_apy_pct - 4.0778) < 0.01);

  const kJito = decodeKaminoReserveAccount(
    makeSyntheticKaminoReserve({
      decimals: 9,
      available: 813_301.59,
      borrowed: 3_855.87,
      marketPrice: 95.9,
      hostFixedBps: 100,
      useTimestamp: false,
      takePct: 20,
      curvePoints: [
        [0, 1],
        [5500, 300],
        [10000, 6788],
      ],
    }),
    { label: 'JITOSOL', slotsPerSec: 1000 / 215 },
  );
  assert.equal(kJito.interest_accrual_mode, 'legacy_slot');
  assert.ok(Math.abs(kJito.borrow_apy_pct - 2.4377) < 0.005);

  const jBuf = Buffer.alloc(ACCOUNT_SIZES.JITO_STAKE_POOL);
  jBuf.writeUInt8(1, 0);
  jBuf.writeBigUInt64LE(10_084_864_333_614_994n, 258);
  jBuf.writeBigUInt64LE(7_676_614_718_586_084n, 266);
  jBuf.writeBigUInt64LE(1098n, 274);
  jBuf.writeBigUInt64LE(7_672_207_112_116_561n, 419);
  jBuf.writeBigUInt64LE(10_077_701_153_517_954n, 427);
  assert.ok(Math.abs(decodeJitoStakePoolAccount(jBuf, { epochsPerYear: 340.69 }).implied_apy_pct - 4.7502) < 0.01);

  const ep = computePostAlpenglowEpochRate([{ numSlots: 280, samplePeriodSecs: 60 }], 432_000);
  assert.ok(ep.epochs_per_year > 330 && ep.epochs_per_year < 360);

  const splBuf = Buffer.alloc(ACCOUNT_SIZES.SPL_TOKEN_ACCOUNT);
  splBuf.writeBigUInt64LE(21_500_000_000_000n, 64);
  splBuf.writeUInt8(1, 108);
  assert.equal(decodeSplTokenAccount(splBuf).amount_u64, 21_500_000_000_000n);

  const jcBuf = Buffer.alloc(ACCOUNT_SIZES.JUPITER_CUSTODY);
  DISCRIMINATORS.JUPITER_CUSTODY.copy(jcBuf, 0);
  jcBuf.writeUInt8(6, 104);
  jcBuf.writeUInt8(1, 105);
  jcBuf.writeBigUInt64LE(94_000_000_000_000n, 222);
  jcBuf.writeBigUInt64LE(22_000_000_000_000n, 230);
  jcBuf.writeBigUInt64LE(7000n, 932);
  jcBuf.writeBigInt64LE(1_795_782_000n, 988);
  assert.equal(decodeJupiterPerpsCustodyAccount(jcBuf).min_borrow_apr_pct, 6.132);

  const dmBuf = Buffer.alloc(ACCOUNT_SIZES.DRIFT_PERP_MARKET);
  DISCRIMINATORS.DRIFT_PERP_MARKET.copy(dmBuf, 0);
  dmBuf.writeBigInt64LE(1775068307n, 112);
  dmBuf.writeBigInt64LE(1775066400n, 792);
  assert.equal(decodeDriftPerpMarketAccount(dmBuf, { nowSec: 1795782000 }).is_frozen, true);

  const dsBuf = Buffer.alloc(ACCOUNT_SIZES.DRIFT_STATE);
  DISCRIMINATORS.DRIFT_STATE.copy(dsBuf, 0);
  dsBuf.writeUInt8(0xfe, 970);
  assert.equal(decodeDriftStateAccount(dsBuf).exchange_status_hex, '0xfe');

  // Fail-closed malformed buffer checks & URL sanitization
  assert.throws(() => decodeKaminoReserveAccount(Buffer.alloc(100)), RangeError);
  assert.throws(() => decodeJupiterPerpsCustodyAccount(Buffer.alloc(ACCOUNT_SIZES.JUPITER_CUSTODY)), /discriminator/i);
  assert.equal(sanitizeRpcUrl('https://rpc.example.com/v1?api-key=SECRET'), 'https://rpc.example.com');
  assert.equal(computePacificaHealthStatus({ totalOnchainTvlUsd: 22_000_000, tvlDiffPct: 0.05, loanUtil: null, loanUtilMax: null }).pacStatus, 'WARN');
});

test('solanaRpcWithFailover & fetchAccountsAtomic handle failover and zero-skew batching', async () => {
  const badSrv = http.createServer((_req, res) => {
    res.writeHead(500);
    res.end('err');
  });
  const okSrv = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const body = JSON.parse(Buffer.concat(chunks).toString('utf8'));
      res.writeHead(200, { 'Content-Type': 'application/json' });
      if (body.method === 'getMultipleAccounts') {
        const count = body.params[0].length;
        res.end(
          JSON.stringify({
            jsonrpc: '2.0',
            id: 1,
            result: {
              context: { slot: 475_000_001 },
              value: Array.from({ length: count }, () => ({
                owner: '11111111111111111111111111111111',
                lamports: 1_000_000,
                data: [Buffer.from('test').toString('base64'), 'base64'],
              })),
            },
          }),
        );
      } else {
        res.end(JSON.stringify({ jsonrpc: '2.0', id: 1, result: { value: 123 } }));
      }
    });
  });

  await new Promise((r) => badSrv.listen(0, '127.0.0.1', r));
  await new Promise((r) => okSrv.listen(0, '127.0.0.1', r));
  const badUrl = `http://127.0.0.1:${badSrv.address().port}`;
  const okUrl = `http://127.0.0.1:${okSrv.address().port}`;
  try {
    const r = await solanaRpcWithFailover('getSlot', [], [badUrl, okUrl], { timeoutMs: 2000 });
    assert.deepEqual(r.result, { value: 123 });
    const { rawMap, slot } = await fetchAccountsAtomic([['a', 'PubA'], ['b', 'PubB']], [badUrl, okUrl]);
    assert.equal(slot, 475_000_001);
    assert.equal(rawMap.a.slot, rawMap.b.slot);
  } finally {
    badSrv.close();
    okSrv.close();
  }
});

test('Live mainnet snapshot JSON meets atomic slot, zero-error & reconciliation bars', () => {
  const raw = readFileSync(join(REPO_ROOT, 'data', 'live_mainnet_snapshot.json'), 'utf8');
  assert.equal(raw.includes('/home/'), false);
  const snap = JSON.parse(raw);
  assert.equal(snap.decode_error_count, 0);
  assert.equal(snap.wallet_spend_usd, 0);
  assert.equal(snap.rpc_fetch_method, 'getMultipleAccounts');
  assert.equal(snap.slot_skew_slots, 0);
  assert.ok(snap.pacifica.total_onchain_tvl_usd > 15_000_000);
  assert.equal(snap.jupiter_perps.status, 'RED');
  assert.equal(snap.drift.status, 'RED');
  assert.equal(snap.velocity.status, 'RED');
});

// ---------------------------------------------------------------------------
// 4. Stage-2 Dual-WS Shadow Recorder & Live 1-Hour Mainnet Soak Artifact
// ---------------------------------------------------------------------------
test('Stage-2 parsers, BoundedStats, PassiveMakerQueueTracker & 1-hour live soak pass all gates', async () => {
  const hlBook = parseHyperliquidL2Book({
    data: { time: 1000, levels: [[{ px: '100.00', sz: '50' }], [{ px: '100.02', sz: '50' }]] },
  });
  assert.equal(hlBook.bestBid, 100.0);
  assert.equal(hlBook.bestAsk, 100.02);

  const pacBook = parsePacificaBook({
    data: { s: 'SOL', t: 2000, l: [[{ p: '99.98', a: '100' }], [{ p: '100.00', a: '50' }, { p: '100.10', a: '100' }]] },
  });
  const sweep10k = computeSweepImpactBps(pacBook.asks, 10_000, pacBook.mid, 'buy');
  assert.equal(sweep10k.unfilled_usd, 0);
  assert.ok(sweep10k.impact_bps > 5.5 && sweep10k.impact_bps < 6.5);

  const bs = new BoundedStats(64);
  for (let i = 1; i <= 5000; i++) bs.push(i);
  assert.equal(bs.samples.length, 64);
  assert.equal(bs.summary(2).count, 5000);

  const tracker = new PassiveMakerQueueTracker('PAC', { notionalUsd: 10_000, ttlMs: 10_000, chaseRequoteMs: 3_000, markoutHorizonMs: 5_000 });
  tracker.onBook(pacBook, 2_000, { vacuumTripped: true });
  assert.equal(tracker.activeOrder, null);
  tracker.onBook(pacBook, 4_000, { vacuumTripped: false });
  const filled = tracker.onBook({ ...pacBook, bestBid: 99.99, bestAsk: 100.01, mid: 100.0 }, 6_000, { vacuumTripped: false });
  assert.equal(filled.length, 1);
  assert.equal(filled[0].status, 'FILLED');

  // Verify real 1-hour Stage-2 Mainnet shadow soak report
  const soakRaw = readFileSync(join(REPO_ROOT, 'data', 'stage2_shadow_1h_20261127.json'), 'utf8');
  assert.equal(soakRaw.includes('/home/'), false);
  const soak = JSON.parse(soakRaw);
  assert.equal(soak.soak_pass, true);
  assert.equal(soak.duration_sec, 3600);
  assert.equal(soak.wallet_spend_usd, 0);
  assert.equal(soak.error_count, 0);
  assert.ok(soak.peak_rss_mib < 80);
  assert.equal(soak.pacifica.book_messages, 13741);
  assert.equal(soak.pacifica.vacuum_trips, 1);
  assert.ok(soak.pacifica.passive_maker_queue_sim.fill_rate_pct > 95);
  assert.equal(soak.jupiter_jitosol_10k_quotes.samples, 180);

  // Live mock WS reconnect & heartbeat resilience check
  function encodeWsText(str) {
    const payload = Buffer.from(str, 'utf8');
    return payload.length < 126
      ? Buffer.concat([Buffer.from([0x81, payload.length]), payload])
      : Buffer.concat([Buffer.from([0x81, 126, (payload.length >> 8) & 0xff, payload.length & 0xff]), payload]);
  }
  function startMockWs(onConn) {
    const sockets = new Set();
    const srv = http.createServer();
    srv.on('upgrade', (req, sock) => {
      const accept = createHash('sha1').update(`${req.headers['sec-websocket-key']}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64');
      sock.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
      sockets.add(sock);
      sock.on('close', () => sockets.delete(sock));
      sock.on('error', () => {});
      let rxBuf = Buffer.alloc(0);
      sock.on('data', (chunk) => {
        rxBuf = Buffer.concat([rxBuf, chunk]);
        while (rxBuf.length >= 2) {
          const masked = (rxBuf[1] & 0x80) !== 0;
          let len = rxBuf[1] & 0x7f;
          let off = 2;
          if (len === 126) {
            if (rxBuf.length < 4) break;
            len = rxBuf.readUInt16BE(2);
            off = 4;
          }
          const maskLen = masked ? 4 : 0;
          if (rxBuf.length < off + maskLen + len) break;
          const mask = masked ? rxBuf.subarray(off, off + 4) : null;
          const data = Buffer.from(rxBuf.subarray(off + maskLen, off + maskLen + len));
          if (mask) {
            for (let i = 0; i < data.length; i++) data[i] ^= mask[i & 3];
          }
          rxBuf = rxBuf.subarray(off + maskLen + len);
          try {
            const msg = JSON.parse(data.toString('utf8'));
            if (msg.method === 'ping' && !sock.destroyed) {
              sock.write(encodeWsText(JSON.stringify({ channel: 'pong' })));
            }
          } catch {
            // ignore control frames
          }
        }
      });
      onConn((obj) => {
        if (!sock.destroyed) sock.write(encodeWsText(JSON.stringify(obj)));
      });
    });
    return new Promise((r) =>
      srv.listen(0, '127.0.0.1', () =>
        r({
          url: `ws://127.0.0.1:${srv.address().port}`,
          close: () => {
            sockets.forEach((s) => s.destroy());
            srv.close();
          },
        }),
      ),
    );
  }
  const hlSrv = await startMockWs((send) => {
    send({ channel: 'activeAssetCtx', data: { ctx: { funding: '0.00001', premium: '-0.0003', oraclePx: '100.03', markPx: '100.00', midPx: '100.00', openInterest: '1000' } } });
    send({ channel: 'l2Book', data: { time: Date.now(), levels: [[{ px: '100.00', sz: '600' }], [{ px: '100.02', sz: '600' }]] } });
  });
  const pacSrv = await startMockWs((send) => {
    send({ channel: 'prices', data: [{ symbol: 'SOL', funding: '0.00001', next_funding: '0.00001', oracle: '100.03', mark: '100.01', mid: '100.01', open_interest: '1000' }] });
    send({ channel: 'book', data: { s: 'SOL', t: Date.now(), l: [[{ p: '100.00', a: '600' }], [{ p: '100.02', a: '600' }]] } });
  });
  const dir = mkdtempSync(join(tmpdir(), 'bg-shadow-'));
  try {
    const sum = await runStage2ShadowSoak({
      durationSec: 0.4,
      summaryOut: join(dir, 's.json'),
      ndjsonGzOut: join(dir, 's.ndjson.gz'),
      hlWsUrl: hlSrv.url,
      pacWsUrl: pacSrv.url,
      heartbeatMs: 100,
      jupPollSec: 5,
      jupQuoteFn: async () => ({ ts: Date.now(), notional_usd: 10_000, round_trip_cost_bps: 2.1, one_way_cost_bps: 1.05, implied_jitosol_usdc: 95 }),
    });
    assert.equal(sum.error_count, 0);
    assert.equal(sum.crashes, 0);
    assert.ok(sum.hyperliquid.l2book_messages >= 1);
    assert.ok(sum.hyperliquid.active_asset_ctx_messages >= 1);
    assert.ok(sum.hyperliquid.pongs_received >= 1);
    assert.ok(sum.pacifica.book_messages >= 1);
    assert.ok(sum.pacifica.prices_messages >= 1);
    assert.ok(sum.pacifica.pongs_received >= 1);
    assert.ok(sum.jupiter_jitosol_10k_quotes.samples >= 1);
  } finally {
    hlSrv.close();
    pacSrv.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

// ---------------------------------------------------------------------------
// 5. Dashboard index.html Integrity, Safe DOM & Optional Devnet Verification
// ---------------------------------------------------------------------------
test('index.html has zero .innerHTML, <=48 SVGs, valid inline JS, real embedded telemetry & zero PII leaks', () => {
  const html = readFileSync(join(REPO_ROOT, 'index.html'), 'utf8');
  assert.equal(html.includes('/home/'), false, 'No /home/ path leak in index.html');
  assert.equal((html.match(/\.innerHTML\b/g) || []).length, 0, 'Must use safe DOM APIs (zero .innerHTML)');
  const svgCount = (html.match(/<svg\b/gi) || []).length;
  assert.ok(svgCount >= 1 && svgCount <= 48, `Expected 1..48 SVGs, got ${svgCount}`);

  const dataMatch = html.match(/<script id="basisguard-data" type="application\/json">([\s\S]*?)<\/script>/);
  assert.ok(dataMatch, 'Missing embedded basisguard-data JSON');
  const embedded = JSON.parse(dataMatch[1]);
  assert.equal(embedded.shadow?.duration_sec, 3600);
  assert.equal(embedded.shadow?.pacifica?.book_messages, 13741);

  const jsMatch = html.match(/<\/script>\s*<script>([\s\S]*?)<\/script>\s*<\/body>/);
  assert.ok(jsMatch, 'Missing inline dashboard script');
  assert.doesNotThrow(() => new Function(jsMatch[1]), 'Inline dashboard JS has syntax errors');

  const devnetPath = join(REPO_ROOT, 'data', 'devnet_verification.json');
  if (existsSync(devnetPath)) {
    const devRaw = readFileSync(devnetPath, 'utf8');
    assert.equal(devRaw.includes('/home/'), false);
    const dev = JSON.parse(devRaw);
    assert.equal(dev.all_checks_passed, true);
    assert.equal(dev.mainnet_spend_usd, 0);
    assert.equal(dev.deployment.onchain_elf_verified, true);
    assert.equal(
      dev.verification.live_svm_security_proofs.durable_nonce_advance_nonce_rejection.expected_error_code,
      6003,
    );
    assert.ok(Object.keys(dev.verification.live_svm_security_proofs).length >= 11);
    assert.equal(embedded.devnet?.program_id, dev.program_id);
  }

  // Verify index.html is deterministically in sync with scripts/build_dashboard.mjs + data/*.json
  const snap = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'live_mainnet_snapshot.json'), 'utf8'));
  const bench = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'stage1_jitosol_carry_v1.json'), 'utf8'));
  const shadow = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'stage2_shadow_1h_20261127.json'), 'utf8'));
  const devnet = existsSync(devnetPath) ? JSON.parse(readFileSync(devnetPath, 'utf8')) : null;
  const regenerated = renderBasisGuardHtml(buildCompactDashboardPayload(snap, bench, shadow, devnet));
  assert.equal(html, regenerated, 'Committed index.html is stale vs scripts/build_dashboard.mjs');
});

test('README.md metrics match data/*.json artifacts verbatim (zero stale numbers)', () => {
  const readme = readFileSync(join(REPO_ROOT, 'README.md'), 'utf8');
  assert.equal(readme.includes('/home/'), false);

  const bench = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'stage1_jitosol_carry_v1.json'), 'utf8'));
  const snap = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'live_mainnet_snapshot.json'), 'utf8'));
  const shadow = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'stage2_shadow_1h_20261127.json'), 'utf8'));
  const dev = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'devnet_verification.json'), 'utf8'));

  const fmt3 = (v) => `${v >= 0 ? '+' : ''}${v.toFixed(3)}%`;
  for (const key of ['hl_70_ema336_maker', 'pac_70_ema336_maker', 'multi_70_ema336_maker', 'multi_70_ema336_taker']) {
    const r = bench.core_matrix[key];
    const apr = fmt3(r.full_365d_vs_kamino_real.annualized_return_pct);
    const exReal = fmt3(r.full_365d_vs_kamino_real.excess_apr_pct);
    const ex409 = fmt3(r.full_365d_vs_kamino_409.excess_apr_pct);
    assert.ok(readme.includes(apr), `README missing ${key} APR ${apr}`);
    assert.ok(readme.includes(exReal), `README missing ${key} excess vs Kamino real ${exReal}`);
    assert.ok(readme.includes(ex409), `README missing ${key} excess vs 4.09% ${ex409}`);
  }
  assert.ok(
    readme.includes(`+${bench.core_matrix.multi_70_ema336_maker.probability_calibration.brier_skill_score.toFixed(4)}`),
    'README missing exact MULTI BSS',
  );
  assert.ok(readme.includes(`${snap.kamino.USDC.supply_apy_pct.toFixed(2)}%`), 'README missing live Kamino USDC supply APY');
  assert.ok(readme.includes(`$${(snap.pacifica.total_onchain_tvl_usd / 1e6).toFixed(2)}M`), 'README missing Pacifica TVL');
  assert.ok(readme.includes(`${snap.pacifica.reconciliation_diff_pct}%`), 'README missing Pacifica reconciliation diff');
  assert.ok(readme.includes(`${shadow.pacifica.passive_maker_queue_sim.fill_rate_pct.toFixed(2)}%`), 'README missing 1h shadow fill rate');
  assert.ok(readme.includes(dev.program_id), 'README missing Devnet Program ID');
  assert.ok(readme.includes(dev.guardian_pda), 'README missing Devnet Guardian PDA');
  assert.ok(readme.includes(dev.deployment.deploy_tx), 'README missing Devnet Deploy TX');
});

test('deploy_and_verify_devnet.py PDA derivation, ABI encoders, symlink boundary guard & metadata merge', () => {
  const pyCheck = `
import os, sys, tempfile
sys.path.insert(0, os.path.join(${JSON.stringify(REPO_ROOT)}, "scripts"))
import deploy_and_verify_devnet as dv

# 1. Canonical PDA derivation matches live Devnet deployment
_, pda_addr, bump = dv.derive_guardian_pda(
    "CWnx1ACuHfwA1QEtxpgdrMrWsXfCy3eF6Nx4HshCHvq",
    "3pcmw8VQooZne1LehScj8FoWjtRF9nJqNfD8h8c5VmmY",
)
assert pda_addr == "7bmBBsN4uxfRkzZWQXJKgrMHwVuUxPtgPPpd4WGFrN3r", pda_addr
assert bump == 254, bump

# 2. Instruction payload byte lengths match Rust ABI exactly
assert len(dv.encode_propose_policy_change(100, b"\\x01" * 32)) == 70
assert len(dv.encode_ts_only_ix(dv.IX_EXECUTE_POLICY_CHANGE, 100)) == 9
assert len(dv.encode_ts_only_ix(dv.IX_CANCEL_POLICY_CHANGE, 100)) == 9
assert len(dv.encode_ts_only_ix(dv.IX_EMERGENCY_PAUSE, 100)) == 9
assert len(dv.encode_publish_regime_checkpoint(100, 9000, 2, -5, 3)) == 17
assert len(dv.encode_validate_execution_intent(100, 1, 2, -5, 10200, 23300, 10000)) == 27

# 3. _assert_outside_repo blocks repo root, repo subpath, and external symlink into repo
for bad in [dv.REPO_ROOT, os.path.join(dv.REPO_ROOT, "k.json")]:
    try:
        dv._assert_outside_repo(bad)
        raise AssertionError("Should have rejected " + bad)
    except PermissionError:
        pass
with tempfile.TemporaryDirectory() as td:
    link_p = os.path.join(td, "sym.json")
    os.symlink(os.path.join(dv.REPO_ROOT, "README.md"), link_p)
    try:
        dv._assert_outside_repo(link_p)
        raise AssertionError("Should have rejected symlink into repo")
    except PermissionError:
        pass

# 4. merge_prior_devnet_metadata preserves historical deploy_tx, initialize & nonce_create_tx
prior = {
    "program_id": "ProgA",
    "deployment": {"deploy_tx": "SigDep", "deploy_slot": 123, "deploy_compute_units": 2970, "buffer_account": "Buf1", "buffer_init_tx": "SigBuf"},
    "verification": {
        "transactions": {"initialize": {"signature": "SigInit"}, "publish_regime_checkpoint": {"signature": "SigCp"}, "validate_execution_intent_pass": {"signature": "SigVal"}},
        "live_svm_security_proofs": {"durable_nonce_advance_nonce_rejection": {"nonce_create_tx": "SigNonce"}},
    },
}
m_dep, m_ver = dv.merge_prior_devnet_metadata(
    prior,
    "ProgA",
    {"program_id": "ProgA", "already_deployed": True},
    {"transactions": {"initialize": {"signature": None}}, "live_svm_security_proofs": {"durable_nonce_advance_nonce_rejection": {"nonce_create_tx": None}}},
)
assert m_dep["deploy_tx"] == "SigDep"
assert m_ver["transactions"]["initialize"]["signature"] == "SigInit"
assert m_ver["transactions"]["publish_regime_checkpoint"]["signature"] == "SigCp"
assert m_ver["live_svm_security_proofs"]["durable_nonce_advance_nonce_rejection"]["nonce_create_tx"] == "SigNonce"
print("PY_UNIT_OK")
`;
  const out = execFileSync('python3', ['-c', pyCheck], { encoding: 'utf8' });
  assert.ok(out.includes('PY_UNIT_OK'));
});

