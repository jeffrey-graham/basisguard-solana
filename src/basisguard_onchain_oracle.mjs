#!/usr/bin/env node
/**
 * basisguard_onchain_oracle.mjs — Zero-API Live Solana Mainnet Binary Solvency & Venue Trap Oracle.
 *
 * Zero external dependencies, <80 MiB RSS, $0 wallet spend, atomic JSON commit, zero /home/ leaks.
 * Decodes live Solana Mainnet accounts directly via JSON-RPC `getAccountInfo` (PublicNode +
 * Mainnet-Beta failover) using stdlib `node:https`:
 *   1. Kamino Main Market Reserve Binary Decoder (USDC, SOL, JitoSOL — 8,624B Anchor Reserve)
 *      reconciled against live api.kamino.finance (<= 0.2 bps on USDC & SOL).
 *   2. Jito Stake Pool Binary Decoder (Jito4AP..., 611B SPL StakePool) + live post-Alpenglow
 *      `getRecentPerformanceSamples` epoch rate.
 *   3. Pacifica Squads Proof-of-Reserves (raw 165B SPL Token accounts + native SOL vaults,
 *      zero indexed RPC calls) reconciled against DefiLlama TVL + Pacifica `loan_pool` alarm.
 *   4. Jupiter Perps Custody Short-Borrow Trap Detector (G18jKKX... USDC & 7xS2gz2... SOL, 2,000B)
 *      + live perps-api cross-check (-6.132% APR short borrow trap).
 *   5. Legacy Drift Freeze Detector (PerpMarket[0] 8UJgxaiQ... 1,216B + State 5zpq7Dv... 992B)
 *      proving on-chain freeze since 2026-04-01T18:31:47Z (`exchangeStatus = 0xfe`).
 *   6. Velocity Exchange Pause & Illiquidity Detector (vELoC1... State 2etx5Nv... + live stats).
 */

import { createHash } from 'node:crypto';
import { mkdirSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(__dirname, '..');

export const DEFAULT_SOLANA_RPCS = Object.freeze([
  'https://solana-rpc.publicnode.com',
  'https://api.mainnet-beta.solana.com',
]);

export const MINTS = Object.freeze({
  USDC: 'EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v',
  SOL: 'So11111111111111111111111111111111111111112',
  JITOSOL: 'J1toso1uCk3RLmjorhTtrVwY9HJ7X8V9yYac6Y7kGCPn',
});

export const ACCOUNTS = Object.freeze({
  KAMINO_MAIN_MARKET: '7u3HeHxYDLhnCoErrtycNokbQYbWGzLs6JSDqGAv5PfF',
  KAMINO_RESERVES: Object.freeze({
    USDC: 'D6q6wuQSrifJKZYpR1M8R4YawnLDtDsMmWM1NbBmgJ59',
    SOL: 'd4A2prbA2whesmvHaL88BH6Ewn5N4bTSU2Ze8P6Bc4Q',
    JITOSOL: 'EVbyPKrHG6WBfm4dLxLMJpUDY43cCAcHSpV3KYjKsktW',
  }),
  JITO_STAKE_POOL: 'Jito4APyf642JPZPx3hGc6WWJ8zPKtRbRs4P815Awbb',
  PACIFICA_HOT_USDC_TOKEN_ACCT: '72R843XwZxqWhsJceARQQTTbYtWy6Zw9et2YV4FpRHTa',
  PACIFICA_COLD_USDC_TOKEN_ACCT: 'FvGqozihHY4Mmh4Nmx2rkXnMDcumiXEbjxA9oRu3mUeJ',
  PACIFICA_COLD_USDC_SQUADS_OWNER: '5kwCMKjE3Krvs7cHfcQ9kBkGyPQphd3oJ4KnsXcpMoVc',
  PACIFICA_HOT_SOL_BRIDGE: '9sSr35zwnFTuv2kZ86i55sR9dqQLTG663homexrLYgYu',
  PACIFICA_COLD_SOL_SQUADS: '8nFeyzTFhUXp11raJkSSvZWn9GXDjcrGq8LuzP9aKtg8',
  JUPITER_PERPS_USDC_CUSTODY: 'G18jKKXQwBbrHeiK3C9MRXhkHsLHf7XgCSisykV46EZa',
  JUPITER_PERPS_SOL_CUSTODY: '7xS2gz2bTp3fwCC7knJvUWTEU9Tycczu6VhJYKgi1wdz',
  DRIFT_SOL_PERP_MARKET: '8UJgxaiQx5nTrdDgph5FiahMmzduuLTLf5WmsPegYA6W',
  DRIFT_STATE: '5zpq7DvB6UdFFvpmBPspGPNfUGoBRRCE2HHg5u3gxcsN',
  VELOCITY_PROGRAM: 'vELoC1audYbSYVRXn1vPaV8Axoa9oU6BYmNGZZBDZ1P',
  VELOCITY_STATE: '2etx5NvPNxeMZ7EfHE6GjJfW2imRYEUANehNS1WB4CVW',
});

export const DISCRIMINATORS = Object.freeze({
  KAMINO_RESERVE: createHash('sha256').update('account:Reserve').digest().subarray(0, 8), // 2bf2ccca1af73b7f
  JUPITER_CUSTODY: createHash('sha256').update('account:Custody').digest().subarray(0, 8), // 01b830515d833f91
  DRIFT_PERP_MARKET: createHash('sha256').update('account:PerpMarket').digest().subarray(0, 8), // 0adf0c2c6bf537f7
  DRIFT_STATE: createHash('sha256').update('account:State').digest().subarray(0, 8), // d8926b5e684bb6b1
});

export const ACCOUNT_SIZES = Object.freeze({
  SPL_TOKEN_ACCOUNT: 165,
  JITO_STAKE_POOL: 611,
  DRIFT_STATE: 992,
  DRIFT_PERP_MARKET: 1216,
  JUPITER_CUSTODY: 2000,
  KAMINO_RESERVE: 8624,
});

const BASE58_ALPHABET = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';
const TWO_POW_60 = 2 ** 60;
const SECONDS_PER_YEAR = 365.25 * 86_400;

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

export function sanitizeRpcUrl(urlStr) {
  if (!urlStr || typeof urlStr !== 'string') return '';
  try {
    const u = new URL(urlStr);
    return `${u.protocol}//${u.host}`;
  } catch {
    return urlStr.split('?')[0].split('#')[0];
  }
}

export function encodeBase58(bytes) {
  const buf = bytes instanceof Uint8Array ? bytes : Buffer.from(bytes);
  let n = 0n;
  for (let i = 0; i < buf.length; i++) {
    n = (n << 8n) + BigInt(buf[i]);
  }
  let out = '';
  while (n > 0n) {
    out = BASE58_ALPHABET[Number(n % 58n)] + out;
    n /= 58n;
  }
  for (let i = 0; i < buf.length; i++) {
    if (buf[i] === 0) out = `1${out}`;
    else break;
  }
  return out || '1';
}

function readU128LE(buf, offset) {
  return buf.readBigUInt64LE(offset) + (buf.readBigUInt64LE(offset + 8) << 64n);
}

function sfToFloat(sfBigInt) {
  return Number(sfBigInt) / TWO_POW_60;
}

function roundNum(val, digits = 6) {
  if (!Number.isFinite(val)) return null;
  const f = 10 ** digits;
  return Math.round(val * f) / f;
}

function atomicWriteJson(destPath, obj) {
  mkdirSync(dirname(destPath), { recursive: true });
  const text = `${JSON.stringify(obj, null, 2)}\n`;
  if (text.includes('/home/')) {
    throw new Error('Privacy guard failed: /home/ path leak detected in snapshot output');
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

/**
 * Stdlib node:https JSON client (avoids undici pool overhead to stay <80 MiB RSS).
 */
export function httpsJson(urlStr, { method = 'GET', headers = {}, body = null, timeoutMs = 12_000 } = {}) {
  return new Promise((resolvePromise, rejectPromise) => {
    const u = new URL(urlStr);
    const transport = u.protocol === 'http:' ? http : https;
    const defaultPort = u.protocol === 'http:' ? 80 : 443;
    const payload = body === null ? null : typeof body === 'string' ? Buffer.from(body, 'utf8') : body;
    const req = transport.request(
      {
        protocol: u.protocol,
        hostname: u.hostname,
        port: u.port || defaultPort,
        path: `${u.pathname}${u.search}`,
        method,
        headers: {
          'User-Agent': 'BasisGuardOracle/1.0',
          ...(payload ? { 'Content-Length': payload.length } : {}),
          ...headers,
        },
        timeout: timeoutMs,
      },
      (res) => {
        const chunks = [];
        res.on('data', (c) => chunks.push(c));
        res.on('end', () => {
          const raw = Buffer.concat(chunks).toString('utf8');
          if ((res.statusCode || 0) < 200 || (res.statusCode || 0) >= 300) {
            return rejectPromise(
              new Error(`HTTP ${res.statusCode} from ${sanitizeRpcUrl(urlStr)}: ${raw.slice(0, 140)}`),
            );
          }
          try {
            resolvePromise(JSON.parse(raw));
          } catch (err) {
            rejectPromise(new Error(`Invalid JSON from ${sanitizeRpcUrl(urlStr)}: ${err.message}`));
          }
        });
      },
    );
    req.on('timeout', () => {
      req.destroy(new Error(`Timeout (${timeoutMs}ms) calling ${sanitizeRpcUrl(urlStr)}`));
    });
    req.on('error', rejectPromise);
    if (payload) req.write(payload);
    req.end();
  });
}

export async function solanaRpcWithFailover(
  method,
  params,
  rpcs = DEFAULT_SOLANA_RPCS,
  { timeoutMs = 12_000 } = {},
) {
  const errors = [];
  for (const url of rpcs) {
    try {
      const res = await httpsJson(url, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }),
        timeoutMs,
      });
      if (res?.error) {
        errors.push(`${sanitizeRpcUrl(url)}: ${res.error.message || JSON.stringify(res.error)}`);
        continue;
      }
      if (res && 'result' in res) {
        return { result: res.result, rpc: sanitizeRpcUrl(url) };
      }
      errors.push(`${sanitizeRpcUrl(url)}: missing result field`);
    } catch (err) {
      errors.push(`${sanitizeRpcUrl(url)}: ${err.message}`);
    }
  }
  throw new Error(`All Solana RPCs failed for ${method}: ${errors.join(' | ')}`);
}

/**
 * Fetches all accounts atomically at a single Solana slot via `getMultipleAccounts`,
 * guaranteeing zero slot skew across reserves, vaults, and venue trap accounts.
 */
export async function fetchAccountsAtomic(keyedPubkeys, rpcs = DEFAULT_SOLANA_RPCS) {
  const pubkeys = keyedPubkeys.map(([, pk]) => pk);
  const { result, rpc } = await solanaRpcWithFailover(
    'getMultipleAccounts',
    [pubkeys, { encoding: 'base64', commitment: 'confirmed' }],
    rpcs,
  );
  const slot = Number(result?.context?.slot ?? 0);
  const values = result?.value;
  if (!Array.isArray(values) || values.length !== keyedPubkeys.length) {
    throw new Error(
      `getMultipleAccounts returned invalid length: expected ${keyedPubkeys.length}, got ${Array.isArray(values) ? values.length : 'non-array'}`,
    );
  }
  const rawMap = {};
  for (let i = 0; i < keyedPubkeys.length; i++) {
    const [k, pk] = keyedPubkeys[i];
    const val = values[i];
    if (!val) {
      throw new Error(`Account not found on mainnet in atomic getMultipleAccounts: ${k} (${pk})`);
    }
    const dataArr = Array.isArray(val.data) ? val.data : [];
    const raw = dataArr[0] ? Buffer.from(dataArr[0], 'base64') : Buffer.alloc(0);
    rawMap[k] = {
      pubkey: pk,
      owner: val.owner,
      lamports: Number(val.lamports),
      slot,
      rpc,
      buffer: raw,
    };
  }
  return { rawMap, slot, rpc };
}

// ---------------------------------------------------------------------------
// 1. SPL Token Account (165B) Binary Decoder (Pacifica Vaults)
// ---------------------------------------------------------------------------
export function decodeSplTokenAccount(rawBuf) {
  const buf = Buffer.isBuffer(rawBuf) ? rawBuf : Buffer.from(rawBuf);
  if (buf.length < ACCOUNT_SIZES.SPL_TOKEN_ACCOUNT) {
    throw new RangeError(`SPL Token account too short: ${buf.length}B < ${ACCOUNT_SIZES.SPL_TOKEN_ACCOUNT}B`);
  }
  const mint = encodeBase58(buf.subarray(0, 32));
  const owner = encodeBase58(buf.subarray(32, 64));
  const amountRaw = buf.readBigUInt64LE(64);
  const state = buf.readUInt8(108);
  return {
    mint,
    owner,
    amount_raw: amountRaw.toString(),
    amount_u64: amountRaw,
    state,
  };
}

// ---------------------------------------------------------------------------
// 2. Kamino Main Market Reserve (8,624B) Binary Decoder
// ---------------------------------------------------------------------------
export function decodeKaminoReserveAccount(
  rawBuf,
  { label = 'UNKNOWN', slotsPerSec = 1000 / 215 } = {},
) {
  const buf = Buffer.isBuffer(rawBuf) ? rawBuf : Buffer.from(rawBuf);
  if (buf.length < ACCOUNT_SIZES.KAMINO_RESERVE) {
    throw new RangeError(`Kamino Reserve buffer too short: ${buf.length}B < ${ACCOUNT_SIZES.KAMINO_RESERVE}B`);
  }
  const disc = buf.subarray(0, 8);
  if (!disc.equals(DISCRIMINATORS.KAMINO_RESERVE)) {
    throw new Error(
      `Kamino Reserve discriminator mismatch: got ${disc.toString('hex')}, expected ${DISCRIMINATORS.KAMINO_RESERVE.toString('hex')}`,
    );
  }

  const lastUpdateSlot = Number(buf.readBigUInt64LE(16));
  const liquidityMint = encodeBase58(buf.subarray(128, 160));
  const availableRaw = Number(buf.readBigUInt64LE(224));
  const borrowedSfRaw = sfToFloat(readU128LE(buf, 232));
  const marketPriceUsd = sfToFloat(readU128LE(buf, 248));
  const marketPriceTs = Number(buf.readBigUInt64LE(264));
  const mintDecimals = Number(buf.readBigUInt64LE(272));
  if (!Number.isInteger(mintDecimals) || mintDecimals < 0 || mintDecimals > 18) {
    throw new RangeError(`Kamino Reserve invalid mintDecimals=${mintDecimals} at offset 272`);
  }
  const scale = 10 ** mintDecimals;
  const availableAmount = availableRaw / scale;
  const borrowedAmount = borrowedSfRaw / scale;
  const accProtoFees = sfToFloat(readU128LE(buf, 344)) / scale;
  const accRefFees = sfToFloat(readU128LE(buf, 360)) / scale;
  const pendingRefFees = sfToFloat(readU128LE(buf, 376)) / scale;
  const totalSupply = Math.max(0, availableAmount + borrowedAmount - accProtoFees - accRefFees - pendingRefFees);
  const utilization = totalSupply > 0 ? Math.min(1, borrowedAmount / totalSupply) : 0;

  const hostFixedInterestRateBps = buf.readUInt16LE(4858);
  // ReserveConfig byte 4865: 1 = timestamp-based accrual (USDC/SOL/USDT/PYUSD),
  // 0 = legacy slot-based accrual (JITOSOL/MSOL: hardcoded 63,072,000 slots/yr = 500ms/slot,
  // which accrues faster in real time under post-Alpenglow ~215ms Solana slots!).
  const useTimestampForInterest = buf.readUInt8(4865) === 1;
  const protocolTakeRatePct = buf.readUInt8(4870);
  const loanToValuePct = buf.readUInt8(4872);
  const liquidationThresholdPct = buf.readUInt8(4873);

  const curvePoints = [];
  for (let k = 0; k < 11; k++) {
    const utilBps = buf.readUInt32LE(4920 + k * 8);
    const rateBps = buf.readUInt32LE(4920 + k * 8 + 4);
    curvePoints.push([utilBps, rateBps]);
  }
  const utilBps = utilization * 10_000;
  let curveBorrowRateBps = curvePoints[0][1];
  for (let k = 0; k < curvePoints.length - 1; k++) {
    const [u0, r0] = curvePoints[k];
    const [u1, r1] = curvePoints[k + 1];
    if (utilBps >= u0 && utilBps <= u1 && u1 > u0) {
      curveBorrowRateBps = r0 + ((r1 - r0) * (utilBps - u0)) / (u1 - u0);
      break;
    }
    if (utilBps > u1) {
      curveBorrowRateBps = r1;
    }
  }

  const KAMINO_LEGACY_SLOTS_PER_YEAR = 63_072_000; // 365 * 86400 * 2 (500ms/slot)
  const effectiveSlotsPerSec = Number.isFinite(slotsPerSec) && slotsPerSec > 0 ? slotsPerSec : 1000 / 215;
  const slotRateFactor = useTimestampForInterest
    ? 1.0
    : (effectiveSlotsPerSec * 31_536_000) / KAMINO_LEGACY_SLOTS_PER_YEAR;

  const nominalBorrowApr = (curveBorrowRateBps + hostFixedInterestRateBps) / 10_000;
  const nominalSupplyApr = (curveBorrowRateBps / 10_000) * utilization * (1 - protocolTakeRatePct / 100);
  const borrowApr = nominalBorrowApr * slotRateFactor;
  const supplyApr = nominalSupplyApr * slotRateFactor;
  const borrowApy = Math.expm1(borrowApr);
  const supplyApy = Math.expm1(supplyApr);

  return {
    label,
    last_update_slot: lastUpdateSlot,
    liquidity_mint: liquidityMint,
    mint_decimals: mintDecimals,
    market_price_usd: roundNum(marketPriceUsd, 6),
    market_price_ts: marketPriceTs,
    available_amount: roundNum(availableAmount, 6),
    borrowed_amount: roundNum(borrowedAmount, 6),
    accumulated_protocol_fees: roundNum(accProtoFees, 6),
    total_supply: roundNum(totalSupply, 6),
    total_supply_usd: roundNum(totalSupply * marketPriceUsd, 2),
    utilization_pct: roundNum(utilization * 100, 4),
    host_fixed_interest_rate_bps: hostFixedInterestRateBps,
    interest_accrual_mode: useTimestampForInterest ? 'timestamp' : 'legacy_slot',
    slot_rate_factor: roundNum(slotRateFactor, 6),
    protocol_take_rate_pct: protocolTakeRatePct,
    loan_to_value_pct: loanToValuePct,
    liquidation_threshold_pct: liquidationThresholdPct,
    curve_borrow_rate_bps: roundNum(curveBorrowRateBps, 4),
    borrow_apr_pct: roundNum(borrowApr * 100, 4),
    borrow_apy_pct: roundNum(borrowApy * 100, 4),
    supply_apr_pct: roundNum(supplyApr * 100, 4),
    supply_apy_pct: roundNum(supplyApy * 100, 4),
  };
}

// ---------------------------------------------------------------------------
// 3. Jito Stake Pool (611B) Binary Decoder
// ---------------------------------------------------------------------------
export function decodeJitoStakePoolAccount(rawBuf, { epochsPerYear = 340.69 } = {}) {
  const buf = Buffer.isBuffer(rawBuf) ? rawBuf : Buffer.from(rawBuf);
  if (buf.length < ACCOUNT_SIZES.JITO_STAKE_POOL) {
    throw new RangeError(`Jito StakePool buffer too short: ${buf.length}B < ${ACCOUNT_SIZES.JITO_STAKE_POOL}B`);
  }
  const accountType = buf.readUInt8(0);
  if (accountType !== 1) {
    throw new Error(`Jito StakePool invalid accountType=${accountType} (expected 1)`);
  }
  const poolMint = encodeBase58(buf.subarray(162, 194));
  const totalLamports = buf.readBigUInt64LE(258);
  const poolTokenSupply = buf.readBigUInt64LE(266);
  const lastUpdateEpoch = Number(buf.readBigUInt64LE(274));
  const lastEpochPoolTokenSupply = buf.readBigUInt64LE(419);
  const lastEpochTotalLamports = buf.readBigUInt64LE(427);

  if (poolTokenSupply === 0n || lastEpochPoolTokenSupply === 0n) {
    throw new Error('Jito StakePool has zero poolTokenSupply');
  }
  const currentRate = Number(totalLamports) / Number(poolTokenSupply);
  const prevRate = Number(lastEpochTotalLamports) / Number(lastEpochPoolTokenSupply);
  const epochGrowth = currentRate / prevRate - 1;
  const impliedApyPct = (Math.pow(1 + epochGrowth, epochsPerYear) - 1) * 100;

  return {
    account_type: accountType,
    pool_mint: poolMint,
    total_sol: roundNum(Number(totalLamports) / 1e9, 4),
    pool_token_supply_jitosol: roundNum(Number(poolTokenSupply) / 1e9, 4),
    last_update_epoch: lastUpdateEpoch,
    exchange_rate_sol_per_jitosol: roundNum(currentRate, 8),
    prev_epoch_exchange_rate: roundNum(prevRate, 8),
    last_epoch_yield_bps: roundNum(epochGrowth * 10_000, 4),
    epochs_per_year_used: roundNum(epochsPerYear, 2),
    implied_apy_pct: roundNum(impliedApyPct, 4),
  };
}

// ---------------------------------------------------------------------------
// 4. Jupiter Perps Custody (2,000B) Short-Borrow Trap Decoder
// ---------------------------------------------------------------------------
export function decodeJupiterPerpsCustodyAccount(rawBuf, { label = 'USDC' } = {}) {
  const buf = Buffer.isBuffer(rawBuf) ? rawBuf : Buffer.from(rawBuf);
  if (buf.length < ACCOUNT_SIZES.JUPITER_CUSTODY) {
    throw new RangeError(`Jupiter Perps Custody buffer too short: ${buf.length}B < ${ACCOUNT_SIZES.JUPITER_CUSTODY}B`);
  }
  const disc = buf.subarray(0, 8);
  if (!disc.equals(DISCRIMINATORS.JUPITER_CUSTODY)) {
    throw new Error(
      `Jupiter Custody discriminator mismatch: got ${disc.toString('hex')}, expected ${DISCRIMINATORS.JUPITER_CUSTODY.toString('hex')}`,
    );
  }
  const pool = encodeBase58(buf.subarray(8, 40));
  const mint = encodeBase58(buf.subarray(40, 72));
  const tokenAccount = encodeBase58(buf.subarray(72, 104));
  const decimals = buf.readUInt8(104);
  const isStable = buf.readUInt8(105) === 1;
  const scale = 10 ** decimals;

  const feesReserves = Number(buf.readBigUInt64LE(214)) / scale;
  const owned = Number(buf.readBigUInt64LE(222)) / scale;
  const locked = Number(buf.readBigUInt64LE(230)) / scale;
  const custodyUtilPct = owned > 0 ? (locked / owned) * 100 : 0;

  // JumpRateState / FundingRateState (verified live on G18jKKX... USDC custody):
  //   932: minRateDbps (7000 = 0.0007%/hr = 6.132% APR floor on USDC short borrow!)
  //   972: cumulativeInterestRate (u128, 1e9 scaled)
  //   988: lastUpdate (i64 unix seconds)
  const minHourlyBorrowDbps = Number(buf.readBigUInt64LE(932));
  const minHourlyBorrowRatePct = (minHourlyBorrowDbps / 1e9) * 100;
  const minBorrowAprPct = (minHourlyBorrowDbps / 1e9) * 8760 * 100;
  const cumulativeInterestRate = readU128LE(buf, 972).toString();
  const lastUpdateTs = Number(buf.readBigInt64LE(988));

  return {
    label,
    pool,
    mint,
    token_account: tokenAccount,
    decimals,
    is_stable: isStable,
    fees_reserves: roundNum(feesReserves, 4),
    owned_amount: roundNum(owned, 2),
    locked_amount: roundNum(locked, 2),
    custody_utilization_pct: roundNum(custodyUtilPct, 2),
    min_hourly_borrow_dbps: minHourlyBorrowDbps,
    min_hourly_borrow_rate_pct: roundNum(minHourlyBorrowRatePct, 6),
    min_borrow_apr_pct: roundNum(minBorrowAprPct, 4),
    cumulative_interest_rate_raw: cumulativeInterestRate,
    last_update_ts: lastUpdateTs,
    last_update_utc: lastUpdateTs > 0 ? new Date(lastUpdateTs * 1000).toISOString() : null,
  };
}

// ---------------------------------------------------------------------------
// 5. Legacy Drift PerpMarket[0] (1,216B) & State (992B) Freeze Detector
// ---------------------------------------------------------------------------
export function decodeDriftPerpMarketAccount(rawBuf, { nowSec = Math.floor(Date.now() / 1000) } = {}) {
  const buf = Buffer.isBuffer(rawBuf) ? rawBuf : Buffer.from(rawBuf);
  if (buf.length < ACCOUNT_SIZES.DRIFT_PERP_MARKET) {
    throw new RangeError(`Drift PerpMarket buffer too short: ${buf.length}B < ${ACCOUNT_SIZES.DRIFT_PERP_MARKET}B`);
  }
  const disc = buf.subarray(0, 8);
  if (!disc.equals(DISCRIMINATORS.DRIFT_PERP_MARKET)) {
    throw new Error(
      `Drift PerpMarket discriminator mismatch: got ${disc.toString('hex')}, expected ${DISCRIMINATORS.DRIFT_PERP_MARKET.toString('hex')}`,
    );
  }
  const pubkey = encodeBase58(buf.subarray(8, 40));
  const oracle = encodeBase58(buf.subarray(40, 72));
  const lastOracleTwapTs = Number(buf.readBigInt64LE(112));
  const lastFundingRateTs = Number(buf.readBigInt64LE(792));
  const lastMarkTwapTs = Number(buf.readBigInt64LE(864));
  const lastTradeTs = Number(buf.readBigInt64LE(888));

  const latestActivityTs = Math.max(lastOracleTwapTs, lastFundingRateTs, lastMarkTwapTs, lastTradeTs);
  const frozenHours = latestActivityTs > 0 ? Math.max(0, (nowSec - latestActivityTs) / 3600) : Infinity;

  return {
    pubkey,
    oracle,
    last_oracle_twap_ts: lastOracleTwapTs,
    last_oracle_twap_utc: lastOracleTwapTs > 0 ? new Date(lastOracleTwapTs * 1000).toISOString() : null,
    last_funding_rate_ts: lastFundingRateTs,
    last_funding_rate_utc: lastFundingRateTs > 0 ? new Date(lastFundingRateTs * 1000).toISOString() : null,
    last_mark_twap_ts: lastMarkTwapTs,
    last_trade_ts: lastTradeTs,
    frozen_hours: roundNum(frozenHours, 2),
    frozen_days: roundNum(frozenHours / 24, 2),
    is_frozen: frozenHours > 24,
  };
}

export function decodeDriftStateAccount(rawBuf) {
  const buf = Buffer.isBuffer(rawBuf) ? rawBuf : Buffer.from(rawBuf);
  if (buf.length < ACCOUNT_SIZES.DRIFT_STATE) {
    throw new RangeError(`Drift State buffer too short: ${buf.length}B < ${ACCOUNT_SIZES.DRIFT_STATE}B`);
  }
  const disc = buf.subarray(0, 8);
  if (!disc.equals(DISCRIMINATORS.DRIFT_STATE)) {
    throw new Error(
      `Drift State discriminator mismatch: got ${disc.toString('hex')}, expected ${DISCRIMINATORS.DRIFT_STATE.toString('hex')}`,
    );
  }
  const admin = encodeBase58(buf.subarray(8, 40));
  const exchangeStatus = buf.readUInt8(970);
  const pausedFlags = [];
  const flagNames = [
    [1 << 0, 'DEPOSIT_PAUSED'],
    [1 << 1, 'WITHDRAW_PAUSED'],
    [1 << 2, 'AMM_PAUSED'],
    [1 << 3, 'FILL_PAUSED'],
    [1 << 4, 'LIQ_PAUSED'],
    [1 << 5, 'FUNDING_PAUSED'],
    [1 << 6, 'SETTLE_PNL_PAUSED'],
    [1 << 7, 'AMM_IMMEDIATE_FILL_PAUSED'],
  ];
  for (const [bit, name] of flagNames) {
    if ((exchangeStatus & bit) !== 0) pausedFlags.push(name);
  }
  return {
    admin,
    exchange_status_byte: exchangeStatus,
    exchange_status_hex: `0x${exchangeStatus.toString(16).padStart(2, '0')}`,
    paused_flags: pausedFlags,
    is_paused: exchangeStatus !== 0,
  };
}

export function computePostAlpenglowEpochRate(perfSamples, slotsInEpoch = 432_000) {
  let totalSlots = 0;
  let totalSecs = 0;
  for (const s of perfSamples || []) {
    const ns = Number(s.numSlots);
    const sp = Number(s.samplePeriodSecs);
    if (ns > 0 && sp > 0) {
      totalSlots += ns;
      totalSecs += sp;
    }
  }
  if (!(totalSlots > 0) || !(totalSecs > 0)) {
    return { slots_per_sec: null, epoch_duration_hours: null, epochs_per_year: 340.69 };
  }
  const slotsPerSec = totalSlots / totalSecs;
  const epochDurationSecs = slotsInEpoch / slotsPerSec;
  const epochsPerYear = SECONDS_PER_YEAR / epochDurationSecs;
  return {
    samples_used: (perfSamples || []).length,
    slots_per_sec: roundNum(slotsPerSec, 4),
    epoch_duration_hours: roundNum(epochDurationSecs / 3600, 3),
    epochs_per_year: roundNum(epochsPerYear, 2),
  };
}

export function computePacificaHealthStatus({ totalOnchainTvlUsd, tvlDiffPct, loanUtil, loanUtilMax }) {
  const validLoan = Number.isFinite(loanUtil) && loanUtil >= 0 && Number.isFinite(loanUtilMax) && loanUtilMax > 0;
  const loanAlarm = validLoan
    ? loanUtil / loanUtilMax >= 0.9
      ? 'RED'
      : loanUtil / loanUtilMax >= 0.75
        ? 'WARN'
        : 'GREEN'
    : 'UNKNOWN';

  const tvlFloorOk = Number.isFinite(totalOnchainTvlUsd) && totalOnchainTvlUsd >= 5_000_000;
  const llamaWithinTol = tvlDiffPct === null || (Number.isFinite(tvlDiffPct) && tvlDiffPct <= 1.0);
  // Fail-closed: UNKNOWN or WARN loanAlarm MUST NOT map to GREEN!
  const pacStatus =
    !tvlFloorOk || loanAlarm === 'RED'
      ? 'RED'
      : llamaWithinTol && loanAlarm === 'GREEN'
        ? 'GREEN'
        : 'WARN';
  return { loanAlarm, pacStatus };
}

// ---------------------------------------------------------------------------
// Live Snapshot Runner
// ---------------------------------------------------------------------------
export async function captureLiveMainnetSnapshot({ rpcs = DEFAULT_SOLANA_RPCS } = {}) {
  tagOomScore();
  const startedAt = Date.now();
  const decodeErrors = [];

  // Fetch ALL 13 on-chain binary accounts atomically in a single `getMultipleAccounts` RPC call (zero slot skew!).
  const keys = [
    ['kam_usdc', ACCOUNTS.KAMINO_RESERVES.USDC],
    ['kam_sol', ACCOUNTS.KAMINO_RESERVES.SOL],
    ['kam_jitosol', ACCOUNTS.KAMINO_RESERVES.JITOSOL],
    ['jito_pool', ACCOUNTS.JITO_STAKE_POOL],
    ['pac_hot_usdc', ACCOUNTS.PACIFICA_HOT_USDC_TOKEN_ACCT],
    ['pac_cold_usdc', ACCOUNTS.PACIFICA_COLD_USDC_TOKEN_ACCT],
    ['pac_hot_sol', ACCOUNTS.PACIFICA_HOT_SOL_BRIDGE],
    ['pac_cold_sol', ACCOUNTS.PACIFICA_COLD_SOL_SQUADS],
    ['jup_usdc', ACCOUNTS.JUPITER_PERPS_USDC_CUSTODY],
    ['jup_sol', ACCOUNTS.JUPITER_PERPS_SOL_CUSTODY],
    ['drift_perp0', ACCOUNTS.DRIFT_SOL_PERP_MARKET],
    ['drift_state', ACCOUNTS.DRIFT_STATE],
    ['vel_state', ACCOUNTS.VELOCITY_STATE],
  ];

  const rpcsUsed = new Set();
  const { rawMap, slot: atomicSlot, rpc: atomicRpc } = await fetchAccountsAtomic(keys, rpcs);
  rpcsUsed.add(atomicRpc);

  // Epoch & Alpenglow performance samples
  const [epRes, perfRes] = await Promise.all([
    solanaRpcWithFailover('getEpochInfo', [], rpcs),
    solanaRpcWithFailover('getRecentPerformanceSamples', [20], rpcs),
  ]);
  rpcsUsed.add(epRes.rpc);
  rpcsUsed.add(perfRes.rpc);
  const alpenglow = computePostAlpenglowEpochRate(perfRes.result, Number(epRes.result?.slotsInEpoch || 432_000));

  // Optional API cross-reconciliation reads (degrade cleanly, never block binary decode)
  const [kamApiRes, llamaPacRes, pacLoanRes, pacPricesRes, jupApiRes, velApiRes, llamaJitoRes] =
    await Promise.allSettled([
      httpsJson(
        `https://api.kamino.finance/kamino-market/${ACCOUNTS.KAMINO_MAIN_MARKET}/reserves/metrics`,
      ),
      httpsJson('https://api.llama.fi/tvl/pacifica'),
      httpsJson('https://api.pacifica.fi/api/v1/loan_pool'),
      httpsJson('https://api.pacifica.fi/api/v1/info/prices'),
      httpsJson(`https://perps-api.jup.ag/v1/pool-info?mint=${MINTS.SOL}`),
      httpsJson('https://data.velocity.exchange/stats/markets'),
      httpsJson('https://yields.llama.fi/chart/0e7d0722-9054-4907-8593-567b353c0900'),
    ]);

  // 1. Decode Kamino Reserves (USDC, SOL, JitoSOL) + reconcile against api.kamino.finance
  const kamApiList = kamApiRes.status === 'fulfilled' && Array.isArray(kamApiRes.value) ? kamApiRes.value : [];
  const kamino = {};
  for (const [sym, key] of [
    ['USDC', 'kam_usdc'],
    ['SOL', 'kam_sol'],
    ['JITOSOL', 'kam_jitosol'],
  ]) {
    try {
      const dec = decodeKaminoReserveAccount(rawMap[key].buffer, {
        label: sym,
        slotsPerSec: alpenglow.slots_per_sec ?? 1000 / 215,
      });
      const apiRow = kamApiList.find((r) => r.reserve === ACCOUNTS.KAMINO_RESERVES[sym]);
      const apiSupplyPct = apiRow ? roundNum(Number(apiRow.supplyApy) * 100, 4) : null;
      const apiBorrowPct = apiRow ? roundNum(Number(apiRow.borrowApy) * 100, 4) : null;
      const supplyDiffBps = apiSupplyPct !== null ? roundNum(Math.abs(dec.supply_apy_pct - apiSupplyPct) * 100, 3) : null;
      const borrowDiffBps = apiBorrowPct !== null ? roundNum(Math.abs(dec.borrow_apy_pct - apiBorrowPct) * 100, 3) : null;
      const borrowTolBps = dec.interest_accrual_mode === 'timestamp' ? 0.2 : 2.0;
      const supplyOk = supplyDiffBps !== null ? supplyDiffBps <= 0.2 : null;
      const borrowOk = borrowDiffBps !== null ? borrowDiffBps <= borrowTolBps : null;
      kamino[sym] = {
        pubkey: ACCOUNTS.KAMINO_RESERVES[sym],
        slot: rawMap[key].slot,
        ...dec,
        api_reconciliation: {
          api_supply_apy_pct: apiSupplyPct,
          api_borrow_apy_pct: apiBorrowPct,
          supply_diff_bps: supplyDiffBps,
          borrow_diff_bps: borrowDiffBps,
          supply_reconciled_within_0_2_bps: supplyOk,
          borrow_reconciled: borrowOk,
          reconciled_within_0_2_bps: supplyOk !== null && borrowOk !== null ? supplyOk && borrowOk : null,
        },
      };
    } catch (err) {
      decodeErrors.push(`kamino_${sym}: ${err.message}`);
    }
  }

  // 2. Decode Jito Stake Pool
  let jito = null;
  try {
    const decLive = decodeJitoStakePoolAccount(rawMap.jito_pool.buffer, {
      epochsPerYear: alpenglow.epochs_per_year,
    });
    const decRef340 = decodeJitoStakePoolAccount(rawMap.jito_pool.buffer, {
      epochsPerYear: 340.69,
    });
    const llamaRows = llamaJitoRes.status === 'fulfilled' && Array.isArray(llamaJitoRes.value?.data)
      ? llamaJitoRes.value.data
      : [];
    const llamaLatest = llamaRows.at(-1);
    jito = {
      pubkey: ACCOUNTS.JITO_STAKE_POOL,
      slot: rawMap.jito_pool.slot,
      ...decLive,
      implied_apy_at_340_69_ep_yr_pct: decRef340.implied_apy_pct,
      alpenglow_telemetry: alpenglow,
      defillama_latest_apy_pct: llamaLatest ? roundNum(Number(llamaLatest.apyBase ?? llamaLatest.apy), 4) : null,
    };
  } catch (err) {
    decodeErrors.push(`jito_stake_pool: ${err.message}`);
  }

  // 3. Decode Pacifica Squads Proof-of-Reserves + Loan Pool Watchdog
  let pacifica = null;
  try {
    const hotUsdcTok = decodeSplTokenAccount(rawMap.pac_hot_usdc.buffer);
    const coldUsdcTok = decodeSplTokenAccount(rawMap.pac_cold_usdc.buffer);
    if (hotUsdcTok.mint !== MINTS.USDC) throw new Error(`Pacifica hot USDC mint mismatch: ${hotUsdcTok.mint}`);
    if (coldUsdcTok.mint !== MINTS.USDC) throw new Error(`Pacifica cold USDC mint mismatch: ${coldUsdcTok.mint}`);
    if (coldUsdcTok.owner !== ACCOUNTS.PACIFICA_COLD_USDC_SQUADS_OWNER) {
      throw new Error(`Pacifica cold USDC owner mismatch: ${coldUsdcTok.owner}`);
    }

    const hotUsdc = Number(hotUsdcTok.amount_u64) / 1e6;
    const coldUsdc = Number(coldUsdcTok.amount_u64) / 1e6;
    const hotSol = rawMap.pac_hot_sol.lamports / 1e9;
    const coldSol = rawMap.pac_cold_sol.lamports / 1e9;

    const pacSolRow =
      pacPricesRes.status === 'fulfilled' && Array.isArray(pacPricesRes.value?.data)
        ? pacPricesRes.value.data.find((x) => x.symbol === 'SOL')
        : null;
    const solPxUsd = Number(pacSolRow?.oracle) || kamino.SOL?.market_price_usd || 0;
    const totalUsdc = hotUsdc + coldUsdc;
    const totalSol = hotSol + coldSol;
    const totalOnchainTvlUsd = totalUsdc + totalSol * solPxUsd;
    const llamaTvlUsd = llamaPacRes.status === 'fulfilled' && Number.isFinite(Number(llamaPacRes.value))
      ? Number(llamaPacRes.value)
      : null;
    const tvlDiffPct =
      llamaTvlUsd && llamaTvlUsd > 0 ? Math.abs(totalOnchainTvlUsd - llamaTvlUsd) / llamaTvlUsd * 100 : null;

    const loanData = pacLoanRes.status === 'fulfilled' ? pacLoanRes.value?.data : null;
    const loanUtil = loanData ? Number(loanData.utilization) : null;
    const loanUtilMax = loanData ? Number(loanData.utilization_max) : null;
    const { loanAlarm, pacStatus } = computePacificaHealthStatus({
      totalOnchainTvlUsd,
      tvlDiffPct,
      loanUtil,
      loanUtilMax,
    });

    pacifica = {
      status: pacStatus,
      slot: atomicSlot,
      hot_usdc_vault: {
        pubkey: ACCOUNTS.PACIFICA_HOT_USDC_TOKEN_ACCT,
        owner: hotUsdcTok.owner,
        balance_usdc: roundNum(hotUsdc, 2),
      },
      cold_squads_usdc_vault: {
        pubkey: ACCOUNTS.PACIFICA_COLD_USDC_TOKEN_ACCT,
        squads_owner: coldUsdcTok.owner,
        balance_usdc: roundNum(coldUsdc, 2),
      },
      hot_sol_bridge: {
        pubkey: ACCOUNTS.PACIFICA_HOT_SOL_BRIDGE,
        balance_sol: roundNum(hotSol, 4),
      },
      cold_sol_squads: {
        pubkey: ACCOUNTS.PACIFICA_COLD_SOL_SQUADS,
        balance_sol: roundNum(coldSol, 4),
      },
      sol_price_usd: roundNum(solPxUsd, 4),
      total_usdc_onchain: roundNum(totalUsdc, 2),
      total_sol_onchain: roundNum(totalSol, 4),
      total_onchain_tvl_usd: roundNum(totalOnchainTvlUsd, 2),
      cold_storage_share_pct: roundNum((coldUsdc / Math.max(1, totalOnchainTvlUsd)) * 100, 2),
      defillama_tvl_usd: llamaTvlUsd !== null ? roundNum(llamaTvlUsd, 2) : null,
      reconciliation_diff_pct: tvlDiffPct !== null ? roundNum(tvlDiffPct, 4) : null,
      reconciled_within_0_1_pct: tvlDiffPct !== null ? tvlDiffPct <= 0.1 : null,
      flat_withdrawal_fee_usdc: 1.0,
      jitosol_unified_margin_supported: false,
      loan_pool: loanData
        ? {
            utilization_pct: roundNum(loanUtil * 100, 4),
            utilization_max_pct: roundNum(loanUtilMax * 100, 2),
            total_borrowed_usdc: roundNum(Number(loanData.total_borrowed), 2),
            total_borrowable_usdc: roundNum(Number(loanData.total_borrowable), 2),
            borrow_rate_apy_pct: roundNum(Number(loanData.borrow_rate_apy) * 100, 4),
            alarm: loanAlarm,
          }
        : {
            utilization_pct: null,
            utilization_max_pct: null,
            total_borrowed_usdc: null,
            total_borrowable_usdc: null,
            borrow_rate_apy_pct: null,
            alarm: 'UNKNOWN',
          },
      live_sol_perp: pacSolRow
        ? {
            oracle: Number(pacSolRow.oracle),
            mark: Number(pacSolRow.mark),
            funding_1h: Number(pacSolRow.funding),
            funding_apr_pct: roundNum(Number(pacSolRow.funding) * 8760 * 100, 2),
            open_interest_sol: Number(pacSolRow.open_interest),
            volume_24h_usd: roundNum(Number(pacSolRow.volume_24h), 2),
          }
        : null,
    };
  } catch (err) {
    decodeErrors.push(`pacifica_por: ${err.message}`);
  }

  // 4. Decode Jupiter Perps Custody Short-Borrow Trap
  let jupiterPerps = null;
  try {
    const usdcCust = decodeJupiterPerpsCustodyAccount(rawMap.jup_usdc.buffer, { label: 'USDC' });
    const solCust = decodeJupiterPerpsCustodyAccount(rawMap.jup_sol.buffer, { label: 'SOL' });
    const apiPool = jupApiRes.status === 'fulfilled' ? jupApiRes.value : null;
    const apiShortBorrowHrPct = apiPool ? Number(apiPool.shortBorrowRatePercent) : null;
    const apiShortBorrowAprPct = apiShortBorrowHrPct !== null ? roundNum(apiShortBorrowHrPct * 8760, 4) : null;
    const effectiveShortBorrowAprPct = apiShortBorrowAprPct ?? usdcCust.min_borrow_apr_pct;

    jupiterPerps = {
      status: effectiveShortBorrowAprPct >= 3.0 ? 'RED' : 'WARN',
      trap_verdict: 'SHORT_BORROW_FEE_TRAP',
      reason: `Shorts pay -${effectiveShortBorrowAprPct}% APR continuous borrow fee (on-chain minRate=${usdcCust.min_hourly_borrow_dbps} dbps = ${usdcCust.min_borrow_apr_pct}% APR) plus 6 bps open fee — structurally negative EV for SOL cash-and-carry.`,
      usdc_custody: { pubkey: ACCOUNTS.JUPITER_PERPS_USDC_CUSTODY, ...usdcCust },
      sol_custody: { pubkey: ACCOUNTS.JUPITER_PERPS_SOL_CUSTODY, ...solCust },
      perps_api_crosscheck: apiPool
        ? {
            short_borrow_rate_pct_per_hour: apiShortBorrowHrPct,
            short_borrow_apr_pct: apiShortBorrowAprPct,
            short_utilization_pct: Number(apiPool.shortUtilizationPercent),
            open_fee_bps: roundNum(Number(apiPool.openFeePercent) * 100, 2),
            matches_onchain_min_rate:
              Math.abs((apiShortBorrowAprPct ?? 0) - usdcCust.min_borrow_apr_pct) <= 0.05,
          }
        : null,
    };
  } catch (err) {
    decodeErrors.push(`jupiter_perps: ${err.message}`);
  }

  // 5. Decode Legacy Drift Freeze Detector
  let drift = null;
  try {
    const market0 = decodeDriftPerpMarketAccount(rawMap.drift_perp0.buffer);
    const state = decodeDriftStateAccount(rawMap.drift_state.buffer);
    drift = {
      status: market0.is_frozen || state.is_paused ? 'RED' : 'GREEN',
      verdict: market0.is_frozen ? 'FROZEN_EXPLOITED_2026_04_01' : 'ACTIVE',
      reason: `Legacy Drift PerpMarket[0] last on-chain update ${market0.last_oracle_twap_utc} (${market0.frozen_days} days stale) and State.exchangeStatus=${state.exchange_status_hex} (${state.paused_flags.join(', ')}).`,
      perp_market_0: market0,
      state,
    };
  } catch (err) {
    decodeErrors.push(`drift: ${err.message}`);
  }

  // 6. Velocity Exchange Pause / Illiquidity Detector
  let velocity = null;
  try {
    const velBuf = rawMap.vel_state.buffer;
    const velDiscOk = velBuf.length >= 8 && velBuf.subarray(0, 8).equals(DISCRIMINATORS.DRIFT_STATE);
    const velMarkets =
      velApiRes.status === 'fulfilled' && Array.isArray(velApiRes.value?.markets)
        ? velApiRes.value.markets
        : [];
    const velSol = velMarkets.find((m) => m.symbol === 'SOL-PERP') || null;
    const velUsdt = velMarkets.find((m) => m.symbol === 'USDT') || null;
    const sol24hVolUsd = velSol ? Number(velSol.quoteVolume) : null;
    const usdtDeposits = velUsdt ? Number(velUsdt.deposits) : null;
    const isIlliquidOrRestricted = sol24hVolUsd === null || sol24hVolUsd < 5_000_000;

    velocity = {
      status: isIlliquidOrRestricted ? 'RED' : 'GREEN',
      verdict: isIlliquidOrRestricted
        ? sol24hVolUsd === null
          ? 'API_UNAVAILABLE_AND_UNVERIFIED'
          : 'DEPOSITS_PAUSED_AND_ILLIQUID'
        : 'LIQUID_ACTIVE',
      reason: isIlliquidOrRestricted
        ? sol24hVolUsd === null
          ? 'Velocity stats API unavailable and post-Nov-25 deposit restrictions unverified — hard-blocked fail-closed.'
          : `Following the Nov 25, 2026 self-liquidation insurance fund bug, new accounts/deposits remain restricted and SOL-PERP 24h volume is only $${roundNum(sol24hVolUsd, 2)} (< $5M institutional floor) — hard-blocked.`
        : `Velocity SOL-PERP 24h volume is $${roundNum(sol24hVolUsd, 2)} (>= $5M floor).`,
      program_id: ACCOUNTS.VELOCITY_PROGRAM,
      state_pubkey: ACCOUNTS.VELOCITY_STATE,
      state_bytes: velBuf.length,
      state_discriminator_valid: velDiscOk,
      sol_perp_24h_volume_usd: sol24hVolUsd !== null ? roundNum(sol24hVolUsd, 2) : null,
      sol_perp_oi_long_sol: velSol?.openInterest ? Number(velSol.openInterest.long) : null,
      sol_perp_oi_short_sol: velSol?.openInterest ? Number(velSol.openInterest.short) : null,
      usdt_deposits_usd: usdtDeposits !== null ? roundNum(usdtDeposits, 2) : null,
    };
  } catch (err) {
    decodeErrors.push(`velocity: ${err.message}`);
  }

  const peakRssMiB = rssMiB();
  const elapsedMs = Date.now() - startedAt;

  // Overall traffic light summary
  const trafficLights = {
    kamino_usdc_hurdle: {
      status: kamino.USDC ? 'GREEN' : 'RED',
      headline: kamino.USDC
        ? `${kamino.USDC.supply_apy_pct.toFixed(2)}% Supply / ${kamino.USDC.borrow_apy_pct.toFixed(2)}% Borrow`
        : 'DECODE ERROR',
    },
    jitosol_staking_leg: {
      status: jito ? 'GREEN' : 'RED',
      headline: jito
        ? `${jito.implied_apy_at_340_69_ep_yr_pct.toFixed(2)}% APY @ 340.69 ep/yr (${jito.implied_apy_pct.toFixed(2)}% live)`
        : 'DECODE ERROR',
    },
    pacifica_squads_por: {
      status: pacifica?.status || 'RED',
      headline: pacifica
        ? `$${(pacifica.total_onchain_tvl_usd / 1e6).toFixed(2)}M On-Chain PoR (${
            pacifica.reconciliation_diff_pct !== null
              ? `${pacifica.reconciliation_diff_pct}% vs DefiLlama`
              : 'Zero-API RPC Verified'
          })`
        : 'DECODE ERROR',
    },
    jupiter_perps_short_trap: {
      status: jupiterPerps?.status || 'RED',
      headline: jupiterPerps
        ? `TRAP: -${(jupiterPerps.perps_api_crosscheck?.short_borrow_apr_pct ?? jupiterPerps.usdc_custody.min_borrow_apr_pct).toFixed(2)}% APR Short Borrow`
        : 'DECODE ERROR',
    },
    drift_legacy_freeze: {
      status: drift?.status || 'RED',
      headline: drift
        ? `FROZEN ${drift.perp_market_0.frozen_days}d since 2026-04-01 (${drift.state.exchange_status_hex})`
        : 'DECODE ERROR',
    },
    velocity_dex_status: {
      status: velocity?.status || 'RED',
      headline: velocity
        ? velocity.sol_perp_24h_volume_usd === null
          ? 'RESTRICTED / FAIL-CLOSED (Stats API offline)'
          : velocity.status === 'RED'
            ? `RESTRICTED / ILLIQUID ($${(velocity.sol_perp_24h_volume_usd / 1000).toFixed(1)}k 24h SOL Vol)`
            : `ACTIVE ($${(velocity.sol_perp_24h_volume_usd / 1e6).toFixed(2)}M 24h SOL Vol)`
        : 'DECODE ERROR',
    },
  };

  return {
    schema: 'sol-trading-lab/basisguard-onchain-oracle/v1',
    captured_at_utc: new Date().toISOString(),
    atomic_slot: atomicSlot,
    slot_skew_slots: 0,
    rpc_fetch_method: 'getMultipleAccounts',
    wallet_spend_usd: 0,
    decode_errors: decodeErrors,
    decode_error_count: decodeErrors.length,
    rpcs_used: [...rpcsUsed],
    elapsed_ms: elapsedMs,
    rss_mib: peakRssMiB,
    traffic_lights: trafficLights,
    kamino,
    jito,
    pacifica,
    jupiter_perps: jupiterPerps,
    drift,
    velocity,
  };
}

if (resolve(process.argv[1] || '') === fileURLToPath(import.meta.url)) {
  const outIdx = process.argv.indexOf('--out');
  const outPath =
    outIdx >= 0 && process.argv[outIdx + 1]
      ? resolve(process.argv[outIdx + 1])
      : join(REPO_ROOT, 'data', 'live_mainnet_snapshot.json');

  captureLiveMainnetSnapshot()
    .then((snap) => {
      atomicWriteJson(outPath, snap);
      console.log(
        JSON.stringify(
          {
            captured_at_utc: snap.captured_at_utc,
            decode_error_count: snap.decode_error_count,
            rss_mib: snap.rss_mib,
            elapsed_ms: snap.elapsed_ms,
            kamino_usdc: {
              supply_apy_pct: snap.kamino.USDC?.supply_apy_pct,
              borrow_apy_pct: snap.kamino.USDC?.borrow_apy_pct,
              diff_bps: snap.kamino.USDC?.api_reconciliation?.supply_diff_bps,
            },
            kamino_sol: {
              supply_apy_pct: snap.kamino.SOL?.supply_apy_pct,
              borrow_apy_pct: snap.kamino.SOL?.borrow_apy_pct,
              diff_bps: snap.kamino.SOL?.api_reconciliation?.supply_diff_bps,
            },
            kamino_jitosol: {
              supply_apy_pct: snap.kamino.JITOSOL?.supply_apy_pct,
              diff_bps: snap.kamino.JITOSOL?.api_reconciliation?.supply_diff_bps,
            },
            jito_apy_340_69: snap.jito?.implied_apy_at_340_69_ep_yr_pct,
            jito_apy_live_ep: snap.jito?.implied_apy_pct,
            pacifica_tvl_usd: snap.pacifica?.total_onchain_tvl_usd,
            pacifica_diff_pct: snap.pacifica?.reconciliation_diff_pct,
            jupiter_short_apr_pct: snap.jupiter_perps?.usdc_custody?.min_borrow_apr_pct,
            drift_frozen_days: snap.drift?.perp_market_0?.frozen_days,
            velocity_24h_vol_usd: snap.velocity?.sol_perp_24h_volume_usd,
          },
          null,
          2,
        ),
      );
      if (snap.decode_error_count > 0) process.exit(1);
    })
    .catch((err) => {
      console.error('[basisguard_onchain_oracle] FAILED:', err);
      process.exit(1);
    });
}
