#!/usr/bin/env node
/**
 * tests/basisguard.test.mjs — Standalone automated verification suite for BasisGuard v2:
 *   1. Binary Solana Mainnet RPC decoders + malformed-buffer guards + failover + atomic batching
 *   2. Causal zero-LVR JitoSOL + Short SOL-PERP carry engine, MTM basis, $50k depth scaling & same-tier vacuum
 *   3. Stage-2 dual-WebSocket shadow parser, L2 sweep impact, FIFO maker queue & 24h Soak #3 artifact
 *   4. BasisGuard v2 zero-dep execution adapter (21 encoders, 5 PDA decoders, vault/market math, DRY_RUN_ONLY)
 *   5. Python (--dry-run-abi-check) vs JS (execution_adapter.mjs) bit-for-bit ABI & PDA parity
 *   6. Self-contained index.html dashboard parity, safe DOM (zero .innerHTML), zero asymptote extrapolations & determinism
 *   7. README.md verbatim metric reconciliation against all data/*.json artifacts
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
  DEFAULT_BENCHMARK_OUT,
  DEFAULT_DATASET_PATH,
  loadFrozenCarryDataset,
  simulateCarry,
  verifyStrictCausality,
} from '../src/eval_carry.mjs';
import {
  ALLOWED_UNIVERSE_MASK,
  DRY_RUN_ONLY,
  ERRORS,
  INTENT_MODE,
  IX,
  MARKET_OUTCOME,
  MARKET_SIDE,
  PDA_SPEC,
  SOLE_LP_DUST_SHARE_WARNING_THRESHOLD,
  STATE_VERSION,
  VENUE,
  VIRTUAL_SHARES,
  WIRE_LENGTHS,
  computeMarketPayout,
  currentLockedYield,
  decodeBase58,
  decodeGuardianState,
  decodeMarketPosition,
  decodeMarketState,
  decodeVaultReceipt,
  decodeVaultState,
  deriveGuardianPda,
  deriveMarketPda,
  derivePositionPda,
  deriveReceiptPda,
  deriveVaultPda,
  encodeAcceptAdminTransfer,
  encodeCancelAdminTransfer,
  encodeCancelPolicyChange,
  encodeClaimPayout,
  encodeCreateMarket,
  encodeEmergencyPause,
  encodeExecutePolicyChange,
  encodeInitVault,
  encodeInitialize,
  encodePlaceBet,
  encodeProposeAdminTransfer,
  encodeProposePolicyChange,
  encodePublishRegimeCheckpoint,
  encodeResolveMarket,
  encodeRevokeOperator,
  encodeValidateExecutionIntent,
  encodeVaultAllocate,
  encodeVaultDeposit,
  encodeVaultRealizeLoss,
  encodeVaultReturn,
  encodeVaultWithdraw,
  planSolanaCarryExecution,
  planVaultWithdraw,
  previewDepositShares,
  previewMarketOddsAndPayout,
  previewWithdrawPayout,
  validateExecutionIntentLocal,
  validatePolicyParams,
} from '../src/execution_adapter.mjs';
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
// 2. MTM Basis, Per-Venue Depth Impact, Same-Tier Vacuum & $50k Benchmark
// ---------------------------------------------------------------------------
test('eval_carry models exact HL basis MTM, perpExtraImpactBpsByVenue, circuit breaker & edge cases', () => {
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

  // Verify perpExtraImpactBpsByVenue reduces end equity monotonically on Pacifica without affecting HL
  const simPacBase = simulateCarry(baseRows, {
    strategyMode: 'always_carry',
    strategyConfig: { venueMode: 'PAC', spotWeight: 0.7, accountUsd: 50_000 },
    executionTier: 'maker',
  });
  const simPacExtra = simulateCarry(baseRows, {
    strategyMode: 'always_carry',
    strategyConfig: { venueMode: 'PAC', spotWeight: 0.7, accountUsd: 50_000 },
    executionTier: 'maker',
    perpExtraImpactBpsByVenue: { PAC: 2.0, HL: 0.0 },
  });
  assert.ok(simPacExtra.end_equity_usd < simPacBase.end_equity_usd, 'PAC extra impact bps must reduce equity');
  assert.equal(simPacExtra.config.pac_perp_one_way_bps, 3.5);
  assert.equal(simPacExtra.config.hl_perp_one_way_bps, 1.5);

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

test('Frozen 365-day benchmark passes Stage-1 walk-forward, $2k floor, $50k depth bucket & same-tier vacuum audit', () => {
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

  // Real $50,000 depth-adjusted bucket anchored to Dec 1 Jupiter $35k + 24h Soak #3 $50k sweep
  assert.ok(tbl.usd_50000, 'Missing usd_50000 bucket in account_size_truth_table');
  assert.equal(tbl.usd_50000.account_usd, 50_000);
  assert.equal(tbl.usd_50000.spot_one_way_bps, 1.6637);
  assert.ok(tbl.usd_50000.maker_perp_extra_impact_bps.PAC > 0.8);
  assert.ok(tbl.usd_50000.taker_perp_extra_impact_bps.PAC > 1.6);
  assert.equal(tbl.usd_50000.pacifica_viable, true);
  assert.ok(tbl.usd_50000.pacifica_ema336_apr_pct > tbl.usd_50000.hl_ema336_apr_pct);
  assert.ok(
    tbl.usd_50000.pacifica_ema336_apr_pct < tbl.usd_10000.pacifica_ema336_apr_pct,
    'Depth-adjusted $50k Pacifica APR must honestly reflect real $35k Jup + $50k L2 impact (no fake asymptote boost)',
  );

  // Taker Max DD exported across every account-size bucket and reflects true taker drawdown
  for (const key of ['usd_200', 'usd_500', 'usd_1900', 'usd_2000', 'usd_10000', 'usd_50000']) {
    const row = tbl[key];
    assert.equal(typeof row.pacifica_taker_max_dd_pct, 'number', `Missing pacifica_taker_max_dd_pct on ${key}`);
    assert.equal(typeof row.hl_taker_max_dd_pct, 'number', `Missing hl_taker_max_dd_pct on ${key}`);
    assert.equal(typeof row.multi_taker_max_dd_pct, 'number', `Missing multi_taker_max_dd_pct on ${key}`);
    assert.ok(row.pacifica_taker_max_dd_pct >= row.pacifica_max_dd_pct, `${key} PAC taker DD < maker DD`);
    assert.ok(row.hl_taker_max_dd_pct >= row.hl_max_dd_pct, `${key} HL taker DD < maker DD`);
  }
  assert.ok(tbl.usd_500.pacifica_taker_max_dd_pct > tbl.usd_500.pacifica_max_dd_pct);
  assert.ok(tbl.usd_50000.hl_taker_max_dd_pct > tbl.usd_50000.hl_max_dd_pct);

  // Same-tier taker vs taker vacuum protection audit
  const vac = bench.stress_tests.pacifica_2026_02_02_vacuum_test;
  assert.equal(vac.same_tier_comparison, true);
  assert.equal(vac.protected_execution_tier, 'taker');
  assert.equal(vac.unprotected_taker_execution_tier, 'taker');
  assert.ok(vac.vacuum_loss_avoided_usd > 500);
  assert.ok(vac.protected_post_only_max_dd_pct < vac.unprotected_taker_max_dd_pct);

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
// 4. Stage-2 Dual-WS Shadow Recorder & Live 24h Soak #3 Artifact
// ---------------------------------------------------------------------------
test('Stage-2 parsers, BoundedStats, PassiveMakerQueueTracker & 24h Soak #3 pass all 7/7 gates', async () => {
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

  // Verify real 24-hour Stage-2 Mainnet shadow soak #3 report (7/7 PASS)
  const soak24Raw = readFileSync(join(REPO_ROOT, 'data', 'stage2_shadow_24h_v2_20261130.json'), 'utf8');
  assert.equal(soak24Raw.includes('/home/'), false);
  const soak24 = JSON.parse(soak24Raw);
  assert.equal(soak24.soak_pass, true);
  assert.equal(soak24.duration_sec, 86_400);
  assert.equal(soak24.wallet_spend_usd, 0);
  assert.equal(soak24.error_count, 0);
  assert.equal(soak24.crashes, 0);
  assert.ok(soak24.peak_rss_mib < 80);
  assert.equal(Object.values(soak24.soak_pass_checks).every(Boolean), true);
  assert.equal(soak24.ndjson_gz_records, 169_175);
  assert.equal(soak24.jupiter_jitosol_10k_quotes.samples, 4_320);
  assert.ok(soak24.pacifica.passive_maker_queue_sim.est_edge_saved_vs_10k_sweep_bps > 0.6);
  assert.ok(soak24.hyperliquid.passive_maker_queue_sim.est_edge_saved_vs_10k_sweep_bps < 0);

  // Verify Dec 1 Jupiter depth curve artifact
  const jupDepth = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'jupiter_jitosol_depth_20261201.json'), 'utf8'));
  assert.equal(jupDepth.quotes.usd_35000.one_way_bps, 1.6637);
  assert.ok(jupDepth.quotes.usd_1000.one_way_bps < jupDepth.quotes.usd_10000.one_way_bps);
  assert.ok(jupDepth.quotes.usd_10000.one_way_bps < jupDepth.quotes.usd_35000.one_way_bps);
  assert.ok(jupDepth.quotes.usd_35000.one_way_bps < jupDepth.quotes.usd_50000.one_way_bps);
  assert.ok(jupDepth.quotes.usd_50000.one_way_bps < jupDepth.quotes.usd_100000.one_way_bps);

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
            // ignore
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
    assert.ok(sum.pacifica.book_messages >= 1);
    assert.ok(sum.jupiter_jitosol_10k_quotes.samples >= 1);
  } finally {
    hlSrv.close();
    pacSrv.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

// ---------------------------------------------------------------------------
// 5. BasisGuard v2 Execution Adapter (DRY_RUN_ONLY, 5 Decoders, Vault/Market Math, Intent Gate)
// ---------------------------------------------------------------------------
test('execution_adapter.mjs enforces DRY_RUN_ONLY, decodes all 5 v2 PDAs, checks ERC-4626/market math & intent gates', () => {
  assert.equal(DRY_RUN_ONLY, true);
  assert.equal(VIRTUAL_SHARES, 1_000n);
  assert.equal(SOLE_LP_DUST_SHARE_WARNING_THRESHOLD, 10_000n);

  const prog = 'cGfHiC6Kgg3FpFZvgwGcswsCRtp4aBP2fzuXRQPizuN';
  const admin = '4vJ9JU1bJJE96FWSJKvHsmmFADCg4gpZQff4P3bkLKi';
  const operator = '8qbHbw2BbbTHBW1sbeqakYXVKRQM8Ne7pLK7m6CVfeR';
  const mint = 'GgBaCs3NCBuZN12kCJgAW63ydqohFkHEdfdEXBPzLHq';
  const bettor = 'LbUiWL3xVV8hTFYBVdbTNrpDo41NKS6o3LHHuDzjfcY';
  const nowTs = 1_796_100_000n;

  // Build synthetic canonical BGG2 (320B) buffer and verify decode
  const gBuf = Buffer.alloc(PDA_SPEC.GUARDIAN.len);
  gBuf.write('BGG2', 0, 'ascii');
  gBuf.writeUInt8(STATE_VERSION, 4);
  gBuf.writeUInt8(255, 5);
  Buffer.from(decodeBase58(admin)).copy(gBuf, 8);
  Buffer.from(decodeBase58(operator)).copy(gBuf, 40);
  gBuf.writeUInt16LE(15, 72);
  gBuf.writeUInt16LE(25, 74);
  gBuf.writeUInt16LE(11_000, 76);
  gBuf.writeUInt16LE(35_000, 78);
  gBuf.writeBigUInt64LE(2_000n, 80);
  gBuf.writeUInt16LE(ALLOWED_UNIVERSE_MASK, 88);
  gBuf.writeUInt16LE(5_000, 90);
  gBuf.writeUInt32LE(3_600, 92);
  gBuf.writeBigInt64LE(172_800n, 96);
  gBuf.writeUInt32LE(1, 104);
  gBuf.writeBigInt64LE(nowTs - 60n, 192);
  gBuf.writeUInt16LE(7_500, 200);
  gBuf.writeUInt16LE(2, 202);
  gBuf.writeInt16LE(-5, 204);
  gBuf.writeUInt16LE(ALLOWED_UNIVERSE_MASK, 206);
  gBuf.writeUInt32LE(1, 208);
  gBuf.writeBigInt64LE(nowTs - 120n, 216);
  gBuf.writeBigUInt64LE(5n, 224);
  gBuf.writeBigUInt64LE(2n, 232);
  Buffer.from(decodeBase58(admin)).copy(gBuf, 288);

  const gState = decodeGuardianState(gBuf);
  assert.equal(gState.magic, 'BGG2');
  assert.equal(gState.min_cp_prob_bps, 5_000);
  assert.equal(gState.max_cp_age_secs, 3_600);
  assert.equal(gState.reduce_only_intents, 2n);
  assert.equal(gState.pda_seed_key, admin);
  assert.throws(() => decodeGuardianState(Buffer.alloc(100)), RangeError);

  // Intent validation: happy path + all critical error codes & ordering invariants
  const baseIntent = {
    validUntilTs: nowTs + 180n,
    venueBit: VENUE.PACIFICA,
    spreadBps: 2,
    basisBps: -5,
    driftBps: 10_200,
    perpLevBps: 23_300,
    accountUsd: 10_000n,
    mode: INTENT_MODE.OPEN,
  };
  assert.equal(validateExecutionIntentLocal(gState, baseIntent, { nowTs, signer: operator }).ok, true);
  assert.equal(
    validateExecutionIntentLocal(gState, baseIntent, { nowTs, signer: operator, usesDurableNonce: true }).errorCode,
    ERRORS.ERR_DURABLE_NONCE_FORBIDDEN,
  );
  assert.equal(
    validateExecutionIntentLocal(gState, { ...baseIntent, validUntilTs: nowTs + 600n }, { nowTs, signer: operator }).errorCode,
    ERRORS.ERR_DEADLINE_OUT_OF_BOUNDS,
  );
  assert.equal(
    validateExecutionIntentLocal(gState, baseIntent, { nowTs, signer: bettor }).errorCode,
    ERRORS.ERR_UNAUTHORIZED,
  );
  // Toxic venue 6012 checked BEFORE stale/missing checkpoint!
  assert.equal(
    validateExecutionIntentLocal(
      { ...gState, checkpoint_count: 0, checkpoint_ts: 0n },
      { ...baseIntent, venueBit: VENUE.LEGACY_DRIFT },
      { nowTs, signer: operator },
    ).errorCode,
    ERRORS.ERR_VENUE_HARD_BLOCKED,
  );
  assert.equal(
    validateExecutionIntentLocal({ ...gState, checkpoint_count: 0 }, baseIntent, { nowTs, signer: operator }).errorCode,
    ERRORS.ERR_CHECKPOINT_MISSING,
  );
  assert.equal(
    validateExecutionIntentLocal({ ...gState, checkpoint_ts: nowTs - 4_000n }, baseIntent, { nowTs, signer: operator }).errorCode,
    ERRORS.ERR_CHECKPOINT_STALE,
  );
  assert.equal(
    validateExecutionIntentLocal({ ...gState, checkpoint_prob_7d_bps: 3_500 }, baseIntent, { nowTs, signer: operator }).errorCode,
    ERRORS.ERR_REGIME_PROB_BELOW_MIN,
  );
  assert.equal(
    validateExecutionIntentLocal(gState, { ...baseIntent, accountUsd: 500n }, { nowTs, signer: operator }).errorCode,
    ERRORS.ERR_ACCOUNT_BELOW_MIN_USD,
  );
  assert.equal(
    validateExecutionIntentLocal(gState, { ...baseIntent, spreadBps: 1034 }, { nowTs, signer: operator }).errorCode,
    ERRORS.ERR_SPREAD_EXCEEDS_CAP,
  );
  // Pause blocks OPEN (6007) but permits REDUCE_ONLY (mode=1)
  const pausedState = { ...gState, paused: true };
  assert.equal(validateExecutionIntentLocal(pausedState, baseIntent, { nowTs, signer: operator }).errorCode, ERRORS.ERR_GUARDIAN_PAUSED);
  const roRes = validateExecutionIntentLocal(
    pausedState,
    { ...baseIntent, spreadBps: 1034, accountUsd: 500n, mode: INTENT_MODE.REDUCE_ONLY },
    { nowTs, signer: operator },
  );
  assert.equal(roRes.ok, true);
  assert.equal(roRes.mode, 'REDUCE_ONLY');

  // Policy bounds validation
  assert.equal(
    validatePolicyParams({
      operator,
      max_spread_bps: 15,
      max_abs_basis_bps: 25,
      max_notional_drift_bps: 11_000,
      max_perp_leverage_bps: 35_000,
      min_account_usd: 1_500n,
      allowed_venue_mask: ALLOWED_UNIVERSE_MASK,
      min_cp_prob_bps: 5_000,
      max_cp_age_secs: 3_600,
      timelock_secs: 172_800n,
    }).errorCode,
    ERRORS.ERR_POLICY_OUT_OF_BOUNDS,
  );

  // Vault BGV2 (224B) + BGR2 (80B) decode, linear vesting, ERC-4626 math & sole-LP dust warning
  const vBuf = Buffer.alloc(PDA_SPEC.VAULT.len);
  vBuf.write('BGV2', 0, 'ascii');
  vBuf.writeUInt8(STATE_VERSION, 4);
  vBuf.writeUInt8(255, 5);
  vBuf.writeUInt8(6, 6);
  const gPda = deriveGuardianPda(prog, admin);
  const vPda = deriveVaultPda(prog, gPda.address, mint);
  Buffer.from(gPda.bytes).copy(vBuf, 8);
  Buffer.from(decodeBase58(mint)).copy(vBuf, 40);
  vBuf.writeBigUInt64LE(50_000_000n, 136);
  vBuf.writeBigUInt64LE(10_000_000_000n, 144); // total_shares
  vBuf.writeBigUInt64LE(0n, 152); // allocated_raw
  vBuf.writeBigUInt64LE(1_000_000n, 160); // realized_yield_raw
  vBuf.writeBigUInt64LE(11_000_000n, 192); // managed_liquid_raw
  vBuf.writeBigUInt64LE(1_000_000n, 200); // locked_yield_raw
  vBuf.writeBigInt64LE(nowTs - 5n, 208); // yield_lock_ts
  vBuf.writeBigUInt64LE(10n, 216); // yield_vesting_secs

  const vState = decodeVaultState(vBuf);
  assert.equal(vState.managed_liquid_raw, 11_000_000n);
  assert.equal(currentLockedYield(1_000_000n, nowTs - 5n, 10n, nowTs), 500_000n);
  assert.equal(currentLockedYield(1_000_000n, nowTs - 5n, 10n, nowTs + 6n), 0n);

  const depPrev = previewDepositShares(1_000_000n, vState);
  assert.equal(depPrev.ok, true);
  assert.ok(depPrev.shares > 0n);

  // Full exit while locked_yield > 0 must reject 6026 (orphan guard)
  const blockedFull = previewWithdrawPayout(10_000_000_000n, vState, nowTs);
  assert.equal(blockedFull.ok, false);
  assert.equal(blockedFull.errorCode, ERRORS.ERR_INSUFFICIENT_LIQUIDITY);

  // Partial exit leaving residual shares < 10 * VIRTUAL_SHARES (10,000) triggers SOLE_LP_DUST_SHARE_WARNING!
  const dustExit = previewWithdrawPayout(9_999_995_000n, vState, nowTs + 10n);
  assert.equal(dustExit.ok, true);
  assert.equal(dustExit.remaining_shares, 5_000n);
  assert.ok(dustExit.warnings.some((w) => w.includes('SOLE_LP_DUST_SHARE_WARNING')));

  const rBuf = Buffer.alloc(PDA_SPEC.RECEIPT.len);
  rBuf.write('BGR2', 0, 'ascii');
  rBuf.writeUInt8(STATE_VERSION, 4);
  rBuf.writeUInt8(255, 5);
  Buffer.from(vPda.bytes).copy(rBuf, 8);
  Buffer.from(decodeBase58(bettor)).copy(rBuf, 40);
  rBuf.writeBigUInt64LE(10_000_000_000n, 72);
  assert.equal(decodeVaultReceipt(rBuf).shares, 10_000_000_000n);

  // Market BGM2 (224B) + BGP2 (96B) decode & pari-mutuel payout math
  const mBuf = Buffer.alloc(PDA_SPEC.MARKET.len);
  mBuf.write('BGM2', 0, 'ascii');
  mBuf.writeUInt8(STATE_VERSION, 4);
  mBuf.writeUInt8(255, 5);
  mBuf.writeUInt8(6, 6);
  mBuf.writeUInt8(MARKET_OUTCOME.YES, 7);
  Buffer.from(gPda.bytes).copy(mBuf, 8);
  Buffer.from(decodeBase58(mint)).copy(mBuf, 40);
  mBuf.writeBigUInt64LE(1n, 104);
  mBuf.writeBigUInt64LE(3_000_000n, 128); // yes_pool
  mBuf.writeBigUInt64LE(1_000_000n, 136); // no_pool
  mBuf.writeBigInt64LE(409n, 152);
  mBuf.writeBigInt64LE(587n, 160);
  const mState = decodeMarketState(mBuf);
  const pBuf = Buffer.alloc(PDA_SPEC.POSITION.len);
  pBuf.write('BGP2', 0, 'ascii');
  pBuf.writeUInt8(STATE_VERSION, 4);
  pBuf.writeUInt8(255, 5);
  pBuf.writeUInt8(0, 6);
  pBuf.writeBigUInt64LE(1_500_000n, 72);
  pBuf.writeBigUInt64LE(0n, 80);
  const pState = decodeMarketPosition(pBuf);
  const mPrev = previewMarketOddsAndPayout(mState, pState);
  assert.equal(mPrev.implied_yes_prob, 0.75);
  assert.equal(mPrev.position_preview.settled_payout_raw, 2_000_000n);
  assert.equal(computeMarketPayout(MARKET_OUTCOME.INVALID, 3_000_000n, 1_000_000n, 1_500_000n, 500_000n), 2_000_000n);

  // Dry-run execution planner enforces $0 spend and produces encoded 0x06 + 0x12 instructions
  assert.throws(
    () => planSolanaCarryExecution({ programId: prog, guardianState: gState, signer: operator, nowTs, accountUsd: 10_000, spreadBps: 2, basisBps: -5, broadcast: true }),
    /DRY_RUN_ONLY/i,
  );
  assert.throws(
    () => planSolanaCarryExecution({ programId: prog, guardianState: gState, signer: operator, nowTs, accountUsd: 10_000, spreadBps: 2, basisBps: -5, liveSpendUsd: 1 }),
    /DRY_RUN_ONLY/i,
  );
  assert.throws(
    () => planSolanaCarryExecution({ programId: prog, guardianState: gState, signer: operator, nowTs, accountUsd: 10_000, spreadBps: 2, basisBps: -5, liveSpendUsd: Number.NaN }),
    /DRY_RUN_ONLY/i,
  );
  assert.throws(
    () => planSolanaCarryExecution({ programId: prog, guardianState: gState, signer: operator, nowTs, accountUsd: 10_000, spreadBps: 2, basisBps: -5, liveSpendUsd: -5 }),
    /DRY_RUN_ONLY/i,
  );
  assert.throws(
    () => encodeProposePolicyChange({ validUntilTs: nowTs + 60n, newOperator: operator, unpauseOnExecute: 2 }),
    RangeError,
  );
  // BGG1 decode rejects corrupt version != 1 and normalizes pending_admin to null
  const badV1 = Buffer.alloc(PDA_SPEC.GUARDIAN_V1.len);
  badV1.write('BGG1', 0, 'ascii');
  badV1.writeUInt8(99, 4);
  assert.throws(() => decodeGuardianState(badV1, { allowV1: true }), /Invalid BGG1/i);
  badV1.writeUInt8(1, 4);
  assert.equal(decodeGuardianState(badV1, { allowV1: true }).pending_admin, null);

  // Corrupted guardian policy (policyCheck.ok === false) must never emit instructions
  const badPolPlan = planSolanaCarryExecution({
    programId: prog,
    guardianState: { ...gState, min_account_usd: 100n },
    signer: operator,
    nowTs,
    accountUsd: 10_000,
    spreadBps: 2,
    basisBps: -5,
  });
  assert.equal(badPolPlan.approved, false);
  assert.equal(badPolPlan.policy_check.ok, false);
  assert.equal(badPolPlan.instructions.length, 0);

  // Failed VaultAllocate must NOT be masked when VaultWithdraw is simultaneously passed
  const bothPlan = planSolanaCarryExecution({
    programId: prog,
    guardianState: gState,
    vaultState: vState,
    mint,
    signer: operator,
    nowTs: nowTs + 10n,
    accountUsd: 10_000,
    spreadBps: 2,
    basisBps: -5,
    vaultAllocateRaw: 999_000_000n, // exceeds max_allocation_raw (50M)
    vaultWithdrawShares: 1_000_000_000n, // valid partial withdrawal
  });
  assert.equal(bothPlan.approved, false);
  assert.equal(bothPlan.vault_check.ok, false);
  assert.equal(bothPlan.vault_checks.length, 2);
  assert.equal(bothPlan.vault_checks[0].errorCode, ERRORS.ERR_ALLOCATION_CAP_EXCEEDED);

  // VaultAllocate in REDUCE_ONLY mode must fail fail-closed
  const roAllocPlan = planSolanaCarryExecution({
    programId: prog,
    guardianState: gState,
    vaultState: vState,
    mint,
    signer: operator,
    nowTs,
    accountUsd: 10_000,
    spreadBps: 2,
    basisBps: -5,
    mode: INTENT_MODE.REDUCE_ONLY,
    vaultAllocateRaw: 1_000_000n,
  });
  assert.equal(roAllocPlan.approved, false);
  assert.equal(roAllocPlan.vault_check.ok, false);

  // u64::MAX overflow guard in previewDepositShares
  const ovDep = previewDepositShares((1n << 64n) - 1n, { ...vState, managed_liquid_raw: 0n, allocated_raw: 0n, total_shares: 0n });
  assert.equal(ovDep.ok, false);
  assert.equal(ovDep.errorName, 'ArithmeticOverflow');

  const plan = planSolanaCarryExecution({
    programId: prog,
    guardianState: gState,
    vaultState: vState,
    mint,
    signer: operator,
    nowTs,
    accountUsd: 10_000,
    spreadBps: 2,
    basisBps: -5,
    vaultAllocateRaw: 5_000_000n,
  });
  assert.equal(plan.dry_run_only, true);
  assert.equal(plan.mainnet_spend_usd, 0);
  assert.equal(plan.approved, true);
  assert.equal(plan.instructions.length, 2);
  assert.equal(plan.instructions[0].wire_len, WIRE_LENGTHS.VALIDATE_EXECUTION_INTENT);
  assert.equal(plan.instructions[1].wire_len, WIRE_LENGTHS.VAULT_ALLOCATE);

  // LOW-2a: planSolanaCarryExecution & planVaultWithdraw must reject v1 BGG1 state cleanly
  const v1State = decodeGuardianState(badV1, { allowV1: true });
  assert.throws(
    () =>
      planSolanaCarryExecution({
        programId: prog,
        guardianState: v1State,
        signer: operator,
        nowTs,
        accountUsd: 10_000,
        spreadBps: 2,
        basisBps: -5,
      }),
    /Unsupported GuardianState version=1/i,
  );
  assert.throws(
    () =>
      planVaultWithdraw({
        programId: prog,
        guardianState: v1State,
        vaultState: vState,
        depositor: bettor,
        mint,
        sharesToBurn: 1_000_000_000n,
        nowTs: nowTs + 10n,
      }),
    /Unsupported GuardianState version=1/i,
  );

  // LOW-2b: Permissionless pause-safe 0x14 VaultWithdraw (both standalone planVaultWithdraw & paused carry plan)
  const pausedPermWd = planVaultWithdraw({
    programId: prog,
    guardianState: pausedState,
    vaultState: vState,
    depositor: bettor, // non-admin, non-operator LP!
    mint,
    sharesToBurn: 1_000_000_000n,
    receiptShares: 5_000_000_000n,
    nowTs: nowTs + 10n,
  });
  assert.equal(pausedPermWd.approved, true);
  assert.equal(pausedPermWd.pause_safe, true);
  assert.equal(pausedPermWd.permissionless, true);
  assert.equal(pausedPermWd.guardian_paused, true);
  assert.equal(pausedPermWd.instructions.length, 1);
  assert.equal(pausedPermWd.instructions[0].tag, '0x14');
  assert.equal(pausedPermWd.instructions[0].wire_len, WIRE_LENGTHS.VAULT_WITHDRAW);

  const nonceWd = planVaultWithdraw({
    programId: prog,
    guardianState: pausedState,
    vaultState: vState,
    depositor: bettor,
    mint,
    sharesToBurn: 1_000_000_000n,
    nowTs: nowTs + 10n,
    usesDurableNonce: true,
  });
  assert.equal(nonceWd.approved, false);
  assert.equal(nonceWd.vault_check.errorCode, ERRORS.ERR_DURABLE_NONCE_FORBIDDEN);
  assert.equal(nonceWd.instructions.length, 0);

  // In planSolanaCarryExecution while paused, 0x06 OPEN is blocked (approved=false) yet pause-safe 0x14 is still emitted
  const pausedCarryWithWd = planSolanaCarryExecution({
    programId: prog,
    guardianState: pausedState,
    vaultState: vState,
    mint,
    signer: bettor,
    nowTs: nowTs + 10n,
    accountUsd: 10_000,
    spreadBps: 2,
    basisBps: -5,
    vaultWithdrawShares: 1_000_000_000n,
  });
  assert.equal(pausedCarryWithWd.approved, false);
  assert.equal(pausedCarryWithWd.guardian_gate.ok, false);
  assert.equal(pausedCarryWithWd.vault_check.ok, true);
  assert.equal(pausedCarryWithWd.instructions.length, 1);
  assert.equal(pausedCarryWithWd.instructions[0].tag, '0x14');

  // LOW-2c: Chained vaultAllocateRaw + vaultWithdrawShares evaluates withdraw against POST-allocation liquidity & allocated_raw
  // vState has managed_liquid_raw = 11M, allocated_raw = 0, total_shares = 10B (vested at nowTs + 10n).
  // Allocating 8M leaves only 3M liquid; redeeming 50% shares (~5.5M payout) MUST fail with 6026 post-alloc!
  const drainedChain = planSolanaCarryExecution({
    programId: prog,
    guardianState: gState,
    vaultState: vState,
    mint,
    signer: operator,
    nowTs: nowTs + 10n,
    accountUsd: 10_000,
    spreadBps: 2,
    basisBps: -5,
    vaultAllocateRaw: 8_000_000n,
    vaultWithdrawShares: 5_000_000_000n,
  });
  assert.equal(drainedChain.approved, false);
  assert.equal(drainedChain.vault_checks.length, 2);
  assert.equal(drainedChain.vault_checks[0].ok, true);
  assert.equal(drainedChain.vault_checks[1].ok, false);
  assert.equal(drainedChain.vault_checks[1].errorCode, ERRORS.ERR_INSUFFICIENT_LIQUIDITY);
  assert.equal(drainedChain.instructions.length, 0, 'Failed chained plan must NOT emit stray 0x06 or 0x12 instructions');

  // Full-exit after a small allocation (1M) MUST also fail the post-allocation orphan guard (allocated_raw > 0)
  const orphanChain = planSolanaCarryExecution({
    programId: prog,
    guardianState: gState,
    vaultState: vState,
    mint,
    signer: operator,
    nowTs: nowTs + 10n,
    accountUsd: 10_000,
    spreadBps: 2,
    basisBps: -5,
    vaultAllocateRaw: 1_000_000n,
    vaultWithdrawShares: 10_000_000_000n,
  });
  assert.equal(orphanChain.approved, false);
  assert.equal(orphanChain.vault_checks[1].errorCode, ERRORS.ERR_INSUFFICIENT_LIQUIDITY);
  assert.equal(orphanChain.instructions.length, 0, 'Failed orphan-guarded chained plan must emit zero instructions');

  // Failed REDUCE_ONLY + vaultAllocateRaw & failed alloc + valid withdraw must also emit zero partial instructions
  assert.equal(roAllocPlan.instructions.length, 0, 'Rejected REDUCE_ONLY + VaultAllocate must not emit stray 0x06');
  assert.equal(bothPlan.instructions.length, 0, 'Rejected combined VaultAllocate + VaultWithdraw must not emit partial instructions');

  // Vault guardian / mint binding mismatches must fail cleanly matching vault.rs (6001 / 6027)
  const wrongGuardWd = planVaultWithdraw({
    programId: prog,
    guardianState: gState,
    vaultState: { ...vState, guardian: admin },
    depositor: bettor,
    mint,
    sharesToBurn: 1_000_000_000n,
    nowTs: nowTs + 10n,
  });
  assert.equal(wrongGuardWd.approved, false);
  assert.equal(wrongGuardWd.vault_check.errorCode, ERRORS.ERR_INVALID_PDA);
  assert.equal(wrongGuardWd.instructions.length, 0);

  const wrongMintWd = planVaultWithdraw({
    programId: prog,
    guardianState: gState,
    vaultState: vState,
    depositor: bettor,
    mint: 'EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v',
    sharesToBurn: 1_000_000_000n,
    nowTs: nowTs + 10n,
  });
  assert.equal(wrongMintWd.approved, false);
  assert.equal(wrongMintWd.vault_check.errorCode, ERRORS.ERR_INVALID_TOKEN_ACCOUNT);
  assert.equal(wrongMintWd.instructions.length, 0);

  const wrongGuardCarry = planSolanaCarryExecution({
    programId: prog,
    guardianState: gState,
    vaultState: { ...vState, guardian: admin },
    mint,
    signer: operator,
    nowTs: nowTs + 10n,
    accountUsd: 10_000,
    spreadBps: 2,
    basisBps: -5,
    vaultAllocateRaw: 1_000_000n,
  });
  assert.equal(wrongGuardCarry.approved, false);
  assert.equal(wrongGuardCarry.vault_check.errorCode, ERRORS.ERR_INVALID_PDA);
  assert.equal(wrongGuardCarry.instructions.length, 0);

  // Near-I64_MAX clock must return clean ArithmeticOverflow instead of throwing RangeError
  const ovfWd = planVaultWithdraw({
    programId: prog,
    guardianState: gState,
    vaultState: vState,
    depositor: bettor,
    mint,
    sharesToBurn: 1_000_000_000n,
    nowTs: (1n << 63n) - 10n,
  });
  assert.equal(ovfWd.approved, false);
  assert.equal(ovfWd.vault_check.errorName, 'ArithmeticOverflow');
  assert.equal(ovfWd.instructions.length, 0);

  // VaultAllocate error ordering: durable-nonce (6003) precedes zero-amount (6032), matching vault.rs
  const nonceZeroAlloc = planSolanaCarryExecution({
    programId: prog,
    guardianState: gState,
    vaultState: vState,
    mint,
    signer: operator,
    nowTs: nowTs + 10n,
    accountUsd: 10_000,
    spreadBps: 2,
    basisBps: -5,
    usesDurableNonce: true,
    vaultAllocateRaw: 0n,
  });
  assert.equal(nonceZeroAlloc.approved, false);
  assert.equal(nonceZeroAlloc.vault_check.errorCode, ERRORS.ERR_DURABLE_NONCE_FORBIDDEN);
  assert.equal(nonceZeroAlloc.instructions.length, 0);

  // When allocation leaves enough post-alloc liquid (11M - 4M = 7M >= ~2.2M payout for 20% shares), all 3 ixs pass!
  const okChain = planSolanaCarryExecution({
    programId: prog,
    guardianState: gState,
    vaultState: vState,
    mint,
    signer: operator,
    nowTs: nowTs + 10n,
    accountUsd: 10_000,
    spreadBps: 2,
    basisBps: -5,
    vaultAllocateRaw: 4_000_000n,
    vaultWithdrawShares: 2_000_000_000n,
  });
  assert.equal(okChain.approved, true);
  assert.deepEqual(okChain.instructions.map((ix) => ix.tag), ['0x06', '0x12', '0x14']);
});

// ---------------------------------------------------------------------------
// 6. Cross-Language Rust/Python/JS ABI Parity + Symlink & Metadata Guards
// ---------------------------------------------------------------------------
test('Python --dry-run-abi-check matches JS execution_adapter.mjs byte-for-byte across all 5 PDAs & 21 instructions', () => {
  const abiOut = execFileSync(
    'python3',
    [join(REPO_ROOT, 'scripts', 'deploy_and_verify_devnet.py'), '--dry-run-abi-check'],
    { encoding: 'utf8' },
  );
  const py = JSON.parse(abiOut);
  assert.equal(py.all_abi_checks_passed, true);
  assert.equal(py.pda_count, 5);
  assert.equal(py.instruction_count, 21);
  assert.equal(py.proof_count, 20);
  assert.equal(py.mainnet_spend_usd, 0);
  assert.equal(py.devnet_sol_spent, 0);

  const fx = py.test_fixtures;
  const gPda = deriveGuardianPda(fx.program_id, fx.admin);
  const vPda = deriveVaultPda(fx.program_id, gPda.address, fx.mint);
  const rPda = deriveReceiptPda(fx.program_id, vPda.address, fx.bettor);
  const mPda = deriveMarketPda(fx.program_id, gPda.address, 1n);
  const pPda = derivePositionPda(fx.program_id, mPda.address, fx.bettor);

  assert.equal(gPda.address, py.pdas.guardian_v2.address);
  assert.equal(gPda.bump, py.pdas.guardian_v2.bump);
  assert.equal(vPda.address, py.pdas.vault_v2.address);
  assert.equal(rPda.address, py.pdas.receipt_v2.address);
  assert.equal(mPda.address, py.pdas.market_v2.address);
  assert.equal(pPda.address, py.pdas.position_v2.address);

  // Verify ALL 21 instruction payloads match Python's exact hex bytes bit-for-bit!
  const jsVectors = {
    '0x00_initialize_default': encodeInitialize(null),
    '0x00_initialize_operator': encodeInitialize(fx.operator),
    '0x01_propose_policy_change': encodeProposePolicyChange({
      validUntilTs: fx.valid_until_ts,
      newOperator: fx.operator,
      maxSpreadBps: 12,
      maxAbsBasisBps: 20,
      maxNotionalDriftBps: 10_800,
      maxPerpLeverageBps: 30_000,
      minAccountUsd: 2_500n,
      allowedVenueMask: VENUE.PACIFICA,
      unpauseOnExecute: 0,
      newTimelockSecs: 86_400n,
      minCpProbBps: 5_500,
      maxCpAgeSecs: 1_800,
      reserved: 0,
    }),
    '0x02_execute_policy_change': encodeExecutePolicyChange(fx.valid_until_ts),
    '0x03_cancel_policy_change': encodeCancelPolicyChange(fx.valid_until_ts),
    '0x04_emergency_pause': encodeEmergencyPause(fx.valid_until_ts),
    '0x05_publish_regime_checkpoint': encodePublishRegimeCheckpoint({
      validUntilTs: fx.valid_until_ts,
      prob7dBps: 7_500,
      spreadBps: 2,
      basisBps: -5,
      venueMask: ALLOWED_UNIVERSE_MASK,
    }),
    '0x06_validate_intent_open': encodeValidateExecutionIntent({
      validUntilTs: fx.valid_until_ts,
      venueBit: VENUE.PACIFICA,
      spreadBps: 2,
      basisBps: -5,
      driftBps: 10_200,
      perpLevBps: 23_300,
      accountUsd: 10_000n,
      mode: INTENT_MODE.OPEN,
    }),
    '0x06_validate_intent_reduce_only': encodeValidateExecutionIntent({
      validUntilTs: fx.valid_until_ts,
      venueBit: VENUE.PACIFICA,
      spreadBps: 1034,
      basisBps: -80,
      driftBps: 11_500,
      perpLevBps: 40_000,
      accountUsd: 500n,
      mode: INTENT_MODE.REDUCE_ONLY,
    }),
    '0x07_revoke_operator': encodeRevokeOperator(fx.valid_until_ts),
    '0x08_propose_admin_transfer': encodeProposeAdminTransfer({ validUntilTs: fx.valid_until_ts, newAdmin: fx.new_admin }),
    '0x09_accept_admin_transfer': encodeAcceptAdminTransfer(fx.valid_until_ts),
    '0x0A_cancel_admin_transfer': encodeCancelAdminTransfer(fx.valid_until_ts),
    '0x10_init_vault': encodeInitVault({ validUntilTs: fx.valid_until_ts, maxAllocationRaw: 50_000_000_000n, yieldVestingSecs: 3n }),
    '0x11_vault_deposit': encodeVaultDeposit({ validUntilTs: fx.valid_until_ts, amountRaw: 10_000_000_000n }),
    '0x12_vault_allocate': encodeVaultAllocate({
      validUntilTs: fx.valid_until_ts,
      amountRaw: 5_000_000_000n,
      venueBit: VENUE.PACIFICA,
      spreadBps: 2,
      basisBps: -5,
      driftBps: 10_200,
      perpLevBps: 23_300,
      accountUsd: 10_000n,
    }),
    '0x13_vault_return': encodeVaultReturn({ validUntilTs: fx.valid_until_ts, amountRaw: 5_100_000_000n }),
    '0x14_vault_withdraw': encodeVaultWithdraw({ validUntilTs: fx.valid_until_ts, sharesToBurn: 10_000_000_000_000n }),
    '0x15_vault_realize_loss': encodeVaultRealizeLoss({ validUntilTs: fx.valid_until_ts, lossRaw: 500_000_000n }),
    '0x20_create_market': encodeCreateMarket({
      validUntilTs: fx.valid_until_ts,
      marketId: 1n,
      closeTs: fx.ts + 3600,
      resolveTs: fx.ts + 7200,
      targetCarryBps: 409n,
      questionHash: fx.question_hash_hex,
    }),
    '0x21_place_bet': encodePlaceBet({ validUntilTs: fx.valid_until_ts, side: MARKET_SIDE.YES, amountRaw: 1_000_000n }),
    '0x22_resolve_market': encodeResolveMarket({ validUntilTs: fx.valid_until_ts, outcome: MARKET_OUTCOME.YES, realizedCarryBps: 587n }),
    '0x23_claim_payout': encodeClaimPayout(fx.valid_until_ts),
  };

  for (const [key, u8] of Object.entries(jsVectors)) {
    const pyVec = py.instructions[key];
    assert.ok(pyVec, `Missing Python ABI vector ${key}`);
    assert.equal(u8.length, pyVec.len, `Wire length mismatch for ${key}`);
    assert.equal(Buffer.from(u8).toString('hex'), pyVec.hex, `Hex mismatch between JS and Python for ${key}`);
  }

  // Symlink keypair boundary guard & prior Devnet metadata preservation check
  const pyGuardCheck = `
import os, sys, tempfile
sys.path.insert(0, os.path.join(${JSON.stringify(REPO_ROOT)}, "scripts"))
import deploy_and_verify_devnet as dv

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

prior = {
    "program_id": "ProgA",
    "deployment": {"deploy_tx": "SigDep", "deploy_slot": 123, "deploy_compute_units": 2970, "buffer_account": "Buf1", "buffer_init_tx": "SigBuf"},
    "verification": {
        "transactions": {"initialize": {"signature": "SigInit"}, "publish_regime_checkpoint": {"signature": "SigCp"}, "validate_execution_intent_pass": {"signature": "SigVal"}},
        "vault_pda": "VaultPda1",
        "market_pda": "MarketPda1",
        "decoded_vault_pda_state": {"magic": "BGV2"},
        "decoded_market_pda_state": {"magic": "BGM2"},
        "live_svm_security_proofs": {
            "durable_nonce_advance_nonce_rejection": {"nonce_create_tx": "SigNonce"},
            "vault_allocate_vacuum_spread_rejection": {"rejected_as_expected": True},
        },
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
assert m_ver["vault_pda"] == "VaultPda1"
assert m_ver["market_pda"] == "MarketPda1"
assert m_ver["decoded_vault_pda_state"]["magic"] == "BGV2"
assert m_ver["live_svm_security_proofs"]["durable_nonce_advance_nonce_rejection"]["nonce_create_tx"] == "SigNonce"
assert m_ver["live_svm_security_proofs"]["vault_allocate_vacuum_spread_rejection"]["rejected_as_expected"] is True

bad_bgg1 = bytearray(256)
bad_bgg1[0:4] = b"BGG1"
bad_bgg1[4] = 99
try:
    dv.decode_guardian_state(bytes(bad_bgg1), allow_v1=True)
    raise AssertionError("Should have rejected BGG1 version 99")
except ValueError:
    pass

# HIGH-1: v2 magic guard rejects v1/non-v2 ELF before any RPC call
with tempfile.TemporaryDirectory() as td:
    bad_elf = os.path.join(td, "v1_only.so")
    open(bad_elf, "wb").write(b"\\x7fELF" + b"BGG1" + b"\\x00" * 1024)
    try:
        dv.deploy_sbf_binary(bad_elf, rpc_url="http://127.0.0.1:1")
        raise AssertionError("Should have rejected ELF missing BGG2/BGV2/BGM2 magics")
    except ValueError as exc:
        assert "missing BasisGuard v2 magics" in str(exc)

    # HIGH-2: All 3 deploy balance & buffer guards (mismatched buffer, full peak balance, pre-deploy balance)
    good_elf = os.path.join(td, "v2_mock.so")
    good_bytes = b"\\x7fELF" + b"BGG2" + b"BGV2" + b"BGM2" + b"\\x00" * 2048
    open(good_elf, "wb").write(good_bytes)
    dep_kp = os.path.join(td, "dep.json")
    prog_kp = os.path.join(td, "prog.json")
    buf_kp = os.path.join(td, "buf.json")
    dep_seed, dep_pub, dep_addr = dv._generate_or_load_keypair_outside_repo(dep_kp, overwrite=True)
    _, _, prog_addr = dv._generate_or_load_keypair_outside_repo(prog_kp, overwrite=True)
    _, _, buf_addr = dv._generate_or_load_keypair_outside_repo(buf_kp, overwrite=True)
    orig_buf_kp_bytes = open(buf_kp, "rb").read()

    orig_rpc = dv._rpc
    orig_rent = dv._get_rent_exempt
    orig_airdrop = dv.maybe_request_devnet_airdrop
    orig_bh = dv._get_latest_blockhash
    orig_send_conf = dv._send_and_confirm
    orig_send_tx = dv._send_tx
    orig_conf_batch = dv._confirm_batch
    try:
        dv._get_rent_exempt = lambda _url, sp: sp * 6960
        # 2a) Mismatched existing BPF buffer with lamports > 0 must raise & NEVER overwrite buf_kp
        import base64 as _b64
        mismatched_buf = _b64.b64encode(b"\\x01\\x00\\x00\\x00\\x01" + dep_pub + b"\\x00" * 50).decode()
        def _rpc_mismatch(_url, payload):
            acc = payload["params"][0]
            if acc == prog_addr:
                return {"result": {"value": None}}
            if acc == buf_addr:
                return {"result": {"value": {"owner": dv.BPF_LOADER_UPGRADEABLE_ID, "lamports": 500_000_000, "data": [mismatched_buf, "base64"]}}}
            raise AssertionError("Unexpected RPC: " + str(payload))
        dv._rpc = _rpc_mismatch
        try:
            dv.deploy_sbf_binary(good_elf, rpc_url="https://api.devnet.solana.com", deployer_keypair_path=dep_kp, program_keypair_path=prog_kp, buffer_keypair_path=buf_kp)
            raise AssertionError("Should have refused to overwrite funded mismatched BPF buffer")
        except RuntimeError as exc:
            assert "Close/reclaim" in str(exc) and "--buffer-keypair" in str(exc)
        assert open(buf_kp, "rb").read() == orig_buf_kp_bytes, "buf_kp must NOT be overwritten!"

        # 2b) Full peak needed balance check (have enough for buf_rent+prog_rent+15M, NOT full needed!)
        dv._rpc = lambda _url, _p: {"result": {"value": None}}
        buf_rent = (dv.BUFFER_METADATA_SIZE + len(good_bytes)) * 6960
        prog_rent = dv.PROGRAM_ACCOUNT_SIZE * 6960
        progdata_rent = (dv.PROGRAMDATA_METADATA_SIZE + len(good_bytes)) * 6960
        partial_bal = buf_rent + prog_rent + 20_000_000  # > old broken check, < full needed!
        assert partial_bal < buf_rent + progdata_rent + prog_rent + 30_000_000
        dv.maybe_request_devnet_airdrop = lambda _u, _a, _n: partial_bal
        try:
            dv.deploy_sbf_binary(good_elf, rpc_url="https://api.devnet.solana.com", deployer_keypair_path=dep_kp, program_keypair_path=prog_kp, buffer_keypair_path=buf_kp)
            raise AssertionError("Should have failed full peak needed balance check")
        except RuntimeError as exc:
            assert "Insufficient Devnet SOL" in str(exc)

        # 2c) Pre-DeployWithMaxDataLen balance guard when resuming existing complete buffer
        full_buf = _b64.b64encode(b"\\x01\\x00\\x00\\x00\\x01" + dep_pub + good_bytes).decode()
        def _rpc_resumed(_url, payload):
            acc = payload["params"][0]
            if acc == prog_addr:
                return {"result": {"value": None}}
            if acc == buf_addr:
                return {"result": {"value": {"owner": dv.BPF_LOADER_UPGRADEABLE_ID, "lamports": buf_rent, "data": [full_buf, "base64"]}}}
            raise AssertionError("Unexpected RPC: " + str(payload))
        dv._rpc = _rpc_resumed
        dv.maybe_request_devnet_airdrop = lambda _u, _a, _n: 1_000_000  # below needed_deploy
        dv._send_and_confirm = lambda *a, **kw: (_ for _ in ()).throw(AssertionError("Must not send tx_dep!"))
        try:
            dv.deploy_sbf_binary(good_elf, rpc_url="https://api.devnet.solana.com", deployer_keypair_path=dep_kp, program_keypair_path=prog_kp, buffer_keypair_path=buf_kp)
            raise AssertionError("Should have failed pre-deploy balance check before DeployWithMaxDataLen")
        except RuntimeError as exc:
            assert "DeployWithMaxDataLen" in str(exc)

        # 2d) Immutable BPF buffer (option=0 None authority, stale dep_pub bytes at [5:37]) must NOT resume
        immutable_buf = _b64.b64encode(b"\\x01\\x00\\x00\\x00\\x00" + dep_pub + good_bytes).decode()
        def _rpc_immutable(_url, payload):
            acc = payload["params"][0]
            if acc == prog_addr:
                return {"result": {"value": None}}
            if acc == buf_addr:
                return {"result": {"value": {"owner": dv.BPF_LOADER_UPGRADEABLE_ID, "lamports": buf_rent, "data": [immutable_buf, "base64"]}}}
            raise AssertionError("Unexpected RPC: " + str(payload))
        dv._rpc = _rpc_immutable
        try:
            dv.deploy_sbf_binary(good_elf, rpc_url="https://api.devnet.solana.com", deployer_keypair_path=dep_kp, program_keypair_path=prog_kp, buffer_keypair_path=buf_kp)
            raise AssertionError("Should have rejected immutable BPF buffer with None authority tag")
        except RuntimeError as exc:
            assert "header_ok=False" in str(exc) and "Close/reclaim" in str(exc)

        # 2e) Deterministic on-chain _wait_for_chain_timestamp must NOT fall back to local wall clock on RPC errors
        import struct as _struct
        seq = ["err", 100, 102, 104]
        idx_box = [0]
        def _rpc_clock(_url, payload):
            i = idx_box[0]
            idx_box[0] += 1
            cur = seq[min(i, len(seq) - 1)]
            if cur == "err":
                raise RuntimeError("HTTP 429")
            if payload["method"] == "getAccountInfo":
                raw_clk = b"\\x00" * 32 + _struct.pack("<q", cur)
                return {"result": {"value": {"data": [_b64.b64encode(raw_clk).decode(), "base64"]}}}
            raise RuntimeError("fallback should not be needed")
        dv._rpc = _rpc_clock
        got_ts = dv._wait_for_chain_timestamp("https://api.devnet.solana.com", 104, timeout_s=5.0, poll_interval_s=0.01, label="vest")
        assert got_ts == 104 and idx_box[0] >= 4, f"Expected wait through transient error & ticks, got ts={got_ts} calls={idx_box[0]}"

        # Stalled clock + RPC errors must raise TimeoutError even though local time.time() >> target_ts
        dv._rpc = lambda _u, _p: (_ for _ in ()).throw(RuntimeError("HTTP 429"))
        try:
            dv._wait_for_chain_timestamp("https://api.devnet.solana.com", 104, timeout_s=0.05, poll_interval_s=0.01, label="vest")
            raise AssertionError("Should have timed out instead of using local wall clock")
        except TimeoutError as exc:
            assert "Timed out waiting for Devnet clock" in str(exc)
    finally:
        dv._rpc = orig_rpc
        dv._get_rent_exempt = orig_rent
        dv.maybe_request_devnet_airdrop = orig_airdrop
        dv._get_latest_blockhash = orig_bh
        dv._send_and_confirm = orig_send_conf
        dv._send_tx = orig_send_tx
        dv._confirm_batch = orig_conf_batch
print("PY_GUARD_OK")
`;
  const guardOut = execFileSync('python3', ['-c', pyGuardCheck], { encoding: 'utf8' });
  assert.ok(guardOut.includes('PY_GUARD_OK'));
});

// ---------------------------------------------------------------------------
// 7. Dashboard index.html Integrity, Zero .innerHTML, Zero Extrapolation & Determinism
// ---------------------------------------------------------------------------
test('index.html has zero .innerHTML, zero asymptote extrapolations, <=48 SVGs, valid JS, 24h soak & determinism', () => {
  const html = readFileSync(join(REPO_ROOT, 'index.html'), 'utf8');
  assert.equal(html.includes('/home/'), false, 'No /home/ path leak in index.html');
  assert.equal((html.match(/\.innerHTML\b/g) || []).length, 0, 'Must use safe DOM APIs (zero .innerHTML)');
  assert.equal(html.includes('asymptoteDeltaPer10k'), false, 'Fake asymptoteDeltaPer10k extrapolation bonuses must be deleted');
  assert.equal(html.includes('132.9 KB'), false, 'Binary size must use standardized 129.8 KiB (132,880 B), never 132.9 KB');
  assert.equal(html.includes('129.8 KB'), false, 'Binary size must use standardized 129.8 KiB (132,880 B), never 129.8 KB');
  assert.ok(html.includes('129.8 KiB (132,880 B)'), 'Missing standardized 129.8 KiB (132,880 B) binary size display');
  const svgCount = (html.match(/<svg\b/gi) || []).length;
  assert.ok(svgCount >= 1 && svgCount <= 48, `Expected 1..48 SVGs, got ${svgCount}`);

  const dataMatch = html.match(/<script id="basisguard-data" type="application\/json">([\s\S]*?)<\/script>/);
  assert.ok(dataMatch, 'Missing embedded basisguard-data JSON');
  const embedded = JSON.parse(dataMatch[1]);
  assert.equal(embedded.shadow?.duration_sec, 86_400);
  assert.equal(embedded.shadow?.soak_pass, true);
  assert.equal(embedded.jupiter_depth?.quotes?.usd_35000?.one_way_bps, 1.6637);
  assert.ok(embedded.benchmark?.account_size_truth_table?.usd_50000);

  const jsMatch = html.match(/<\/script>\s*<script>([\s\S]*?)<\/script>\s*<\/body>/);
  assert.ok(jsMatch, 'Missing inline dashboard script');
  assert.doesNotThrow(() => new Function(jsMatch[1]), 'Inline dashboard JS has syntax errors');

  // Verify interactive v2 controls, fail-closed Pacifica browser PoR, sprint honesty, PublicNode chunking & responsive CSS
  assert.ok(html.includes('id="btn-refresh-mainnet"'), 'Missing live 13-account Mainnet refresh button');
  assert.ok(html.includes('MAX_ACCTS_PER_CALL = 8'), 'Mainnet browser refresh must chunk <=10 accounts per getMultipleAccounts call for PublicNode CORS');
  assert.ok(html.includes("pacTvl >= 5_000_000 ? 'WARN' : 'RED'"), 'Browser Pacifica PoR must fail closed to WARN/RED when loan_pool REST API is skipped');
  assert.ok(html.includes('M RPC PoR (loan_pool API skipped in browser)'), 'Browser Pacifica PoR missing explicit loan_pool-skipped headline');
  assert.ok(html.includes('hotU8[108] !== 1') && html.includes('coldU8[108] !== 1') && html.includes('USDC_MINT_ID') && html.includes('SPL_TOKEN_PROGRAM_ID'), 'Browser Pacifica PoR must validate SPL owner, state===1 and USDC mint');
  assert.ok(html.includes('/->\\s*PASS/i') && !html.includes('/->s*PASS/i'), 'Proof #18 hybrid outcome regex must escape whitespace cleanly as /->\\s*PASS/i');
  assert.ok(html.includes('completed Nov 30 21:24Z, 7/7 PASS'), 'Dashboard must transparently attribute Nov 30 soak completion vs Dec 1 v2 integration');
  assert.ok(html.includes('interpolated toward $50k L2 depth'), 'Dashboard must label intermediate $10k-$50k slider values as interpolated toward $50k L2 depth');
  assert.ok(html.includes('pacifica_taker_max_dd_pct') && html.includes('hl_taker_max_dd_pct'), 'Dashboard calculator must wire true Taker Max DD');
  assert.ok(html.includes('id="btn-fetch-devnet-pdas"'), 'Missing Live Devnet PDA Explorer button');
  assert.ok(html.includes('id="sim-buttons"'), 'Missing walletless 6-button attack simulator');
  assert.ok(html.includes('data-size="50000"'), 'Missing $50,000 preset button');
  assert.ok(html.includes('minmax(min(460px, 100%), 1fr)'), 'grid-2 must clamp track min-width to 100%');
  assert.ok(
    html.includes('@media (max-width: 520px)') && html.includes('.grid-2, .grid-3, .grid-6 { grid-template-columns: 1fr; }'),
    'Missing <=520px mobile 1fr grid collapse rule',
  );
  assert.ok(html.includes('.table-wrap { overflow-x: auto; max-width: 100%; }'), 'Missing .table-wrap horizontal containment');

  const devnetPath = join(REPO_ROOT, 'data', 'devnet_verification.json');
  if (existsSync(devnetPath)) {
    const devRaw = readFileSync(devnetPath, 'utf8');
    assert.equal(devRaw.includes('/home/'), false);
    const dev = JSON.parse(devRaw);
    assert.equal(dev.all_checks_passed, true);
    assert.equal(dev.mainnet_spend_usd, 0);
    assert.equal(dev.deployment.onchain_elf_verified, true);
    assert.equal(embedded.devnet?.program_id, dev.program_id);
  }

  // Verify index.html is 100% deterministically in sync with scripts/build_dashboard.mjs + data/*.json
  const snap = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'live_mainnet_snapshot.json'), 'utf8'));
  const bench = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'stage1_jitosol_carry_v1.json'), 'utf8'));
  const shadow = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'stage2_shadow_24h_v2_20261130.json'), 'utf8'));
  const jupDepth = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'jupiter_jitosol_depth_20261201.json'), 'utf8'));
  const devnet = existsSync(devnetPath) ? JSON.parse(readFileSync(devnetPath, 'utf8')) : null;
  const regenerated = renderBasisGuardHtml(buildCompactDashboardPayload(snap, bench, shadow, devnet, jupDepth));
  assert.equal(html, regenerated, 'Committed index.html is stale vs scripts/build_dashboard.mjs');

  // Verify post-v2-deploy payload & client DOM rendering (Proof #18 full outcome, BGV2/BGM2 Explorer links, dynamic pill, Taker DD, $25k label)
  const syntheticV2Devnet = {
    ...devnet,
    schema: 'basisguard-solana/devnet-verification/v2',
    program_id: 'V2Prog1111111111111111111111111111111111111',
    program_explorer_url: 'https://explorer.solana.com/address/V2Prog1111111111111111111111111111111111111?cluster=devnet',
    guardian_pda: 'V2Guard111111111111111111111111111111111111',
    guardian_pda_explorer_url: 'https://explorer.solana.com/address/V2Guard111111111111111111111111111111111111?cluster=devnet',
    vault_pda: 'V2Vault111111111111111111111111111111111111',
    vault_pda_explorer_url: 'https://explorer.solana.com/address/V2Vault111111111111111111111111111111111111?cluster=devnet',
    market_pda: 'V2Mkt11111111111111111111111111111111111111',
    market_pda_explorer_url: 'https://explorer.solana.com/address/V2Mkt11111111111111111111111111111111111111?cluster=devnet',
    deployment: { ...devnet.deployment, elf_bytes: 132_880 },
    verification: {
      ...devnet.verification,
      decoded_guardian_pda_state: { ...devnet.verification.decoded_guardian_pda_state, magic: 'BGG2' },
      live_svm_security_proofs: {
        ...devnet.verification.live_svm_security_proofs,
        vault_lifecycle_loss_return_vesting_and_withdraw: {
          label: 'Full SPL BGV2 Lifecycle (Proof #18)',
          expected_error_code: 6026,
          expected_outcome: 'Custom(6026) while vesting -> PASS post-vesting',
          units_consumed: 21_500,
          rejected_as_expected: true,
        },
      },
    },
  };
  const v2Payload = buildCompactDashboardPayload(snap, bench, shadow, syntheticV2Devnet, jupDepth);
  assert.equal(v2Payload.v2_program_meta.elf_bytes, 132_880);
  assert.equal(v2Payload.v2_program_meta.devnet_v2_status, 'LIVE_ON_DEVNET');
  const v2Html = renderBasisGuardHtml(v2Payload);
  const v2Js = v2Html.match(/<\/script>\s*<script>([\s\S]*?)<\/script>\s*<\/body>/)[1];
  const v2EmbeddedText = v2Html.match(/<script id="basisguard-data" type="application\/json">([\s\S]*?)<\/script>/)[1];

  // Execute dashboard render script against a minimal DOM harness to assert real rendered DOM outputs!
  const nodesById = new Map();
  const makeNode = (tag, id = null) => {
    const node = {
      tagName: String(tag).toUpperCase(),
      id,
      className: '',
      textContent: '',
      value: '',
      dataset: {},
      attrs: {},
      children: [],
      listeners: {},
      classList: {
        add() {},
        remove() {},
        toggle() {},
      },
      get firstChild() {
        return this.children[0] || null;
      },
      appendChild(child) {
        this.children.push(child);
        return child;
      },
      removeChild(child) {
        const idx = this.children.indexOf(child);
        if (idx >= 0) this.children.splice(idx, 1);
        return child;
      },
      setAttribute(k, v) {
        this.attrs[k] = String(v);
      },
      addEventListener(ev, fn) {
        (this.listeners[ev] ||= []).push(fn);
      },
      getBoundingClientRect() {
        return { left: 0, width: 1000 };
      },
    };
    if (id) nodesById.set(id, node);
    return node;
  };
  const dataNode = makeNode('script', 'basisguard-data');
  dataNode.textContent = v2EmbeddedText;
  for (const id of [
    'header-pills', 'sprint-whats-new-grid', 'traffic-lights-grid', 'shadow-headline-pill',
    'shadow-telemetry-grid', 'devnet-headline-pill', 'devnet-guardian-grid', 'btn-refresh-mainnet',
    'mainnet-refresh-status', 'btn-fetch-devnet-pdas', 'pda-explorer-status', 'pda-explorer-output',
    'sim-result-kv', 'sim-result-logs', 'size-slider', 'size-readout', 'th-kam-real', 'th-kam-live',
    'calc-banner', 'calc-tbody', 'equity-svg', 'prob-svg', 'hover-readout', 'cal-headline',
    'bss-badge', 'cal-tbody', 'causality-badge', 'stress-summary', 'footer-left',
  ]) {
    makeNode('div', id);
  }
  const takerBtn = makeNode('button');
  takerBtn.dataset.tier = 'taker';
  const mockDocument = {
    getElementById: (id) => nodesById.get(id) || null,
    createElement: (tag) => makeNode(tag),
    createElementNS: (_ns, tag) => makeNode(tag),
    createTextNode: (t) => ({ textContent: String(t), children: [], attrs: {} }),
    querySelectorAll: (sel) => (sel === '#tier-toggle .btn' ? [takerBtn] : []),
  };
  new Function('document', v2Js)(mockDocument);

  const collectText = (n) => [n.textContent || '', ...(n.children || []).map(collectText)].join(' ');
  const collectHrefs = (n) => [n.attrs?.href || '', ...(n.children || []).map(collectHrefs)].flat().filter(Boolean);
  const devGrid = nodesById.get('devnet-guardian-grid');
  const devText = collectText(devGrid);
  const devHrefs = collectHrefs(devGrid);
  assert.ok(devText.includes('Custom(6026) while vesting -> PASS post-vesting'), 'Proof #18 full expected_outcome must NOT be truncated');
  const findRows = (n) => (n.tagName === 'TR' ? [n] : (n.children || []).flatMap(findRows));
  const p18Row = findRows(devGrid).find((tr) => collectText(tr).includes('Full SPL BGV2 Lifecycle (Proof #18)'));
  assert.ok(p18Row, 'Missing Proof #18 table row in synthetic v2 DOM');
  assert.equal(p18Row.children[1].className, 'pos', 'Proof #18 hybrid outcome cell must have pos class');
  assert.equal(collectText(p18Row.children[3]).trim(), 'PROVEN', 'Proof #18 hybrid outcome badge must be PROVEN (not REJECTED)');
  assert.ok(nodesById.get('devnet-headline-pill').textContent.includes('SBFv3 v2 LIVE: 129.8 KiB (132,880 B)'), 'devnet-headline-pill must update dynamically for live v2');
  assert.ok(devHrefs.includes(syntheticV2Devnet.vault_pda_explorer_url), 'Missing clickable BGV2 vault PDA Explorer link');
  assert.ok(devHrefs.includes(syntheticV2Devnet.market_pda_explorer_url), 'Missing clickable BGM2 market PDA Explorer link');

  // Switch calculator to Taker mode + intermediate $25,000 slider and verify true Taker Max DD & interpolated depth label
  takerBtn.listeners.click[0]();
  const slider = nodesById.get('size-slider');
  slider.listeners.input[0]({ target: { value: '25000' } });
  const calcBannerText = collectText(nodesById.get('calc-banner'));
  const calcBodyText = collectText(nodesById.get('calc-tbody'));
  assert.ok(calcBannerText.includes('interpolated toward $50k L2 depth'), 'Intermediate $25k banner must say interpolated toward $50k L2 depth');
  assert.ok(calcBodyText.includes('interpolated toward $50k L2 depth'), 'Intermediate $25k drag cell must say interpolated toward $50k L2 depth');

  // Check $500 Taker Max DD specifically differs from Maker Max DD (0.85% vs 0.81% on PAC)
  slider.listeners.input[0]({ target: { value: '500' } });
  const calc500TakerText = collectText(nodesById.get('calc-tbody'));
  assert.ok(calc500TakerText.includes(bench.account_size_truth_table.usd_500.pacifica_taker_max_dd_pct.toFixed(2) + '%'));

  // Verify zero-dep HTML5 video player pages (pitch.html, technical.html) & index.html header links
  assert.ok(html.includes('./pitch.html') && html.includes('./technical.html'), 'index.html missing video player header links');
  for (const [fname, asset] of [
    ['pitch.html', 'pitch.mp4'],
    ['technical.html', 'technical.mp4'],
  ]) {
    const pHtml = readFileSync(join(REPO_ROOT, fname), 'utf8');
    assert.equal(pHtml.includes('/home/'), false, `${fname} leaked local /home/ path`);
    assert.equal(pHtml.includes('.innerHTML'), false, `${fname} must have zero .innerHTML`);
    assert.equal(/crossorigin/i.test(pHtml), false, `${fname} must NOT set crossorigin on <video>`);
    assert.ok(
      pHtml.includes(`https://github.com/jeffrey-graham/basisguard-solana/releases/download/v2.0.0/${asset}`),
      `${fname} missing canonical GitHub Release v2.0.0 URL for ${asset}`,
    );
    const scriptMatch = pHtml.match(/<script>([\s\S]*?)<\/script>/);
    assert.ok(scriptMatch, `${fname} missing inline player script`);
    new Function(scriptMatch[1]); // Must parse cleanly as valid JS
    const seeks = Array.from(pHtml.matchAll(/data-seek="([0-9.]+)"/g), (m) => Number(m[1]));
    assert.equal(seeks.length, 6, `${fname} must have 6 clickable chapters`);
    for (let i = 1; i < seeks.length; i++) {
      assert.ok(seeks[i] > seeks[i - 1], `${fname} chapter timestamps must strictly increase`);
    }
  }
});

test('Browser refreshMainnetLive validates Pacifica SPL owner, state===1, USDC mint & cold owner and fails closed to WARN/RED without loan_pool', async () => {
  const html = readFileSync(join(REPO_ROOT, 'index.html'), 'utf8');
  const jsCode = html.match(/<\/script>\s*<script>([\s\S]*?)<\/script>\s*<\/body>/)[1];
  const embeddedText = html.match(/<script id="basisguard-data" type="application\/json">([\s\S]*?)<\/script>/)[1];

  const makeSpl = ({ mint, owner, amountRaw, state = 1 }) => {
    const b = Buffer.alloc(ACCOUNT_SIZES.SPL_TOKEN_ACCOUNT);
    Buffer.from(decodeBase58(mint)).copy(b, 0);
    Buffer.from(decodeBase58(owner)).copy(b, 32);
    b.writeBigUInt64LE(amountRaw, 64);
    b.writeUInt8(state, 108);
    return b;
  };
  const SPL_TOKEN_PROG = 'TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA';
  const USDC_MINT = 'EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v';
  const COLD_OWNER = '5kwCMKjE3Krvs7cHfcQ9kBkGyPQphd3oJ4KnsXcpMoVc';
  const HOT_OWNER = '9Gdmhq4Gv1LnNMp7aiS1HSVd7pNnXNMsbuXALCQRmGjY';

  const makeAccountsMap = ({
    hotMint = USDC_MINT,
    hotState = 1,
    coldState = 1,
    coldAmount = 21_500_000_000_000n,
    hotProgramOwner = SPL_TOKEN_PROG,
    coldProgramOwner = SPL_TOKEN_PROG,
  } = {}) => {
    const kUsdc = makeSyntheticKaminoReserve({ decimals: 6, useTimestamp: true });
    const kSol = makeSyntheticKaminoReserve({ decimals: 9, marketPrice: 75.0, useTimestamp: true });
    const kJito = makeSyntheticKaminoReserve({ decimals: 9, marketPrice: 95.0, useTimestamp: false });
    const jPool = Buffer.alloc(ACCOUNT_SIZES.JITO_STAKE_POOL);
    jPool.writeUInt8(1, 0);
    jPool.writeBigUInt64LE(10_084_864_333_614_994n, 258);
    jPool.writeBigUInt64LE(7_676_614_718_586_084n, 266);
    jPool.writeBigUInt64LE(1098n, 274);
    jPool.writeBigUInt64LE(7_672_207_112_116_561n, 419);
    jPool.writeBigUInt64LE(10_077_701_153_517_954n, 427);
    const jc = Buffer.alloc(ACCOUNT_SIZES.JUPITER_CUSTODY);
    DISCRIMINATORS.JUPITER_CUSTODY.copy(jc, 0);
    jc.writeUInt8(6, 104);
    jc.writeBigUInt64LE(94_000_000_000_000n, 222);
    jc.writeBigUInt64LE(22_000_000_000_000n, 230);
    jc.writeBigUInt64LE(7000n, 932);
    const dm = Buffer.alloc(ACCOUNT_SIZES.DRIFT_PERP_MARKET);
    DISCRIMINATORS.DRIFT_PERP_MARKET.copy(dm, 0);
    dm.writeBigInt64LE(1775068307n, 112);
    dm.writeBigInt64LE(1775066400n, 792);
    const ds = Buffer.alloc(ACCOUNT_SIZES.DRIFT_STATE);
    DISCRIMINATORS.DRIFT_STATE.copy(ds, 0);
    ds.writeUInt8(0xfe, 970);
    const vel = Buffer.alloc(32);
    DISCRIMINATORS.DRIFT_STATE.copy(vel, 0);
    return {
      D6q6wuQSrifJKZYpR1M8R4YawnLDtDsMmWM1NbBmgJ59: { lamports: 1, data: [kUsdc.toString('base64'), 'base64'] },
      d4A2prbA2whesmvHaL88BH6Ewn5N4bTSU2Ze8P6Bc4Q: { lamports: 1, data: [kSol.toString('base64'), 'base64'] },
      EVbyPKrHG6WBfm4dLxLMJpUDY43cCAcHSpV3KYjKsktW: { lamports: 1, data: [kJito.toString('base64'), 'base64'] },
      Jito4APyf642JPZPx3hGc6WWJ8zPKtRbRs4P815Awbb: { lamports: 1, data: [jPool.toString('base64'), 'base64'] },
      '72R843XwZxqWhsJceARQQTTbYtWy6Zw9et2YV4FpRHTa': {
        lamports: 1,
        owner: hotProgramOwner,
        data: [makeSpl({ mint: hotMint, owner: HOT_OWNER, amountRaw: 850_000_000_000n, state: hotState }).toString('base64'), 'base64'],
      },
      FvGqozihHY4Mmh4Nmx2rkXnMDcumiXEbjxA9oRu3mUeJ: {
        lamports: 1,
        owner: coldProgramOwner,
        data: [makeSpl({ mint: USDC_MINT, owner: COLD_OWNER, amountRaw: coldAmount, state: coldState }).toString('base64'), 'base64'],
      },
      '9sSr35zwnFTuv2kZ86i55sR9dqQLTG663homexrLYgYu': { lamports: 2_000_000_000_000, data: ['', 'base64'] },
      '8nFeyzTFhUXp11raJkSSvZWn9GXDjcrGq8LuzP9aKtg8': { lamports: 500_000_000, data: ['', 'base64'] },
      G18jKKXQwBbrHeiK3C9MRXhkHsLHf7XgCSisykV46EZa: { lamports: 1, data: [jc.toString('base64'), 'base64'] },
      '7xS2gz2bTp3fwCC7knJvUWTEU9Tycczu6VhJYKgi1wdz': { lamports: 1, data: [jc.toString('base64'), 'base64'] },
      '8UJgxaiQx5nTrdDgph5FiahMmzduuLTLf5WmsPegYA6W': { lamports: 1, data: [dm.toString('base64'), 'base64'] },
      '5zpq7DvB6UdFFvpmBPspGPNfUGoBRRCE2HHg5u3gxcsN': { lamports: 1, data: [ds.toString('base64'), 'base64'] },
      '2etx5NvPNxeMZ7EfHE6GjJfW2imRYEUANehNS1WB4CVW': { lamports: 1, data: [vel.toString('base64'), 'base64'] },
    };
  };

  async function runRefreshCase(acctOverrides) {
    const acctMap = makeAccountsMap(acctOverrides);
    const nodesById = new Map();
    const makeNode = (tag, id = null) => {
      const node = {
        tagName: String(tag).toUpperCase(),
        id,
        className: '',
        textContent: '',
        value: '',
        disabled: false,
        dataset: {},
        attrs: {},
        children: [],
        listeners: {},
        classList: { add() {}, remove() {}, toggle() {} },
        get firstChild() {
          return this.children[0] || null;
        },
        appendChild(c) {
          this.children.push(c);
          return c;
        },
        removeChild(c) {
          const i = this.children.indexOf(c);
          if (i >= 0) this.children.splice(i, 1);
          return c;
        },
        setAttribute(k, v) {
          this.attrs[k] = String(v);
        },
        addEventListener(ev, fn) {
          (this.listeners[ev] ||= []).push(fn);
        },
        getBoundingClientRect() {
          return { left: 0, width: 1000 };
        },
      };
      if (id) nodesById.set(id, node);
      return node;
    };
    const dataNode = makeNode('script', 'basisguard-data');
    dataNode.textContent = embeddedText;
    for (const id of [
      'header-pills', 'sprint-whats-new-grid', 'traffic-lights-grid', 'shadow-headline-pill',
      'shadow-telemetry-grid', 'devnet-headline-pill', 'devnet-guardian-grid', 'btn-refresh-mainnet',
      'mainnet-refresh-status', 'btn-fetch-devnet-pdas', 'pda-explorer-status', 'pda-explorer-output',
      'sim-result-kv', 'sim-result-logs', 'size-slider', 'size-readout', 'th-kam-real', 'th-kam-live',
      'calc-banner', 'calc-tbody', 'equity-svg', 'prob-svg', 'hover-readout', 'cal-headline',
      'bss-badge', 'cal-tbody', 'causality-badge', 'stress-summary', 'footer-left',
    ]) {
      makeNode('div', id);
    }
    const mockDocument = {
      getElementById: (id) => nodesById.get(id) || null,
      createElement: (tag) => makeNode(tag),
      createElementNS: (_ns, tag) => makeNode(tag),
      createTextNode: (t) => ({ textContent: String(t), children: [], attrs: {} }),
      querySelectorAll: () => [],
    };
    const mockFetch = async (_url, opts) => {
      const req = JSON.parse(opts.body);
      if (req.method === 'getMultipleAccounts') {
        return {
          ok: true,
          json: async () => ({
            jsonrpc: '2.0',
            id: 1,
            result: { context: { slot: 476_000_000 }, value: req.params[0].map((k) => acctMap[k] || null) },
          }),
        };
      }
      if (req.method === 'getRecentPerformanceSamples') {
        return { ok: true, json: async () => ({ jsonrpc: '2.0', id: 1, result: [{ numSlots: 280, samplePeriodSecs: 60 }] }) };
      }
      if (req.method === 'getEpochInfo') {
        return { ok: true, json: async () => ({ jsonrpc: '2.0', id: 1, result: { slotsInEpoch: 432_000 } }) };
      }
      throw new Error('Unexpected method ' + req.method);
    };
    new Function('document', 'fetch', jsCode)(mockDocument, mockFetch);
    await nodesById.get('btn-refresh-mainnet').listeners.click[0]();
    const collectText = (n) => [n.textContent || '', ...(n.children || []).map(collectText)].join(' ');
    const pacCard = nodesById.get('traffic-lights-grid').children[2];
    return {
      statusText: nodesById.get('mainnet-refresh-status').textContent,
      pacBadge: pacCard ? pacCard.children[0].children[1].textContent : null,
      pacText: pacCard ? collectText(pacCard) : '',
    };
  }

  // 1. Healthy >=$5M TVL in browser CORS mode MUST fail closed to WARN (never GREEN without loan_pool!)
  const okRes = await runRefreshCase({});
  assert.ok(okRes.statusText.includes('(0 errors)'), `Expected 0 errors, got: ${okRes.statusText}`);
  assert.equal(okRes.pacBadge, 'WARN', 'Browser Pacifica PoR without loan_pool must fail closed to WARN, never GREEN');
  assert.ok(okRes.pacText.includes('RPC PoR (loan_pool API skipped in browser)'));
  assert.ok(okRes.pacText.includes('fail-closed WARN'));

  // 2. Low TVL (<$5M) MUST fail closed to RED (including loan_pool row label!)
  const lowRes = await runRefreshCase({ coldAmount: 1_000_000_000_000n });
  assert.equal(lowRes.pacBadge, 'RED');
  assert.ok(lowRes.pacText.includes('fail-closed RED') && !lowRes.pacText.includes('fail-closed WARN'));

  // 3. Frozen SPL account (state !== 1) MUST be rejected
  const frozenRes = await runRefreshCase({ coldState: 2 });
  assert.ok(frozenRes.statusText.includes('SPL state invalid'));

  // 4. Wrong mint MUST be rejected
  const badMintRes = await runRefreshCase({ hotMint: 'So11111111111111111111111111111111111111112' });
  assert.ok(badMintRes.statusText.includes('mint mismatch'));

  // 5. Non-Tokenkeg account owner MUST be rejected
  const badOwnerRes = await runRefreshCase({ coldProgramOwner: '11111111111111111111111111111111' });
  assert.ok(badOwnerRes.statusText.includes('account owner mismatch'));
});

test('README.md metrics match data/*.json artifacts verbatim (zero stale numbers)', () => {
  const readme = readFileSync(join(REPO_ROOT, 'README.md'), 'utf8');
  assert.equal(readme.includes('/home/'), false);
  assert.equal(readme.includes('132.9 KB'), false, 'README must use standardized 129.8 KiB (132,880 B), never 132.9 KB');
  assert.equal(readme.includes('129.8 KB'), false, 'README must use standardized 129.8 KiB (132,880 B), never 129.8 KB');
  assert.ok(readme.includes('129.8 KiB (132,880 B)'), 'README missing standardized 129.8 KiB (132,880 B)');
  assert.ok(readme.includes('completed Nov 30 21:24Z'), 'README missing transparent Nov 30 soak attribution');

  const bench = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'stage1_jitosol_carry_v1.json'), 'utf8'));
  const snap = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'live_mainnet_snapshot.json'), 'utf8'));
  const shadow = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'stage2_shadow_24h_v2_20261130.json'), 'utf8'));
  const dev = JSON.parse(readFileSync(join(REPO_ROOT, 'data', 'devnet_verification.json'), 'utf8'));

  const fmt3 = (v) => `${v >= 0 ? '+' : ''}${v.toFixed(3)}%`;
  for (const key of ['pac_70_ema336_maker', 'hl_70_ema336_maker', 'multi_70_ema336_maker', 'multi_70_ema336_taker']) {
    const r = bench.core_matrix[key];
    assert.ok(readme.includes(fmt3(r.full_365d_vs_kamino_real.annualized_return_pct)), `README missing ${key} APR`);
    assert.ok(readme.includes(fmt3(r.full_365d_vs_kamino_real.excess_apr_pct)), `README missing ${key} excess vs Kamino real`);
    assert.ok(readme.includes(fmt3(r.full_365d_vs_kamino_409.excess_apr_pct)), `README missing ${key} excess vs 4.09%`);
  }
  const b50k = bench.account_size_truth_table.usd_50000;
  assert.ok(readme.includes(fmt3(b50k.pacifica_ema336_apr_pct)), 'README missing $50k Pacifica maker APR');
  assert.ok(readme.includes(fmt3(b50k.pacifica_taker_apr_pct)), 'README missing $50k Pacifica taker APR');
  assert.ok(readme.includes(fmt3(b50k.hl_ema336_apr_pct)), 'README missing $50k HL maker APR');
  assert.ok(readme.includes(`$${bench.stress_tests.pacifica_2026_02_02_vacuum_test.vacuum_loss_avoided_usd.toFixed(2)}`), 'README missing honest same-tier vacuum savings');
  assert.ok(readme.includes(`+${bench.core_matrix.multi_70_ema336_maker.probability_calibration.brier_skill_score.toFixed(4)}`), 'README missing MULTI BSS');
  assert.ok(readme.includes(`${snap.kamino.USDC.supply_apy_pct.toFixed(2)}%`), 'README missing live Kamino USDC supply APY');
  assert.ok(readme.includes(`$${(snap.pacifica.total_onchain_tvl_usd / 1e6).toFixed(2)}M`), 'README missing Pacifica TVL');
  assert.ok(readme.includes(`${shadow.pacifica.passive_maker_queue_sim.fill_rate_pct.toFixed(2)}%`), 'README missing 24h shadow PAC fill rate');
  assert.ok(readme.includes(`+${shadow.pacifica.passive_maker_queue_sim.est_edge_saved_vs_10k_sweep_bps.toFixed(4)} bps`), 'README missing 24h shadow PAC edge');
  assert.ok(readme.includes(`${shadow.hyperliquid.passive_maker_queue_sim.est_edge_saved_vs_10k_sweep_bps.toFixed(4)} bps`), 'README missing 24h shadow HL edge');
  assert.ok(readme.includes('132,880 B'), 'README missing v2 SBFv3 ELF byte size');
  assert.ok(readme.includes('23/23'), 'README missing 23/23 locked Rust test count');
  assert.ok(readme.includes(dev.program_id), 'README missing Devnet Program ID');
  assert.ok(readme.includes(dev.guardian_pda), 'README missing Devnet Guardian PDA');
  assert.ok(readme.includes(dev.deployment.deploy_tx), 'README missing Devnet Deploy TX');
});
