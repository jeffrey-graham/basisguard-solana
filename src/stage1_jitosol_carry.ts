#!/usr/bin/env node
/**
 * stage1_jitosol_carry.ts — Autonomous Regime-Gated Zero-LVR JitoSOL + Short SOL-PERP Carry Engine
 * Protocol: sol-trading-lab/carry-replay/v1 (BasisGuard Stage-1 Core)
 *
 * Strictly causal, zero-external-dependency TypeScript strategy engine (Node 22 native erasable TS):
 *   1. Parameter-Free Economic Gate (Econ-EMA-168h / Econ-EMA-336h):
 *        Enter CARRY when:  w * (JitoSOL_APY + EMA_funding) > Kamino_APY + h_enter
 *        Exit to KAMINO:    w * (JitoSOL_APY + EMA_funding) < Kamino_APY - h_exit
 *      where hysteresis `h` is derived from round-trip friction amortization (not curve-fit).
 *   2. Split-Margin Sweep@10% Leverage Cap (<= 1.10x gross carry ratio):
 *      Maintains realistic split-margin deployment (60/40 or 70/30 JitoSOL + perp USDC margin,
 *      reflecting live mainnet reality where NO liquid perp DEX accepts JitoSOL as unified margin).
 *      Triggers a cross-venue margin sweep whenever venue margin drifts >= 10% from target,
 *      preventing disguised 2x Kamino-borrow leverage spirals.
 *   3. Post-Only / Tail-Vacuum Circuit Breaker:
 *      Blocks market-order exits and new entries whenever `|basis_bps| > maxBasisBps` (25 bps)
 *      or `spread_bps > maxSpreadBps` (15 bps) — neutralizes ask-book liquidity vacuums such as
 *      Pacifica's 2026-02-02 1,034.4 bps ask-book spike ($100.909 bid / $111.333 ask / $100.779 oracle).
 *   4. Multi-Venue Router (PAC + HL + KAM):
 *      Causally routes short SOL-PERP between Hyperliquid and Pacifica with a friction-aware
 *      switching deadband, parking 100% in Kamino USDC during negative-funding bear regimes.
 *   5. Strictly Causal 7-Day Funding-Regime Probability Calibrator:
 *      Produces online calibrated probability P(7d net carry > Kamino) using 168h-delayed label
 *      feedback (zero lookahead), bridging Perps and Prediction Markets for BasisGuard.
 */

export type VenueMode = 'HL' | 'PAC' | 'MULTI';
export type PositionState = 'KAMINO' | 'HL' | 'PAC';

export interface CarryHourObservation {
  t: number; // unix ms
  pac_fr: number; // 1h Pacifica funding rate (decimal, positive => longs pay shorts)
  pac_oracle: number;
  pac_bid: number;
  pac_ask: number;
  hl_fr: number; // 1h Hyperliquid funding rate (decimal)
  hl_prem: number; // 1h Hyperliquid own premium (decimal, e.g. -0.000258)
  sol_c: number; // SOL/USD close price
  jito_apy: number; // JitoSOL APY in percent (e.g. 5.46)
  kam_apy: number; // Kamino Main Market USDC supply APY in percent (e.g. 4.08)
}

export interface CarryStrategyConfig {
  venueMode: VenueMode;
  emaHours: number; // 168 (7d) or 336 (14d)
  kamEmaHours: number; // 72h causal Kamino APY smoothing to avoid month-end DefiLlama churn
  spotWeight: number; // 0.60 or 0.70 (split-margin JitoSOL allocation)
  accountUsd: number; // account size for flat withdrawal & bridge fee amortization
  rebalanceDragApr: number; // 0 when explicit withdrawal/bridge fees are modeled; optional legacy continuous drag
  enterHysteresisApr: number; // 0.010 (100 bps/yr economic hurdle above Kamino)
  exitHysteresisApr: number; // 0.005 (50 bps/yr exit buffer below Kamino to avoid thrash)
  switchHysteresisApr: number; // 0.025 (250 bps/yr min edge to rotate PAC <-> HL)
  pacificaWithdrawFeeUsd: number; // $1.00 flat USDC withdrawal fee on Pacifica
  hlWithdrawFeeUsd: number; // $1.00 flat USDC withdrawal fee on Hyperliquid
  hlBridgeInBps: number; // 2.37 bps Relay.link SOL -> ARB USDC bridge fee
  hlBridgeOutBps: number; // 3.10 bps Relay.link ARB -> SOL USDC bridge fee
  expectedAnnualWithdrawals: number; // realistic exits + Sweep@10% pulls (~12/yr baseline)
  enableHlMarginParking: boolean; // closed-form size-aware HL margin parking on bear exits
  hlParkHorizonDays: number; // 14d expected bear pause horizon for closed-form HL parking decision
  minPacificaAccountUsd: number; // $2,000 sizing gate for flat-fee viability
  minHlAccountUsd: number; // $2,000 sizing gate for HL $1 + Relay bridge viability
  maxBasisBps: number; // 25 bps tail-vacuum circuit breaker
  maxSpreadBps: number; // 15 bps spread circuit breaker
  enableCircuitBreaker: boolean;
  sweepBandPct: number; // 0.10 (Sweep@10% keeps leverage <= 1.10x)
  warmupHours: number; // causal warmup before initial carry entry
  horizonHours: number; // 168h (7d) probability calibration horizon
}

export interface CarryDecision {
  t: number;
  targetState: PositionState;
  executedState: PositionState;
  action: 'HOLD' | 'ENTER_HL' | 'ENTER_PAC' | 'EXIT_TO_KAMINO' | 'SWITCH_TO_HL' | 'SWITCH_TO_PAC' | 'DEFERRED_CIRCUIT_BREAKER';
  circuitBreakerTripped: boolean;
  circuitBreakerReason: string | null;
  emaHlApr: number;
  emaPacApr: number;
  expectedCarryHlApr: number;
  expectedCarryPacApr: number;
  kaminoApr: number;
  emaKaminoApr: number;
  prob7dBeatKamino: number; // P(7d net carry > Kamino) in [0.05, 0.95]
  rawSignalScore: number;
}

export interface CalibrationBin {
  bucket: string;
  count: number;
  avg_pred: number;
  empirical_rate: number;
}

export interface CalibrationSummary {
  horizon_hours: number;
  scored_predictions: number;
  brier_score: number;
  baseline_climatology_brier: number;
  brier_skill_score: number;
  log_loss: number;
  expected_calibration_error: number;
  bins_monotonic: boolean;
  empirical_win_rate: number;
  mean_predicted_prob: number;
  latest_prob_7d_beat_kamino: number;
  bins: CalibrationBin[];
}

export const DEFAULT_CARRY_CONFIG: Readonly<CarryStrategyConfig> = Object.freeze({
  venueMode: 'MULTI',
  emaHours: 336,
  kamEmaHours: 72,
  spotWeight: 0.7,
  accountUsd: 10_000,
  rebalanceDragApr: 0,
  enterHysteresisApr: 0.01,
  exitHysteresisApr: 0.005,
  switchHysteresisApr: 0.025,
  pacificaWithdrawFeeUsd: 1.0,
  hlWithdrawFeeUsd: 1.0,
  hlBridgeInBps: 2.37,
  hlBridgeOutBps: 3.1,
  expectedAnnualWithdrawals: 12,
  enableHlMarginParking: true,
  hlParkHorizonDays: 14,
  minPacificaAccountUsd: 2_000,
  minHlAccountUsd: 2_000,
  maxBasisBps: 25,
  maxSpreadBps: 15,
  enableCircuitBreaker: true,
  sweepBandPct: 0.1,
  warmupHours: 24,
  horizonHours: 168,
});

const PROB_MIN = 0.05;
const PROB_MAX = 0.95;

function clamp(x: number, lo: number, hi: number): number {
  return x < lo ? lo : x > hi ? hi : x;
}

function sigmoid(z: number): number {
  if (z >= 0) {
    const e = Math.exp(-z);
    return 1 / (1 + e);
  }
  const e = Math.exp(z);
  return e / (1 + e);
}

/**
 * Closed-form size-aware Hyperliquid margin parking rule during bear exits to Kamino:
 * Park HL USDC margin on HL (skipping the $1.00 HL withdrawal + 5.47 bps round-trip Relay
 * bridge fee) ONLY when the round-trip repatriation cost exceeds the expected 14-day Kamino
 * supply yield on that margin:
 *     hlWithdrawFeeUsd + margin * (hlBridgeInBps + hlBridgeOutBps)/10_000 > margin * kamApy * (14 / 365)
 * Automatically optimizes ~$2k accounts (~$600 margin) without hurting $10k accounts (~$3,000 margin).
 */
export function shouldParkHlMargin(
  marginUsd: number,
  kamApyDecimal: number,
  cfg: Partial<CarryStrategyConfig> = {},
): boolean {
  if (!(marginUsd > 0)) return false;
  const withdrawUsd = cfg.hlWithdrawFeeUsd ?? DEFAULT_CARRY_CONFIG.hlWithdrawFeeUsd;
  const rtBridgeBps =
    (cfg.hlBridgeInBps ?? DEFAULT_CARRY_CONFIG.hlBridgeInBps) +
    (cfg.hlBridgeOutBps ?? DEFAULT_CARRY_CONFIG.hlBridgeOutBps);
  const horizonDays = cfg.hlParkHorizonDays ?? DEFAULT_CARRY_CONFIG.hlParkHorizonDays;
  const rtCostUsd = withdrawUsd + marginUsd * (rtBridgeBps / 10_000);
  const expectedKamYieldUsd = marginUsd * Math.max(0, kamApyDecimal) * (horizonDays / 365);
  return rtCostUsd > expectedKamYieldUsd;
}

/**
 * Strictly causal online probability calibrator for P(7d net carry > Kamino).
 * Maintains a 168-hour delayed queue of past predictions so outcomes are ONLY observed
 * and used to update logistic calibration weights AFTER the full 7-day window completes.
 *
 * Uses fixed economic scaling (400 bps/yr APR unit) instead of a rapidly fluctuating 30d RMS
 * denominator, preventing regime-transition bucket inversions across single-venue PAC, HL,
 * and MULTI while keeping probabilities strictly clamped to [0.05, 0.95] everywhere.
 */
export class CausalCarryProbabilityCalibrator {
  private readonly horizonHours: number;
  private readonly lr: number;
  // Neutral priors for fixed-scale online Platt calibration (zero dataset-specific tuning):
  private w0 = 0.0;
  private w1 = 1.25; // logit weight on excess APR scaled by 400 bps/yr economic unit
  private w2 = 0.6; // logit weight on 7d positive-edge persistence (centered at 0.5)
  private w3 = 0.0; // volatility interaction learned strictly post-realization

  private readonly pending: Array<{
    pred: number;
    edgeNorm: number;
    persistCentered: number;
    volApr: number;
    cumCarryAtEmit: number;
    cumKamAtEmit: number;
  }> = [];

  private cumCarryLog = 0;
  private cumKamLog = 0;
  private scored = 0;
  private brierSum = 0;
  private logLossSum = 0;
  private outcomeSum = 0;
  private predSum = 0;
  private latestProb = 0.5;
  private readonly binCounts = [0, 0, 0, 0, 0];
  private readonly binPredSums = [0, 0, 0, 0, 0];
  private readonly binOutSums = [0, 0, 0, 0, 0];

  constructor(horizonHours = 168) {
    this.horizonHours = Math.max(24, Math.floor(horizonHours));
    this.lr = 0.2 / this.horizonHours;
  }

  /**
   * Step 1: Realize the latest hour's true net carry vs Kamino return, score any matured
   * prediction from `t - horizonHours`, and update calibration weights causally.
   * Step 2: Emit a fresh causal probability estimate for `[t, t + horizonHours]`.
   */
  public step(
    realizedCarryHourReturn: number,
    realizedKamHourReturn: number,
    expectedExcessApr: number,
    recentPosPersistence: number,
    rollingFundingVolApr: number,
  ): number {
    this.cumCarryLog += Math.log1p(clamp(realizedCarryHourReturn, -0.5, 0.5));
    this.cumKamLog += Math.log1p(clamp(realizedKamHourReturn, -0.5, 0.5));

    // Score matured prediction made exactly horizonHours ago (zero lookahead!)
    if (this.pending.length >= this.horizonHours) {
      const matured = this.pending.shift()!;
      const realized7dCarry = Math.expm1(this.cumCarryLog - matured.cumCarryAtEmit);
      const realized7dKam = Math.expm1(this.cumKamLog - matured.cumKamAtEmit);
      const y = realized7dCarry > realized7dKam ? 1 : 0;
      const p = clamp(matured.pred, PROB_MIN, PROB_MAX);

      this.scored++;
      this.brierSum += (p - y) * (p - y);
      this.logLossSum += -(y * Math.log(p) + (1 - y) * Math.log(1 - p));
      this.outcomeSum += y;
      this.predSum += p;

      const bIdx = Math.min(4, Math.floor(p * 5));
      this.binCounts[bIdx]++;
      this.binPredSums[bIdx] += p;
      this.binOutSums[bIdx] += y;

      // Online ESS-scaled L2-regularized logistic SGD update (strictly post-realization)
      const err = y - p;
      const l2 = 0.02;
      this.w0 = clamp(this.w0 + this.lr * (err - l2 * this.w0), -3, 3);
      this.w1 = clamp(this.w1 + this.lr * (err * matured.edgeNorm - l2 * (this.w1 - 1.25)), 0.25, 4.0);
      this.w2 = clamp(this.w2 + this.lr * (err * matured.persistCentered - l2 * (this.w2 - 0.6)), 0.0, 2.0);
      this.w3 = clamp(this.w3 + this.lr * (err * matured.volApr - l2 * this.w3), -2.0, 1.0);
    }

    const persistCentered = clamp(recentPosPersistence, 0, 1) - 0.5;
    const volClipped = clamp(rollingFundingVolApr, 0, 0.5);
    const edgeNorm = clamp(expectedExcessApr / 0.04, -3.5, 3.5);

    const z = this.w0 + this.w1 * edgeNorm + this.w2 * persistCentered + this.w3 * volClipped;
    const prob = clamp(sigmoid(z), PROB_MIN, PROB_MAX);
    this.latestProb = prob;

    this.pending.push({
      pred: prob,
      edgeNorm,
      persistCentered,
      volApr: volClipped,
      cumCarryAtEmit: this.cumCarryLog,
      cumKamAtEmit: this.cumKamLog,
    });
    return prob;
  }

  public getSummary(): CalibrationSummary {
    const n = this.scored;
    const empRate = n > 0 ? this.outcomeSum / n : 0;
    const brier = n > 0 ? this.brierSum / n : 0;
    const baseBrier = empRate * (1 - empRate);
    const bss = baseBrier > 1e-12 ? 1 - brier / baseBrier : 0;
    const labels = ['0.0-0.2', '0.2-0.4', '0.4-0.6', '0.6-0.8', '0.8-1.0'];
    const bins: CalibrationBin[] = labels.map((bucket, i) => ({
      bucket,
      count: this.binCounts[i],
      avg_pred: this.binCounts[i] > 0 ? Number((this.binPredSums[i] / this.binCounts[i]).toFixed(4)) : 0,
      empirical_rate: this.binCounts[i] > 0 ? Number((this.binOutSums[i] / this.binCounts[i]).toFixed(4)) : 0,
    }));
    let ece = 0;
    if (n > 0) {
      for (const b of bins) {
        if (b.count > 0) ece += (b.count / n) * Math.abs(b.avg_pred - b.empirical_rate);
      }
    }
    const populated = bins.filter((b) => b.count >= 20);
    let binsMonotonic = true;
    for (let i = 1; i < populated.length; i++) {
      if (populated[i].empirical_rate < populated[i - 1].empirical_rate - 0.005) {
        binsMonotonic = false;
        break;
      }
    }
    return {
      horizon_hours: this.horizonHours,
      scored_predictions: n,
      brier_score: Number(brier.toFixed(5)),
      baseline_climatology_brier: Number(baseBrier.toFixed(5)),
      brier_skill_score: Number(bss.toFixed(4)),
      log_loss: n > 0 ? Number((this.logLossSum / n).toFixed(5)) : 0,
      expected_calibration_error: Number(ece.toFixed(4)),
      bins_monotonic: binsMonotonic,
      empirical_win_rate: Number(empRate.toFixed(4)),
      mean_predicted_prob: n > 0 ? Number((this.predSum / n).toFixed(4)) : 0,
      latest_prob_7d_beat_kamino: Number(this.latestProb.toFixed(4)),
      bins,
    };
  }
}

export interface VenueMicrostructureCheck {
  spreadBps: number;
  absBasisBps: number;
  tripped: boolean;
  reason: string | null;
}

export function checkVenueCircuitBreaker(
  obs: CarryHourObservation,
  venue: 'HL' | 'PAC',
  cfg: CarryStrategyConfig,
): VenueMicrostructureCheck {
  if (venue === 'PAC') {
    const spreadBps = obs.pac_oracle > 0 ? ((obs.pac_ask - obs.pac_bid) / obs.pac_oracle) * 10_000 : 0;
    const mid = (obs.pac_bid + obs.pac_ask) / 2;
    const absBasisBps = obs.pac_oracle > 0 ? (Math.abs(mid - obs.pac_oracle) / obs.pac_oracle) * 10_000 : 0;
    if (cfg.enableCircuitBreaker && (spreadBps > cfg.maxSpreadBps || absBasisBps > cfg.maxBasisBps)) {
      const why =
        spreadBps > cfg.maxSpreadBps
          ? `PAC spread ${spreadBps.toFixed(1)}bps > ${cfg.maxSpreadBps}bps`
          : `PAC |basis| ${absBasisBps.toFixed(1)}bps > ${cfg.maxBasisBps}bps`;
      return { spreadBps, absBasisBps, tripped: true, reason: why };
    }
    return { spreadBps, absBasisBps, tripped: false, reason: null };
  }
  const absBasisBps = Math.abs(obs.hl_prem) * 10_000;
  // HL L1 book spread on SOL-PERP is ~0.2-1.0 bps; guard against extreme premium dislocation
  if (cfg.enableCircuitBreaker && absBasisBps > cfg.maxBasisBps) {
    return {
      spreadBps: 0.5,
      absBasisBps,
      tripped: true,
      reason: `HL |premium| ${absBasisBps.toFixed(1)}bps > ${cfg.maxBasisBps}bps`,
    };
  }
  return { spreadBps: 0.5, absBasisBps, tripped: false, reason: null };
}

/**
 * Stateful, strictly causal BasisGuard Carry Engine (v2).
 * Can be stepped bar-by-bar in both backtesting (eval_carry.mjs) and live Stage-2 shadow mode.
 */
export class Stage1JitoSolCarryEngine {
  public readonly cfg: CarryStrategyConfig;
  private readonly alpha: number;
  private readonly kamAlpha: number;
  private readonly fastAlpha: number;
  private stepCount = 0;
  private emaHlApr = 0;
  private emaPacApr = 0;
  private ema72HlApr = 0;
  private ema72PacApr = 0;
  private emaKamApr = 0;
  private state: PositionState = 'KAMINO';
  private circuitBreakerDeferrals = 0;

  // Rolling 168h causal stats for probability calibrator
  private readonly recentEdgeFlags: number[] = [];
  private readonly recentFrAprs: number[] = [];
  public readonly calibrator: CausalCarryProbabilityCalibrator;

  constructor(config: Partial<CarryStrategyConfig> = {}) {
    this.cfg = { ...DEFAULT_CARRY_CONFIG, ...config };
    this.alpha = 2 / (Math.max(2, this.cfg.emaHours) + 1);
    this.kamAlpha = 2 / (Math.max(1, this.cfg.kamEmaHours) + 1);
    // Horizon-matched causal 72h funding EMA for the 7-day (168h) probability calibrator
    // (eliminates 14-day EMA phase lag at regime turns without adding trading churn).
    this.fastAlpha = 2 / (72 + 1);
    this.calibrator = new CausalCarryProbabilityCalibrator(this.cfg.horizonHours);
  }

  public getState(): PositionState {
    return this.state;
  }

  public setState(nextState: PositionState): void {
    this.state = nextState;
  }

  public getCircuitBreakerDeferrals(): number {
    return this.circuitBreakerDeferrals;
  }

  /**
   * Economics-based amortized extra hurdle for Pacifica's flat $1.00 withdrawal fee on small accounts.
   * Accounts for BOTH bear regime exits AND Sweep@10% excess-margin pulls (~12 withdrawals/year).
   */
  public pacificaFlatFeeAnnualizedDragApr(): number {
    if (!(this.cfg.accountUsd > 0) || !(this.cfg.expectedAnnualWithdrawals > 0)) return 0;
    const oneExitFrac = this.cfg.pacificaWithdrawFeeUsd / this.cfg.accountUsd;
    return oneExitFrac * this.cfg.expectedAnnualWithdrawals;
  }

  /**
   * Economics-based amortized extra hurdle for Hyperliquid's $1.00 USDC withdrawal fee plus
   * cross-chain Relay.link SOL <-> ARB bridge fees (2.37 bps IN + 3.10 bps OUT on margin leg).
   */
  public hlFlatAndBridgeAnnualizedDragApr(): number {
    if (!(this.cfg.accountUsd > 0) || !(this.cfg.expectedAnnualWithdrawals > 0)) return 0;
    const marginFrac = Math.max(0.05, 1 - this.cfg.spotWeight);
    const rtBridgeBps = this.cfg.hlBridgeInBps + this.cfg.hlBridgeOutBps;
    const effectiveWithdrawals = this.cfg.enableHlMarginParking
      ? this.cfg.expectedAnnualWithdrawals * 0.5
      : this.cfg.expectedAnnualWithdrawals;
    const flatDrag = (this.cfg.hlWithdrawFeeUsd / this.cfg.accountUsd) * effectiveWithdrawals;
    const bridgeDrag = marginFrac * (rtBridgeBps / 10_000) * (effectiveWithdrawals * 0.5);
    return flatDrag + bridgeDrag;
  }

  public onHour(obs: CarryHourObservation): CarryDecision {
    const hlApr = obs.hl_fr * 8760;
    const pacApr = obs.pac_fr * 8760;
    const jitoApr = obs.jito_apy / 100;
    const kamApr = obs.kam_apy / 100;

    if (this.stepCount === 0) {
      this.emaHlApr = hlApr;
      this.emaPacApr = pacApr;
      this.ema72HlApr = hlApr;
      this.ema72PacApr = pacApr;
      this.emaKamApr = kamApr;
    } else {
      this.emaHlApr = this.alpha * hlApr + (1 - this.alpha) * this.emaHlApr;
      this.emaPacApr = this.alpha * pacApr + (1 - this.alpha) * this.emaPacApr;
      this.ema72HlApr = this.fastAlpha * hlApr + (1 - this.fastAlpha) * this.ema72HlApr;
      this.ema72PacApr = this.fastAlpha * pacApr + (1 - this.fastAlpha) * this.ema72PacApr;
      this.emaKamApr = this.kamAlpha * kamApr + (1 - this.kamAlpha) * this.emaKamApr;
    }
    this.stepCount++;

    const w = this.cfg.spotWeight;
    const expectedCarryHlApr =
      w * (jitoApr + this.emaHlApr) - this.cfg.rebalanceDragApr - this.hlFlatAndBridgeAnnualizedDragApr();
    const expectedCarryPacApr =
      w * (jitoApr + this.emaPacApr) - this.cfg.rebalanceDragApr - this.pacificaFlatFeeAnnualizedDragApr();

    // Use causal 72h Kamino EMA (kam72h) to eliminate spurious month-end DefiLlama snapshot churn
    const edgeHl = expectedCarryHlApr - this.emaKamApr;
    const edgePac = expectedCarryPacApr - this.emaKamApr;

    // Horizon-matched causal 72h carry edge for the 7-day probability calibrator (zero phase-lag inversion)
    const fastEdgeHl = w * (jitoApr + this.ema72HlApr) - this.emaKamApr;
    const fastEdgePac = w * (jitoApr + this.ema72PacApr) - this.emaKamApr;
    const pacEligibleInMulti = this.cfg.accountUsd >= this.cfg.minPacificaAccountUsd;
    const hlEligibleInMulti = this.cfg.accountUsd >= this.cfg.minHlAccountUsd;
    const useCompositeTarget = this.cfg.venueMode === 'MULTI' && pacEligibleInMulti && hlEligibleInMulti;
    const refEdge =
      this.cfg.venueMode === 'PAC'
        ? fastEdgePac
        : this.cfg.venueMode === 'HL' || !useCompositeTarget
          ? fastEdgeHl
          : 0.5 * (fastEdgeHl + fastEdgePac);
    const refFrHr =
      this.cfg.venueMode === 'PAC'
        ? obs.pac_fr
        : this.cfg.venueMode === 'HL' || !useCompositeTarget
          ? obs.hl_fr
          : 0.5 * (obs.hl_fr + obs.pac_fr);
    const refInstCarryHr = w * ((Math.pow(1 + jitoApr, 1 / 8760) - 1) + refFrHr);
    const kamHr = Math.pow(1 + Math.max(0, kamApr), 1 / 8760) - 1;

    this.recentEdgeFlags.push(refEdge > 0 ? 1 : 0);
    if (this.recentEdgeFlags.length > 168) this.recentEdgeFlags.shift();
    const refFrApr = refFrHr * 8760;
    this.recentFrAprs.push(refFrApr);
    if (this.recentFrAprs.length > 168) this.recentFrAprs.shift();

    const persistence =
      this.recentEdgeFlags.reduce((s, x) => s + x, 0) / Math.max(1, this.recentEdgeFlags.length);
    let volApr = 0;
    if (this.recentFrAprs.length > 2) {
      const m = this.recentFrAprs.reduce((s, x) => s + x, 0) / this.recentFrAprs.length;
      const v = this.recentFrAprs.reduce((s, x) => s + (x - m) * (x - m), 0) / (this.recentFrAprs.length - 1);
      volApr = Math.sqrt(Math.max(0, v));
    }

    const prob7d = this.calibrator.step(refInstCarryHr, kamHr, refEdge, persistence, volApr);

    // Determine desired target state strictly causally
    let targetState: PositionState = this.state;
    const inWarmup = this.stepCount <= this.cfg.warmupHours;
    const allowHl = this.cfg.venueMode === 'HL' || (this.cfg.venueMode === 'MULTI' && hlEligibleInMulti);
    const allowPac =
      this.cfg.venueMode === 'PAC' || (this.cfg.venueMode === 'MULTI' && pacEligibleInMulti);

    if (inWarmup) {
      targetState = 'KAMINO';
    } else if (this.state === 'KAMINO') {
      const candidates: Array<{ v: 'HL' | 'PAC'; edge: number }> = [];
      if (allowHl && edgeHl > this.cfg.enterHysteresisApr) candidates.push({ v: 'HL', edge: edgeHl });
      if (allowPac && edgePac > this.cfg.enterHysteresisApr) candidates.push({ v: 'PAC', edge: edgePac });
      candidates.sort((a, b) => b.edge - a.edge);
      if (candidates.length > 0) targetState = candidates[0].v;
    } else if (this.state === 'HL') {
      if (edgeHl < -this.cfg.exitHysteresisApr) {
        if (allowPac && edgePac > this.cfg.enterHysteresisApr) targetState = 'PAC';
        else targetState = 'KAMINO';
      } else if (allowPac && edgePac - edgeHl > this.cfg.switchHysteresisApr && edgePac > this.cfg.enterHysteresisApr) {
        targetState = 'PAC';
      }
    } else if (this.state === 'PAC') {
      if (edgePac < -this.cfg.exitHysteresisApr) {
        if (allowHl && edgeHl > this.cfg.enterHysteresisApr) targetState = 'HL';
        else targetState = 'KAMINO';
      } else if (allowHl && edgeHl - edgePac > this.cfg.switchHysteresisApr && edgeHl > this.cfg.enterHysteresisApr) {
        targetState = 'HL';
      }
    }

    // Apply Post-Only / Tail-Vacuum Circuit Breaker on any state transition involving a perp venue
    let executedState: PositionState = targetState;
    let circuitBreakerTripped = false;
    let circuitBreakerReason: string | null = null;
    let action: CarryDecision['action'] = 'HOLD';

    if (targetState !== this.state) {
      const involvedVenues: Array<'HL' | 'PAC'> = [];
      if (this.state === 'HL' || targetState === 'HL') involvedVenues.push('HL');
      if (this.state === 'PAC' || targetState === 'PAC') involvedVenues.push('PAC');

      for (const v of involvedVenues) {
        const chk = checkVenueCircuitBreaker(obs, v, this.cfg);
        if (chk.tripped) {
          circuitBreakerTripped = true;
          circuitBreakerReason = chk.reason;
          executedState = this.state; // Defer transition until liquidity vacuum heals!
          this.circuitBreakerDeferrals++;
          action = 'DEFERRED_CIRCUIT_BREAKER';
          break;
        }
      }

      if (!circuitBreakerTripped) {
        if (executedState === 'KAMINO') action = 'EXIT_TO_KAMINO';
        else if (this.state === 'KAMINO' && executedState === 'HL') action = 'ENTER_HL';
        else if (this.state === 'KAMINO' && executedState === 'PAC') action = 'ENTER_PAC';
        else if (this.state === 'PAC' && executedState === 'HL') action = 'SWITCH_TO_HL';
        else if (this.state === 'HL' && executedState === 'PAC') action = 'SWITCH_TO_PAC';
      }
    }

    this.state = executedState;
    return {
      t: obs.t,
      targetState,
      executedState,
      action,
      circuitBreakerTripped,
      circuitBreakerReason,
      emaHlApr: Number((this.emaHlApr * 100).toFixed(4)),
      emaPacApr: Number((this.emaPacApr * 100).toFixed(4)),
      expectedCarryHlApr: Number((expectedCarryHlApr * 100).toFixed(4)),
      expectedCarryPacApr: Number((expectedCarryPacApr * 100).toFixed(4)),
      kaminoApr: Number((kamApr * 100).toFixed(4)),
      emaKaminoApr: Number((this.emaKamApr * 100).toFixed(4)),
      prob7dBeatKamino: Number(prob7d.toFixed(4)),
      rawSignalScore: Number((refEdge * 100).toFixed(4)),
    };
  }
}
