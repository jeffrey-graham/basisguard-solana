#!/usr/bin/env node
/**
 * src/execution_adapter.mjs — Zero-Dependency Solana-Native BasisGuard v2 Dry-Run Execution Adapter.
 *
 * Bit-for-bit ABI parity with the frozen Phase 1.5 Rust v2 SBFv3 program
 * (`programs/basisguard-guardian/src/{lib.rs,guardian.rs,vault.rs,market.rs}`):
 *   - All 21 instruction wire encoders (`0x00..=0x0A`, `0x10..=0x15`, `0x20..=0x23`)
 *   - All 5 canonical PDA derivations (`BGG2`, `BGV2`, `BGR2`, `BGM2`, `BGP2`)
 *   - All 5 binary account decoders (`BGG2 320B`, `BGV2 224B`, `BGR2 80B`, `BGM2 224B`, `BGP2 96B`)
 *     plus `BGG1 256B` v1 read-only fallback
 *   - Exact BigInt ERC-4626 virtual-offset (`VIRTUAL_SHARES = 1_000n`, `VIRTUAL_ASSETS = 1n`)
 *     vault math, linear yield vesting (`currentLockedYield`), sole-LP dust-share warnings
 *     (`remainingShares < 10 * VIRTUAL_SHARES`), and pari-mutuel `BasisMarket` odds & payouts
 *   - Strictly `DRY_RUN_ONLY = true` live-intent validator & transaction planner for 100%
 *     Solana-native JitoSOL (Jupiter) + Pacifica Short SOL-PERP + Kamino USDC carry ($0 live spend)
 */

import { createHash } from 'node:crypto';

export const DRY_RUN_ONLY = true;
export const STATE_VERSION = 2;

// ---------------------------------------------------------------------------
// PDA Seeds, Magics, Sizes & SPL Constants
// ---------------------------------------------------------------------------
export const PDA_SPEC = Object.freeze({
  GUARDIAN_V1: Object.freeze({ seed: 'basisguard-guardian-v1', magic: 'BGG1', version: 1, len: 256 }),
  GUARDIAN: Object.freeze({ seed: 'basisguard-guardian-v2', magic: 'BGG2', version: 2, len: 320 }),
  VAULT: Object.freeze({ seed: 'basisguard-vault-v2', magic: 'BGV2', version: 2, len: 224 }),
  RECEIPT: Object.freeze({ seed: 'basisguard-receipt-v2', magic: 'BGR2', version: 2, len: 80 }),
  MARKET: Object.freeze({ seed: 'basisguard-market-v2', magic: 'BGM2', version: 2, len: 224 }),
  POSITION: Object.freeze({ seed: 'basisguard-position-v2', magic: 'BGP2', version: 2, len: 96 }),
});

export const SYSTEM_PROGRAM_ID = '11111111111111111111111111111111';
export const SPL_TOKEN_PROGRAM_ID = 'TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA';
export const SYSVAR_INSTRUCTIONS_ID = 'Sysvar1nstructions1111111111111111111111111';
export const SYSVAR_CLOCK_ID = 'SysvarC1ock11111111111111111111111111111111';

// ---------------------------------------------------------------------------
// 21 Instruction Tags & Exact Wire Lengths
// ---------------------------------------------------------------------------
export const IX = Object.freeze({
  INITIALIZE: 0x00,
  PROPOSE_POLICY_CHANGE: 0x01,
  EXECUTE_POLICY_CHANGE: 0x02,
  CANCEL_POLICY_CHANGE: 0x03,
  EMERGENCY_PAUSE: 0x04,
  PUBLISH_REGIME_CHECKPOINT: 0x05,
  VALIDATE_EXECUTION_INTENT: 0x06,
  REVOKE_OPERATOR: 0x07,
  PROPOSE_ADMIN_TRANSFER: 0x08,
  ACCEPT_ADMIN_TRANSFER: 0x09,
  CANCEL_ADMIN_TRANSFER: 0x0a,

  INIT_VAULT: 0x10,
  VAULT_DEPOSIT: 0x11,
  VAULT_ALLOCATE: 0x12,
  VAULT_RETURN: 0x13,
  VAULT_WITHDRAW: 0x14,
  VAULT_REALIZE_LOSS: 0x15,

  CREATE_MARKET: 0x20,
  PLACE_BET: 0x21,
  RESOLVE_MARKET: 0x22,
  CLAIM_PAYOUT: 0x23,
});

export const WIRE_LENGTHS = Object.freeze({
  INITIALIZE_DEFAULT: 1,
  INITIALIZE_WITH_OPERATOR: 33,
  PROPOSE_POLICY_CHANGE: 76,
  EXECUTE_POLICY_CHANGE: 9,
  CANCEL_POLICY_CHANGE: 9,
  EMERGENCY_PAUSE: 9,
  PUBLISH_REGIME_CHECKPOINT: 17,
  VALIDATE_EXECUTION_INTENT: 28,
  REVOKE_OPERATOR: 9,
  PROPOSE_ADMIN_TRANSFER: 41,
  ACCEPT_ADMIN_TRANSFER: 9,
  CANCEL_ADMIN_TRANSFER: 9,
  INIT_VAULT: 25,
  VAULT_DEPOSIT: 17,
  VAULT_ALLOCATE: 35,
  VAULT_RETURN: 17,
  VAULT_WITHDRAW: 17,
  VAULT_REALIZE_LOSS: 17,
  CREATE_MARKET: 73,
  PLACE_BET: 18,
  RESOLVE_MARKET: 18,
  CLAIM_PAYOUT: 9,
});

// ---------------------------------------------------------------------------
// Venue Masks, Intent Modes, Market Sides/Outcomes & Constitutional Bounds
// ---------------------------------------------------------------------------
export const VENUE = Object.freeze({
  PACIFICA: 1 << 0,
  HYPERLIQUID: 1 << 1,
  LEGACY_DRIFT: 1 << 2,
  VELOCITY: 1 << 3,
  JUPITER_PERPS: 1 << 4,
});

export const ALLOWED_UNIVERSE_MASK = VENUE.PACIFICA | VENUE.HYPERLIQUID; // 0x0003
export const EXPLICIT_BLOCKED_VENUE_MASK = VENUE.LEGACY_DRIFT | VENUE.VELOCITY | VENUE.JUPITER_PERPS; // 0x001C
export const HARD_BLOCKED_VENUE_MASK = (~ALLOWED_UNIVERSE_MASK) & 0xffff; // 0xFFFC

export const INTENT_MODE = Object.freeze({
  OPEN: 0,
  REDUCE_ONLY: 1,
});

export const MARKET_SIDE = Object.freeze({
  YES: 1,
  NO: 2,
});

export const MARKET_OUTCOME = Object.freeze({
  UNRESOLVED: 0,
  YES: 1,
  NO: 2,
  INVALID: 3,
});

export const POLICY_BOUNDS = Object.freeze({
  DEFAULT_MAX_SPREAD_BPS: 15,
  HARD_MIN_SPREAD_BPS: 5,
  HARD_CAP_SPREAD_BPS: 50,

  DEFAULT_MAX_ABS_BASIS_BPS: 25,
  HARD_MIN_ABS_BASIS_BPS: 5,
  HARD_CAP_ABS_BASIS_BPS: 100,

  DEFAULT_MAX_NOTIONAL_DRIFT_BPS: 11_000,
  HARD_MIN_DRIFT_BPS: 10_200,
  HARD_CAP_DRIFT_BPS: 12_000,

  DEFAULT_MAX_PERP_LEVERAGE_BPS: 35_000,
  HARD_MIN_LEVERAGE_BPS: 20_000,
  HARD_CAP_LEVERAGE_BPS: 50_000,

  DEFAULT_MIN_ACCOUNT_USD: 2_000n,
  HARD_FLOOR_MIN_ACCOUNT_USD: 2_000n,
  HARD_CAP_MIN_ACCOUNT_USD: 1_000_000n,

  DEFAULT_MIN_CP_PROB_BPS: 5_000,
  HARD_MIN_CP_PROB_BPS: 3_000,
  HARD_CAP_CP_PROB_BPS: 9_000,

  DEFAULT_MAX_CP_AGE_SECS: 3_600,
  HARD_MIN_CP_AGE_SECS: 60,
  HARD_CAP_CP_AGE_SECS: 86_400,

  MIN_TIMELOCK_SECS: 86_400n,
  DEFAULT_TIMELOCK_SECS: 172_800n,
  MAX_TIMELOCK_SECS: 604_800n,

  MAX_VALID_UNTIL_WINDOW_SECS: 300n,
  MAX_YIELD_VESTING_SECS: 604_800n,
});

// Exact ERC-4626 virtual offsets matching `vault.rs`
export const VIRTUAL_SHARES = 1_000n;
export const VIRTUAL_ASSETS = 1n;
export const SOLE_LP_DUST_SHARE_WARNING_THRESHOLD = 10n * VIRTUAL_SHARES; // 10_000n

// All 34 Custom ProgramError codes (`6000..=6033`) matching `lib.rs`
export const ERRORS = Object.freeze({
  ERR_INVALID_ADMIN: 6000,
  ERR_INVALID_PDA: 6001,
  ERR_INVALID_INSTRUCTIONS_SYSVAR: 6002,
  ERR_DURABLE_NONCE_FORBIDDEN: 6003,
  ERR_INVALID_CLOCK: 6004,
  ERR_DEADLINE_OUT_OF_BOUNDS: 6005,
  ERR_UNAUTHORIZED: 6006,
  ERR_GUARDIAN_PAUSED: 6007,
  ERR_POLICY_OUT_OF_BOUNDS: 6008,
  ERR_PROPOSAL_ALREADY_PENDING: 6009,
  ERR_NO_PENDING_PROPOSAL: 6010,
  ERR_TIMELOCK_NOT_MATURED: 6011,
  ERR_VENUE_HARD_BLOCKED: 6012,
  ERR_VENUE_NOT_ALLOWED: 6013,
  ERR_SPREAD_EXCEEDS_CAP: 6014,
  ERR_BASIS_EXCEEDS_CAP: 6015,
  ERR_NOTIONAL_DRIFT_EXCEEDS_CAP: 6016,
  ERR_LEVERAGE_EXCEEDS_CAP: 6017,
  ERR_ACCOUNT_BELOW_MIN_USD: 6018,
  ERR_CLOCK_ROLLBACK: 6019,
  ERR_INVALID_OPERATOR: 6020,
  ERR_CHECKPOINT_MISSING: 6021,
  ERR_CHECKPOINT_STALE: 6022,
  ERR_REGIME_PROB_BELOW_MIN: 6023,
  ERR_VENUE_NOT_IN_CHECKPOINT: 6024,
  ERR_INVALID_TOKEN_ACCOUNT: 6025,
  ERR_INSUFFICIENT_LIQUIDITY: 6026,
  ERR_ALLOCATION_CAP_EXCEEDED: 6027,
  ERR_MARKET_CLOSED: 6028,
  ERR_MARKET_NOT_RESOLVABLE: 6029,
  ERR_MARKET_ALREADY_RESOLVED: 6030,
  ERR_ALREADY_CLAIMED: 6031,
  ERR_ZERO_AMOUNT: 6032,
  ERR_LOSS_EXCEEDS_ALLOCATED: 6033,
});

export const ERROR_NAME_BY_CODE = Object.freeze(
  Object.fromEntries(Object.entries(ERRORS).map(([name, code]) => [code, name])),
);

// ---------------------------------------------------------------------------
// Zero-Dependency Base58 & Ed25519 Off-Curve PDA Derivation
// ---------------------------------------------------------------------------
const B58_ALPHABET = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';
const B58_MAP = new Map([...B58_ALPHABET].map((ch, idx) => [ch, BigInt(idx)]));
const ZERO_PUBKEY_BYTES = new Uint8Array(32);

export function encodeBase58(bytes) {
  const buf = bytes instanceof Uint8Array ? bytes : Uint8Array.from(bytes);
  let n = 0n;
  for (let i = 0; i < buf.length; i++) n = (n << 8n) + BigInt(buf[i]);
  let out = '';
  while (n > 0n) {
    out = B58_ALPHABET[Number(n % 58n)] + out;
    n /= 58n;
  }
  for (let i = 0; i < buf.length; i++) {
    if (buf[i] === 0) out = `1${out}`;
    else break;
  }
  return out || '1';
}

export function decodeBase58(text) {
  if (typeof text !== 'string' || text.length === 0) {
    throw new TypeError('Base58 string must be non-empty');
  }
  let n = 0n;
  for (let i = 0; i < text.length; i++) {
    const v = B58_MAP.get(text[i]);
    if (v === undefined) throw new RangeError(`Invalid Base58 character: ${text[i]}`);
    n = n * 58n + v;
  }
  const bytes = [];
  while (n > 0n) {
    bytes.push(Number(n & 0xffn));
    n >>= 8n;
  }
  bytes.reverse();
  let pad = 0;
  for (let i = 0; i < text.length; i++) {
    if (text[i] === '1') pad++;
    else break;
  }
  const out = new Uint8Array(pad + bytes.length);
  out.set(bytes, pad);
  return out;
}

export function toPubkeyBytes(pubkeyOrBytes, label = 'pubkey') {
  if (pubkeyOrBytes instanceof Uint8Array) {
    if (pubkeyOrBytes.length !== 32) {
      throw new RangeError(`${label} must be 32 bytes, got ${pubkeyOrBytes.length}`);
    }
    return pubkeyOrBytes;
  }
  if (typeof pubkeyOrBytes === 'string') {
    const raw = decodeBase58(pubkeyOrBytes);
    if (raw.length !== 32) {
      throw new RangeError(`${label} Base58 decoded to ${raw.length} bytes, expected 32`);
    }
    return raw;
  }
  throw new TypeError(`${label} must be a Base58 string or 32-byte Uint8Array`);
}

export function isZeroPubkey(pubkeyOrBytes) {
  const b = toPubkeyBytes(pubkeyOrBytes);
  for (let i = 0; i < 32; i++) {
    if (b[i] !== 0) return false;
  }
  return true;
}

export const ZERO_PUBKEY_B58 = encodeBase58(ZERO_PUBKEY_BYTES);

// Pure BigInt Ed25519 curve membership test (matches Solana SVM `Pubkey::find_program_address`)
const ED25519_P = (1n << 255n) - 19n;

function modP(a) {
  const r = a % ED25519_P;
  return r >= 0n ? r : r + ED25519_P;
}

function modPow(base, exp, mod) {
  let result = 1n;
  let b = ((base % mod) + mod) % mod;
  let e = exp;
  while (e > 0n) {
    if ((e & 1n) === 1n) result = (result * b) % mod;
    e >>= 1n;
    b = (b * b) % mod;
  }
  return result;
}

const ED25519_D = modP(-121665n * modPow(121666n, ED25519_P - 2n, ED25519_P));
const ED25519_SQRT_M1 = modPow(2n, (ED25519_P - 1n) / 4n, ED25519_P);

export function isOnEd25519Curve(bytes32) {
  if (!(bytes32 instanceof Uint8Array) || bytes32.length !== 32) return false;
  let y = 0n;
  for (let i = 31; i >= 0; i--) y = (y << 8n) | BigInt(bytes32[i]);
  const sign = Number((y >> 255n) & 1n);
  y &= (1n << 255n) - 1n;
  if (y >= ED25519_P) return false;

  const y2 = modP(y * y);
  const u = modP(y2 - 1n);
  const v = modP(ED25519_D * y2 + 1n);
  const v3 = modP(v * v * v);
  const v7 = modP(v3 * v3 * v);
  let x = modP(u * v3 * modPow(modP(u * v7), (ED25519_P - 5n) / 8n, ED25519_P));
  const vx2 = modP(v * x * x);
  if (vx2 === u) {
    // valid root
  } else if (vx2 === modP(-u)) {
    x = modP(x * ED25519_SQRT_M1);
  } else {
    return false;
  }
  if (x === 0n && sign === 1) return false;
  return true;
}

const PDA_MARKER = Buffer.from('ProgramDerivedAddress', 'utf8');

export function findProgramAddress(seeds, programId) {
  const progBytes = toPubkeyBytes(programId, 'programId');
  const seedBufs = seeds.map((s) => (typeof s === 'string' ? Buffer.from(s, 'utf8') : Buffer.from(s)));
  for (let bump = 255; bump >= 0; bump--) {
    const h = createHash('sha256');
    for (const s of seedBufs) h.update(s);
    h.update(Buffer.from([bump]));
    h.update(progBytes);
    h.update(PDA_MARKER);
    const digest = new Uint8Array(h.digest());
    if (!isOnEd25519Curve(digest)) {
      return { address: encodeBase58(digest), bytes: digest, bump };
    }
  }
  throw new Error('Unable to derive off-curve PDA');
}

export function deriveGuardianPda(programId, initialAdmin, seed = PDA_SPEC.GUARDIAN.seed) {
  return findProgramAddress([seed, toPubkeyBytes(initialAdmin, 'initialAdmin')], programId);
}

export function deriveVaultPda(programId, guardianPda, mint) {
  return findProgramAddress(
    [PDA_SPEC.VAULT.seed, toPubkeyBytes(guardianPda, 'guardianPda'), toPubkeyBytes(mint, 'mint')],
    programId,
  );
}

export function deriveReceiptPda(programId, vaultPda, depositor) {
  return findProgramAddress(
    [PDA_SPEC.RECEIPT.seed, toPubkeyBytes(vaultPda, 'vaultPda'), toPubkeyBytes(depositor, 'depositor')],
    programId,
  );
}

export function deriveMarketPda(programId, guardianPda, marketId) {
  const idBuf = new Uint8Array(8);
  new DataView(idBuf.buffer).setBigUint64(0, toBigU64(marketId, 'marketId'), true);
  return findProgramAddress([PDA_SPEC.MARKET.seed, toPubkeyBytes(guardianPda, 'guardianPda'), idBuf], programId);
}

export function derivePositionPda(programId, marketPda, bettor) {
  return findProgramAddress(
    [PDA_SPEC.POSITION.seed, toPubkeyBytes(marketPda, 'marketPda'), toPubkeyBytes(bettor, 'bettor')],
    programId,
  );
}

// ---------------------------------------------------------------------------
// Strict Integer Coercion Helpers (Little-Endian Wire Safety)
// ---------------------------------------------------------------------------
const U16_MAX = 0xffff;
const I16_MIN = -32768;
const I16_MAX = 32767;
const U32_MAX = 0xffffffff;
const U64_MAX = (1n << 64n) - 1n;
const I64_MIN = -(1n << 63n);
const I64_MAX = (1n << 63n) - 1n;

function toU8(v, name) {
  const n = Number(v);
  if (!Number.isInteger(n) || n < 0 || n > 255) throw new RangeError(`${name} out of u8 range: ${v}`);
  return n;
}

function toU16(v, name) {
  const n = Number(v);
  if (!Number.isInteger(n) || n < 0 || n > U16_MAX) throw new RangeError(`${name} out of u16 range: ${v}`);
  return n;
}

function toI16(v, name) {
  const n = Number(v);
  if (!Number.isInteger(n) || n < I16_MIN || n > I16_MAX) throw new RangeError(`${name} out of i16 range: ${v}`);
  return n;
}

function toU32(v, name) {
  const n = Number(v);
  if (!Number.isInteger(n) || n < 0 || n > U32_MAX) throw new RangeError(`${name} out of u32 range: ${v}`);
  return n;
}

function toBigU64(v, name) {
  const b = typeof v === 'bigint' ? v : BigInt(v);
  if (b < 0n || b > U64_MAX) throw new RangeError(`${name} out of u64 range: ${v}`);
  return b;
}

function toBigI64(v, name) {
  const b = typeof v === 'bigint' ? v : BigInt(v);
  if (b < I64_MIN || b > I64_MAX) throw new RangeError(`${name} out of i64 range: ${v}`);
  return b;
}

function toFixedBytes32(v, name) {
  if (typeof v === 'string') {
    if (/^[0-9a-fA-F]{64}$/.test(v)) return Uint8Array.from(Buffer.from(v, 'hex'));
    return toPubkeyBytes(v, name);
  }
  if (v instanceof Uint8Array && v.length === 32) return v;
  throw new RangeError(`${name} must be 32 bytes, 64-char hex, or Base58 pubkey`);
}

function makeBuf(len, tag) {
  const buf = new Uint8Array(len);
  buf[0] = toU8(tag, 'tag');
  return { buf, dv: new DataView(buf.buffer) };
}

// ---------------------------------------------------------------------------
// All 21 Exact v2 Wire Encoders (`0x00..=0x23`)
// ---------------------------------------------------------------------------

/** `0x00 Initialize` — 1B (operator=admin) or 33B (explicit operator) */
export function encodeInitialize(operator = null) {
  if (operator == null) return new Uint8Array([IX.INITIALIZE]);
  const opBytes = toPubkeyBytes(operator, 'operator');
  const buf = new Uint8Array(WIRE_LENGTHS.INITIALIZE_WITH_OPERATOR);
  buf[0] = IX.INITIALIZE;
  buf.set(opBytes, 1);
  return buf;
}

/** `0x01 ProposePolicyChange` — 76B (`[60..68] timelock`, `[68..70] min_cp_prob`, `[70..74] max_cp_age`, `[74..76] reserved==0`) */
export function encodeProposePolicyChange({
  validUntilTs,
  newOperator,
  maxSpreadBps = POLICY_BOUNDS.DEFAULT_MAX_SPREAD_BPS,
  maxAbsBasisBps = POLICY_BOUNDS.DEFAULT_MAX_ABS_BASIS_BPS,
  maxNotionalDriftBps = POLICY_BOUNDS.DEFAULT_MAX_NOTIONAL_DRIFT_BPS,
  maxPerpLeverageBps = POLICY_BOUNDS.DEFAULT_MAX_PERP_LEVERAGE_BPS,
  minAccountUsd = POLICY_BOUNDS.DEFAULT_MIN_ACCOUNT_USD,
  allowedVenueMask = ALLOWED_UNIVERSE_MASK,
  unpauseOnExecute = 0,
  newTimelockSecs = POLICY_BOUNDS.DEFAULT_TIMELOCK_SECS,
  minCpProbBps = POLICY_BOUNDS.DEFAULT_MIN_CP_PROB_BPS,
  maxCpAgeSecs = POLICY_BOUNDS.DEFAULT_MAX_CP_AGE_SECS,
  reserved = 0,
}) {
  const { buf, dv } = makeBuf(WIRE_LENGTHS.PROPOSE_POLICY_CHANGE, IX.PROPOSE_POLICY_CHANGE);
  dv.setBigInt64(1, toBigI64(validUntilTs, 'validUntilTs'), true);
  buf.set(toPubkeyBytes(newOperator, 'newOperator'), 9);
  dv.setUint16(41, toU16(maxSpreadBps, 'maxSpreadBps'), true);
  dv.setUint16(43, toU16(maxAbsBasisBps, 'maxAbsBasisBps'), true);
  dv.setUint16(45, toU16(maxNotionalDriftBps, 'maxNotionalDriftBps'), true);
  dv.setUint16(47, toU16(maxPerpLeverageBps, 'maxPerpLeverageBps'), true);
  dv.setBigUint64(49, toBigU64(minAccountUsd, 'minAccountUsd'), true);
  dv.setUint16(57, toU16(allowedVenueMask, 'allowedVenueMask'), true);
  let unpauseByte;
  if (typeof unpauseOnExecute === 'boolean') {
    unpauseByte = unpauseOnExecute ? 1 : 0;
  } else {
    unpauseByte = toU8(unpauseOnExecute, 'unpauseOnExecute');
    if (unpauseByte > 1) throw new RangeError(`unpauseOnExecute must be 0, 1, or boolean, got: ${unpauseOnExecute}`);
  }
  buf[59] = unpauseByte;
  dv.setBigInt64(60, toBigI64(newTimelockSecs, 'newTimelockSecs'), true);
  dv.setUint16(68, toU16(minCpProbBps, 'minCpProbBps'), true);
  dv.setUint32(70, toU32(maxCpAgeSecs, 'maxCpAgeSecs'), true);
  dv.setUint16(74, toU16(reserved, 'reserved'), true);
  return buf;
}

/** Shared 9B encoder for `0x02/0x03/0x04/0x07/0x09/0x0A/0x23` (`tag + valid_until_ts: i64 LE`) */
export function encodeTimestampOnlyIx(tag, validUntilTs) {
  const { buf, dv } = makeBuf(9, tag);
  dv.setBigInt64(1, toBigI64(validUntilTs, 'validUntilTs'), true);
  return buf;
}

export const encodeExecutePolicyChange = (validUntilTs) => encodeTimestampOnlyIx(IX.EXECUTE_POLICY_CHANGE, validUntilTs);
export const encodeCancelPolicyChange = (validUntilTs) => encodeTimestampOnlyIx(IX.CANCEL_POLICY_CHANGE, validUntilTs);
export const encodeEmergencyPause = (validUntilTs) => encodeTimestampOnlyIx(IX.EMERGENCY_PAUSE, validUntilTs);
export const encodeRevokeOperator = (validUntilTs) => encodeTimestampOnlyIx(IX.REVOKE_OPERATOR, validUntilTs);
export const encodeAcceptAdminTransfer = (validUntilTs) => encodeTimestampOnlyIx(IX.ACCEPT_ADMIN_TRANSFER, validUntilTs);
export const encodeCancelAdminTransfer = (validUntilTs) => encodeTimestampOnlyIx(IX.CANCEL_ADMIN_TRANSFER, validUntilTs);

/** `0x05 PublishRegimeCheckpoint` — 17B */
export function encodePublishRegimeCheckpoint({ validUntilTs, prob7dBps, spreadBps, basisBps, venueMask }) {
  const { buf, dv } = makeBuf(WIRE_LENGTHS.PUBLISH_REGIME_CHECKPOINT, IX.PUBLISH_REGIME_CHECKPOINT);
  dv.setBigInt64(1, toBigI64(validUntilTs, 'validUntilTs'), true);
  dv.setUint16(9, toU16(prob7dBps, 'prob7dBps'), true);
  dv.setUint16(11, toU16(spreadBps, 'spreadBps'), true);
  dv.setInt16(13, toI16(basisBps, 'basisBps'), true);
  dv.setUint16(15, toU16(venueMask, 'venueMask'), true);
  return buf;
}

/** `0x06 ValidateExecutionIntent` — 28B (`[27] mode: 0=OPEN | 1=REDUCE_ONLY`) */
export function encodeValidateExecutionIntent({
  validUntilTs,
  venueBit,
  spreadBps,
  basisBps,
  driftBps,
  perpLevBps,
  accountUsd,
  mode = INTENT_MODE.OPEN,
}) {
  const { buf, dv } = makeBuf(WIRE_LENGTHS.VALIDATE_EXECUTION_INTENT, IX.VALIDATE_EXECUTION_INTENT);
  dv.setBigInt64(1, toBigI64(validUntilTs, 'validUntilTs'), true);
  dv.setUint16(9, toU16(venueBit, 'venueBit'), true);
  dv.setUint16(11, toU16(spreadBps, 'spreadBps'), true);
  dv.setInt16(13, toI16(basisBps, 'basisBps'), true);
  dv.setUint16(15, toU16(driftBps, 'driftBps'), true);
  dv.setUint16(17, toU16(perpLevBps, 'perpLevBps'), true);
  dv.setBigUint64(19, toBigU64(accountUsd, 'accountUsd'), true);
  buf[27] = toU8(mode, 'mode');
  return buf;
}

/** `0x08 ProposeAdminTransfer` — 41B */
export function encodeProposeAdminTransfer({ validUntilTs, newAdmin }) {
  const { buf, dv } = makeBuf(WIRE_LENGTHS.PROPOSE_ADMIN_TRANSFER, IX.PROPOSE_ADMIN_TRANSFER);
  dv.setBigInt64(1, toBigI64(validUntilTs, 'validUntilTs'), true);
  buf.set(toPubkeyBytes(newAdmin, 'newAdmin'), 9);
  return buf;
}

/** `0x10 InitVault` — 25B (`[9..17] max_allocation_raw`, `[17..25] yield_vesting_secs <= 604_800`) */
export function encodeInitVault({ validUntilTs, maxAllocationRaw, yieldVestingSecs = 0n }) {
  const { buf, dv } = makeBuf(WIRE_LENGTHS.INIT_VAULT, IX.INIT_VAULT);
  dv.setBigInt64(1, toBigI64(validUntilTs, 'validUntilTs'), true);
  dv.setBigUint64(9, toBigU64(maxAllocationRaw, 'maxAllocationRaw'), true);
  dv.setBigUint64(17, toBigU64(yieldVestingSecs, 'yieldVestingSecs'), true);
  return buf;
}

function encodeVaultU64Ix(tag, validUntilTs, amountRaw, label) {
  const { buf, dv } = makeBuf(17, tag);
  dv.setBigInt64(1, toBigI64(validUntilTs, 'validUntilTs'), true);
  dv.setBigUint64(9, toBigU64(amountRaw, label), true);
  return buf;
}

/** `0x11 VaultDeposit` — 17B */
export const encodeVaultDeposit = ({ validUntilTs, amountRaw }) =>
  encodeVaultU64Ix(IX.VAULT_DEPOSIT, validUntilTs, amountRaw, 'amountRaw');

/** `0x12 VaultAllocate` — 35B */
export function encodeVaultAllocate({
  validUntilTs,
  amountRaw,
  venueBit,
  spreadBps,
  basisBps,
  driftBps,
  perpLevBps,
  accountUsd,
}) {
  const { buf, dv } = makeBuf(WIRE_LENGTHS.VAULT_ALLOCATE, IX.VAULT_ALLOCATE);
  dv.setBigInt64(1, toBigI64(validUntilTs, 'validUntilTs'), true);
  dv.setBigUint64(9, toBigU64(amountRaw, 'amountRaw'), true);
  dv.setUint16(17, toU16(venueBit, 'venueBit'), true);
  dv.setUint16(19, toU16(spreadBps, 'spreadBps'), true);
  dv.setInt16(21, toI16(basisBps, 'basisBps'), true);
  dv.setUint16(23, toU16(driftBps, 'driftBps'), true);
  dv.setUint16(25, toU16(perpLevBps, 'perpLevBps'), true);
  dv.setBigUint64(27, toBigU64(accountUsd, 'accountUsd'), true);
  return buf;
}

/** `0x13 VaultReturn` — 17B */
export const encodeVaultReturn = ({ validUntilTs, amountRaw }) =>
  encodeVaultU64Ix(IX.VAULT_RETURN, validUntilTs, amountRaw, 'amountRaw');

/** `0x14 VaultWithdraw` — 17B */
export const encodeVaultWithdraw = ({ validUntilTs, sharesToBurn }) =>
  encodeVaultU64Ix(IX.VAULT_WITHDRAW, validUntilTs, sharesToBurn, 'sharesToBurn');

/** `0x15 VaultRealizeLoss` — 17B */
export const encodeVaultRealizeLoss = ({ validUntilTs, lossRaw }) =>
  encodeVaultU64Ix(IX.VAULT_REALIZE_LOSS, validUntilTs, lossRaw, 'lossRaw');

/** `0x20 CreateMarket` — 73B */
export function encodeCreateMarket({ validUntilTs, marketId, closeTs, resolveTs, targetCarryBps, questionHash }) {
  const { buf, dv } = makeBuf(WIRE_LENGTHS.CREATE_MARKET, IX.CREATE_MARKET);
  dv.setBigInt64(1, toBigI64(validUntilTs, 'validUntilTs'), true);
  dv.setBigUint64(9, toBigU64(marketId, 'marketId'), true);
  dv.setBigInt64(17, toBigI64(closeTs, 'closeTs'), true);
  dv.setBigInt64(25, toBigI64(resolveTs, 'resolveTs'), true);
  dv.setBigInt64(33, toBigI64(targetCarryBps, 'targetCarryBps'), true);
  buf.set(toFixedBytes32(questionHash, 'questionHash'), 41);
  return buf;
}

/** `0x21 PlaceBet` — 18B */
export function encodePlaceBet({ validUntilTs, side, amountRaw }) {
  const { buf, dv } = makeBuf(WIRE_LENGTHS.PLACE_BET, IX.PLACE_BET);
  dv.setBigInt64(1, toBigI64(validUntilTs, 'validUntilTs'), true);
  buf[9] = toU8(side, 'side');
  dv.setBigUint64(10, toBigU64(amountRaw, 'amountRaw'), true);
  return buf;
}

/** `0x22 ResolveMarket` — 18B */
export function encodeResolveMarket({ validUntilTs, outcome, realizedCarryBps }) {
  const { buf, dv } = makeBuf(WIRE_LENGTHS.RESOLVE_MARKET, IX.RESOLVE_MARKET);
  dv.setBigInt64(1, toBigI64(validUntilTs, 'validUntilTs'), true);
  buf[9] = toU8(outcome, 'outcome');
  dv.setBigInt64(10, toBigI64(realizedCarryBps, 'realizedCarryBps'), true);
  return buf;
}

/** `0x23 ClaimPayout` — 9B */
export const encodeClaimPayout = (validUntilTs) => encodeTimestampOnlyIx(IX.CLAIM_PAYOUT, validUntilTs);

// ---------------------------------------------------------------------------
// All 5 Exact Binary Account Decoders (+ BGG1 v1 fallback)
// ---------------------------------------------------------------------------
function toU8View(raw) {
  const u8 = raw instanceof Uint8Array ? raw : Uint8Array.from(raw);
  return { u8, dv: new DataView(u8.buffer, u8.byteOffset, u8.byteLength) };
}

function readAscii(u8, start, end) {
  let s = '';
  for (let i = start; i < end; i++) s += String.fromCharCode(u8[i]);
  return s;
}

/** Decodes `GuardianState` (`BGG2`, 320B) or `BGG1` (256B fallback when `allowV1 = true`). */
export function decodeGuardianState(raw, { allowV1 = false } = {}) {
  const { u8, dv } = toU8View(raw);
  if (u8.length < 8) throw new RangeError(`Guardian account too small: ${u8.length}B`);
  const magic = readAscii(u8, 0, 4);
  const version = u8[4];

  if (magic === 'BGG1' && allowV1) {
    if (version !== PDA_SPEC.GUARDIAN_V1.version) {
      throw new Error(`Invalid BGG1 Guardian header: magic=${magic} version=${version}`);
    }
    if (u8.length < PDA_SPEC.GUARDIAN_V1.len) {
      throw new RangeError(`BGG1 account too small: ${u8.length}B < 256B`);
    }
    return {
      magic,
      version,
      bump: u8[5],
      paused: u8[6] !== 0,
      has_pending_proposal: u8[7] !== 0,
      admin: encodeBase58(u8.subarray(8, 40)),
      operator: encodeBase58(u8.subarray(40, 72)),
      operator_revoked: isZeroPubkey(u8.subarray(40, 72)),
      max_spread_bps: dv.getUint16(72, true),
      max_abs_basis_bps: dv.getUint16(74, true),
      max_notional_drift_bps: dv.getUint16(76, true),
      max_perp_leverage_bps: dv.getUint16(78, true),
      min_account_usd: dv.getBigUint64(80, true),
      allowed_venue_mask: dv.getUint16(88, true),
      min_cp_prob_bps: null,
      max_cp_age_secs: null,
      timelock_secs: dv.getBigInt64(92, true),
      policy_nonce: dv.getUint32(100, true),
      checkpoint_ts: dv.getBigInt64(176, true),
      checkpoint_prob_7d_bps: dv.getUint16(184, true),
      checkpoint_spread_bps: dv.getUint16(186, true),
      checkpoint_basis_bps: dv.getInt16(188, true),
      checkpoint_venue_mask: dv.getUint16(190, true),
      checkpoint_count: dv.getUint32(192, true),
      last_intent_ts: dv.getBigInt64(196, true),
      validated_intents: dv.getBigUint64(204, true),
      reduce_only_intents: 0n,
      pause_count: dv.getUint32(212, true),
      op_revoke_count: 0,
      pending_admin: null,
      pending_admin_eta: 0n,
      pda_seed_key: encodeBase58(u8.subarray(8, 40)),
    };
  }

  if (u8.length < PDA_SPEC.GUARDIAN.len) {
    throw new RangeError(`BGG2 Guardian account too small: ${u8.length}B < ${PDA_SPEC.GUARDIAN.len}B`);
  }
  if (magic !== PDA_SPEC.GUARDIAN.magic || version !== STATE_VERSION) {
    throw new Error(`Invalid BGG2 Guardian header: magic=${magic} version=${version}`);
  }

  const operatorBytes = u8.subarray(40, 72);
  const pendingAdminBytes = u8.subarray(248, 280);
  const hasPending = u8[7] !== 0;

  return {
    magic,
    version,
    bump: u8[5],
    paused: u8[6] !== 0,
    has_pending_proposal: hasPending,
    admin: encodeBase58(u8.subarray(8, 40)),
    operator: encodeBase58(operatorBytes),
    operator_revoked: isZeroPubkey(operatorBytes),
    max_spread_bps: dv.getUint16(72, true),
    max_abs_basis_bps: dv.getUint16(74, true),
    max_notional_drift_bps: dv.getUint16(76, true),
    max_perp_leverage_bps: dv.getUint16(78, true),
    min_account_usd: dv.getBigUint64(80, true),
    allowed_venue_mask: dv.getUint16(88, true),
    min_cp_prob_bps: dv.getUint16(90, true),
    max_cp_age_secs: dv.getUint32(92, true),
    timelock_secs: dv.getBigInt64(96, true),
    policy_nonce: dv.getUint32(104, true),
    pending_policy: hasPending
      ? {
          eta: dv.getBigInt64(112, true),
          operator: encodeBase58(u8.subarray(120, 152)),
          max_spread_bps: dv.getUint16(152, true),
          max_abs_basis_bps: dv.getUint16(154, true),
          max_notional_drift_bps: dv.getUint16(156, true),
          max_perp_leverage_bps: dv.getUint16(158, true),
          min_account_usd: dv.getBigUint64(160, true),
          allowed_venue_mask: dv.getUint16(168, true),
          unpause_on_execute: u8[170] !== 0,
          min_cp_prob_bps: dv.getUint16(172, true),
          max_cp_age_secs: dv.getUint32(176, true),
          timelock_secs: dv.getBigInt64(184, true),
        }
      : null,
    checkpoint_ts: dv.getBigInt64(192, true),
    checkpoint_prob_7d_bps: dv.getUint16(200, true),
    checkpoint_spread_bps: dv.getUint16(202, true),
    checkpoint_basis_bps: dv.getInt16(204, true),
    checkpoint_venue_mask: dv.getUint16(206, true),
    checkpoint_count: dv.getUint32(208, true),
    last_intent_ts: dv.getBigInt64(216, true),
    validated_intents: dv.getBigUint64(224, true),
    reduce_only_intents: dv.getBigUint64(232, true),
    pause_count: dv.getUint32(240, true),
    op_revoke_count: dv.getUint32(244, true),
    pending_admin: isZeroPubkey(pendingAdminBytes) ? null : encodeBase58(pendingAdminBytes),
    pending_admin_eta: dv.getBigInt64(280, true),
    pda_seed_key: encodeBase58(u8.subarray(288, 320)),
  };
}

/** Decodes `BasisGuardVault` (`BGV2`, 224B) matching `vault.rs:67-86`. */
export function decodeVaultState(raw) {
  const { u8, dv } = toU8View(raw);
  if (u8.length < PDA_SPEC.VAULT.len) {
    throw new RangeError(`BGV2 Vault account too small: ${u8.length}B < ${PDA_SPEC.VAULT.len}B`);
  }
  const magic = readAscii(u8, 0, 4);
  const version = u8[4];
  if (magic !== PDA_SPEC.VAULT.magic || version !== STATE_VERSION) {
    throw new Error(`Invalid BGV2 Vault header: magic=${magic} version=${version}`);
  }
  return {
    magic,
    version,
    bump: u8[5],
    decimals: u8[6],
    guardian: encodeBase58(u8.subarray(8, 40)),
    mint: encodeBase58(u8.subarray(40, 72)),
    token_account: encodeBase58(u8.subarray(72, 104)),
    allowed_venue_dest: encodeBase58(u8.subarray(104, 136)),
    max_allocation_raw: dv.getBigUint64(136, true),
    total_shares: dv.getBigUint64(144, true),
    allocated_raw: dv.getBigUint64(152, true),
    realized_yield_raw: dv.getBigUint64(160, true),
    deposit_count: dv.getBigUint64(168, true),
    allocate_count: dv.getBigUint64(176, true),
    withdraw_count: dv.getBigUint64(184, true),
    managed_liquid_raw: dv.getBigUint64(192, true),
    locked_yield_raw: dv.getBigUint64(200, true),
    yield_lock_ts: dv.getBigInt64(208, true),
    yield_vesting_secs: dv.getBigUint64(216, true),
  };
}

/** Decodes `VaultReceipt` (`BGR2`, 80B) matching `vault.rs:89-95`. */
export function decodeVaultReceipt(raw) {
  const { u8, dv } = toU8View(raw);
  if (u8.length < PDA_SPEC.RECEIPT.len) {
    throw new RangeError(`BGR2 Receipt account too small: ${u8.length}B < ${PDA_SPEC.RECEIPT.len}B`);
  }
  const magic = readAscii(u8, 0, 4);
  const version = u8[4];
  if (magic !== PDA_SPEC.RECEIPT.magic || version !== STATE_VERSION) {
    throw new Error(`Invalid BGR2 Receipt header: magic=${magic} version=${version}`);
  }
  return {
    magic,
    version,
    bump: u8[5],
    vault: encodeBase58(u8.subarray(8, 40)),
    depositor: encodeBase58(u8.subarray(40, 72)),
    shares: dv.getBigUint64(72, true),
  };
}

/** Decodes `BasisMarket` (`BGM2`, 224B) matching `market.rs:52-71`. */
export function decodeMarketState(raw) {
  const { u8, dv } = toU8View(raw);
  if (u8.length < PDA_SPEC.MARKET.len) {
    throw new RangeError(`BGM2 Market account too small: ${u8.length}B < ${PDA_SPEC.MARKET.len}B`);
  }
  const magic = readAscii(u8, 0, 4);
  const version = u8[4];
  if (magic !== PDA_SPEC.MARKET.magic || version !== STATE_VERSION) {
    throw new Error(`Invalid BGM2 Market header: magic=${magic} version=${version}`);
  }
  const outcomeNames = ['UNRESOLVED', 'YES', 'NO', 'INVALID'];
  const outcome = u8[7];
  return {
    magic,
    version,
    bump: u8[5],
    decimals: u8[6],
    outcome,
    outcome_name: outcomeNames[outcome] || `UNKNOWN(${outcome})`,
    guardian: encodeBase58(u8.subarray(8, 40)),
    mint: encodeBase58(u8.subarray(40, 72)),
    escrow_token_account: encodeBase58(u8.subarray(72, 104)),
    market_id: dv.getBigUint64(104, true),
    close_ts: dv.getBigInt64(112, true),
    resolve_ts: dv.getBigInt64(120, true),
    yes_pool: dv.getBigUint64(128, true),
    no_pool: dv.getBigUint64(136, true),
    claimed_raw: dv.getBigUint64(144, true),
    target_carry_bps: dv.getBigInt64(152, true),
    realized_carry_bps: dv.getBigInt64(160, true),
    resolved_at_ts: dv.getBigInt64(168, true),
    bet_count: dv.getBigUint64(176, true),
    claim_count: dv.getBigUint64(184, true),
    question_hash_hex: Buffer.from(u8.subarray(192, 224)).toString('hex'),
  };
}

/** Decodes `MarketPosition` (`BGP2`, 96B) matching `market.rs:74-83`. */
export function decodeMarketPosition(raw) {
  const { u8, dv } = toU8View(raw);
  if (u8.length < PDA_SPEC.POSITION.len) {
    throw new RangeError(`BGP2 Position account too small: ${u8.length}B < ${PDA_SPEC.POSITION.len}B`);
  }
  const magic = readAscii(u8, 0, 4);
  const version = u8[4];
  if (magic !== PDA_SPEC.POSITION.magic || version !== STATE_VERSION) {
    throw new Error(`Invalid BGP2 Position header: magic=${magic} version=${version}`);
  }
  return {
    magic,
    version,
    bump: u8[5],
    claimed: u8[6] !== 0,
    market: encodeBase58(u8.subarray(8, 40)),
    bettor: encodeBase58(u8.subarray(40, 72)),
    yes_stake: dv.getBigUint64(72, true),
    no_stake: dv.getBigUint64(80, true),
    claimed_amount: dv.getBigUint64(88, true),
  };
}

// ---------------------------------------------------------------------------
// Exact Vault & Market Math (BigInt Parity with `vault.rs` & `market.rs`)
// ---------------------------------------------------------------------------

/** Exact ceiling-rounded linear yield vesting matching `vault.rs:current_locked_yield`. */
export function currentLockedYield(lockedYieldRaw, yieldLockTs, yieldVestingSecs, nowTs) {
  const locked = toBigU64(lockedYieldRaw, 'lockedYieldRaw');
  const lockTs = toBigI64(yieldLockTs, 'yieldLockTs');
  const dur = toBigU64(yieldVestingSecs, 'yieldVestingSecs');
  const now = toBigI64(nowTs, 'nowTs');

  if (locked === 0n || dur === 0n) return 0n;
  if (now <= lockTs) return locked;
  const elapsed = now - lockTs;
  if (elapsed >= dur) return 0n;
  const remaining = dur - elapsed;
  return (locked * remaining + (dur - 1n)) / dur;
}

/** Exact ERC-4626 virtual-offset deposit share preview matching `vault.rs:compute_deposit_shares`. */
export function previewDepositShares(amountRaw, vaultState) {
  const amount = toBigU64(amountRaw, 'amountRaw');
  if (amount === 0n) return { ok: false, errorCode: ERRORS.ERR_ZERO_AMOUNT, errorName: 'ERR_ZERO_AMOUNT', shares: 0n };
  const managedLiquid = toBigU64(vaultState.managed_liquid_raw, 'managed_liquid_raw');
  const allocated = toBigU64(vaultState.allocated_raw, 'allocated_raw');
  const totalShares = toBigU64(vaultState.total_shares, 'total_shares');

  const fullAssets = managedLiquid + allocated;
  const shares = (amount * (totalShares + VIRTUAL_SHARES)) / (fullAssets + VIRTUAL_ASSETS);
  if (shares === 0n) {
    return { ok: false, errorCode: ERRORS.ERR_ZERO_AMOUNT, errorName: 'ERR_ZERO_AMOUNT', shares: 0n };
  }
  if (shares > U64_MAX || totalShares + shares > U64_MAX || managedLiquid + amount > U64_MAX) {
    return { ok: false, errorCode: null, errorName: 'ArithmeticOverflow', shares: 0n };
  }
  return {
    ok: true,
    shares,
    full_assets_raw: fullAssets,
    post_total_shares: totalShares + shares,
    post_managed_liquid_raw: managedLiquid + amount,
  };
}

/**
 * Exact ERC-4626 virtual-offset redemption preview matching `vault.rs:compute_withdraw_payout` +
 * `process_vault_withdraw`, PLUS sole-LP dust-share warning when residual shares < `10 * VIRTUAL_SHARES`.
 */
export function previewWithdrawPayout(sharesToBurnRaw, vaultState, nowTs, { onchainTokenBalRaw = null } = {}) {
  const sharesToBurn = toBigU64(sharesToBurnRaw, 'sharesToBurn');
  const managedLiquid = toBigU64(vaultState.managed_liquid_raw, 'managed_liquid_raw');
  const allocated = toBigU64(vaultState.allocated_raw, 'allocated_raw');
  const totalShares = toBigU64(vaultState.total_shares, 'total_shares');

  if (sharesToBurn === 0n) {
    return { ok: false, errorCode: ERRORS.ERR_ZERO_AMOUNT, errorName: 'ERR_ZERO_AMOUNT', payout: 0n, warnings: [] };
  }
  if (sharesToBurn > totalShares) {
    return { ok: false, errorCode: null, errorName: 'InsufficientFunds', payout: 0n, warnings: [] };
  }

  const lockedYield = currentLockedYield(
    vaultState.locked_yield_raw,
    vaultState.yield_lock_ts,
    vaultState.yield_vesting_secs,
    nowTs,
  );
  const fullAssets = managedLiquid + allocated;
  const vestedAssets = fullAssets > lockedYield ? fullAssets - lockedYield : 0n;
  const remainingShares = totalShares - sharesToBurn;

  const warnings = [];
  if (remainingShares > 0n && remainingShares < SOLE_LP_DUST_SHARE_WARNING_THRESHOLD) {
    warnings.push(
      `SOLE_LP_DUST_SHARE_WARNING: residual vault shares (${remainingShares}) < 10 * VIRTUAL_SHARES (${SOLE_LP_DUST_SHARE_WARNING_THRESHOLD}); redeem full position once allocated/unvested assets clear to avoid virtual-offset dust dilution.`,
    );
  }

  if (sharesToBurn === totalShares && (allocated > 0n || lockedYield > 0n)) {
    return {
      ok: false,
      errorCode: ERRORS.ERR_INSUFFICIENT_LIQUIDITY,
      errorName: 'ERR_INSUFFICIENT_LIQUIDITY',
      reason: 'Full LP exit blocked while allocated_raw > 0 or locked_yield > 0 (orphan guard)',
      payout: 0n,
      locked_yield_raw: lockedYield,
      vested_assets_raw: vestedAssets,
      remaining_shares: remainingShares,
      warnings,
    };
  }

  const payout = (sharesToBurn * (vestedAssets + VIRTUAL_ASSETS)) / (totalShares + VIRTUAL_SHARES);
  if (payout === 0n) {
    return {
      ok: false,
      errorCode: ERRORS.ERR_ZERO_AMOUNT,
      errorName: 'ERR_ZERO_AMOUNT',
      payout: 0n,
      locked_yield_raw: lockedYield,
      vested_assets_raw: vestedAssets,
      remaining_shares: remainingShares,
      warnings,
    };
  }
  if (payout > U64_MAX) {
    return {
      ok: false,
      errorCode: null,
      errorName: 'ArithmeticOverflow',
      payout: 0n,
      locked_yield_raw: lockedYield,
      vested_assets_raw: vestedAssets,
      remaining_shares: remainingShares,
      warnings,
    };
  }

  const effectiveLiquid =
    onchainTokenBalRaw != null
      ? toBigU64(onchainTokenBalRaw, 'onchainTokenBalRaw') < managedLiquid
        ? toBigU64(onchainTokenBalRaw, 'onchainTokenBalRaw')
        : managedLiquid
      : managedLiquid;

  if (payout > effectiveLiquid) {
    return {
      ok: false,
      errorCode: ERRORS.ERR_INSUFFICIENT_LIQUIDITY,
      errorName: 'ERR_INSUFFICIENT_LIQUIDITY',
      reason: `Payout (${payout}) exceeds available managed liquid (${effectiveLiquid})`,
      payout,
      locked_yield_raw: lockedYield,
      vested_assets_raw: vestedAssets,
      remaining_shares: remainingShares,
      warnings,
    };
  }

  return {
    ok: true,
    payout,
    locked_yield_raw: lockedYield,
    vested_assets_raw: vestedAssets,
    full_assets_raw: fullAssets,
    remaining_shares: remainingShares,
    warnings,
  };
}

/** Exact pari-mutuel payout matching `market.rs:compute_market_payout`. */
export function computeMarketPayout(outcome, yesPoolRaw, noPoolRaw, yesStakeRaw, noStakeRaw) {
  const yesPool = toBigU64(yesPoolRaw, 'yesPool');
  const noPool = toBigU64(noPoolRaw, 'noPool');
  const yesStake = toBigU64(yesStakeRaw, 'yesStake');
  const noStake = toBigU64(noStakeRaw, 'noStake');
  const totalUserStake = yesStake + noStake;
  if (totalUserStake > U64_MAX) throw new RangeError('ArithmeticOverflow: yesStake + noStake exceeds u64::MAX');
  const totalPool = yesPool + noPool;

  let payout;
  if (outcome === MARKET_OUTCOME.INVALID) payout = totalUserStake;
  else if (outcome === MARKET_OUTCOME.YES) payout = yesPool === 0n ? totalUserStake : (yesStake * totalPool) / yesPool;
  else if (outcome === MARKET_OUTCOME.NO) payout = noPool === 0n ? totalUserStake : (noStake * totalPool) / noPool;
  else throw new Error(`Market outcome ${outcome} is not claimable (ERR_MARKET_NOT_RESOLVABLE 6029)`);

  if (payout > U64_MAX) throw new RangeError('ArithmeticOverflow: market payout exceeds u64::MAX');
  return payout;
}

/** Computes pari-mutuel implied odds & winning/refund payout previews for a `BasisMarket`. */
export function previewMarketOddsAndPayout(marketState, positionState = null) {
  const yesPool = toBigU64(marketState.yes_pool, 'yes_pool');
  const noPool = toBigU64(marketState.no_pool, 'no_pool');
  const totalPool = yesPool + noPool;
  const impliedYesProb = totalPool > 0n ? Number((yesPool * 1_000_000n) / totalPool) / 1_000_000 : 0.5;
  const impliedNoProb = totalPool > 0n ? Number((noPool * 1_000_000n) / totalPool) / 1_000_000 : 0.5;

  const out = {
    market_id: marketState.market_id,
    outcome: marketState.outcome,
    outcome_name: marketState.outcome_name,
    yes_pool_raw: yesPool,
    no_pool_raw: noPool,
    total_pool_raw: totalPool,
    implied_yes_prob: Number(impliedYesProb.toFixed(6)),
    implied_no_prob: Number(impliedNoProb.toFixed(6)),
    yes_multiplier: yesPool > 0n ? Number(((totalPool * 10_000n) / yesPool)) / 10_000 : null,
    no_multiplier: noPool > 0n ? Number(((totalPool * 10_000n) / noPool)) / 10_000 : null,
    position_preview: null,
  };

  if (positionState) {
    const ys = toBigU64(positionState.yes_stake, 'yes_stake');
    const ns = toBigU64(positionState.no_stake, 'no_stake');
    out.position_preview = {
      claimed: Boolean(positionState.claimed),
      yes_stake_raw: ys,
      no_stake_raw: ns,
      payout_if_yes_raw: computeMarketPayout(MARKET_OUTCOME.YES, yesPool, noPool, ys, ns),
      payout_if_no_raw: computeMarketPayout(MARKET_OUTCOME.NO, yesPool, noPool, ys, ns),
      payout_if_invalid_raw: computeMarketPayout(MARKET_OUTCOME.INVALID, yesPool, noPool, ys, ns),
      settled_payout_raw:
        marketState.outcome !== MARKET_OUTCOME.UNRESOLVED
          ? computeMarketPayout(marketState.outcome, yesPool, noPool, ys, ns)
          : null,
    };
  }
  return out;
}

// ---------------------------------------------------------------------------
// Constitutional Policy & `BasisGuard v2` Live-Intent Validator
// ---------------------------------------------------------------------------
function fail(code, reason) {
  return {
    ok: false,
    errorCode: code,
    errorName: ERROR_NAME_BY_CODE[code] || `UNKNOWN_${code}`,
    reason,
  };
}

function popcount16(v) {
  let x = v & 0xffff;
  let c = 0;
  while (x) {
    c += x & 1;
    x >>= 1;
  }
  return c;
}

/** Mirrors `guardian.rs:PolicyParams::validate` constitutional bounds bit-for-bit. */
export function validatePolicyParams(params) {
  if (isZeroPubkey(params.operator)) {
    return fail(ERRORS.ERR_INVALID_OPERATOR, 'Operator cannot be zero pubkey');
  }
  if (
    params.max_spread_bps < POLICY_BOUNDS.HARD_MIN_SPREAD_BPS ||
    params.max_spread_bps > POLICY_BOUNDS.HARD_CAP_SPREAD_BPS
  ) {
    return fail(ERRORS.ERR_POLICY_OUT_OF_BOUNDS, 'max_spread_bps outside [5, 50]');
  }
  if (
    params.max_abs_basis_bps < POLICY_BOUNDS.HARD_MIN_ABS_BASIS_BPS ||
    params.max_abs_basis_bps > POLICY_BOUNDS.HARD_CAP_ABS_BASIS_BPS
  ) {
    return fail(ERRORS.ERR_POLICY_OUT_OF_BOUNDS, 'max_abs_basis_bps outside [5, 100]');
  }
  if (
    params.max_notional_drift_bps < POLICY_BOUNDS.HARD_MIN_DRIFT_BPS ||
    params.max_notional_drift_bps > POLICY_BOUNDS.HARD_CAP_DRIFT_BPS
  ) {
    return fail(ERRORS.ERR_POLICY_OUT_OF_BOUNDS, 'max_notional_drift_bps outside [10200, 12000]');
  }
  if (
    params.max_perp_leverage_bps < POLICY_BOUNDS.HARD_MIN_LEVERAGE_BPS ||
    params.max_perp_leverage_bps > POLICY_BOUNDS.HARD_CAP_LEVERAGE_BPS
  ) {
    return fail(ERRORS.ERR_POLICY_OUT_OF_BOUNDS, 'max_perp_leverage_bps outside [20000, 50000]');
  }
  const minUsd = toBigU64(params.min_account_usd, 'min_account_usd');
  if (minUsd < POLICY_BOUNDS.HARD_FLOOR_MIN_ACCOUNT_USD || minUsd > POLICY_BOUNDS.HARD_CAP_MIN_ACCOUNT_USD) {
    return fail(ERRORS.ERR_POLICY_OUT_OF_BOUNDS, 'min_account_usd outside [$2,000, $1,000,000]');
  }
  if (
    (params.allowed_venue_mask & EXPLICIT_BLOCKED_VENUE_MASK) !== 0 ||
    (params.allowed_venue_mask & HARD_BLOCKED_VENUE_MASK) !== 0
  ) {
    return fail(ERRORS.ERR_VENUE_HARD_BLOCKED, 'allowed_venue_mask contains hard-blocked toxic venue bit');
  }
  if (params.allowed_venue_mask === 0) {
    return fail(ERRORS.ERR_VENUE_NOT_ALLOWED, 'allowed_venue_mask cannot be 0');
  }
  if (
    params.min_cp_prob_bps < POLICY_BOUNDS.HARD_MIN_CP_PROB_BPS ||
    params.min_cp_prob_bps > POLICY_BOUNDS.HARD_CAP_CP_PROB_BPS
  ) {
    return fail(ERRORS.ERR_POLICY_OUT_OF_BOUNDS, 'min_cp_prob_bps outside [3000, 9000]');
  }
  if (
    params.max_cp_age_secs < POLICY_BOUNDS.HARD_MIN_CP_AGE_SECS ||
    params.max_cp_age_secs > POLICY_BOUNDS.HARD_CAP_CP_AGE_SECS
  ) {
    return fail(ERRORS.ERR_POLICY_OUT_OF_BOUNDS, 'max_cp_age_secs outside [60, 86400]');
  }
  const tl = toBigI64(params.timelock_secs, 'timelock_secs');
  if (tl < POLICY_BOUNDS.MIN_TIMELOCK_SECS || tl > POLICY_BOUNDS.MAX_TIMELOCK_SECS) {
    return fail(ERRORS.ERR_POLICY_OUT_OF_BOUNDS, 'timelock_secs outside [86400, 604800]');
  }
  return { ok: true };
}

/**
 * Exact client-side deterministic mirror of `guardian.rs:process_validate_execution_intent` +
 * `validate_open_gate` check ordering.
 */
export function validateExecutionIntentLocal(guardianState, intent, { nowTs, signer = null, usesDurableNonce = false } = {}) {
  if (usesDurableNonce) {
    return fail(ERRORS.ERR_DURABLE_NONCE_FORBIDDEN, 'Durable-nonce AdvanceNonceAccount forbidden');
  }
  const now = toBigI64(nowTs, 'nowTs');
  if (now <= 0n) return fail(ERRORS.ERR_INVALID_CLOCK, 'Invalid clock timestamp <= 0');

  const validUntil = toBigI64(intent.validUntilTs, 'validUntilTs');
  if (now > I64_MAX - POLICY_BOUNDS.MAX_VALID_UNTIL_WINDOW_SECS) {
    return { ok: false, errorCode: null, errorName: 'ArithmeticOverflow', reason: 'now_ts + 300 overflows i64' };
  }
  if (validUntil < now || validUntil > now + POLICY_BOUNDS.MAX_VALID_UNTIL_WINDOW_SECS) {
    return fail(ERRORS.ERR_DEADLINE_OUT_OF_BOUNDS, 'valid_until_ts outside [now, now + 300]');
  }

  const mode = toU8(intent.mode ?? INTENT_MODE.OPEN, 'mode');
  if (mode > INTENT_MODE.REDUCE_ONLY) {
    return { ok: false, errorCode: null, errorName: 'InvalidInstructionData', reason: 'Invalid intent_mode' };
  }

  if (signer != null) {
    const signerB58 = typeof signer === 'string' ? signer : encodeBase58(signer);
    const isAdmin = signerB58 === guardianState.admin;
    const isOp = !guardianState.operator_revoked && guardianState.operator !== ZERO_PUBKEY_B58 && signerB58 === guardianState.operator;
    if (!isAdmin && !isOp) {
      return fail(ERRORS.ERR_UNAUTHORIZED, 'Signer is neither active admin nor non-revoked operator');
    }
  }

  const prevIntentTs = toBigI64(guardianState.last_intent_ts ?? 0n, 'last_intent_ts');
  if (now < prevIntentTs) {
    return fail(ERRORS.ERR_CLOCK_ROLLBACK, 'Clock rollback detected (now_ts < last_intent_ts)');
  }

  const venueBit = toU16(intent.venueBit, 'venueBit');

  if (mode === INTENT_MODE.REDUCE_ONLY) {
    if ((venueBit & EXPLICIT_BLOCKED_VENUE_MASK) !== 0 || (venueBit & HARD_BLOCKED_VENUE_MASK) !== 0) {
      return fail(ERRORS.ERR_VENUE_HARD_BLOCKED, 'Venue bit is constitutionally hard-blocked');
    }
    if (popcount16(venueBit) !== 1) {
      return fail(ERRORS.ERR_VENUE_NOT_ALLOWED, 'Venue bit must be a single allowed venue bit');
    }
    return { ok: true, mode: 'REDUCE_ONLY', bypassedPauseAndRiskCaps: Boolean(guardianState.paused) };
  }

  // `OPEN` mode — exact `validate_open_gate` ordering!
  // 1. Freeze breaker
  if (guardianState.paused) {
    return fail(ERRORS.ERR_GUARDIAN_PAUSED, 'Guardian is paused (OPEN blocked; REDUCE_ONLY unwind permitted)');
  }
  // 2. Hard-blocked toxic venue FIRST (even before checkpoint staleness!)
  if ((venueBit & EXPLICIT_BLOCKED_VENUE_MASK) !== 0 || (venueBit & HARD_BLOCKED_VENUE_MASK) !== 0) {
    return fail(ERRORS.ERR_VENUE_HARD_BLOCKED, 'Toxic or unknown venue bit is hard-blocked');
  }
  // 3. Single-bit allowed venue whitelist
  if (popcount16(venueBit) !== 1 || (venueBit & guardianState.allowed_venue_mask) === 0) {
    return fail(ERRORS.ERR_VENUE_NOT_ALLOWED, 'Venue bit not enabled in active policy whitelist');
  }
  // 4. RegimeCheckpoint presence, monotonicity, freshness, prob floor, venue match
  const cpCount = Number(guardianState.checkpoint_count ?? 0);
  const cpTs = toBigI64(guardianState.checkpoint_ts ?? 0n, 'checkpoint_ts');
  if (cpCount === 0 || cpTs <= 0n) {
    return fail(ERRORS.ERR_CHECKPOINT_MISSING, 'No RegimeCheckpoint has been published yet');
  }
  if (now < cpTs) {
    return fail(ERRORS.ERR_CLOCK_ROLLBACK, 'Clock rollback detected (now_ts < checkpoint_ts)');
  }
  const ageSecs = now - cpTs;
  const maxCpAge = BigInt(guardianState.max_cp_age_secs ?? POLICY_BOUNDS.DEFAULT_MAX_CP_AGE_SECS);
  if (ageSecs > maxCpAge) {
    return fail(ERRORS.ERR_CHECKPOINT_STALE, `RegimeCheckpoint stale (${ageSecs}s > ${maxCpAge}s)`);
  }
  const cpProb = Number(guardianState.checkpoint_prob_7d_bps ?? 0);
  const minCpProb = Number(guardianState.min_cp_prob_bps ?? POLICY_BOUNDS.DEFAULT_MIN_CP_PROB_BPS);
  if (cpProb < minCpProb) {
    return fail(ERRORS.ERR_REGIME_PROB_BELOW_MIN, `Regime prob (${cpProb} bps) < policy floor (${minCpProb} bps)`);
  }
  const cpVenueMask = Number(guardianState.checkpoint_venue_mask ?? 0);
  if ((venueBit & cpVenueMask) === 0) {
    return fail(ERRORS.ERR_VENUE_NOT_IN_CHECKPOINT, 'Target venue not covered by latest RegimeCheckpoint');
  }

  // 5. Worst-of-intent-and-checkpoint bounds
  const acctUsd = toBigU64(intent.accountUsd, 'accountUsd');
  const minAcctUsd = toBigU64(guardianState.min_account_usd, 'min_account_usd');
  if (acctUsd < minAcctUsd) {
    return fail(ERRORS.ERR_ACCOUNT_BELOW_MIN_USD, `Account $${acctUsd} below minimum viable floor $${minAcctUsd}`);
  }
  const worstSpread = Math.max(toU16(intent.spreadBps, 'spreadBps'), Number(guardianState.checkpoint_spread_bps ?? 0));
  if (worstSpread > guardianState.max_spread_bps) {
    return fail(ERRORS.ERR_SPREAD_EXCEEDS_CAP, `Worst-of spread (${worstSpread} bps) > cap (${guardianState.max_spread_bps} bps)`);
  }
  const worstAbsBasis = Math.max(
    Math.abs(toI16(intent.basisBps, 'basisBps')),
    Math.abs(Number(guardianState.checkpoint_basis_bps ?? 0)),
  );
  if (worstAbsBasis > guardianState.max_abs_basis_bps) {
    return fail(ERRORS.ERR_BASIS_EXCEEDS_CAP, `Worst-of |basis| (${worstAbsBasis} bps) > cap (${guardianState.max_abs_basis_bps} bps)`);
  }
  if (toU16(intent.driftBps, 'driftBps') > guardianState.max_notional_drift_bps) {
    return fail(
      ERRORS.ERR_NOTIONAL_DRIFT_EXCEEDS_CAP,
      `Notional drift (${intent.driftBps} bps) > cap (${guardianState.max_notional_drift_bps} bps)`,
    );
  }
  if (toU16(intent.perpLevBps, 'perpLevBps') > guardianState.max_perp_leverage_bps) {
    return fail(
      ERRORS.ERR_LEVERAGE_EXCEEDS_CAP,
      `Perp leverage (${intent.perpLevBps} bps) > cap (${guardianState.max_perp_leverage_bps} bps)`,
    );
  }

  return {
    ok: true,
    mode: 'OPEN',
    checkpoint_age_secs: Number(ageSecs),
    worst_spread_bps: worstSpread,
    worst_abs_basis_bps: worstAbsBasis,
  };
}

// ---------------------------------------------------------------------------
// 100% Solana-Native Dry-Run Carry Execution Planner ($0 Live Mainnet Spend)
// ---------------------------------------------------------------------------

/**
 * Validates and plans a 100% Solana-native JitoSOL (Jupiter) + Pacifica Short SOL-PERP
 * cash-and-carry action strictly in DRY_RUN_ONLY mode (never signs or broadcasts mainnet capital).
 */
export function planSolanaCarryExecution({
  programId,
  guardianState,
  vaultState = null,
  mint = null,
  signer,
  nowTs,
  accountUsd,
  spotWeight = 0.7,
  spreadBps,
  basisBps,
  driftBps = 10_000,
  perpLevBps = 23_333,
  mode = INTENT_MODE.OPEN,
  venueBit = VENUE.PACIFICA,
  vaultAllocateRaw = null,
  vaultWithdrawShares = null,
  onchainTokenBalRaw = null,
  validWindowSecs = 180,
  usesDurableNonce = false,
  broadcast = false,
  liveSpendUsd = 0,
}) {
  const spendNum = Number(liveSpendUsd);
  if (!DRY_RUN_ONLY || broadcast || !Number.isFinite(spendNum) || spendNum !== 0) {
    throw new Error(
      'DRY_RUN_ONLY guardrail violation: BasisGuard execution adapter forbids live mainnet signing/broadcasting ($0 spend invariant).',
    );
  }

  if (!guardianState || guardianState.version !== STATE_VERSION || (guardianState.magic && guardianState.magic !== PDA_SPEC.GUARDIAN.magic)) {
    throw new Error(
      `Unsupported GuardianState version=${guardianState?.version} magic=${guardianState?.magic ?? 'unknown'}: BasisGuard v2 planner requires BGG2 v2 state (version=${STATE_VERSION}).`,
    );
  }
  if (vaultState && (vaultState.version !== STATE_VERSION || (vaultState.magic && vaultState.magic !== PDA_SPEC.VAULT.magic))) {
    throw new Error(
      `Unsupported VaultState version=${vaultState?.version} magic=${vaultState?.magic ?? 'unknown'}: BasisGuard v2 planner requires BGV2 v2 state (version=${STATE_VERSION}).`,
    );
  }

  let accountUsdBig;
  if (typeof accountUsd === 'bigint') {
    accountUsdBig = toBigU64(accountUsd, 'accountUsd');
  } else {
    const n = Number(accountUsd);
    if (!Number.isFinite(n) || n < 0) throw new RangeError(`accountUsd must be a finite non-negative number, got: ${accountUsd}`);
    accountUsdBig = toBigU64(BigInt(Math.floor(n)), 'accountUsd');
  }

  const now = toBigI64(nowTs, 'nowTs');
  const winSecs = Number.isFinite(Number(validWindowSecs)) ? Math.max(1, Math.min(300, Math.floor(Number(validWindowSecs)))) : 180;
  const deadlineOverflows = now > I64_MAX - BigInt(winSecs);
  const validUntilTs = deadlineOverflows ? I64_MAX : now + BigInt(winSecs);

  // Verify constitutional policy integrity on the decoded v2 Guardian state
  const policyCheck = validatePolicyParams({
    operator: guardianState.operator_revoked ? guardianState.admin : guardianState.operator,
    max_spread_bps: guardianState.max_spread_bps,
    max_abs_basis_bps: guardianState.max_abs_basis_bps,
    max_notional_drift_bps: guardianState.max_notional_drift_bps,
    max_perp_leverage_bps: guardianState.max_perp_leverage_bps,
    min_account_usd: guardianState.min_account_usd,
    allowed_venue_mask: guardianState.allowed_venue_mask,
    min_cp_prob_bps: guardianState.min_cp_prob_bps,
    max_cp_age_secs: guardianState.max_cp_age_secs,
    timelock_secs: guardianState.timelock_secs,
  });

  const intentPayload = {
    validUntilTs,
    venueBit,
    spreadBps,
    basisBps,
    driftBps,
    perpLevBps,
    accountUsd: accountUsdBig,
    mode,
  };

  const gateResult = deadlineOverflows
    ? { ok: false, errorCode: null, errorName: 'ArithmeticOverflow', reason: 'now_ts + validWindowSecs overflows i64' }
    : validateExecutionIntentLocal(guardianState, intentPayload, {
        nowTs: now,
        signer,
        usesDurableNonce,
      });

  const warnings = [];
  if (venueBit !== VENUE.PACIFICA) {
    warnings.push('NON_SOLANA_NATIVE_VENUE: Solana-native execution prioritizes Pacifica (0 bridge fees); HL requires cross-chain Relay bridge.');
  }

  const guardianPda = deriveGuardianPda(programId, guardianState.pda_seed_key || guardianState.admin, PDA_SPEC.GUARDIAN.seed);
  const effectiveMint = mint ?? vaultState?.mint ?? null;
  const vaultPda = effectiveMint ? deriveVaultPda(programId, guardianPda.address, effectiveMint) : null;

  const vaultBindingFailure = !vaultState
    ? null
    : vaultState.guardian && vaultState.guardian !== guardianPda.address
      ? fail(ERRORS.ERR_INVALID_PDA, `Vault guardian (${vaultState.guardian}) does not match Guardian PDA (${guardianPda.address})`)
      : mint != null && vaultState.mint && mint !== vaultState.mint
        ? fail(ERRORS.ERR_INVALID_TOKEN_ACCOUNT, `Requested mint (${mint}) does not match vault mint (${vaultState.mint})`)
        : null;

  const vaultChecks = [];
  let effectiveVaultForWithdraw = vaultState;
  let effectiveOnchainBalForWithdraw = onchainTokenBalRaw;
  let pendingIx12 = null;
  let pendingIx14 = null;

  if (vaultState && vaultAllocateRaw != null) {
    const allocAmt = toBigU64(vaultAllocateRaw, 'vaultAllocateRaw');
    if (mode !== INTENT_MODE.OPEN) {
      vaultChecks.push({
        action: 'VAULT_ALLOCATE',
        ok: false,
        errorCode: ERRORS.ERR_POLICY_OUT_OF_BOUNDS,
        errorName: 'ERR_POLICY_OUT_OF_BOUNDS',
        reason: 'VaultAllocate (0x12) requires OPEN mode (shared validate_open_gate) and is forbidden in REDUCE_ONLY mode',
      });
    } else if (usesDurableNonce) {
      vaultChecks.push({
        action: 'VAULT_ALLOCATE',
        ...fail(ERRORS.ERR_DURABLE_NONCE_FORBIDDEN, 'Durable-nonce AdvanceNonceAccount forbidden'),
      });
    } else if (now <= 0n) {
      vaultChecks.push({
        action: 'VAULT_ALLOCATE',
        ...fail(ERRORS.ERR_INVALID_CLOCK, 'Invalid clock timestamp <= 0'),
      });
    } else if (deadlineOverflows) {
      vaultChecks.push({
        action: 'VAULT_ALLOCATE',
        ok: false,
        errorCode: null,
        errorName: 'ArithmeticOverflow',
        reason: 'now_ts + validWindowSecs overflows i64',
      });
    } else if (allocAmt === 0n) {
      vaultChecks.push({
        action: 'VAULT_ALLOCATE',
        ...fail(ERRORS.ERR_ZERO_AMOUNT, 'Allocation amount must be > 0'),
      });
    } else if (!policyCheck.ok) {
      vaultChecks.push({
        action: 'VAULT_ALLOCATE',
        ok: false,
        errorCode: policyCheck.errorCode,
        errorName: policyCheck.errorName,
        reason: policyCheck.reason,
      });
    } else if (!gateResult.ok) {
      vaultChecks.push({
        action: 'VAULT_ALLOCATE',
        ok: false,
        errorCode: gateResult.errorCode,
        errorName: gateResult.errorName,
        reason: gateResult.reason,
      });
    } else if (vaultBindingFailure) {
      vaultChecks.push({ action: 'VAULT_ALLOCATE', ...vaultBindingFailure });
    } else {
      const curAlloc = toBigU64(vaultState.allocated_raw, 'allocated_raw');
      const maxAlloc = toBigU64(vaultState.max_allocation_raw, 'max_allocation_raw');
      const managedLiq = toBigU64(vaultState.managed_liquid_raw, 'managed_liquid_raw');
      const effectiveLiq =
        onchainTokenBalRaw != null
          ? toBigU64(onchainTokenBalRaw, 'onchainTokenBalRaw') < managedLiq
            ? toBigU64(onchainTokenBalRaw, 'onchainTokenBalRaw')
            : managedLiq
          : managedLiq;
      const newAlloc = curAlloc + allocAmt;
      const overflow = newAlloc > U64_MAX;
      const capOk = !overflow && newAlloc <= maxAlloc;
      const liqOk = allocAmt <= effectiveLiq;
      const allocOk = capOk && liqOk;
      const allocCheck = {
        action: 'VAULT_ALLOCATE',
        ok: allocOk,
        errorCode: overflow
          ? null
          : !capOk
            ? ERRORS.ERR_ALLOCATION_CAP_EXCEEDED
            : !liqOk
              ? ERRORS.ERR_INSUFFICIENT_LIQUIDITY
              : null,
        ...(overflow ? { errorName: 'ArithmeticOverflow' } : {}),
      };
      vaultChecks.push(allocCheck);
      if (allocCheck.ok) {
        effectiveVaultForWithdraw = {
          ...vaultState,
          managed_liquid_raw: managedLiq - allocAmt,
          allocated_raw: newAlloc,
        };
        if (onchainTokenBalRaw != null) {
          effectiveOnchainBalForWithdraw = toBigU64(onchainTokenBalRaw, 'onchainTokenBalRaw') - allocAmt;
        }
        const ix12 = encodeVaultAllocate({
          validUntilTs,
          amountRaw: allocAmt,
          venueBit,
          spreadBps,
          basisBps,
          driftBps,
          perpLevBps,
          accountUsd: intentPayload.accountUsd,
        });
        pendingIx12 = {
          tag: '0x12',
          name: 'VaultAllocate',
          program_id: programId,
          vault_pda: vaultPda?.address || null,
          wire_len: ix12.length,
          wire_hex: Buffer.from(ix12).toString('hex'),
        };
      }
    }
  }

  let wdPreview = null;
  if (vaultState && vaultWithdrawShares != null) {
    if (usesDurableNonce) {
      wdPreview = { ...fail(ERRORS.ERR_DURABLE_NONCE_FORBIDDEN, 'Durable-nonce AdvanceNonceAccount forbidden'), payout: 0n, warnings: [] };
    } else if (now <= 0n) {
      wdPreview = { ...fail(ERRORS.ERR_INVALID_CLOCK, 'Invalid clock timestamp <= 0'), payout: 0n, warnings: [] };
    } else if (deadlineOverflows) {
      wdPreview = { ok: false, errorCode: null, errorName: 'ArithmeticOverflow', reason: 'now_ts + validWindowSecs overflows i64', payout: 0n, warnings: [] };
    } else if (vaultBindingFailure) {
      wdPreview = { ...vaultBindingFailure, payout: 0n, warnings: [] };
    } else {
      wdPreview = previewWithdrawPayout(vaultWithdrawShares, effectiveVaultForWithdraw, now, {
        onchainTokenBalRaw: effectiveOnchainBalForWithdraw,
      });
    }
    warnings.push(...(wdPreview.warnings || []));
    const wdCheck = { action: 'VAULT_WITHDRAW', pause_safe: true, ...wdPreview };
    vaultChecks.push(wdCheck);
    if (wdPreview.ok) {
      const ix14 = encodeVaultWithdraw({ validUntilTs, sharesToBurn: vaultWithdrawShares });
      pendingIx14 = {
        tag: '0x14',
        name: 'VaultWithdraw',
        program_id: programId,
        vault_pda: vaultPda?.address || null,
        pause_safe: true,
        wire_len: ix14.length,
        wire_hex: Buffer.from(ix14).toString('hex'),
      };
    }
  }

  const allVaultChecksOk = vaultChecks.every((vc) => vc.ok);
  const approved = Boolean(policyCheck.ok && gateResult.ok && allVaultChecksOk);

  // Never emit risk-increasing carry instructions (0x06 / 0x12) when the combined plan fails!
  // Standalone pause-safe 0x14 VaultWithdraw (when no vaultAllocateRaw bundle was requested) remains
  // emittable even while Guardian is paused or OPEN gate rejects, matching vault.rs:process_vault_withdraw.
  const instructions = [];
  if (approved) {
    const ix06 = encodeValidateExecutionIntent(intentPayload);
    instructions.push({
      tag: '0x06',
      name: mode === INTENT_MODE.REDUCE_ONLY ? 'ValidateExecutionIntent(REDUCE_ONLY)' : 'ValidateExecutionIntent(OPEN)',
      program_id: programId,
      accounts: [
        { pubkey: signer, isSigner: true, isWritable: false },
        { pubkey: guardianPda.address, isSigner: false, isWritable: true },
        { pubkey: SYSVAR_INSTRUCTIONS_ID, isSigner: false, isWritable: false },
      ],
      wire_len: ix06.length,
      wire_hex: Buffer.from(ix06).toString('hex'),
    });
    if (pendingIx12) instructions.push(pendingIx12);
    if (pendingIx14) instructions.push(pendingIx14);
  } else if (pendingIx14 && vaultAllocateRaw == null) {
    instructions.push(pendingIx14);
  }

  const vaultCheck =
    vaultChecks.length === 0
      ? null
      : vaultChecks.length === 1
        ? vaultChecks[0]
        : {
            action: 'VAULT_COMBINED',
            ok: allVaultChecksOk,
            errorCode: (vaultChecks.find((vc) => !vc.ok) || {}).errorCode ?? null,
            checks: vaultChecks,
          };

  const acctNum = Number(accountUsdBig);
  const spotLegUsd = Number((acctNum * spotWeight).toFixed(2));
  const perpMarginUsd = Number((acctNum * (1 - spotWeight)).toFixed(2));

  return {
    dry_run_only: DRY_RUN_ONLY,
    mainnet_spend_usd: 0,
    approved,
    policy_check: policyCheck,
    guardian_gate: gateResult,
    vault_check: vaultCheck,
    vault_checks: vaultChecks,
    solana_native_legs: {
      venue: venueBit === VENUE.PACIFICA ? 'PACIFICA_SOLANA_NATIVE' : 'CROSS_CHAIN_BENCHMARK',
      mode: mode === INTENT_MODE.REDUCE_ONLY ? 'REDUCE_ONLY' : 'OPEN',
      spot_jitosol_leg_usd: spotLegUsd,
      short_sol_perp_notional_usd: spotLegUsd,
      perp_usdc_margin_usd: perpMarginUsd,
      bridge_fees_usd: venueBit === VENUE.PACIFICA ? 0 : null,
      sweep_cap_ratio: 1.1,
    },
    pdas: {
      guardian_pda: guardianPda.address,
      guardian_bump: guardianPda.bump,
      vault_pda: vaultPda?.address || null,
      vault_bump: vaultPda?.bump ?? null,
    },
    instructions,
    warnings,
  };
}

/**
 * Permissionless, pause-safe `0x14 VaultWithdraw` dry-run planner matching `vault.rs:process_vault_withdraw`.
 * Any depositor with vault shares can redeem liquid vested assets even while the Guardian is paused
 * or without operator privileges (still enforces durable-nonce rejection, fresh clock, guardian/mint binding,
 * orphan guard & vesting).
 */
export function planVaultWithdraw({
  programId,
  guardianState,
  vaultState,
  depositor,
  mint = vaultState?.mint ?? null,
  sharesToBurn,
  receiptShares = null,
  nowTs,
  onchainTokenBalRaw = null,
  validWindowSecs = 180,
  usesDurableNonce = false,
  broadcast = false,
  liveSpendUsd = 0,
}) {
  const spendNum = Number(liveSpendUsd);
  if (!DRY_RUN_ONLY || broadcast || !Number.isFinite(spendNum) || spendNum !== 0) {
    throw new Error(
      'DRY_RUN_ONLY guardrail violation: BasisGuard execution adapter forbids live mainnet signing/broadcasting ($0 spend invariant).',
    );
  }
  if (!guardianState || guardianState.version !== STATE_VERSION || (guardianState.magic && guardianState.magic !== PDA_SPEC.GUARDIAN.magic)) {
    throw new Error(
      `Unsupported GuardianState version=${guardianState?.version} magic=${guardianState?.magic ?? 'unknown'}: planVaultWithdraw requires BGG2 v2 state (version=${STATE_VERSION}).`,
    );
  }
  if (!vaultState || vaultState.version !== STATE_VERSION || (vaultState.magic && vaultState.magic !== PDA_SPEC.VAULT.magic)) {
    throw new Error(
      `Unsupported VaultState version=${vaultState?.version} magic=${vaultState?.magic ?? 'unknown'}: planVaultWithdraw requires BGV2 v2 state (version=${STATE_VERSION}).`,
    );
  }

  const now = toBigI64(nowTs, 'nowTs');
  const winSecs = Number.isFinite(Number(validWindowSecs)) ? Math.max(1, Math.min(300, Math.floor(Number(validWindowSecs)))) : 180;
  const deadlineOverflows = now > I64_MAX - BigInt(winSecs);
  const validUntilTs = deadlineOverflows ? I64_MAX : now + BigInt(winSecs);
  const sharesBig = toBigU64(sharesToBurn, 'sharesToBurn');

  const guardianPda = deriveGuardianPda(programId, guardianState.pda_seed_key || guardianState.admin, PDA_SPEC.GUARDIAN.seed);
  const vaultPda = mint ? deriveVaultPda(programId, guardianPda.address, mint) : null;
  const receiptPda = vaultPda && depositor ? deriveReceiptPda(programId, vaultPda.address, depositor) : null;

  let wdPreview;
  if (usesDurableNonce) {
    wdPreview = { ...fail(ERRORS.ERR_DURABLE_NONCE_FORBIDDEN, 'Durable-nonce AdvanceNonceAccount forbidden'), payout: 0n, warnings: [] };
  } else if (now <= 0n) {
    wdPreview = { ...fail(ERRORS.ERR_INVALID_CLOCK, 'Invalid clock timestamp <= 0'), payout: 0n, warnings: [] };
  } else if (deadlineOverflows) {
    wdPreview = { ok: false, errorCode: null, errorName: 'ArithmeticOverflow', reason: 'now_ts + validWindowSecs overflows i64', payout: 0n, warnings: [] };
  } else if (sharesBig === 0n) {
    wdPreview = { ...fail(ERRORS.ERR_ZERO_AMOUNT, 'sharesToBurn must be > 0'), payout: 0n, warnings: [] };
  } else if (vaultState.guardian && vaultState.guardian !== guardianPda.address) {
    wdPreview = {
      ...fail(ERRORS.ERR_INVALID_PDA, `Vault guardian (${vaultState.guardian}) does not match Guardian PDA (${guardianPda.address})`),
      payout: 0n,
      warnings: [],
    };
  } else if (mint != null && vaultState.mint && mint !== vaultState.mint) {
    wdPreview = {
      ...fail(ERRORS.ERR_INVALID_TOKEN_ACCOUNT, `Requested mint (${mint}) does not match vault mint (${vaultState.mint})`),
      payout: 0n,
      warnings: [],
    };
  } else if (receiptShares != null && sharesBig > toBigU64(receiptShares, 'receiptShares')) {
    wdPreview = {
      ok: false,
      errorCode: null,
      errorName: 'InsufficientFunds',
      reason: `Requested shares (${sharesBig}) exceed depositor receipt shares (${receiptShares})`,
      payout: 0n,
      warnings: [],
    };
  } else {
    wdPreview = previewWithdrawPayout(sharesBig, vaultState, now, { onchainTokenBalRaw });
  }

  const warnings = [...(wdPreview.warnings || [])];
  const instructions = [];
  if (wdPreview.ok) {
    const ix14 = encodeVaultWithdraw({ validUntilTs, sharesToBurn: sharesBig });
    instructions.push({
      tag: '0x14',
      name: 'VaultWithdraw',
      program_id: programId,
      depositor: depositor || null,
      vault_pda: vaultPda?.address || null,
      receipt_pda: receiptPda?.address || null,
      pause_safe: true,
      permissionless: true,
      wire_len: ix14.length,
      wire_hex: Buffer.from(ix14).toString('hex'),
    });
  }

  return {
    dry_run_only: DRY_RUN_ONLY,
    mainnet_spend_usd: 0,
    permissionless: true,
    pause_safe: true,
    guardian_paused: Boolean(guardianState.paused),
    approved: Boolean(wdPreview.ok),
    vault_check: { action: 'VAULT_WITHDRAW', pause_safe: true, ...wdPreview },
    pdas: {
      guardian_pda: guardianPda.address,
      guardian_bump: guardianPda.bump,
      vault_pda: vaultPda?.address || null,
      vault_bump: vaultPda?.bump ?? null,
      receipt_pda: receiptPda?.address || null,
      receipt_bump: receiptPda?.bump ?? null,
    },
    instructions,
    warnings,
  };
}
