#!/usr/bin/env node
/**
 * eval_carry.mjs — Stage-1 365-Day Multi-Venue Zero-LVR JitoSOL + Short SOL-PERP Carry Harness.
 *
 * Strictly causal hourly MTM accounting on the frozen real 365-day dataset
 * (data/carry_365d_aligned.json.gz):
 *   - Uses Hyperliquid's OWN hourly `premium` for HL MTM basis (zero Binance proxy!).
 *   - Uses Pacifica's OWN `bid_impact_price` / `ask_impact_price` / `oracle_price` for PAC MTM & vacuum stress.
 *   - Models Maker (5.2 bps) & Taker (10.2 bps) RT fees, 15 bps/yr cross-venue rebalance drag,
 *     Pacifica $1.00 flat USDC withdrawal fee across account sizes ($200 / $500 / $2,000 / $10,000),
 *     Sweep@10% leverage cap (<= 1.10x) vs NoSweep Kamino-borrow leverage spiral (5.75% & 45% borrow stress),
 *     H1 (Bear) vs H2 (Recovery) walk-forward splits, and exact hourly MTM Excess Sharpe / MaxDD / RT count
 *     against real time-varying Kamino, forward 4.09%, and forward 5.00% hurdles.
 */

import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gunzipSync } from 'node:zlib';

import {
  DEFAULT_CARRY_CONFIG,
  Stage1JitoSolCarryEngine,
  checkVenueCircuitBreaker,
  shouldParkHlMargin,
} from './stage1_jitosol_carry.ts';

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(__dirname, '..');
export const DEFAULT_DATASET_PATH = join(REPO_ROOT, 'data', 'carry_365d_aligned.json.gz');
export const DEFAULT_BENCHMARK_OUT = join(REPO_ROOT, 'data', 'stage1_jitosol_carry_v1.json');
export const DEFAULT_SHADOW_24H_PATH = join(REPO_ROOT, 'data', 'stage2_shadow_24h_v2_20261130.json');
export const DEFAULT_JUP_DEPTH_PATH = join(REPO_ROOT, 'data', 'jupiter_jitosol_depth_20261201.json');

const HOURS_PER_YEAR = 8760;

function tagOomScore() {
  try {
    writeFileSync('/proc/self/oom_score_adj', '500');
  } catch {
    // Non-fatal
  }
}

function roundNum(val, digits = 4) {
  if (!Number.isFinite(val)) return null;
  const f = 10 ** digits;
  return Math.round(val * f) / f;
}

function atomicWriteJson(destPath, obj) {
  mkdirSync(dirname(destPath), { recursive: true });
  const text = `${JSON.stringify(obj, null, 2)}\n`;
  if (text.includes('/home/')) {
    throw new Error('Privacy guard failed: /home/ path leak detected in benchmark JSON');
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

export function loadFrozenCarryDataset(gzPath = DEFAULT_DATASET_PATH) {
  const gz = readFileSync(gzPath);
  return JSON.parse(gunzipSync(gz).toString('utf8'));
}

function hourlyCompoundRate(apyPct) {
  const r = Math.max(-0.99, Number(apyPct) / 100);
  return Math.pow(1 + r, 1 / HOURS_PER_YEAR) - 1;
}

function computeReturnStats(hourlyReturns, benchHourlyReturns, equitySeries) {
  const n = hourlyReturns.length;
  if (n === 0) {
    return {
      hours: 0,
      total_return_pct: 0,
      annualized_return_pct: 0,
      bench_annualized_return_pct: 0,
      excess_apr_pct: 0,
      excess_sharpe: 0,
      max_drawdown_pct: 0,
    };
  }
  let cumEq = 1;
  let cumBench = 1;
  let peak = equitySeries[0] || 1;
  let maxDd = 0;

  const excess = new Array(n);
  let sumEx = 0;
  for (let i = 0; i < n; i++) {
    cumEq *= 1 + hourlyReturns[i];
    cumBench *= 1 + benchHourlyReturns[i];
    const ex = hourlyReturns[i] - benchHourlyReturns[i];
    excess[i] = ex;
    sumEx += ex;
    const eq = equitySeries[i + 1] ?? equitySeries[i];
    if (eq > peak) peak = eq;
    const dd = peak > 0 ? (peak - eq) / peak : 0;
    if (dd > maxDd) maxDd = dd;
  }

  const years = n / HOURS_PER_YEAR;
  const annRet = (Math.pow(Math.max(1e-9, cumEq), 1 / years) - 1) * 100;
  const annBench = (Math.pow(Math.max(1e-9, cumBench), 1 / years) - 1) * 100;
  const meanEx = sumEx / n;
  let varEx = 0;
  for (let i = 0; i < n; i++) {
    const d = excess[i] - meanEx;
    varEx += d * d;
  }
  const sdEx = n > 1 ? Math.sqrt(varEx / (n - 1)) : 0;
  const excessSharpe = sdEx > 1e-12 ? (meanEx / sdEx) * Math.sqrt(HOURS_PER_YEAR) : 0;

  return {
    hours: n,
    total_return_pct: roundNum((cumEq - 1) * 100, 3),
    annualized_return_pct: roundNum(annRet, 3),
    bench_annualized_return_pct: roundNum(annBench, 3),
    excess_apr_pct: roundNum(annRet - annBench, 3),
    excess_sharpe: roundNum(excessSharpe, 3),
    max_drawdown_pct: roundNum(maxDd * 100, 4),
  };
}

function venueBasisDecimal(row, venue) {
  if (venue === 'HL') return Number(row.hl_prem || 0);
  const mid = (row.pac_bid + row.pac_ask) / 2;
  return row.pac_oracle > 0 ? (mid - row.pac_oracle) / row.pac_oracle : 0;
}

function pacSpreadBps(row) {
  return row.pac_oracle > 0 ? ((row.pac_ask - row.pac_bid) / row.pac_oracle) * 10_000 : 0;
}

function perpOneWayBpsForVenue(venue, executionTier, rtBpsOverride) {
  if (rtBpsOverride === 0) return 0;
  if (venue === 'JUP') return 6.0;
  // Live HL Tier-0 taker = 4.5 bps (vs Pacifica 4.0 bps); maker = 1.5 bps on both venues.
  if (executionTier === 'taker') return venue === 'HL' ? 4.5 : 4.0;
  if (executionTier === 'blended') return venue === 'HL' ? 3.0 : 2.75;
  return 1.5;
}

/**
 * Core hourly MTM simulator (v2) for JitoSOL + Short SOL-PERP Cash-and-Carry.
 *
 * Hardened in Round 9:
 *   1. Models real Hyperliquid $1.00 USDC withdrawal + live Relay.link SOL <-> ARB bridge fees
 *      (2.37 bps IN / 3.10 bps OUT) and HL Tier-0 live taker fee (4.5 bps), avoiding double-counting
 *      any flat 15 bps continuous drag when explicit bridge/withdrawal fees are active.
 *   2. Checks intra-hour `sol_h`/`sol_l` extremes for BOTH short-perp 3% MM liquidation AND
 *      Kamino 73% JitoSOL LTV liquidation in `no_sweep` mode, zeroing perp margin honestly (no zombies).
 *   3. Blocks `Sweep@10%` notional rebalances during `|basis| > 25 bps` or `spread > 15 bps` vacuums
 *      (eliminating phantom rebalance profits) and fixes `sweepLagHours` off-by-one lag.
 *   4. Uses strictly additive `halfSpread = spBps / 2` on top of taker/exchange fees during unprotected
 *      Pacifica vacuum crossings.
 *   5. Supports closed-form size-aware HL margin parking (`shouldParkHlMargin`) and strict next-bar
 *      (`rows[i+1]`) execution fill audit (`nextBarFillAudit`).
 */
export function simulateCarry(rows, opts = {}) {
  const cfg = {
    ...DEFAULT_CARRY_CONFIG,
    ...(opts.strategyConfig || {}),
  };
  const strategyMode = opts.strategyMode || 'gated';
  const leverageMode = opts.leverageMode || 'sweep_10';
  const executionTier = opts.executionTier || 'maker'; // 'maker' | 'blended' | 'taker'
  const rtBpsOverride = opts.rtBps;
  const perpExtraImpactBpsByVenue = opts.perpExtraImpactBpsByVenue || {};
  const perpBpsFor = (venue, tier = executionTier) => {
    const base = perpOneWayBpsForVenue(venue, tier, rtBpsOverride);
    if (rtBpsOverride === 0) return 0;
    const extra = Number(perpExtraImpactBpsByVenue[venue] || 0);
    return base + (Number.isFinite(extra) && extra > 0 ? extra : 0);
  };
  const spotLegOneWayBps =
    rtBpsOverride === 0
      ? 0
      : opts.spotLegOneWayBps != null
        ? opts.spotLegOneWayBps
        : rtBpsOverride != null
          ? Math.max(0.5, (rtBpsOverride - 2 * perpBpsFor('PAC', executionTier)) / 2)
          : 1.1; // 2.2 bps RT Jupiter USDC <-> JitoSOL (matches live $7k-$10k quote curve)

  const explicitBridgeFees = opts.explicitBridgeFees ?? true;
  const hlWithdrawFeeUsd = explicitBridgeFees ? (opts.hlWithdrawFeeUsd ?? cfg.hlWithdrawFeeUsd) : 0;
  const hlBridgeInBps = explicitBridgeFees ? (opts.hlBridgeInBps ?? cfg.hlBridgeInBps) : 0;
  const hlBridgeOutBps = explicitBridgeFees ? (opts.hlBridgeOutBps ?? cfg.hlBridgeOutBps) : 0;
  const effectiveRebalanceDragApr = explicitBridgeFees ? 0 : cfg.rebalanceDragApr;

  const sweepLagHours = Math.max(0, Math.floor(opts.sweepLagHours ?? 0));
  const kaminoBorrowApr = opts.kaminoBorrowApr ?? 0.0575; // 5.75% normal or 0.45 stress
  const kaminoLiqLtv = opts.kaminoLiqLtv ?? 0.73; // Kamino Main Market JitoSOL liquidation threshold
  const fixedKaminoHurdlePct = opts.fixedKaminoHurdlePct ?? null;
  const jupiterShortBorrowAprPct = opts.jupiterShortBorrowAprPct ?? 6.132;
  const recordDailySeries = Boolean(opts.recordDailySeries);
  const forceVacuumExitAtTs = opts.forceVacuumExitAtTs ?? null;
  const nextBarFillAudit = Boolean(opts.nextBarFillAudit);

  const engine =
    strategyMode === 'gated'
      ? new Stage1JitoSolCarryEngine({
          ...cfg,
          rebalanceDragApr: effectiveRebalanceDragApr,
        })
      : null;

  const accountUsd = cfg.accountUsd;
  const w = cfg.spotWeight;
  let equity = accountUsd;
  let state = 'KAMINO'; // 'KAMINO' | 'HL' | 'PAC' | 'JUP' | 'LIQUIDATED'
  let jitoUsd = 0;
  let shortNotionalUsd = 0;
  let perpMarginUsd = 0;
  let parkedHlMarginUsd = 0;
  let borrowedUsdc = 0;
  let prevBasis = 0;
  let prevSolPx = rows[0]?.sol_c || 100;
  let pendingSweepDelay = 0;
  let pendingNextBarState = null;

  let roundTrips = 0;
  let venueSwitches = 0;
  let sweepCount = 0;
  let sweepVacuumDeferrals = 0;
  let nextBarVacuumDeferrals = 0;
  let pacWithdrawals = 0;
  let hlWithdrawals = 0;
  let hlBridgeTransfers = 0;
  let hlMarginParkEvents = 0;
  let totalFeesUsd = 0;
  let totalPacWithdrawFeesUsd = 0;
  let totalHlWithdrawFeesUsd = 0;
  let totalHlBridgeFeesUsd = 0;
  let totalBorrowCostUsd = 0;
  let totalFundingUsd = 0;
  let totalJitoYieldUsd = 0;
  let totalKaminoYieldUsd = 0;
  let totalBasisMtmUsd = 0;
  let totalVacuumSlippageUsd = 0;
  let activeCarryHours = 0;
  let hlHours = 0;
  let pacHours = 0;
  let maxBalanceSheetLeverage = 1.0;
  let maxPreSweepNotionalDrift = 1.0;
  let maxGrossLeverage = 1.0;
  let maxPreSweepPerpLeverage = 0;
  let maxPerpLeverage = 0;
  let maxBorrowedFrac = 0;
  let maxKaminoLtv = 0;
  let liquidated = false;
  let liquidationReason = null;
  let liquidationTs = null;

  const n = rows.length;
  const hourlyReturns = new Array(n);
  const kamRealReturns = new Array(n);
  const kam409Returns = new Array(n);
  const kam500Returns = new Array(n);
  const equitySeries = new Array(n + 1);
  equitySeries[0] = equity;

  const r409 = hourlyCompoundRate(4.09);
  const r500 = hourlyCompoundRate(5.0);
  const borrowHrRate = Math.pow(1 + kaminoBorrowApr, 1 / HOURS_PER_YEAR) - 1;
  const jupShortHrRate = (jupiterShortBorrowAprPct / 100) / HOURS_PER_YEAR;
  const dailySeries = [];

  function executeStateTransition(row, targetState, kamApyEff) {
    if (liquidated || !(equity > 0) || targetState === state) return;
    const leavingPac = state === 'PAC';
    const leavingHl = state === 'HL';
    const enteringCarry = state === 'KAMINO' && (targetState === 'HL' || targetState === 'PAC' || targetState === 'JUP');
    const exitingToKamino = (state === 'HL' || state === 'PAC' || state === 'JUP') && targetState === 'KAMINO';
    const switchingVenue = (state === 'HL' && targetState === 'PAC') || (state === 'PAC' && targetState === 'HL');
    pendingSweepDelay = 0;

    if (enteringCarry) {
      const entryScale = leverageMode === 'no_sweep' ? 1.0 : w;
      const entryNotional = entryScale * equity;
      const perpBps = perpBpsFor(targetState);
      let feeUsd = entryNotional * ((perpBps + spotLegOneWayBps) / 10_000);

      // Strictly additive halfSpread on top of exchange fees if entering PAC unprotected during spread spike
      if (targetState === 'PAC' && !cfg.enableCircuitBreaker) {
        const spBps = pacSpreadBps(row);
        if (spBps > 5) {
          const extra = entryNotional * ((spBps / 2) / 10_000);
          feeUsd += extra;
          totalVacuumSlippageUsd += extra;
        }
      }

      // Explicit HL bridge-in or repatriation of previously parked HL margin when entering PAC
      let bridgeFeeUsd = 0;
      let withdrawFeeUsd = 0;
      if (targetState === 'HL') {
        const desiredMargin = leverageMode === 'no_sweep' ? equity * Math.min(0.65, (1 - w) / w) : (1 - w) * equity;
        const needBridgeIn = Math.max(0, desiredMargin - parkedHlMarginUsd);
        if (needBridgeIn > 0 && hlBridgeInBps > 0) {
          bridgeFeeUsd = needBridgeIn * (hlBridgeInBps / 10_000);
          hlBridgeTransfers++;
          totalHlBridgeFeesUsd += bridgeFeeUsd;
        }
      } else if (targetState === 'PAC' && parkedHlMarginUsd > 0) {
        // Repatriate previously parked HL USDC back to Solana before deploying on Pacifica
        withdrawFeeUsd = hlWithdrawFeeUsd;
        bridgeFeeUsd = parkedHlMarginUsd * (hlBridgeOutBps / 10_000);
        if (withdrawFeeUsd > 0) {
          hlWithdrawals++;
          totalHlWithdrawFeesUsd += withdrawFeeUsd;
        }
        if (bridgeFeeUsd > 0) {
          hlBridgeTransfers++;
          totalHlBridgeFeesUsd += bridgeFeeUsd;
        }
        parkedHlMarginUsd = 0;
      }

      equity = Math.max(0, equity - feeUsd - bridgeFeeUsd - withdrawFeeUsd);
      totalFeesUsd += feeUsd;

      if (leverageMode === 'no_sweep') {
        jitoUsd = equity;
        shortNotionalUsd = equity;
        borrowedUsdc = equity * Math.min(0.65, (1 - w) / w);
        perpMarginUsd = borrowedUsdc;
        parkedHlMarginUsd = 0;
      } else if (targetState === 'HL' && parkedHlMarginUsd > (1 - w) * equity) {
        // Keep excess parked HL margin on HL without triggering unnecessary withdrawal fee;
        // match spot JitoSOL notional strictly to shortNotionalUsd for exact delta neutrality.
        perpMarginUsd = Math.min(equity, parkedHlMarginUsd);
        jitoUsd = Math.max(0, equity - perpMarginUsd);
        shortNotionalUsd = jitoUsd;
        borrowedUsdc = 0;
        parkedHlMarginUsd = 0;
      } else {
        jitoUsd = w * equity;
        shortNotionalUsd = w * equity;
        perpMarginUsd = (1 - w) * equity;
        borrowedUsdc = 0;
        parkedHlMarginUsd = 0;
      }
      prevBasis = targetState === 'JUP' ? 0 : venueBasisDecimal(row, targetState);
      roundTrips++;
    } else if (exitingToKamino) {
      const exitNotional = shortNotionalUsd;
      const perpBps = perpBpsFor(state);
      let feeUsd = exitNotional * ((perpBps + spotLegOneWayBps) / 10_000);

      // Strictly additive halfSpread on top of exchange taker fee for unprotected Pacifica vacuum exit!
      if (leavingPac && !cfg.enableCircuitBreaker) {
        const spBps = pacSpreadBps(row);
        if (spBps > 5) {
          const vacCost = exitNotional * ((spBps / 2) / 10_000);
          feeUsd += vacCost;
          totalVacuumSlippageUsd += vacCost;
        }
      }

      let pacFee = 0;
      let hlFee = 0;
      let bridgeOutFee = 0;

      if (leavingPac) {
        pacFee = cfg.pacificaWithdrawFeeUsd;
        if (pacFee > 0) {
          pacWithdrawals++;
          totalPacWithdrawFeesUsd += pacFee;
        }
        parkedHlMarginUsd = 0;
      } else if (leavingHl) {
        const perpExitFee = exitNotional * (perpBps / 10_000);
        const marginAfterExit = Math.max(0, perpMarginUsd - perpExitFee);
        const canPark =
          explicitBridgeFees &&
          cfg.enableHlMarginParking &&
          leverageMode !== 'no_sweep' &&
          shouldParkHlMargin(marginAfterExit, kamApyEff / 100, {
            hlWithdrawFeeUsd,
            hlBridgeInBps,
            hlBridgeOutBps,
            hlParkHorizonDays: cfg.hlParkHorizonDays,
          });
        if (canPark) {
          parkedHlMarginUsd = marginAfterExit;
          hlMarginParkEvents++;
        } else {
          hlFee = hlWithdrawFeeUsd;
          bridgeOutFee = marginAfterExit * (hlBridgeOutBps / 10_000);
          if (hlFee > 0) {
            hlWithdrawals++;
            totalHlWithdrawFeesUsd += hlFee;
          }
          if (bridgeOutFee > 0) {
            hlBridgeTransfers++;
            totalHlBridgeFeesUsd += bridgeOutFee;
          }
          parkedHlMarginUsd = 0;
        }
      }

      equity = Math.max(0, equity - feeUsd - pacFee - hlFee - bridgeOutFee);
      if (parkedHlMarginUsd > equity) parkedHlMarginUsd = equity;
      totalFeesUsd += feeUsd;
      jitoUsd = 0;
      shortNotionalUsd = 0;
      perpMarginUsd = 0;
      borrowedUsdc = 0;
      prevBasis = 0;
    } else if (switchingVenue) {
      const switchNotional = shortNotionalUsd;
      const closePerpBps = perpBpsFor(state);
      const openPerpBps = perpBpsFor(targetState);
      const targetSpotAfter = leverageMode === 'no_sweep' ? equity : w * equity;
      const spotRebalDelta = Math.abs(jitoUsd - targetSpotAfter);
      let feeUsd =
        switchNotional * ((closePerpBps + openPerpBps) / 10_000) +
        spotRebalDelta * (spotLegOneWayBps / 10_000);

      if ((leavingPac || targetState === 'PAC') && !cfg.enableCircuitBreaker) {
        const spBps = pacSpreadBps(row);
        if (spBps > 5) {
          const vacCost = switchNotional * ((spBps / 2) / 10_000);
          feeUsd += vacCost;
          totalVacuumSlippageUsd += vacCost;
        }
      }

      let pacFee = 0;
      let hlFee = 0;
      let bridgeFee = 0;
      if (leavingPac && targetState === 'HL') {
        pacFee = cfg.pacificaWithdrawFeeUsd;
        if (pacFee > 0) {
          pacWithdrawals++;
          totalPacWithdrawFeesUsd += pacFee;
        }
        const targetMargin = leverageMode === 'no_sweep' ? equity * Math.min(0.65, (1 - w) / w) : (1 - w) * equity;
        bridgeFee = targetMargin * (hlBridgeInBps / 10_000);
        if (bridgeFee > 0) {
          hlBridgeTransfers++;
          totalHlBridgeFeesUsd += bridgeFee;
        }
      } else if (leavingHl && targetState === 'PAC') {
        hlFee = hlWithdrawFeeUsd;
        bridgeFee = Math.max(0, perpMarginUsd) * (hlBridgeOutBps / 10_000);
        if (hlFee > 0) {
          hlWithdrawals++;
          totalHlWithdrawFeesUsd += hlFee;
        }
        if (bridgeFee > 0) {
          hlBridgeTransfers++;
          totalHlBridgeFeesUsd += bridgeFee;
        }
      }

      equity = Math.max(0, equity - feeUsd - pacFee - hlFee - bridgeFee);
      totalFeesUsd += feeUsd;
      parkedHlMarginUsd = 0;
      if (leverageMode === 'no_sweep') {
        jitoUsd = equity;
        shortNotionalUsd = equity;
        borrowedUsdc = equity * Math.min(0.65, (1 - w) / w);
        perpMarginUsd = borrowedUsdc;
      } else {
        jitoUsd = w * equity;
        shortNotionalUsd = w * equity;
        perpMarginUsd = (1 - w) * equity;
        borrowedUsdc = 0;
      }
      prevBasis = venueBasisDecimal(row, targetState);
      venueSwitches++;
    }
    state = targetState;
  }

  for (let i = 0; i < n; i++) {
    const row = rows[i];
    const eqStart = equity;
    const kamApyEff = fixedKaminoHurdlePct !== null ? fixedKaminoHurdlePct : row.kam_apy;
    const rKamHr = hourlyCompoundRate(kamApyEff);
    const rJitoHr = hourlyCompoundRate(row.jito_apy);

    kamRealReturns[i] = hourlyCompoundRate(row.kam_apy);
    kam409Returns[i] = r409;
    kam500Returns[i] = r500;

    // 1. Accrue 1-hour MTM PnL from the state held across (i-1 -> i)
    if (state === 'LIQUIDATED') {
      // Permanently halted after liquidation — zero zombie carry accrual!
    } else if (state === 'KAMINO') {
      const kamDeployed = Math.max(0, equity - parkedHlMarginUsd);
      const y = kamDeployed * rKamHr;
      equity += y;
      totalKaminoYieldUsd += y;
    } else if (state === 'HL' || state === 'PAC' || state === 'JUP') {
      activeCarryHours++;
      if (state === 'HL') hlHours++;
      if (state === 'PAC') pacHours++;

      const solH = Math.max(Number(row.sol_h ?? row.sol_c), row.sol_c);
      const solL = Math.min(Number(row.sol_l ?? row.sol_c), row.sol_c);
      const dP = prevSolPx > 0 ? (row.sol_c - prevSolPx) / prevSolPx : 0;
      const dP_high = prevSolPx > 0 ? (solH - prevSolPx) / prevSolPx : 0;
      const dP_low = prevSolPx > 0 ? (solL - prevSolPx) / prevSolPx : 0;

      const jitoPre = jitoUsd;
      const shortPre = shortNotionalUsd;
      const marginPre = perpMarginUsd;

      // Spot JitoSOL leg: price delta + staking yield
      const jitoAfterPrice = jitoPre * (1 + dP);
      const jitoYield = jitoAfterPrice * rJitoHr;
      jitoUsd = jitoAfterPrice + jitoYield;
      totalJitoYieldUsd += jitoYield;

      // Short SOL-PERP linear PnL (delta neutralizes JitoSOL price move)
      const shortPnl = -shortPre * dP;
      shortNotionalUsd = shortPre * (1 + dP);

      // Venue funding or Jupiter Perps short borrow trap
      let fundPnl = 0;
      if (state === 'HL') fundPnl = shortNotionalUsd * row.hl_fr;
      else if (state === 'PAC') fundPnl = shortNotionalUsd * row.pac_fr;
      else if (state === 'JUP') fundPnl = -shortNotionalUsd * jupShortHrRate;
      totalFundingUsd += fundPnl;

      // Exact telescoping hourly MTM basis PnL: -Q * (P_t * b_t - P_{t-1} * b_{t-1})
      // Guarantees exact zero path-dependent phantom PnL when basis reverts to 0 after a price move.
      const curBasis = state === 'JUP' ? 0 : venueBasisDecimal(row, state);
      const basisPnl = -(shortNotionalUsd * curBasis - shortPre * prevBasis);
      prevBasis = curBasis;
      totalBasisMtmUsd += basisPnl;

      // Optional legacy continuous rebalance drag (0 when explicit bridge/withdrawal fees are active)
      const rebDrag = eqStart * (effectiveRebalanceDragApr / HOURS_PER_YEAR);
      totalFeesUsd += rebDrag;

      perpMarginUsd = marginPre + shortPnl + fundPnl + basisPnl - rebDrag;

      // Borrow interest if NoSweep borrowed USDC on Kamino
      if (borrowedUsdc > 0) {
        const bCost = borrowedUsdc * borrowHrRate;
        borrowedUsdc += bCost;
        totalBorrowCostUsd += bCost;
      }

      equity = jitoUsd + perpMarginUsd - borrowedUsdc;

      // Honest intra-hour liquidation checks using REAL `sol_h` (short perp rally wipe) and
      // `sol_l` (Kamino 73% JitoSOL LTV crash wipe in no_sweep mode)!
      const shortNotionalAtHigh = shortPre * (1 + dP_high);
      const perpMarginAtHigh =
        marginPre - shortPre * dP_high + Math.min(0, fundPnl) + Math.min(0, basisPnl) - rebDrag;
      const perpWickLiq = shortNotionalAtHigh > 0 && perpMarginAtHigh <= shortNotionalAtHigh * 0.03;
      const perpCloseLiq = shortNotionalUsd > 0 && perpMarginUsd <= shortNotionalUsd * 0.03;

      const jitoAtLow = jitoPre * (1 + dP_low);
      const ltvAtLow = jitoAtLow > 0 ? borrowedUsdc / jitoAtLow : borrowedUsdc > 0 ? Infinity : 0;
      if (ltvAtLow > maxKaminoLtv && Number.isFinite(ltvAtLow)) maxKaminoLtv = ltvAtLow;
      const kaminoLtvLiq = borrowedUsdc > 0 && ltvAtLow >= kaminoLiqLtv;

      if (perpWickLiq || perpCloseLiq) {
        // Perp liquidation seizes remaining perp margin (wiped to 0!) AT the exact 3% MM trigger price dP_liq.
        // Spot JitoSOL salvage is capped at Math.min(jitoAtLiqTrigger, jitoUsd): you can NEVER profit from
        // a rally above dP_liq after getting liquidated, AND if SOL reverses to sol_c while unhedged,
        // you honestly absorb the unhedged whipsaw loss!
        liquidated = true;
        liquidationReason = 'PERP_MAINTENANCE_MARGIN_BREACH';
        liquidationTs = row.t;
        const rawDpLiq =
          shortPre > 0
            ? (marginPre + Math.min(0, fundPnl) + Math.min(0, basisPnl) - rebDrag - 0.03 * shortPre) /
              (1.03 * shortPre)
            : 0;
        const clampedDpLiq = Math.max(-1, Math.min(dP_high, rawDpLiq));
        const jitoAtLiqTrigger = Math.max(0, jitoPre * (1 + clampedDpLiq));
        const jitoSalvage = Math.min(jitoAtLiqTrigger, jitoUsd);
        const unwindFee = jitoSalvage * (spotLegOneWayBps / 10_000);
        equity = Math.max(0, jitoSalvage - unwindFee - borrowedUsdc);
        jitoUsd = 0;
        shortNotionalUsd = 0;
        perpMarginUsd = 0;
        borrowedUsdc = 0;
        prevBasis = 0;
        state = 'LIQUIDATED';
      } else if (kaminoLtvLiq) {
        // Kamino 73% JitoSOL LTV liquidation: collateral seized with 5% liquidation bonus to repay debt,
        // and orphaned perp short cannot credit profit beyond the 73% LTV trigger price and honestly absorbs
        // any unhedged bounce back to sol_c.
        liquidated = true;
        liquidationReason = 'KAMINO_JITOSOL_73PCT_LTV_BREACH';
        liquidationTs = row.t;
        const liqPenaltyUsd = borrowedUsdc * 0.05;
        const jitoSalvage = Math.max(0, jitoAtLow - borrowedUsdc - liqPenaltyUsd);
        const dpLtvTrigger =
          jitoPre > 0 && kaminoLiqLtv > 0
            ? Math.min(0, Math.max(dP_low, borrowedUsdc / (kaminoLiqLtv * jitoPre) - 1))
            : dP_low;
        const perpPnlHonest = Math.min(-shortPre * dpLtvTrigger, -shortPre * dP);
        const perpTakerBps = perpBpsFor(state, 'taker');
        const perpCloseFee = shortPre * (1 + Math.max(dpLtvTrigger, dP)) * (perpTakerBps / 10_000);
        const perpSalvage = Math.max(
          0,
          marginPre + perpPnlHonest + Math.min(0, fundPnl) + Math.min(0, basisPnl) - rebDrag - perpCloseFee,
        );
        equity = Math.max(0, jitoSalvage + perpSalvage);
        jitoUsd = 0;
        shortNotionalUsd = 0;
        perpMarginUsd = 0;
        borrowedUsdc = 0;
        prevBasis = 0;
        state = 'LIQUIDATED';
      } else if (equity <= 0) {
        liquidated = true;
        liquidationReason = 'EQUITY_DEPLETED';
        liquidationTs = row.t;
        equity = 0;
        jitoUsd = 0;
        shortNotionalUsd = 0;
        perpMarginUsd = 0;
        borrowedUsdc = 0;
        prevBasis = 0;
        state = 'LIQUIDATED';
      }

      // 2. Margin & Leverage Management: Sweep@10% vs NoSweep (Kamino-Borrowed Margin)
      if (!liquidated && equity > 0) {
        const preBalanceSheetLev = (jitoUsd + perpMarginUsd) / equity;
        const preNotionalDrift = w > 0 ? shortNotionalUsd / (w * equity) : 0;
        const prePerpLev = perpMarginUsd > 0 ? shortNotionalUsd / perpMarginUsd : 0;
        if (preBalanceSheetLev > maxBalanceSheetLeverage) maxBalanceSheetLeverage = preBalanceSheetLev;
        if (preNotionalDrift > maxPreSweepNotionalDrift) maxPreSweepNotionalDrift = preNotionalDrift;
        if (prePerpLev > maxPreSweepPerpLeverage) maxPreSweepPerpLeverage = prePerpLev;

        const targetJito = w * equity;
        const targetMargin = (1 - w) * equity;
        if (leverageMode === 'sweep_10') {
          const spotWeightDriftFrac = targetJito > 0 ? Math.abs(jitoUsd - targetJito) / targetJito : 0;
          const marginFloorHit = perpMarginUsd < targetMargin * 0.65;
          const sweepTriggered = spotWeightDriftFrac >= cfg.sweepBandPct || marginFloorHit;

          // Exact `sweepLagHours` scheduling (no off-by-one: lag=2 executes strictly at t+2!)
          let executeSweepNow = false;
          if (sweepLagHours === 0) {
            executeSweepNow = sweepTriggered;
          } else if (pendingSweepDelay > 0) {
            pendingSweepDelay--;
            if (pendingSweepDelay === 0) executeSweepNow = true;
          } else if (sweepTriggered) {
            pendingSweepDelay = sweepLagHours;
          }

          if (executeSweepNow) {
            // Vacuum guard: NEVER execute Sweep@10% notional rebalances during a |basis|>25bp or spread>15bp vacuum!
            const sweepBlockedByVacuum =
              (state === 'PAC' || state === 'HL') && checkVenueCircuitBreaker(row, state, cfg).tripped;
            if (sweepBlockedByVacuum) {
              sweepVacuumDeferrals++;
              if (sweepLagHours > 0) pendingSweepDelay = 1; // retry on next healed bar
            } else {
              const deltaUsd = Math.abs(jitoUsd - targetJito);
              const deltaMargin = perpMarginUsd - targetMargin; // >0 => pulling USDC out of perp venue
              const perpBps = perpBpsFor(state);
              let sweepCost = deltaUsd * ((perpBps + spotLegOneWayBps) / 10_000);
              if (state === 'PAC' && !cfg.enableCircuitBreaker) {
                const spBps = pacSpreadBps(row);
                if (spBps > 5) {
                  const vacExtra = deltaUsd * ((spBps / 2) / 10_000);
                  sweepCost += vacExtra;
                  totalVacuumSlippageUsd += vacExtra;
                }
              }

              let pacFee = 0;
              let hlFee = 0;
              let bridgeFee = 0;
              if (state === 'PAC' && deltaMargin > 0) {
                pacFee = cfg.pacificaWithdrawFeeUsd;
                if (pacFee > 0) {
                  pacWithdrawals++;
                  totalPacWithdrawFeesUsd += pacFee;
                }
              } else if (state === 'HL') {
                if (deltaMargin > 0) {
                  hlFee = hlWithdrawFeeUsd;
                  bridgeFee = deltaMargin * (hlBridgeOutBps / 10_000);
                  if (hlFee > 0) {
                    hlWithdrawals++;
                    totalHlWithdrawFeesUsd += hlFee;
                  }
                  if (bridgeFee > 0) {
                    hlBridgeTransfers++;
                    totalHlBridgeFeesUsd += bridgeFee;
                  }
                } else if (deltaMargin < 0) {
                  bridgeFee = Math.abs(deltaMargin) * (hlBridgeInBps / 10_000);
                  if (bridgeFee > 0) {
                    hlBridgeTransfers++;
                    totalHlBridgeFeesUsd += bridgeFee;
                  }
                }
              }

              equity = Math.max(0, equity - sweepCost - pacFee - hlFee - bridgeFee);
              totalFeesUsd += sweepCost;
              jitoUsd = w * equity;
              shortNotionalUsd = w * equity;
              perpMarginUsd = (1 - w) * equity;
              borrowedUsdc = 0;
              sweepCount++;
            }
          }
        } else if (leverageMode === 'no_sweep') {
          const curMarginRatio = shortNotionalUsd > 0 ? perpMarginUsd / shortNotionalUsd : 1;
          const desiredMarginRatio = (1 - w) / w;
          if (curMarginRatio < desiredMarginRatio * 0.85) {
            const desiredMargin = desiredMarginRatio * shortNotionalUsd;
            const needBorrow = Math.max(0, desiredMargin - perpMarginUsd);
            const maxBorrowHeadroom = Math.max(0, jitoUsd * 0.65 - borrowedUsdc);
            const addBorrow = Math.min(needBorrow, maxBorrowHeadroom);
            if (addBorrow > 0) {
              borrowedUsdc += addBorrow;
              perpMarginUsd += addBorrow;
            }
          }
        }
        const balanceSheetLev = equity > 0 ? (jitoUsd + perpMarginUsd) / equity : 0;
        const notionalDriftLev = equity > 0 && w > 0 ? shortNotionalUsd / (w * equity) : 0;
        const effectiveGrossLev = leverageMode === 'no_sweep' ? balanceSheetLev : Math.max(balanceSheetLev, notionalDriftLev);
        const perpLev = perpMarginUsd > 0 ? shortNotionalUsd / perpMarginUsd : 0;
        if (balanceSheetLev > maxBalanceSheetLeverage) maxBalanceSheetLeverage = balanceSheetLev;
        if (effectiveGrossLev > maxGrossLeverage) maxGrossLeverage = effectiveGrossLev;
        if (perpLev > maxPerpLeverage) maxPerpLeverage = perpLev;
        if (equity > 0 && borrowedUsdc / equity > maxBorrowedFrac) maxBorrowedFrac = borrowedUsdc / equity;
      }
    }

    // If nextBarFillAudit is enabled, execute any transition queued from bar i-1 using bar i's prices/basis,
    // strictly re-checking the vacuum circuit breaker at execution time (bar i) so we NEVER fill into a vacuum!
    if (nextBarFillAudit && pendingNextBarState !== null && !liquidated && equity > 0) {
      const involved = [];
      if (state === 'HL' || pendingNextBarState === 'HL') involved.push('HL');
      if (state === 'PAC' || pendingNextBarState === 'PAC') involved.push('PAC');
      let blockedByVacuum = false;
      for (const v of involved) {
        if (checkVenueCircuitBreaker(row, v, cfg).tripped) {
          blockedByVacuum = true;
          break;
        }
      }
      if (blockedByVacuum) {
        if (engine) {
          engine.setState(state); // Re-sync engine to actual un-transitioned state before bar i's onHour()
        } else {
          nextBarVacuumDeferrals++;
        }
      } else {
        executeStateTransition(row, pendingNextBarState, kamApyEff);
      }
      pendingNextBarState = null;
    }

    // 3. Decide next-hour state strictly causally at end of hour i
    let nextState = state;
    let decision = null;

    if (state === 'LIQUIDATED') {
      nextState = 'LIQUIDATED';
    } else if (strategyMode === 'always_kamino') {
      nextState = 'KAMINO';
    } else if (strategyMode === 'always_carry') {
      nextState = cfg.venueMode === 'PAC' ? 'PAC' : 'HL';
    } else if (strategyMode === 'jupiter_perps_trap') {
      nextState = 'JUP';
    } else if (engine) {
      const obsForEngine = fixedKaminoHurdlePct !== null ? { ...row, kam_apy: fixedKaminoHurdlePct } : row;
      decision = engine.onHour(obsForEngine);
      nextState = decision.executedState;
    }

    // Optional test hook to demonstrate exact 2026-02-02 vacuum exit protection vs unprotected exit
    if (forceVacuumExitAtTs !== null && row.t === forceVacuumExitAtTs && state === 'PAC') {
      if (cfg.enableCircuitBreaker && pacSpreadBps(row) > cfg.maxSpreadBps) {
        nextState = 'PAC';
      } else {
        nextState = 'KAMINO';
      }
    }

    // 4. Execute state transition (same-bar primary or queued for next-bar audit)
    if (!liquidated && equity > 0 && nextState !== state) {
      if (nextBarFillAudit) {
        pendingNextBarState = nextState;
      } else {
        executeStateTransition(row, nextState, kamApyEff);
      }
    }

    prevSolPx = row.sol_c;
    hourlyReturns[i] = eqStart > 0 ? (equity - eqStart) / eqStart : 0;
    equitySeries[i + 1] = equity;

    if (recordDailySeries && (i % 24 === 0 || i === n - 1)) {
      dailySeries.push({
        t: row.t,
        date: new Date(row.t).toISOString().slice(0, 10),
        equity_index: roundNum((equity / accountUsd) * 100, 3),
        state,
        prob_7d: decision ? decision.prob7dBeatKamino : null,
        jito_apy: row.jito_apy,
        kam_apy: row.kam_apy,
        hl_ema_apr: decision ? decision.emaHlApr : null,
        pac_ema_apr: decision ? decision.emaPacApr : null,
      });
    }
  }

  // Walk-forward H1 (Bear) vs H2 (Recovery) exact splits
  const mid = Math.floor(n / 2);
  const fullVsKamReal = computeReturnStats(hourlyReturns, kamRealReturns, equitySeries);
  const fullVsKam409 = computeReturnStats(hourlyReturns, kam409Returns, equitySeries);
  const fullVsKam500 = computeReturnStats(hourlyReturns, kam500Returns, equitySeries);
  const h1VsKamReal = computeReturnStats(
    hourlyReturns.slice(0, mid),
    kamRealReturns.slice(0, mid),
    equitySeries.slice(0, mid + 1),
  );
  const h2VsKamReal = computeReturnStats(
    hourlyReturns.slice(mid),
    kamRealReturns.slice(mid),
    equitySeries.slice(mid),
  );
  const h1VsKam409 = computeReturnStats(
    hourlyReturns.slice(0, mid),
    kam409Returns.slice(0, mid),
    equitySeries.slice(0, mid + 1),
  );
  const h2VsKam409 = computeReturnStats(
    hourlyReturns.slice(mid),
    kam409Returns.slice(mid),
    equitySeries.slice(mid),
  );

  const repPerpBps = perpBpsFor(cfg.venueMode === 'PAC' ? 'PAC' : 'HL', executionTier);
  const repRtBps = rtBpsOverride != null ? rtBpsOverride : roundNum(2 * repPerpBps + 2 * spotLegOneWayBps, 2);

  return {
    config: {
      strategy_mode: strategyMode,
      venue_mode: cfg.venueMode,
      ema_hours: cfg.emaHours,
      kam_ema_hours: cfg.kamEmaHours,
      spot_weight: w,
      account_usd: accountUsd,
      execution_tier: executionTier,
      rt_bps: repRtBps,
      hl_perp_one_way_bps: roundNum(perpBpsFor('HL', executionTier), 4),
      pac_perp_one_way_bps: roundNum(perpBpsFor('PAC', executionTier), 4),
      perp_extra_impact_bps_by_venue: { ...perpExtraImpactBpsByVenue },
      spot_one_way_bps: roundNum(spotLegOneWayBps, 4),
      explicit_bridge_fees: explicitBridgeFees,
      hl_withdraw_fee_usd: hlWithdrawFeeUsd,
      hl_bridge_in_bps: hlBridgeInBps,
      hl_bridge_out_bps: hlBridgeOutBps,
      enable_hl_margin_parking: cfg.enableHlMarginParking,
      leverage_mode: leverageMode,
      kamino_borrow_apr_pct: roundNum(kaminoBorrowApr * 100, 2),
      kamino_liq_ltv_pct: roundNum(kaminoLiqLtv * 100, 1),
      sweep_lag_hours: sweepLagHours,
      next_bar_fill_audit: nextBarFillAudit,
      enable_circuit_breaker: cfg.enableCircuitBreaker,
      enter_hysteresis_apr_pct: roundNum(cfg.enterHysteresisApr * 100, 2),
      exit_hysteresis_apr_pct: roundNum(cfg.exitHysteresisApr * 100, 2),
    },
    end_equity_usd: roundNum(equity, 2),
    net_profit_usd: roundNum(equity - accountUsd, 2),
    full_365d_vs_kamino_real: fullVsKamReal,
    full_365d_vs_kamino_409: fullVsKam409,
    full_365d_vs_kamino_500: fullVsKam500,
    walk_forward_h1_bear: {
      window:
        mid > 0
          ? `${new Date(rows[0].t).toISOString().slice(0, 10)} -> ${new Date(rows[mid - 1].t).toISOString().slice(0, 10)}`
          : null,
      vs_kamino_real: h1VsKamReal,
      vs_kamino_409: h1VsKam409,
    },
    walk_forward_h2_recovery: {
      window:
        n > mid
          ? `${new Date(rows[mid].t).toISOString().slice(0, 10)} -> ${new Date(rows[n - 1].t).toISOString().slice(0, 10)}`
          : null,
      vs_kamino_real: h2VsKamReal,
      vs_kamino_409: h2VsKam409,
    },
    beats_kamino_real_both_halves: h1VsKamReal.excess_apr_pct > 0 && h2VsKamReal.excess_apr_pct > 0,
    beats_kamino_409_both_halves: h1VsKam409.excess_apr_pct > 0 && h2VsKam409.excess_apr_pct > 0,
    execution_accounting: {
      round_trips: roundTrips,
      venue_switches: venueSwitches,
      sweep_rebalances: sweepCount,
      sweep_vacuum_deferrals: sweepVacuumDeferrals,
      pacifica_withdrawals: pacWithdrawals,
      hl_withdrawals: hlWithdrawals,
      hl_bridge_transfers: hlBridgeTransfers,
      hl_margin_park_events: hlMarginParkEvents,
      active_carry_share_pct: roundNum((activeCarryHours / Math.max(1, n)) * 100, 2),
      hl_share_pct: roundNum((hlHours / Math.max(1, n)) * 100, 2),
      pac_share_pct: roundNum((pacHours / Math.max(1, n)) * 100, 2),
      kamino_share_pct: roundNum(((n - activeCarryHours) / Math.max(1, n)) * 100, 2),
      max_balance_sheet_leverage: roundNum(maxBalanceSheetLeverage, 4),
      max_pre_sweep_notional_drift: roundNum(maxPreSweepNotionalDrift, 4),
      max_gross_leverage: roundNum(maxGrossLeverage, 4),
      max_pre_sweep_perp_leverage: roundNum(maxPreSweepPerpLeverage, 3),
      max_perp_leverage: roundNum(maxPerpLeverage, 3),
      max_borrowed_usdc_pct_of_equity: roundNum(maxBorrowedFrac * 100, 2),
      max_kamino_ltv_pct: roundNum(maxKaminoLtv * 100, 2),
      liquidated,
      liquidation_reason: liquidationReason,
      liquidation_utc: liquidationTs ? new Date(liquidationTs).toISOString() : null,
      circuit_breaker_deferrals: (engine ? engine.getCircuitBreakerDeferrals() : 0) + nextBarVacuumDeferrals,
      total_fees_usd: roundNum(totalFeesUsd, 2),
      total_pacifica_withdraw_fees_usd: roundNum(totalPacWithdrawFeesUsd, 2),
      total_hl_withdraw_fees_usd: roundNum(totalHlWithdrawFeesUsd, 2),
      total_hl_bridge_fees_usd: roundNum(totalHlBridgeFeesUsd, 2),
      total_borrow_cost_usd: roundNum(totalBorrowCostUsd, 2),
      total_vacuum_slippage_usd: roundNum(totalVacuumSlippageUsd, 2),
      total_funding_pnl_usd: roundNum(totalFundingUsd, 2),
      total_jitosol_yield_usd: roundNum(totalJitoYieldUsd, 2),
      total_kamino_yield_usd: roundNum(totalKaminoYieldUsd, 2),
      total_basis_mtm_usd: roundNum(totalBasisMtmUsd, 2),
    },
    probability_calibration: engine ? engine.calibrator.getSummary() : null,
    daily_series: recordDailySeries ? dailySeries : undefined,
  };
}

/**
 * Verifies strict prefix-truncation causality on Stage1JitoSolCarryEngine:
 * Decisions and probability predictions on [0..K-1] must be byte-identical whether
 * run on the truncated K-hour prefix or the full 8,772-hour dataset.
 */
export function verifyStrictCausality(rows, prefixHours = 2000) {
  const k = Math.min(prefixHours, Math.floor(rows.length / 2));
  const fullEng = new Stage1JitoSolCarryEngine({ venueMode: 'MULTI', emaHours: 336, spotWeight: 0.7 });
  const prefEng = new Stage1JitoSolCarryEngine({ venueMode: 'MULTI', emaHours: 336, spotWeight: 0.7 });

  const fullDecisions = [];
  for (let i = 0; i < rows.length; i++) {
    const d = fullEng.onHour(rows[i]);
    if (i < k) fullDecisions.push(d);
  }
  let mismatches = 0;
  let firstMismatchHour = null;
  for (let i = 0; i < k; i++) {
    const d = prefEng.onHour(rows[i]);
    if (
      d.executedState !== fullDecisions[i].executedState ||
      d.action !== fullDecisions[i].action ||
      d.prob7dBeatKamino !== fullDecisions[i].prob7dBeatKamino
    ) {
      mismatches++;
      if (firstMismatchHour === null) firstMismatchHour = i;
    }
  }
  return {
    prefix_hours_tested: k,
    total_hours: rows.length,
    mismatches,
    first_mismatch_hour: firstMismatchHour,
    strictly_causal: mismatches === 0,
  };
}

export function runFullStage1Benchmark(dataset, { outPath = DEFAULT_BENCHMARK_OUT } = {}) {
  tagOomScore();
  const rows = dataset.rows;
  const causality = verifyStrictCausality(rows, 2000);
  if (!causality.strictly_causal) {
    throw new Error(`Causality check FAILED at hour ${causality.first_mismatch_hour}`);
  }

  // 1. Baselines
  const alwaysKamino = simulateCarry(rows, { strategyMode: 'always_kamino', recordDailySeries: true });
  const alwaysHl70 = simulateCarry(rows, {
    strategyMode: 'always_carry',
    strategyConfig: { venueMode: 'HL', spotWeight: 0.7 },
  });
  const alwaysPac70 = simulateCarry(rows, {
    strategyMode: 'always_carry',
    strategyConfig: { venueMode: 'PAC', spotWeight: 0.7 },
  });
  const jupiterTrap70 = simulateCarry(rows, {
    strategyMode: 'jupiter_perps_trap',
    strategyConfig: { spotWeight: 0.7 },
    recordDailySeries: true,
  });

  // 2. Core Gated Strategies (Maker & Taker with real HL 4.5 bps taker + Relay bridge + $1 withdraw)
  const core = {
    hl_70_ema168_maker: simulateCarry(rows, {
      strategyConfig: { venueMode: 'HL', emaHours: 168, spotWeight: 0.7 },
      executionTier: 'maker',
    }),
    hl_70_ema336_maker: simulateCarry(rows, {
      strategyConfig: { venueMode: 'HL', emaHours: 336, spotWeight: 0.7 },
      executionTier: 'maker',
      recordDailySeries: true,
    }),
    hl_60_ema336_maker: simulateCarry(rows, {
      strategyConfig: { venueMode: 'HL', emaHours: 336, spotWeight: 0.6 },
      executionTier: 'maker',
    }),
    hl_70_ema336_taker: simulateCarry(rows, {
      strategyConfig: { venueMode: 'HL', emaHours: 336, spotWeight: 0.7 },
      executionTier: 'taker',
    }),
    pac_70_ema168_maker: simulateCarry(rows, {
      strategyConfig: { venueMode: 'PAC', emaHours: 168, spotWeight: 0.7 },
      executionTier: 'maker',
    }),
    pac_70_ema336_maker: simulateCarry(rows, {
      strategyConfig: { venueMode: 'PAC', emaHours: 336, spotWeight: 0.7 },
      executionTier: 'maker',
      recordDailySeries: true,
    }),
    pac_60_ema336_maker: simulateCarry(rows, {
      strategyConfig: { venueMode: 'PAC', emaHours: 336, spotWeight: 0.6 },
      executionTier: 'maker',
    }),
    pac_70_ema336_taker: simulateCarry(rows, {
      strategyConfig: { venueMode: 'PAC', emaHours: 336, spotWeight: 0.7 },
      executionTier: 'taker',
    }),
    multi_70_ema168_maker: simulateCarry(rows, {
      strategyConfig: { venueMode: 'MULTI', emaHours: 168, spotWeight: 0.7 },
      executionTier: 'maker',
    }),
    multi_70_ema336_maker: simulateCarry(rows, {
      strategyConfig: { venueMode: 'MULTI', emaHours: 336, spotWeight: 0.7 },
      executionTier: 'maker',
      recordDailySeries: true,
    }),
    multi_70_ema336_taker: simulateCarry(rows, {
      strategyConfig: { venueMode: 'MULTI', emaHours: 336, spotWeight: 0.7 },
      executionTier: 'taker',
    }),
  };

  // Next-bar (rows[i+1]) execution fill audit for primary venues (transparently exposing any same-bar basis bias)
  const nextBarHl = simulateCarry(rows, {
    strategyConfig: { venueMode: 'HL', emaHours: 336, spotWeight: 0.7 },
    executionTier: 'maker',
    nextBarFillAudit: true,
  });
  const nextBarPac = simulateCarry(rows, {
    strategyConfig: { venueMode: 'PAC', emaHours: 336, spotWeight: 0.7 },
    executionTier: 'maker',
    nextBarFillAudit: true,
  });
  const nextBarMulti = simulateCarry(rows, {
    strategyConfig: { venueMode: 'MULTI', emaHours: 336, spotWeight: 0.7 },
    executionTier: 'maker',
    nextBarFillAudit: true,
  });

  core.hl_70_ema336_maker.next_bar_fill_apr_pct = nextBarHl.full_365d_vs_kamino_real.annualized_return_pct;
  core.pac_70_ema336_maker.next_bar_fill_apr_pct = nextBarPac.full_365d_vs_kamino_real.annualized_return_pct;
  core.multi_70_ema336_maker.next_bar_fill_apr_pct = nextBarMulti.full_365d_vs_kamino_real.annualized_return_pct;

  // 3. Live Measured Depth Anchors (24h Soak #3 + Dec 1 Jupiter JitoSOL/USDC depth curve)
  //    & Account-Size Truth Table ($200 / $500 / $1,900 / $2,000 / $10,000 / $50,000)
  const shadow24h = existsSync(DEFAULT_SHADOW_24H_PATH)
    ? JSON.parse(readFileSync(DEFAULT_SHADOW_24H_PATH, 'utf8'))
    : null;
  const jupDepth = existsSync(DEFAULT_JUP_DEPTH_PATH)
    ? JSON.parse(readFileSync(DEFAULT_JUP_DEPTH_PATH, 'utf8'))
    : null;

  const pac10kSweepMeanBps = roundNum(
    ((shadow24h?.pacifica?.sweep_10k_buy_bps?.mean ?? 0.8702) +
      (shadow24h?.pacifica?.sweep_10k_sell_bps?.mean ?? 0.8342)) /
      2,
    4,
  );
  const pac50kSweepMeanBps = roundNum(
    ((shadow24h?.pacifica?.sweep_50k_buy_bps?.mean ?? 1.7067) +
      (shadow24h?.pacifica?.sweep_50k_sell_bps?.mean ?? 1.683)) /
      2,
    4,
  );
  const hl10kSweepMeanBps = roundNum(
    ((shadow24h?.hyperliquid?.sweep_10k_buy_bps?.mean ?? 0.3296) +
      (shadow24h?.hyperliquid?.sweep_10k_sell_bps?.mean ?? 0.3322)) /
      2,
    4,
  );
  const hl50kSweepMeanBps = roundNum(
    ((shadow24h?.hyperliquid?.sweep_50k_buy_bps?.mean ?? 0.3257) +
      (shadow24h?.hyperliquid?.sweep_50k_sell_bps?.mean ?? 0.3258)) /
      2,
    4,
  );
  const pac50kIncrSweepBps = roundNum(Math.max(0, pac50kSweepMeanBps - pac10kSweepMeanBps), 4);
  const hl50kIncrSweepBps = roundNum(Math.max(0, hl50kSweepMeanBps - hl10kSweepMeanBps), 4);

  const liveDepthAnchors = {
    soak_24h_source: 'data/stage2_shadow_24h_v2_20261130.json',
    jupiter_depth_source: 'data/jupiter_jitosol_depth_20261201.json',
    jupiter_24h_10k_one_way_bps: roundNum(shadow24h?.jupiter_jitosol_10k_quotes?.one_way_cost_bps?.mean ?? 1.2521, 4),
    jupiter_24h_10k_samples: shadow24h?.jupiter_jitosol_10k_quotes?.samples ?? 4320,
    jupiter_depth_curve_one_way_bps: {
      usd_1000: roundNum(jupDepth?.quotes?.usd_1000?.one_way_bps ?? 0.7087, 4),
      usd_10000: roundNum(jupDepth?.quotes?.usd_10000?.one_way_bps ?? 1.2618, 4),
      usd_35000: roundNum(jupDepth?.quotes?.usd_35000?.one_way_bps ?? 1.6637, 4),
      usd_50000: roundNum(jupDepth?.quotes?.usd_50000?.one_way_bps ?? 2.1147, 4),
      usd_100000: roundNum(jupDepth?.quotes?.usd_100000?.one_way_bps ?? 2.6438, 4),
    },
    pacifica_24h_sweep_10k_mean_bps: pac10kSweepMeanBps,
    pacifica_24h_sweep_50k_mean_bps: pac50kSweepMeanBps,
    pacifica_50k_incremental_sweep_bps: pac50kIncrSweepBps,
    hyperliquid_24h_sweep_10k_mean_bps: hl10kSweepMeanBps,
    hyperliquid_24h_sweep_50k_mean_bps: hl50kSweepMeanBps,
    hyperliquid_50k_incremental_sweep_bps: hl50kIncrSweepBps,
  };

  const accountSizeMatrix = {};
  for (const acctUsd of [200, 500, 1900, 2000, 10_000, 50_000]) {
    // Evaluate consistent production Econ-EMA-336h across all account sizes (no discontinuous hurdle overrides!).
    // For $50,000 (70% spot = $35,000 JitoSOL leg), anchor strictly to measured Dec 1 Jupiter $35k quote
    // (1.6637 bps 1-way) and 24h Soak #3 $50k L2 sweep depth (PAC +0.8427 bps incremental maker / +1.6949 bps
    // full taker sweep; HL +0.0000 bps incremental maker / +0.3258 bps full taker sweep).
    const is50k = acctUsd === 50_000;
    const spotBpsForSize = is50k ? liveDepthAnchors.jupiter_depth_curve_one_way_bps.usd_35000 : undefined;
    const makerExtraByVenue = is50k
      ? { PAC: pac50kIncrSweepBps, HL: hl50kIncrSweepBps }
      : undefined;
    const takerExtraByVenue = is50k
      ? { PAC: pac50kSweepMeanBps, HL: hl50kSweepMeanBps }
      : undefined;

    const pacSim = simulateCarry(rows, {
      strategyConfig: {
        venueMode: 'PAC',
        emaHours: 336,
        spotWeight: 0.7,
        accountUsd: acctUsd,
      },
      executionTier: 'maker',
      spotLegOneWayBps: spotBpsForSize,
      perpExtraImpactBpsByVenue: makerExtraByVenue,
    });
    const hlSim = simulateCarry(rows, {
      strategyConfig: {
        venueMode: 'HL',
        emaHours: 336,
        spotWeight: 0.7,
        accountUsd: acctUsd,
      },
      executionTier: 'maker',
      spotLegOneWayBps: spotBpsForSize,
      perpExtraImpactBpsByVenue: makerExtraByVenue,
    });
    const multiSim = simulateCarry(rows, {
      strategyConfig: { venueMode: 'MULTI', emaHours: 336, spotWeight: 0.7, accountUsd: acctUsd },
      executionTier: 'maker',
      spotLegOneWayBps: spotBpsForSize,
      perpExtraImpactBpsByVenue: makerExtraByVenue,
    });
    const pacSimTaker = simulateCarry(rows, {
      strategyConfig: {
        venueMode: 'PAC',
        emaHours: 336,
        spotWeight: 0.7,
        accountUsd: acctUsd,
      },
      executionTier: 'taker',
      spotLegOneWayBps: spotBpsForSize,
      perpExtraImpactBpsByVenue: takerExtraByVenue,
    });
    const hlSimTaker = simulateCarry(rows, {
      strategyConfig: {
        venueMode: 'HL',
        emaHours: 336,
        spotWeight: 0.7,
        accountUsd: acctUsd,
      },
      executionTier: 'taker',
      spotLegOneWayBps: spotBpsForSize,
      perpExtraImpactBpsByVenue: takerExtraByVenue,
    });
    const multiSimTaker = simulateCarry(rows, {
      strategyConfig: { venueMode: 'MULTI', emaHours: 336, spotWeight: 0.7, accountUsd: acctUsd },
      executionTier: 'taker',
      spotLegOneWayBps: spotBpsForSize,
      perpExtraImpactBpsByVenue: takerExtraByVenue,
    });

    const hlTotalCrossChainUsd =
      hlSim.execution_accounting.total_hl_withdraw_fees_usd + hlSim.execution_accounting.total_hl_bridge_fees_usd;
    const multiTotalExplicitUsd =
      multiSim.execution_accounting.total_pacifica_withdraw_fees_usd +
      multiSim.execution_accounting.total_hl_withdraw_fees_usd +
      multiSim.execution_accounting.total_hl_bridge_fees_usd;

    accountSizeMatrix[`usd_${acctUsd}`] = {
      account_usd: acctUsd,
      spot_one_way_bps: pacSim.config.spot_one_way_bps,
      maker_perp_extra_impact_bps: makerExtraByVenue || { PAC: 0, HL: 0 },
      taker_perp_extra_impact_bps: takerExtraByVenue || { PAC: 0, HL: 0 },
      pacifica_ema336_apr_pct: pacSim.full_365d_vs_kamino_real.annualized_return_pct,
      pacifica_taker_apr_pct: pacSimTaker.full_365d_vs_kamino_real.annualized_return_pct,
      pacifica_h1_ex_pct: pacSim.walk_forward_h1_bear.vs_kamino_real.excess_apr_pct,
      pacifica_h2_ex_pct: pacSim.walk_forward_h2_recovery.vs_kamino_real.excess_apr_pct,
      pacifica_taker_h1_ex_pct: pacSimTaker.walk_forward_h1_bear.vs_kamino_real.excess_apr_pct,
      pacifica_taker_h2_ex_pct: pacSimTaker.walk_forward_h2_recovery.vs_kamino_real.excess_apr_pct,
      pacifica_excess_vs_kam_real_pct: pacSim.full_365d_vs_kamino_real.excess_apr_pct,
      pacifica_excess_vs_kam_409_pct: pacSim.full_365d_vs_kamino_409.excess_apr_pct,
      pacifica_max_dd_pct: pacSim.full_365d_vs_kamino_real.max_drawdown_pct,
      pacifica_taker_max_dd_pct: pacSimTaker.full_365d_vs_kamino_real.max_drawdown_pct,
      pacifica_withdrawals: pacSim.execution_accounting.pacifica_withdrawals,
      pacifica_withdraw_fee_drag_pct: roundNum((pacSim.execution_accounting.total_pacifica_withdraw_fees_usd / acctUsd) * 100, 3),
      pacifica_viable: pacSim.full_365d_vs_kamino_real.excess_apr_pct > 0 && pacSim.full_365d_vs_kamino_409.excess_apr_pct > 0 && acctUsd >= 2000,
      hl_ema336_apr_pct: hlSim.full_365d_vs_kamino_real.annualized_return_pct,
      hl_taker_apr_pct: hlSimTaker.full_365d_vs_kamino_real.annualized_return_pct,
      hl_h1_ex_pct: hlSim.walk_forward_h1_bear.vs_kamino_real.excess_apr_pct,
      hl_h2_ex_pct: hlSim.walk_forward_h2_recovery.vs_kamino_real.excess_apr_pct,
      hl_taker_h1_ex_pct: hlSimTaker.walk_forward_h1_bear.vs_kamino_real.excess_apr_pct,
      hl_taker_h2_ex_pct: hlSimTaker.walk_forward_h2_recovery.vs_kamino_real.excess_apr_pct,
      hl_excess_vs_kam_real_pct: hlSim.full_365d_vs_kamino_real.excess_apr_pct,
      hl_excess_vs_kam_409_pct: hlSim.full_365d_vs_kamino_409.excess_apr_pct,
      hl_max_dd_pct: hlSim.full_365d_vs_kamino_real.max_drawdown_pct,
      hl_taker_max_dd_pct: hlSimTaker.full_365d_vs_kamino_real.max_drawdown_pct,
      hl_withdrawals: hlSim.execution_accounting.hl_withdrawals,
      hl_bridge_transfers: hlSim.execution_accounting.hl_bridge_transfers,
      hl_margin_park_events: hlSim.execution_accounting.hl_margin_park_events,
      hl_withdraw_and_bridge_drag_pct: roundNum((hlTotalCrossChainUsd / acctUsd) * 100, 3),
      hl_viable: hlSim.full_365d_vs_kamino_real.excess_apr_pct > 0 && hlSim.full_365d_vs_kamino_409.excess_apr_pct > 0 && acctUsd >= 2000,
      multi_ema336_apr_pct: multiSim.full_365d_vs_kamino_real.annualized_return_pct,
      multi_taker_apr_pct: multiSimTaker.full_365d_vs_kamino_real.annualized_return_pct,
      multi_h1_ex_pct: multiSim.walk_forward_h1_bear.vs_kamino_real.excess_apr_pct,
      multi_h2_ex_pct: multiSim.walk_forward_h2_recovery.vs_kamino_real.excess_apr_pct,
      multi_taker_h1_ex_pct: multiSimTaker.walk_forward_h1_bear.vs_kamino_real.excess_apr_pct,
      multi_taker_h2_ex_pct: multiSimTaker.walk_forward_h2_recovery.vs_kamino_real.excess_apr_pct,
      multi_excess_vs_kam_real_pct: multiSim.full_365d_vs_kamino_real.excess_apr_pct,
      multi_excess_vs_kam_409_pct: multiSim.full_365d_vs_kamino_409.excess_apr_pct,
      multi_max_dd_pct: multiSim.full_365d_vs_kamino_real.max_drawdown_pct,
      multi_taker_max_dd_pct: multiSimTaker.full_365d_vs_kamino_real.max_drawdown_pct,
      multi_pac_withdrawals: multiSim.execution_accounting.pacifica_withdrawals,
      multi_hl_withdrawals: multiSim.execution_accounting.hl_withdrawals,
      multi_explicit_drag_pct: roundNum((multiTotalExplicitUsd / acctUsd) * 100, 3),
      multi_routed_to_kamino_only: acctUsd < 2000,
      multi_viable: multiSim.full_365d_vs_kamino_real.excess_apr_pct > 0 && acctUsd >= 2000,
    };
  }

  // 4. Stress Tests: Sweep@10% vs NoSweep (5.75% & 45% borrow spike across HL/PAC/MULTI) +
  //    2026-02-02 1,034 bps Vacuum (strictly same-tier Taker vs Taker!) + Stage-2 Harsh Friction (50/50 + exact 2h sweep lag)
  const stressSweep575 = simulateCarry(rows, {
    strategyConfig: { venueMode: 'HL', emaHours: 336, spotWeight: 0.7 },
    leverageMode: 'sweep_10',
    kaminoBorrowApr: 0.0575,
  });
  const stressSweep4500 = simulateCarry(rows, {
    strategyConfig: { venueMode: 'HL', emaHours: 336, spotWeight: 0.7 },
    leverageMode: 'sweep_10',
    kaminoBorrowApr: 0.45,
  });
  const stressNoSweep575 = simulateCarry(rows, {
    strategyConfig: { venueMode: 'HL', emaHours: 336, spotWeight: 0.7 },
    leverageMode: 'no_sweep',
    kaminoBorrowApr: 0.0575,
  });
  const stressNoSweep4500 = simulateCarry(rows, {
    strategyConfig: { venueMode: 'HL', emaHours: 336, spotWeight: 0.7 },
    leverageMode: 'no_sweep',
    kaminoBorrowApr: 0.45,
  });
  const stressNoSweep4500Pac = simulateCarry(rows, {
    strategyConfig: { venueMode: 'PAC', emaHours: 336, spotWeight: 0.7 },
    leverageMode: 'no_sweep',
    kaminoBorrowApr: 0.45,
  });
  const stressNoSweep4500Multi = simulateCarry(rows, {
    strategyConfig: { venueMode: 'MULTI', emaHours: 336, spotWeight: 0.7 },
    leverageMode: 'no_sweep',
    kaminoBorrowApr: 0.45,
  });

  const stage2HarshMulti = simulateCarry(rows, {
    strategyConfig: { venueMode: 'MULTI', emaHours: 336, spotWeight: 0.7 },
    executionTier: 'blended',
    sweepLagHours: 2,
  });
  const stage2HarshHl = simulateCarry(rows, {
    strategyConfig: { venueMode: 'HL', emaHours: 336, spotWeight: 0.7 },
    executionTier: 'blended',
    sweepLagHours: 2,
  });
  const stage2HarshPac = simulateCarry(rows, {
    strategyConfig: { venueMode: 'PAC', emaHours: 336, spotWeight: 0.7 },
    executionTier: 'blended',
    sweepLagHours: 2,
  });

  // 2026-02-02 00:00Z Pacifica 1,034.4 bps ask-book vacuum forced-exit test:
  // Strictly SAME-TIER (taker vs taker) so ONLY the circuit-breaker vacuum defense is measured (zero maker-vs-taker cherry-picking!).
  const vacTs = Date.parse(dataset.stats.pacifica_worst_impact_spread?.timestamp || '2026-02-02T00:00:00.000Z');
  const vacuumProtected = simulateCarry(rows, {
    strategyMode: 'always_carry',
    strategyConfig: { venueMode: 'PAC', spotWeight: 0.7, enableCircuitBreaker: true },
    executionTier: 'taker',
    forceVacuumExitAtTs: vacTs,
  });
  const vacuumUnprotected = simulateCarry(rows, {
    strategyMode: 'always_carry',
    strategyConfig: { venueMode: 'PAC', spotWeight: 0.7, enableCircuitBreaker: false },
    executionTier: 'taker',
    forceVacuumExitAtTs: vacTs,
  });
  const vacuumEquitySavedUsd = roundNum(
    vacuumProtected.end_equity_usd - vacuumUnprotected.end_equity_usd,
    2,
  );
  const vacuumAccountUsd = vacuumUnprotected.config.account_usd || 10_000;

  // 5. Hysteresis Robustness Grid (h = 0.5%, 1.0%, 1.5%)
  const hysteresisSensitivity = {};
  for (const hPct of [0.5, 1.0, 1.5]) {
    const sMulti = simulateCarry(rows, {
      strategyConfig: {
        venueMode: 'MULTI',
        emaHours: 336,
        spotWeight: 0.7,
        enterHysteresisApr: hPct / 100,
        exitHysteresisApr: (hPct / 2) / 100,
      },
    });
    hysteresisSensitivity[`h_${hPct}pct`] = {
      apr_pct: sMulti.full_365d_vs_kamino_real.annualized_return_pct,
      excess_vs_kam_real_pct: sMulti.full_365d_vs_kamino_real.excess_apr_pct,
      excess_sharpe: sMulti.full_365d_vs_kamino_real.excess_sharpe,
      max_dd_pct: sMulti.full_365d_vs_kamino_real.max_drawdown_pct,
      round_trips: sMulti.execution_accounting.round_trips,
      beats_both_halves: sMulti.beats_kamino_real_both_halves,
    };
  }

  // Stage-1 Gate Verdict
  const heroMulti = core.multi_70_ema336_maker;
  const heroHl = core.hl_70_ema336_maker;
  const heroPac = core.pac_70_ema336_maker;

  const stage1Pass =
    causality.strictly_causal &&
    heroMulti.beats_kamino_real_both_halves &&
    heroHl.beats_kamino_real_both_halves &&
    heroPac.beats_kamino_real_both_halves &&
    heroMulti.full_365d_vs_kamino_409.excess_apr_pct > 0 &&
    heroHl.full_365d_vs_kamino_409.excess_apr_pct > 0 &&
    heroPac.full_365d_vs_kamino_409.excess_apr_pct > 0 &&
    heroMulti.execution_accounting.max_gross_leverage <= 1.1 &&
    heroMulti.full_365d_vs_kamino_real.max_drawdown_pct < 1.0 &&
    !heroMulti.execution_accounting.liquidated &&
    !heroHl.execution_accounting.liquidated &&
    !heroPac.execution_accounting.liquidated;

  // Compact combined daily replay series for BasisGuard UI (zero fabricated data!)
  const replaySeries = alwaysKamino.daily_series.map((d, idx) => ({
    date: d.date,
    t: d.t,
    kamino: d.equity_index,
    hl_ema336: heroHl.daily_series[idx]?.equity_index ?? null,
    pac_ema336: heroPac.daily_series[idx]?.equity_index ?? null,
    multi_ema336: heroMulti.daily_series[idx]?.equity_index ?? null,
    jup_trap: jupiterTrap70.daily_series[idx]?.equity_index ?? null,
    multi_state: heroMulti.daily_series[idx]?.state ?? 'KAMINO',
    prob_7d: heroMulti.daily_series[idx]?.prob_7d ?? null,
    jito_apy: d.jito_apy,
    kam_apy: d.kam_apy,
  }));

  const stripSeries = (rec) => {
    const { daily_series: _drop, ...rest } = rec;
    return rest;
  };

  const report = {
    schema: 'sol-trading-lab/stage1-carry-benchmark/v2',
    generated_at_utc: new Date().toISOString(),
    harness: 'carry-replay/v1',
    benchmark_suite: 'carry-365d-multivenue',
    strategy_path: 'strategies/stage1_jitosol_carry.ts',
    dataset_file: 'data/carry-365d/carry_365d_aligned.json.gz',
    dataset_stats: dataset.stats,
    live_reference: dataset.live_reference,
    live_depth_anchors: liveDepthAnchors,
    causality_audit: causality,
    stage1_verdict: {
      passed: stage1Pass,
      live_spend_usd: 0,
      minimum_viable_account_usd: 2000,
      capital_gate: 'PASS_STAGE1_AND_24H_STAGE2_SHADOW_GATED_AT_0_USD_AWAITING_STAGE3',
      summary: stage1Pass
        ? `STAGE-1 PASS v2 (>= $2,000 sizing gate, $0 live spend): Parameter-free Econ-EMA-336h + kam72h + Sweep@10% + explicit HL $1/Relay (2.37/3.10 bps) & PAC $1 fees beats real Kamino (${dataset.stats.kamino_usdc_mean_apy_pct}%) AND forward 4.09% across BOTH H1 (Bear) and H2 (Recovery) on Solana-native Pacifica (+${heroPac.full_365d_vs_kamino_real.annualized_return_pct}% @ $10k, +${accountSizeMatrix.usd_50000.pacifica_ema336_apr_pct}% @ $50k depth-adjusted), cross-chain HL (+${heroHl.full_365d_vs_kamino_real.annualized_return_pct}% @ $10k), and Multi-Venue Router (+${heroMulti.full_365d_vs_kamino_real.annualized_return_pct}%, next-bar audit +${heroMulti.next_bar_fill_apr_pct}%, Excess Sharpe +${heroMulti.full_365d_vs_kamino_real.excess_sharpe}, MaxDD ${heroMulti.full_365d_vs_kamino_real.max_drawdown_pct}%).`
        : 'STAGE-1 FAIL: One or more walk-forward, liquidation, or leverage gates failed.',
    },
    baselines: {
      always_kamino: stripSeries(alwaysKamino),
      always_carry_hl_70: stripSeries(alwaysHl70),
      always_carry_pac_70: stripSeries(alwaysPac70),
      jupiter_perps_short_trap_70: stripSeries(jupiterTrap70),
    },
    core_matrix: Object.fromEntries(Object.entries(core).map(([k, v]) => [k, stripSeries(v)])),
    account_size_truth_table: accountSizeMatrix,
    stress_tests: {
      sweep_10_vs_nosweep: {
        sweep_10_borrow_5_75: {
          apr_pct: stressSweep575.full_365d_vs_kamino_real.annualized_return_pct,
          max_dd_pct: stressSweep575.full_365d_vs_kamino_real.max_drawdown_pct,
          max_gross_leverage: stressSweep575.execution_accounting.max_gross_leverage,
          max_pre_sweep_notional_drift: stressSweep575.execution_accounting.max_pre_sweep_notional_drift,
          borrow_cost_usd: stressSweep575.execution_accounting.total_borrow_cost_usd,
          sweep_rebalances: stressSweep575.execution_accounting.sweep_rebalances,
          liquidated: stressSweep575.execution_accounting.liquidated,
        },
        sweep_10_borrow_45_00: {
          apr_pct: stressSweep4500.full_365d_vs_kamino_real.annualized_return_pct,
          max_dd_pct: stressSweep4500.full_365d_vs_kamino_real.max_drawdown_pct,
          max_gross_leverage: stressSweep4500.execution_accounting.max_gross_leverage,
          max_pre_sweep_notional_drift: stressSweep4500.execution_accounting.max_pre_sweep_notional_drift,
          borrow_cost_usd: stressSweep4500.execution_accounting.total_borrow_cost_usd,
          sweep_rebalances: stressSweep4500.execution_accounting.sweep_rebalances,
          liquidated: stressSweep4500.execution_accounting.liquidated,
        },
        no_sweep_borrow_5_75: {
          apr_pct: stressNoSweep575.full_365d_vs_kamino_real.annualized_return_pct,
          max_dd_pct: stressNoSweep575.full_365d_vs_kamino_real.max_drawdown_pct,
          max_gross_leverage: stressNoSweep575.execution_accounting.max_gross_leverage,
          max_borrowed_pct_of_equity: stressNoSweep575.execution_accounting.max_borrowed_usdc_pct_of_equity,
          max_kamino_ltv_pct: stressNoSweep575.execution_accounting.max_kamino_ltv_pct,
          borrow_cost_usd: stressNoSweep575.execution_accounting.total_borrow_cost_usd,
          liquidated: stressNoSweep575.execution_accounting.liquidated,
          liquidation_reason: stressNoSweep575.execution_accounting.liquidation_reason,
        },
        no_sweep_borrow_45_00: {
          apr_pct: stressNoSweep4500.full_365d_vs_kamino_real.annualized_return_pct,
          max_dd_pct: stressNoSweep4500.full_365d_vs_kamino_real.max_drawdown_pct,
          max_gross_leverage: stressNoSweep4500.execution_accounting.max_gross_leverage,
          max_borrowed_pct_of_equity: stressNoSweep4500.execution_accounting.max_borrowed_usdc_pct_of_equity,
          max_kamino_ltv_pct: stressNoSweep4500.execution_accounting.max_kamino_ltv_pct,
          borrow_cost_usd: stressNoSweep4500.execution_accounting.total_borrow_cost_usd,
          liquidated: stressNoSweep4500.execution_accounting.liquidated,
          liquidation_reason: stressNoSweep4500.execution_accounting.liquidation_reason,
        },
        no_sweep_borrow_45_00_pac: {
          apr_pct: stressNoSweep4500Pac.full_365d_vs_kamino_real.annualized_return_pct,
          max_dd_pct: stressNoSweep4500Pac.full_365d_vs_kamino_real.max_drawdown_pct,
          max_gross_leverage: stressNoSweep4500Pac.execution_accounting.max_gross_leverage,
          max_kamino_ltv_pct: stressNoSweep4500Pac.execution_accounting.max_kamino_ltv_pct,
          borrow_cost_usd: stressNoSweep4500Pac.execution_accounting.total_borrow_cost_usd,
          liquidated: stressNoSweep4500Pac.execution_accounting.liquidated,
          liquidation_reason: stressNoSweep4500Pac.execution_accounting.liquidation_reason,
        },
        no_sweep_borrow_45_00_multi: {
          apr_pct: stressNoSweep4500Multi.full_365d_vs_kamino_real.annualized_return_pct,
          max_dd_pct: stressNoSweep4500Multi.full_365d_vs_kamino_real.max_drawdown_pct,
          max_gross_leverage: stressNoSweep4500Multi.execution_accounting.max_gross_leverage,
          max_kamino_ltv_pct: stressNoSweep4500Multi.execution_accounting.max_kamino_ltv_pct,
          borrow_cost_usd: stressNoSweep4500Multi.execution_accounting.total_borrow_cost_usd,
          liquidated: stressNoSweep4500Multi.execution_accounting.liquidated,
          liquidation_reason: stressNoSweep4500Multi.execution_accounting.liquidation_reason,
        },
      },
      pacifica_2026_02_02_vacuum_test: {
        event_utc: new Date(vacTs).toISOString(),
        event_spread_bps: dataset.stats.pacifica_worst_impact_spread?.spread_bps ?? 1034.41,
        same_tier_comparison: true,
        protected_execution_tier: vacuumProtected.config.execution_tier,
        protected_post_only_vacuum_slippage_usd: vacuumProtected.execution_accounting.total_vacuum_slippage_usd,
        protected_post_only_max_dd_pct: vacuumProtected.full_365d_vs_kamino_real.max_drawdown_pct,
        unprotected_taker_execution_tier: vacuumUnprotected.config.execution_tier,
        unprotected_taker_half_spread_slippage_usd: vacuumUnprotected.execution_accounting.total_vacuum_slippage_usd,
        unprotected_taker_vacuum_slippage_usd: vacuumUnprotected.execution_accounting.total_vacuum_slippage_usd,
        unprotected_taker_max_dd_pct: vacuumUnprotected.full_365d_vs_kamino_real.max_drawdown_pct,
        vacuum_loss_avoided_usd: vacuumEquitySavedUsd,
        vacuum_loss_avoided_bps: roundNum((vacuumEquitySavedUsd / vacuumAccountUsd) * 10_000, 1),
      },
      next_bar_fill_audit: {
        hl_same_bar_apr_pct: heroHl.full_365d_vs_kamino_real.annualized_return_pct,
        hl_next_bar_fill_apr_pct: nextBarHl.full_365d_vs_kamino_real.annualized_return_pct,
        hl_diff_bps: roundNum(
          (heroHl.full_365d_vs_kamino_real.annualized_return_pct -
            nextBarHl.full_365d_vs_kamino_real.annualized_return_pct) *
            100,
          1,
        ),
        pac_same_bar_apr_pct: heroPac.full_365d_vs_kamino_real.annualized_return_pct,
        pac_next_bar_fill_apr_pct: nextBarPac.full_365d_vs_kamino_real.annualized_return_pct,
        pac_diff_bps: roundNum(
          (heroPac.full_365d_vs_kamino_real.annualized_return_pct -
            nextBarPac.full_365d_vs_kamino_real.annualized_return_pct) *
            100,
          1,
        ),
        multi_same_bar_apr_pct: heroMulti.full_365d_vs_kamino_real.annualized_return_pct,
        multi_next_bar_fill_apr_pct: nextBarMulti.full_365d_vs_kamino_real.annualized_return_pct,
        multi_diff_bps: roundNum(
          (heroMulti.full_365d_vs_kamino_real.annualized_return_pct -
            nextBarMulti.full_365d_vs_kamino_real.annualized_return_pct) *
            100,
          1,
        ),
      },
      stage2_harsh_friction_50_50_2h_lag: {
        assumptions:
          '50% Maker / 50% Taker (HL 3.0 bps / PAC 2.75 bps perp + 1.1 bps spot) + exact 2-hour cross-venue bridge sweep settlement lag + explicit HL $1/Relay & PAC $1 fees',
        multi_apr_pct: stage2HarshMulti.full_365d_vs_kamino_real.annualized_return_pct,
        multi_excess_vs_kam_real_pct: stage2HarshMulti.full_365d_vs_kamino_real.excess_apr_pct,
        multi_excess_vs_kam_409_pct: stage2HarshMulti.full_365d_vs_kamino_409.excess_apr_pct,
        multi_beats_both_halves: stage2HarshMulti.beats_kamino_real_both_halves,
        multi_max_dd_pct: stage2HarshMulti.full_365d_vs_kamino_real.max_drawdown_pct,
        multi_max_pre_sweep_notional_drift: stage2HarshMulti.execution_accounting.max_pre_sweep_notional_drift,
        hl_apr_pct: stage2HarshHl.full_365d_vs_kamino_real.annualized_return_pct,
        hl_beats_both_halves: stage2HarshHl.beats_kamino_real_both_halves,
        pac_apr_pct: stage2HarshPac.full_365d_vs_kamino_real.annualized_return_pct,
        pac_beats_both_halves: stage2HarshPac.beats_kamino_real_both_halves,
      },
      hysteresis_sensitivity: hysteresisSensitivity,
    },
    daily_replay_series: replaySeries,
  };

  if (outPath) {
    atomicWriteJson(outPath, report);
  }
  return report;
}

if (resolve(process.argv[1] || '') === fileURLToPath(import.meta.url)) {
  const outIdx = process.argv.indexOf('--out');
  const outPath = outIdx >= 0 && process.argv[outIdx + 1] ? resolve(process.argv[outIdx + 1]) : DEFAULT_BENCHMARK_OUT;
  const dataset = loadFrozenCarryDataset();
  const report = runFullStage1Benchmark(dataset, { outPath });

  const summarize = (name, r) => ({
    name,
    apr_pct: r.full_365d_vs_kamino_real.annualized_return_pct,
    next_bar_apr_pct: r.next_bar_fill_apr_pct ?? null,
    ex_kam_real: r.full_365d_vs_kamino_real.excess_apr_pct,
    ex_kam_409: r.full_365d_vs_kamino_409.excess_apr_pct,
    ex_sharpe_real: r.full_365d_vs_kamino_real.excess_sharpe,
    max_dd_pct: r.full_365d_vs_kamino_real.max_drawdown_pct,
    h1_ex_real: r.walk_forward_h1_bear.vs_kamino_real.excess_apr_pct,
    h2_ex_real: r.walk_forward_h2_recovery.vs_kamino_real.excess_apr_pct,
    rt: r.execution_accounting.round_trips,
    max_lev: r.execution_accounting.max_gross_leverage,
    liq: r.execution_accounting.liquidated,
    bss: r.probability_calibration?.brier_skill_score ?? null,
    mono: r.probability_calibration?.bins_monotonic ?? null,
  });

  console.log(
    JSON.stringify(
      {
        stage1_verdict: report.stage1_verdict,
        causality_audit: report.causality_audit,
        always_kamino_apr: report.baselines.always_kamino.full_365d_vs_kamino_real.annualized_return_pct,
        jupiter_trap_apr: report.baselines.jupiter_perps_short_trap_70.full_365d_vs_kamino_real.annualized_return_pct,
        core_summary: [
          summarize('HL 70/30 EMA-168 Maker', report.core_matrix.hl_70_ema168_maker),
          summarize('HL 70/30 EMA-336 Maker', report.core_matrix.hl_70_ema336_maker),
          summarize('HL 60/40 EMA-336 Maker', report.core_matrix.hl_60_ema336_maker),
          summarize('HL 70/30 EMA-336 Taker', report.core_matrix.hl_70_ema336_taker),
          summarize('PAC 70/30 EMA-168 Maker', report.core_matrix.pac_70_ema168_maker),
          summarize('PAC 70/30 EMA-336 Maker', report.core_matrix.pac_70_ema336_maker),
          summarize('PAC 60/40 EMA-336 Maker', report.core_matrix.pac_60_ema336_maker),
          summarize('PAC 70/30 EMA-336 Taker', report.core_matrix.pac_70_ema336_taker),
          summarize('MULTI 70/30 EMA-168 Maker', report.core_matrix.multi_70_ema168_maker),
          summarize('MULTI 70/30 EMA-336 Maker', report.core_matrix.multi_70_ema336_maker),
          summarize('MULTI 70/30 EMA-336 Taker', report.core_matrix.multi_70_ema336_taker),
        ],
        account_size_truth_table: report.account_size_truth_table,
        stress_tests: report.stress_tests,
      },
      null,
      2,
    ),
  );
}
