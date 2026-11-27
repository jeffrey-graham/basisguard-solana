//! BasisGuardGuardian — Hardened Solana SBF On-Chain Policy Guardian
//! =================================================================
//! Zero-heap fixed-layout Solana SBF program enforcing institutional carry
//! guardrails on-chain for BasisGuard (`basisguard-solana`):
//!
//!   0x00 `Initialize`              — Canonical PDA initialization (`["basisguard-guardian-v1", admin]`),
//!                                    zero first-writer-wins vulnerability, safe default caps.
//!   0x01 `ProposePolicyChange`     — Admin-only 2-step timelocked governance proposal (`>= 24h`,
//!                                    default `48h`) bounded by immutable constitutional limits.
//!   0x02 `ExecutePolicyChange`     — Admin-only execution strictly after `now >= eta`, with
//!                                    durable-nonce rejection and bounded `valid_until_ts`.
//!   0x03 `CancelPolicyChange`      — Admin-only cancellation of pending proposal.
//!   0x04 `EmergencyPause`          — Strictly freeze-only breaker (admin or operator); CANNOT
//!                                    weaken caps, unpause, or swap authority.
//!   0x05 `PublishRegimeCheckpoint` — Publishes calibrated 7-day funding-regime probability &
//!                                    microstructure checkpoint on-chain.
//!   0x06 `ValidateExecutionIntent` — Fail-closed execution mandate gate checking pause state,
//!                                    venue whitelist & hard-block mask (blocks Drift/Velocity/
//!                                    Jupiter Perps), `$2,000` sizing floor, `<= 15 bps` spread,
//!                                    `<= 25 bps` |basis|, `<= 1.10x` drift, `<= 3.50x` perp lev,
//!                                    durable-nonce rejection, and `<= 300s` deadline bound.

#![allow(unexpected_cfgs)]

#[allow(deprecated)]
use solana_program::{
    account_info::{next_account_info, AccountInfo},
    clock::Clock,
    entrypoint::ProgramResult,
    instruction::{AccountMeta, Instruction},
    msg,
    program::{invoke, invoke_signed},
    program_error::ProgramError,
    pubkey::Pubkey,
    rent::Rent,
    system_program,
    sysvar::{
        self,
        instructions::{load_current_index_checked, load_instruction_at_checked},
        Sysvar,
    },
};

#[cfg(not(feature = "no-entrypoint"))]
solana_program::entrypoint!(process_instruction);

// ---------------------------------------------------------------------------
// Constants, Discriminators & Immutable Constitutional Bounds
// ---------------------------------------------------------------------------
pub const GUARDIAN_MAGIC: &[u8; 4] = b"BGG1";
pub const GUARDIAN_SEED: &[u8] = b"basisguard-guardian-v1";
pub const STATE_VERSION: u8 = 1;
pub const GUARDIAN_STATE_LEN: usize = 256;

// Instruction tags
pub const IX_INITIALIZE: u8 = 0x00;
pub const IX_PROPOSE_POLICY_CHANGE: u8 = 0x01;
pub const IX_EXECUTE_POLICY_CHANGE: u8 = 0x02;
pub const IX_CANCEL_POLICY_CHANGE: u8 = 0x03;
pub const IX_EMERGENCY_PAUSE: u8 = 0x04;
pub const IX_PUBLISH_REGIME_CHECKPOINT: u8 = 0x05;
pub const IX_VALIDATE_EXECUTION_INTENT: u8 = 0x06;

// SystemInstruction::AdvanceNonceAccount discriminant (4u32 LE)
pub const SYSTEM_ADVANCE_NONCE_DISC: [u8; 4] = 4u32.to_le_bytes();

// Venue bitmask constants
pub const VENUE_PACIFICA: u16 = 1 << 0;
pub const VENUE_HYPERLIQUID: u16 = 1 << 1;
pub const VENUE_LEGACY_DRIFT: u16 = 1 << 2;
pub const VENUE_VELOCITY: u16 = 1 << 3;
pub const VENUE_JUPITER_PERPS: u16 = 1 << 4;

/// Only Pacifica & Hyperliquid are permitted in the BasisGuard v1 universe.
pub const ALLOWED_UNIVERSE_MASK: u16 = VENUE_PACIFICA | VENUE_HYPERLIQUID;
/// Named toxic venues + every unknown bit outside the verified universe are hard-blocked fail-closed.
pub const EXPLICIT_BLOCKED_VENUE_MASK: u16 =
    VENUE_LEGACY_DRIFT | VENUE_VELOCITY | VENUE_JUPITER_PERPS;
pub const HARD_BLOCKED_VENUE_MASK: u16 = !ALLOWED_UNIVERSE_MASK;

// Default & constitutional safety bounds
pub const DEFAULT_MAX_SPREAD_BPS: u16 = 15;
pub const HARD_CAP_SPREAD_BPS: u16 = 50;

pub const DEFAULT_MAX_ABS_BASIS_BPS: u16 = 25;
pub const HARD_CAP_ABS_BASIS_BPS: u16 = 100;

pub const DEFAULT_MAX_NOTIONAL_DRIFT_BPS: u16 = 11_000; // 1.10x Sweep@10%
pub const HARD_MIN_DRIFT_BPS: u16 = 10_000; // 1.00x
pub const HARD_CAP_DRIFT_BPS: u16 = 12_000; // 1.20x

pub const DEFAULT_MAX_PERP_LEVERAGE_BPS: u16 = 35_000; // 3.50x
pub const HARD_MIN_LEVERAGE_BPS: u16 = 10_000; // 1.00x
pub const HARD_CAP_LEVERAGE_BPS: u16 = 50_000; // 5.00x

pub const DEFAULT_MIN_ACCOUNT_USD: u64 = 2_000;
pub const HARD_FLOOR_MIN_ACCOUNT_USD: u64 = 2_000;

pub const MIN_TIMELOCK_SECS: i64 = 86_400; // 24h
pub const DEFAULT_TIMELOCK_SECS: i64 = 172_800; // 48h
pub const MAX_TIMELOCK_SECS: i64 = 604_800; // 7d

pub const MAX_VALID_UNTIL_WINDOW_SECS: i64 = 300; // 5 min strict replay/freshness bound

// Custom ProgramError codes
pub const ERR_INVALID_PDA: u32 = 6001;
pub const ERR_INVALID_INSTRUCTIONS_SYSVAR: u32 = 6002;
pub const ERR_DURABLE_NONCE_FORBIDDEN: u32 = 6003;
pub const ERR_INVALID_CLOCK: u32 = 6004;
pub const ERR_DEADLINE_OUT_OF_BOUNDS: u32 = 6005;
pub const ERR_UNAUTHORIZED: u32 = 6006;
pub const ERR_GUARDIAN_PAUSED: u32 = 6007;
pub const ERR_POLICY_OUT_OF_BOUNDS: u32 = 6008;
pub const ERR_PROPOSAL_ALREADY_PENDING: u32 = 6009;
pub const ERR_NO_PENDING_PROPOSAL: u32 = 6010;
pub const ERR_TIMELOCK_NOT_MATURED: u32 = 6011;
pub const ERR_VENUE_HARD_BLOCKED: u32 = 6012;
pub const ERR_VENUE_NOT_ALLOWED: u32 = 6013;
pub const ERR_SPREAD_EXCEEDS_CAP: u32 = 6014;
pub const ERR_BASIS_EXCEEDS_CAP: u32 = 6015;
pub const ERR_NOTIONAL_DRIFT_EXCEEDS_CAP: u32 = 6016;
pub const ERR_LEVERAGE_EXCEEDS_CAP: u32 = 6017;
pub const ERR_ACCOUNT_BELOW_MIN_USD: u32 = 6018;
pub const ERR_CLOCK_ROLLBACK: u32 = 6019;
pub const ERR_INVALID_OPERATOR: u32 = 6020;

// Fixed byte offsets inside the 256-byte Guardian account
const OFF_MAGIC: usize = 0; // [0..4]
const OFF_VERSION: usize = 4; // [4]
const OFF_BUMP: usize = 5; // [5]
const OFF_PAUSED: usize = 6; // [6]
const OFF_HAS_PENDING: usize = 7; // [7]
const OFF_ADMIN: usize = 8; // [8..40]
const OFF_OPERATOR: usize = 40; // [40..72]
const OFF_MAX_SPREAD_BPS: usize = 72; // [72..74]
const OFF_MAX_ABS_BASIS_BPS: usize = 74; // [74..76]
const OFF_MAX_DRIFT_BPS: usize = 76; // [76..78]
const OFF_MAX_LEV_BPS: usize = 78; // [78..80]
const OFF_MIN_ACCOUNT_USD: usize = 80; // [80..88]
const OFF_ALLOWED_VENUES: usize = 88; // [88..90]
const OFF_TIMELOCK_SECS: usize = 92; // [92..100]
const OFF_POLICY_NONCE: usize = 100; // [100..104]

const OFF_PENDING_START: usize = 104;
const OFF_PENDING_ETA: usize = 104; // [104..112]
const OFF_PENDING_OPERATOR: usize = 112; // [112..144]
const OFF_PENDING_SPREAD: usize = 144; // [144..146]
const OFF_PENDING_BASIS: usize = 146; // [146..148]
const OFF_PENDING_DRIFT: usize = 148; // [148..150]
const OFF_PENDING_LEV: usize = 150; // [150..152]
const OFF_PENDING_MIN_USD: usize = 152; // [152..160]
const OFF_PENDING_VENUES: usize = 160; // [160..162]
const OFF_PENDING_UNPAUSE: usize = 162; // [162]
const OFF_PENDING_TIMELOCK: usize = 164; // [164..172]
const OFF_PENDING_END: usize = 176;

const OFF_CP_TS: usize = 176; // [176..184]
const OFF_CP_PROB_BPS: usize = 184; // [184..186]
const OFF_CP_SPREAD_BPS: usize = 186; // [186..188]
const OFF_CP_BASIS_BPS: usize = 188; // [188..190]
const OFF_CP_VENUE_MASK: usize = 190; // [190..192]
const OFF_CP_COUNT: usize = 192; // [192..196]
const OFF_LAST_INTENT_TS: usize = 196; // [196..204]
const OFF_VALIDATED_INTENTS: usize = 204; // [204..212]
const OFF_PAUSE_COUNT: usize = 212; // [212..216]

// ---------------------------------------------------------------------------
// Public Helpers
// ---------------------------------------------------------------------------
pub fn derive_guardian_pda(program_id: &Pubkey, admin: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[GUARDIAN_SEED, admin.as_ref()], program_id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PolicyParams {
    pub operator: [u8; 32],
    pub max_spread_bps: u16,
    pub max_abs_basis_bps: u16,
    pub max_notional_drift_bps: u16,
    pub max_perp_leverage_bps: u16,
    pub min_account_usd: u64,
    pub allowed_venue_mask: u16,
    pub timelock_secs: i64,
}

impl PolicyParams {
    pub fn validate(&self) -> ProgramResult {
        if self.operator == [0u8; 32] {
            return Err(ProgramError::Custom(ERR_INVALID_OPERATOR));
        }
        if self.max_spread_bps == 0 || self.max_spread_bps > HARD_CAP_SPREAD_BPS {
            return Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS));
        }
        if self.max_abs_basis_bps == 0 || self.max_abs_basis_bps > HARD_CAP_ABS_BASIS_BPS {
            return Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS));
        }
        if self.max_notional_drift_bps < HARD_MIN_DRIFT_BPS
            || self.max_notional_drift_bps > HARD_CAP_DRIFT_BPS
        {
            return Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS));
        }
        if self.max_perp_leverage_bps < HARD_MIN_LEVERAGE_BPS
            || self.max_perp_leverage_bps > HARD_CAP_LEVERAGE_BPS
        {
            return Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS));
        }
        if self.min_account_usd < HARD_FLOOR_MIN_ACCOUNT_USD {
            return Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS));
        }
        if (self.allowed_venue_mask & EXPLICIT_BLOCKED_VENUE_MASK) != 0
            || (self.allowed_venue_mask & HARD_BLOCKED_VENUE_MASK) != 0
        {
            return Err(ProgramError::Custom(ERR_VENUE_HARD_BLOCKED));
        }
        if self.allowed_venue_mask == 0 {
            return Err(ProgramError::Custom(ERR_VENUE_NOT_ALLOWED));
        }
        if self.timelock_secs < MIN_TIMELOCK_SECS || self.timelock_secs > MAX_TIMELOCK_SECS {
            return Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS));
        }
        Ok(())
    }
}

/// Unbypassable durable-nonce rejection via the Instructions Sysvar.
///
/// Defends against:
///   1. Spoofed sysvar accounts (wrong pubkey -> `ERR_INVALID_INSTRUCTIONS_SYSVAR`).
///   2. Fake 2-byte zeroed buffers (`len < 4` or `num_ix == 0` -> `ERR_INVALID_INSTRUCTIONS_SYSVAR`).
///   3. Corrupted / truncated instruction tables (`load_current_index_checked` / `load_instruction_at_checked`).
///   4. Any `SystemInstruction::AdvanceNonceAccount` (`4u32 LE`) at ANY instruction index in the transaction
///      -> `ERR_DURABLE_NONCE_FORBIDDEN`.
pub fn reject_durable_nonce(ix_sysvar: &AccountInfo) -> ProgramResult {
    if !sysvar::instructions::check_id(ix_sysvar.key) || ix_sysvar.owner != &sysvar::ID {
        return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
    }

    let num_ix: u16 = {
        let data = ix_sysvar
            .try_borrow_data()
            .map_err(|_| ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))?;
        if data.len() < 4 {
            return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
        }
        u16::from_le_bytes([data[0], data[1]])
    };

    if num_ix < 1 {
        return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
    }

    let cur_idx = load_current_index_checked(ix_sysvar)
        .map_err(|_| ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))?;
    if cur_idx >= num_ix {
        return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
    }

    for idx in 0..usize::from(num_ix) {
        let ix = load_instruction_at_checked(idx, ix_sysvar)
            .map_err(|_| ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))?;
        if ix.program_id == system_program::ID
            && ix.data.len() >= 4
            && ix.data[0..4] == SYSTEM_ADVANCE_NONCE_DISC
        {
            return Err(ProgramError::Custom(ERR_DURABLE_NONCE_FORBIDDEN));
        }
    }

    Ok(())
}

/// Fail-closed clock read and bounded `valid_until_ts` check (`now <= valid_until <= now + 300`).
pub fn verify_fresh_clock_and_deadline(valid_until_ts: i64) -> Result<i64, ProgramError> {
    let now_ts = Clock::get()?.unix_timestamp;
    if now_ts <= 0 {
        return Err(ProgramError::Custom(ERR_INVALID_CLOCK));
    }
    let max_allowed = now_ts
        .checked_add(MAX_VALID_UNTIL_WINDOW_SECS)
        .ok_or(ProgramError::ArithmeticOverflow)?;
    if valid_until_ts < now_ts || valid_until_ts > max_allowed {
        return Err(ProgramError::Custom(ERR_DEADLINE_OUT_OF_BOUNDS));
    }
    Ok(now_ts)
}

#[inline]
fn read_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn read_u64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

#[inline]
fn read_i64(buf: &[u8], off: usize) -> i64 {
    i64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

#[inline]
fn write_u16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn write_i16(buf: &mut [u8], off: usize, v: i16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn write_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn write_u64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn write_i64(buf: &mut [u8], off: usize, v: i64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn verify_initialized_guardian(
    program_id: &Pubkey,
    guardian_info: &AccountInfo,
    data: &[u8],
) -> Result<([u8; 32], [u8; 32]), ProgramError> {
    if !guardian_info.is_writable {
        return Err(ProgramError::InvalidAccountData);
    }
    if guardian_info.owner != program_id {
        return Err(ProgramError::IncorrectProgramId);
    }
    if data.len() < GUARDIAN_STATE_LEN {
        return Err(ProgramError::AccountDataTooSmall);
    }
    if &data[OFF_MAGIC..OFF_MAGIC + 4] != GUARDIAN_MAGIC || data[OFF_VERSION] != STATE_VERSION {
        return Err(ProgramError::UninitializedAccount);
    }

    let mut admin = [0u8; 32];
    admin.copy_from_slice(&data[OFF_ADMIN..OFF_ADMIN + 32]);
    let mut operator = [0u8; 32];
    operator.copy_from_slice(&data[OFF_OPERATOR..OFF_OPERATOR + 32]);
    let bump = data[OFF_BUMP];

    let expected_pda =
        Pubkey::create_program_address(&[GUARDIAN_SEED, &admin, &[bump]], program_id)
            .map_err(|_| ProgramError::Custom(ERR_INVALID_PDA))?;
    if guardian_info.key != &expected_pda {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }

    Ok((admin, operator))
}

fn read_active_policy(data: &[u8]) -> PolicyParams {
    let mut operator = [0u8; 32];
    operator.copy_from_slice(&data[OFF_OPERATOR..OFF_OPERATOR + 32]);
    PolicyParams {
        operator,
        max_spread_bps: read_u16(data, OFF_MAX_SPREAD_BPS),
        max_abs_basis_bps: read_u16(data, OFF_MAX_ABS_BASIS_BPS),
        max_notional_drift_bps: read_u16(data, OFF_MAX_DRIFT_BPS),
        max_perp_leverage_bps: read_u16(data, OFF_MAX_LEV_BPS),
        min_account_usd: read_u64(data, OFF_MIN_ACCOUNT_USD),
        allowed_venue_mask: read_u16(data, OFF_ALLOWED_VENUES),
        timelock_secs: read_i64(data, OFF_TIMELOCK_SECS),
    }
}

fn write_active_policy(data: &mut [u8], p: &PolicyParams) {
    data[OFF_OPERATOR..OFF_OPERATOR + 32].copy_from_slice(&p.operator);
    write_u16(data, OFF_MAX_SPREAD_BPS, p.max_spread_bps);
    write_u16(data, OFF_MAX_ABS_BASIS_BPS, p.max_abs_basis_bps);
    write_u16(data, OFF_MAX_DRIFT_BPS, p.max_notional_drift_bps);
    write_u16(data, OFF_MAX_LEV_BPS, p.max_perp_leverage_bps);
    write_u64(data, OFF_MIN_ACCOUNT_USD, p.min_account_usd);
    write_u16(data, OFF_ALLOWED_VENUES, p.allowed_venue_mask);
    write_i64(data, OFF_TIMELOCK_SECS, p.timelock_secs);
}

// ---------------------------------------------------------------------------
// Entrypoint Instruction Processor
// ---------------------------------------------------------------------------
pub fn process_instruction(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    instruction_data: &[u8],
) -> ProgramResult {
    let (&tag, payload) = instruction_data
        .split_first()
        .ok_or(ProgramError::InvalidInstructionData)?;

    match tag {
        IX_INITIALIZE => process_initialize(program_id, accounts, payload),
        IX_PROPOSE_POLICY_CHANGE => process_propose_policy_change(program_id, accounts, payload),
        IX_EXECUTE_POLICY_CHANGE => process_execute_policy_change(program_id, accounts, payload),
        IX_CANCEL_POLICY_CHANGE => process_cancel_policy_change(program_id, accounts, payload),
        IX_EMERGENCY_PAUSE => process_emergency_pause(program_id, accounts, payload),
        IX_PUBLISH_REGIME_CHECKPOINT => {
            process_publish_regime_checkpoint(program_id, accounts, payload)
        }
        IX_VALIDATE_EXECUTION_INTENT => {
            process_validate_execution_intent(program_id, accounts, payload)
        }
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

fn build_sys_create_account_ix(
    from: &Pubkey,
    to: &Pubkey,
    lamports: u64,
    space: u64,
    owner: &Pubkey,
) -> Instruction {
    let mut data = Vec::with_capacity(52);
    data.extend_from_slice(&0u32.to_le_bytes()); // SystemInstruction::CreateAccount = 0
    data.extend_from_slice(&lamports.to_le_bytes());
    data.extend_from_slice(&space.to_le_bytes());
    data.extend_from_slice(&owner.to_bytes());
    Instruction {
        program_id: system_program::ID,
        accounts: vec![AccountMeta::new(*from, true), AccountMeta::new(*to, true)],
        data,
    }
}

fn build_sys_transfer_ix(from: &Pubkey, to: &Pubkey, lamports: u64) -> Instruction {
    let mut data = Vec::with_capacity(12);
    data.extend_from_slice(&2u32.to_le_bytes()); // SystemInstruction::Transfer = 2
    data.extend_from_slice(&lamports.to_le_bytes());
    Instruction {
        program_id: system_program::ID,
        accounts: vec![AccountMeta::new(*from, true), AccountMeta::new(*to, false)],
        data,
    }
}

fn build_sys_allocate_ix(acct: &Pubkey, space: u64) -> Instruction {
    let mut data = Vec::with_capacity(12);
    data.extend_from_slice(&8u32.to_le_bytes()); // SystemInstruction::Allocate = 8
    data.extend_from_slice(&space.to_le_bytes());
    Instruction {
        program_id: system_program::ID,
        accounts: vec![AccountMeta::new(*acct, true)],
        data,
    }
}

fn build_sys_assign_ix(acct: &Pubkey, owner: &Pubkey) -> Instruction {
    let mut data = Vec::with_capacity(36);
    data.extend_from_slice(&1u32.to_le_bytes()); // SystemInstruction::Assign = 1
    data.extend_from_slice(&owner.to_bytes());
    Instruction {
        program_id: system_program::ID,
        accounts: vec![AccountMeta::new(*acct, true)],
        data,
    }
}

/// `0x00 Initialize`: canonical PDA (`["basisguard-guardian-v1", admin]`), admin signer required.
/// Optional 32-byte payload sets initial `operator`; empty payload defaults `operator = admin`.
///
/// Accounts:
///   0. `[signer, writable (if creating PDA)]` admin
///   1. `[writable]` guardian PDA (`["basisguard-guardian-v1", admin]`)
///   2. `[]` system_program (required when creating an unallocated PDA via CPI)
fn process_initialize(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if !payload.is_empty() && payload.len() != 32 {
        return Err(ProgramError::InvalidInstructionData);
    }

    let iter = &mut accounts.iter();
    let admin_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;

    if !admin_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !guardian_info.is_writable {
        return Err(ProgramError::InvalidAccountData);
    }

    let (expected_pda, bump) = derive_guardian_pda(program_id, admin_info.key);
    if guardian_info.key != &expected_pda {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }

    let operator_bytes: [u8; 32] = if payload.len() == 32 {
        let mut op = [0u8; 32];
        op.copy_from_slice(payload);
        op
    } else {
        admin_info.key.to_bytes()
    };

    let default_policy = PolicyParams {
        operator: operator_bytes,
        max_spread_bps: DEFAULT_MAX_SPREAD_BPS,
        max_abs_basis_bps: DEFAULT_MAX_ABS_BASIS_BPS,
        max_notional_drift_bps: DEFAULT_MAX_NOTIONAL_DRIFT_BPS,
        max_perp_leverage_bps: DEFAULT_MAX_PERP_LEVERAGE_BPS,
        min_account_usd: DEFAULT_MIN_ACCOUNT_USD,
        allowed_venue_mask: ALLOWED_UNIVERSE_MASK,
        timelock_secs: DEFAULT_TIMELOCK_SECS,
    };
    default_policy.validate()?;

    if guardian_info.owner == &system_program::ID {
        if !guardian_info.data_is_empty() {
            return Err(ProgramError::AccountAlreadyInitialized);
        }
        if !admin_info.is_writable {
            return Err(ProgramError::InvalidAccountData);
        }
        let system_program_info = next_account_info(iter)?;
        if system_program_info.key != &system_program::ID {
            return Err(ProgramError::IncorrectProgramId);
        }
        let rent_lamports = Rent::get()?.minimum_balance(GUARDIAN_STATE_LEN);
        let bump_seed = [bump];
        let signer_seeds: &[&[&[u8]]] = &[&[GUARDIAN_SEED, admin_info.key.as_ref(), &bump_seed]];

        let existing_lamports = guardian_info.lamports();
        if existing_lamports == 0 {
            let create_ix = build_sys_create_account_ix(
                admin_info.key,
                guardian_info.key,
                rent_lamports,
                GUARDIAN_STATE_LEN as u64,
                program_id,
            );
            invoke_signed(
                &create_ix,
                &[
                    admin_info.clone(),
                    guardian_info.clone(),
                    system_program_info.clone(),
                ],
                signer_seeds,
            )?;
        } else {
            // Dust-griefing defense: if an attacker pre-funded the PDA with lamports,
            // top up to rent-exempt minimum (if needed), then allocate + assign via PDA signer.
            let needed = rent_lamports.saturating_sub(existing_lamports);
            if needed > 0 {
                let xfer_ix = build_sys_transfer_ix(admin_info.key, guardian_info.key, needed);
                invoke(
                    &xfer_ix,
                    &[
                        admin_info.clone(),
                        guardian_info.clone(),
                        system_program_info.clone(),
                    ],
                )?;
            }
            let alloc_ix = build_sys_allocate_ix(guardian_info.key, GUARDIAN_STATE_LEN as u64);
            invoke_signed(
                &alloc_ix,
                &[guardian_info.clone(), system_program_info.clone()],
                signer_seeds,
            )?;
            let assign_ix = build_sys_assign_ix(guardian_info.key, program_id);
            invoke_signed(
                &assign_ix,
                &[guardian_info.clone(), system_program_info.clone()],
                signer_seeds,
            )?;
        }
    } else if guardian_info.owner != program_id {
        return Err(ProgramError::IncorrectProgramId);
    }

    let mut data = guardian_info.try_borrow_mut_data()?;
    if data.len() < GUARDIAN_STATE_LEN {
        return Err(ProgramError::AccountDataTooSmall);
    }
    if &data[OFF_MAGIC..OFF_MAGIC + 4] != &[0, 0, 0, 0] {
        return Err(ProgramError::AccountAlreadyInitialized);
    }

    data[0..GUARDIAN_STATE_LEN].fill(0);
    data[OFF_MAGIC..OFF_MAGIC + 4].copy_from_slice(GUARDIAN_MAGIC);
    data[OFF_VERSION] = STATE_VERSION;
    data[OFF_BUMP] = bump;
    data[OFF_PAUSED] = 0;
    data[OFF_HAS_PENDING] = 0;
    data[OFF_ADMIN..OFF_ADMIN + 32].copy_from_slice(&admin_info.key.to_bytes());
    write_active_policy(&mut data, &default_policy);

    msg!("BGG1 initialized bump={} min_usd={}", bump, DEFAULT_MIN_ACCOUNT_USD);
    Ok(())
}

/// `0x01 ProposePolicyChange` (69 bytes payload):
/// `[0..8]` valid_until_ts (i64)
/// `[8..40]` new_operator ([u8; 32])
/// `[40..42]` max_spread_bps (u16)
/// `[42..44]` max_abs_basis_bps (u16)
/// `[44..46]` max_notional_drift_bps (u16)
/// `[46..48]` max_perp_leverage_bps (u16)
/// `[48..56]` min_account_usd (u64)
/// `[56..58]` allowed_venue_mask (u16)
/// `[58]` unpause_on_execute (u8: 0 or 1)
/// `[59..67]` new_timelock_secs (i64)
/// `[67..69]` reserved (u16 == 0)
fn process_propose_policy_change(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 69 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let admin_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !admin_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;

    let unpause_flag = payload[58];
    let reserved = read_u16(payload, 67);
    if unpause_flag > 1 || reserved != 0 {
        return Err(ProgramError::InvalidInstructionData);
    }

    let mut new_operator = [0u8; 32];
    new_operator.copy_from_slice(&payload[8..40]);
    let proposed = PolicyParams {
        operator: new_operator,
        max_spread_bps: read_u16(payload, 40),
        max_abs_basis_bps: read_u16(payload, 42),
        max_notional_drift_bps: read_u16(payload, 44),
        max_perp_leverage_bps: read_u16(payload, 46),
        min_account_usd: read_u64(payload, 48),
        allowed_venue_mask: read_u16(payload, 56),
        timelock_secs: read_i64(payload, 59),
    };
    proposed.validate()?;

    let mut data = guardian_info.try_borrow_mut_data()?;
    let (stored_admin, _) = verify_initialized_guardian(program_id, guardian_info, &data)?;
    if admin_info.key.to_bytes() != stored_admin {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }
    if data[OFF_HAS_PENDING] != 0 {
        return Err(ProgramError::Custom(ERR_PROPOSAL_ALREADY_PENDING));
    }

    // Use the active timelock delay (floored at MIN_TIMELOCK_SECS = 24h) so a proposal
    // can never shorten its own activation delay.
    let active_delay = read_i64(&data, OFF_TIMELOCK_SECS).max(MIN_TIMELOCK_SECS);
    let eta = now_ts
        .checked_add(active_delay)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    data[OFF_PENDING_START..OFF_PENDING_END].fill(0);
    write_i64(&mut data, OFF_PENDING_ETA, eta);
    data[OFF_PENDING_OPERATOR..OFF_PENDING_OPERATOR + 32].copy_from_slice(&proposed.operator);
    write_u16(&mut data, OFF_PENDING_SPREAD, proposed.max_spread_bps);
    write_u16(&mut data, OFF_PENDING_BASIS, proposed.max_abs_basis_bps);
    write_u16(&mut data, OFF_PENDING_DRIFT, proposed.max_notional_drift_bps);
    write_u16(&mut data, OFF_PENDING_LEV, proposed.max_perp_leverage_bps);
    write_u64(&mut data, OFF_PENDING_MIN_USD, proposed.min_account_usd);
    write_u16(&mut data, OFF_PENDING_VENUES, proposed.allowed_venue_mask);
    data[OFF_PENDING_UNPAUSE] = unpause_flag;
    write_i64(&mut data, OFF_PENDING_TIMELOCK, proposed.timelock_secs);
    data[OFF_HAS_PENDING] = 1;

    msg!("BGG1 policy proposed eta={}", eta);
    Ok(())
}

/// `0x02 ExecutePolicyChange` (8 bytes payload: `valid_until_ts: i64 LE`).
fn process_execute_policy_change(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 8 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let admin_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !admin_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;

    let mut data = guardian_info.try_borrow_mut_data()?;
    let (stored_admin, _) = verify_initialized_guardian(program_id, guardian_info, &data)?;
    if admin_info.key.to_bytes() != stored_admin {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }
    if data[OFF_HAS_PENDING] != 1 {
        return Err(ProgramError::Custom(ERR_NO_PENDING_PROPOSAL));
    }

    let eta = read_i64(&data, OFF_PENDING_ETA);
    if now_ts < eta {
        return Err(ProgramError::Custom(ERR_TIMELOCK_NOT_MATURED));
    }

    let mut new_operator = [0u8; 32];
    new_operator.copy_from_slice(&data[OFF_PENDING_OPERATOR..OFF_PENDING_OPERATOR + 32]);
    let proposed = PolicyParams {
        operator: new_operator,
        max_spread_bps: read_u16(&data, OFF_PENDING_SPREAD),
        max_abs_basis_bps: read_u16(&data, OFF_PENDING_BASIS),
        max_notional_drift_bps: read_u16(&data, OFF_PENDING_DRIFT),
        max_perp_leverage_bps: read_u16(&data, OFF_PENDING_LEV),
        min_account_usd: read_u64(&data, OFF_PENDING_MIN_USD),
        allowed_venue_mask: read_u16(&data, OFF_PENDING_VENUES),
        timelock_secs: read_i64(&data, OFF_PENDING_TIMELOCK),
    };
    proposed.validate()?;

    let unpause_flag = data[OFF_PENDING_UNPAUSE];
    let next_nonce = read_u32(&data, OFF_POLICY_NONCE)
        .checked_add(1)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    write_active_policy(&mut data, &proposed);
    write_u32(&mut data, OFF_POLICY_NONCE, next_nonce);
    if unpause_flag == 1 {
        data[OFF_PAUSED] = 0;
    }
    data[OFF_HAS_PENDING] = 0;
    data[OFF_PENDING_START..OFF_PENDING_END].fill(0);

    msg!("BGG1 policy executed nonce={}", next_nonce);
    Ok(())
}

/// `0x03 CancelPolicyChange` (8 bytes payload: `valid_until_ts: i64 LE`).
fn process_cancel_policy_change(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 8 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let admin_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !admin_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let _now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;

    let mut data = guardian_info.try_borrow_mut_data()?;
    let (stored_admin, _) = verify_initialized_guardian(program_id, guardian_info, &data)?;
    if admin_info.key.to_bytes() != stored_admin {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }
    if data[OFF_HAS_PENDING] != 1 {
        return Err(ProgramError::Custom(ERR_NO_PENDING_PROPOSAL));
    }

    data[OFF_HAS_PENDING] = 0;
    data[OFF_PENDING_START..OFF_PENDING_END].fill(0);
    msg!("BGG1 policy proposal cancelled");
    Ok(())
}

/// `0x04 EmergencyPause` (8 bytes payload: `valid_until_ts: i64 LE`).
/// Strictly freeze-only: sets `paused = 1`. Cannot weaken caps, swap admin/operator, or unpause.
fn process_emergency_pause(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 8 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let authority_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !authority_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let _now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;

    let mut data = guardian_info.try_borrow_mut_data()?;
    let (stored_admin, stored_operator) =
        verify_initialized_guardian(program_id, guardian_info, &data)?;
    let signer = authority_info.key.to_bytes();
    if signer != stored_admin && signer != stored_operator {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }

    data[OFF_PAUSED] = 1;
    // Disarm any stale pre-emergency pending unpause flag so an already-matured proposal
    // cannot immediately bypass the post-emergency unpause timelock!
    data[OFF_PENDING_UNPAUSE] = 0;
    let pause_count = read_u32(&data, OFF_PAUSE_COUNT).saturating_add(1);
    write_u32(&mut data, OFF_PAUSE_COUNT, pause_count);
    msg!("BGG1 emergency pause count={}", pause_count);
    Ok(())
}

/// `0x05 PublishRegimeCheckpoint` (16 bytes payload):
/// `[0..8]` valid_until_ts (i64)
/// `[8..10]` prob_7d_bps (u16, 0..=10_000)
/// `[10..12]` spread_bps (u16)
/// `[12..14]` basis_bps (i16)
/// `[14..16]` venue_mask (u16, non-zero, no blocked bits)
fn process_publish_regime_checkpoint(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 16 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let authority_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !authority_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;

    let prob_7d_bps = read_u16(payload, 8);
    let spread_bps = read_u16(payload, 10);
    let basis_bps = i16::from_le_bytes([payload[12], payload[13]]);
    let venue_mask = read_u16(payload, 14);

    if prob_7d_bps > 10_000 {
        return Err(ProgramError::InvalidArgument);
    }
    if (venue_mask & HARD_BLOCKED_VENUE_MASK) != 0 {
        return Err(ProgramError::Custom(ERR_VENUE_HARD_BLOCKED));
    }
    if venue_mask == 0 {
        return Err(ProgramError::Custom(ERR_VENUE_NOT_ALLOWED));
    }

    let mut data = guardian_info.try_borrow_mut_data()?;
    let (stored_admin, stored_operator) =
        verify_initialized_guardian(program_id, guardian_info, &data)?;
    let signer = authority_info.key.to_bytes();
    if signer != stored_admin && signer != stored_operator {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }

    let prev_ts = read_i64(&data, OFF_CP_TS);
    if now_ts < prev_ts {
        return Err(ProgramError::Custom(ERR_CLOCK_ROLLBACK));
    }

    let count = read_u32(&data, OFF_CP_COUNT)
        .checked_add(1)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    write_i64(&mut data, OFF_CP_TS, now_ts);
    write_u16(&mut data, OFF_CP_PROB_BPS, prob_7d_bps);
    write_u16(&mut data, OFF_CP_SPREAD_BPS, spread_bps);
    write_i16(&mut data, OFF_CP_BASIS_BPS, basis_bps);
    write_u16(&mut data, OFF_CP_VENUE_MASK, venue_mask);
    write_u32(&mut data, OFF_CP_COUNT, count);

    msg!(
        "BGG1 checkpoint={} prob_bps={} spread_bps={} basis_bps={}",
        count,
        prob_7d_bps,
        spread_bps,
        basis_bps
    );
    Ok(())
}

/// `0x06 ValidateExecutionIntent` (26 bytes payload):
/// `[0..8]` valid_until_ts (i64)
/// `[8..10]` venue_bit (u16, single venue bit)
/// `[10..12]` spread_bps (u16)
/// `[12..14]` basis_bps (i16)
/// `[14..16]` post_trade_notional_drift_bps (u16)
/// `[16..18]` perp_leverage_bps (u16)
/// `[18..26]` account_usd (u64)
fn process_validate_execution_intent(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 26 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let authority_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !authority_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;

    let venue_bit = read_u16(payload, 8);
    let spread_bps = read_u16(payload, 10);
    let basis_bps = i16::from_le_bytes([payload[12], payload[13]]);
    let drift_bps = read_u16(payload, 14);
    let perp_lev_bps = read_u16(payload, 16);
    let account_usd = read_u64(payload, 18);

    let mut data = guardian_info.try_borrow_mut_data()?;
    let (stored_admin, stored_operator) =
        verify_initialized_guardian(program_id, guardian_info, &data)?;
    let signer = authority_info.key.to_bytes();
    if signer != stored_admin && signer != stored_operator {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }

    if data[OFF_PAUSED] != 0 {
        return Err(ProgramError::Custom(ERR_GUARDIAN_PAUSED));
    }

    let prev_intent_ts = read_i64(&data, OFF_LAST_INTENT_TS);
    if now_ts < prev_intent_ts {
        return Err(ProgramError::Custom(ERR_CLOCK_ROLLBACK));
    }

    let policy = read_active_policy(&data);

    // 1. Venue whitelist & explicit toxic-venue hard block (fail-closed)
    if (venue_bit & EXPLICIT_BLOCKED_VENUE_MASK) != 0 || (venue_bit & HARD_BLOCKED_VENUE_MASK) != 0
    {
        return Err(ProgramError::Custom(ERR_VENUE_HARD_BLOCKED));
    }
    if venue_bit.count_ones() != 1 || (venue_bit & policy.allowed_venue_mask) == 0 {
        return Err(ProgramError::Custom(ERR_VENUE_NOT_ALLOWED));
    }

    // 2. Minimum sizing floor ($2,000)
    if account_usd < policy.min_account_usd {
        return Err(ProgramError::Custom(ERR_ACCOUNT_BELOW_MIN_USD));
    }

    // 3. Liquidity vacuum spread breaker (<= 15 bps default)
    if spread_bps > policy.max_spread_bps {
        return Err(ProgramError::Custom(ERR_SPREAD_EXCEEDS_CAP));
    }

    // 4. Basis divergence breaker (<= 25 bps default; unsigned_abs handles i16::MIN cleanly!)
    if basis_bps.unsigned_abs() > policy.max_abs_basis_bps {
        return Err(ProgramError::Custom(ERR_BASIS_EXCEEDS_CAP));
    }

    // 5. Sweep@10% post-trade notional drift cap (<= 1.10x = 11,000 bps)
    if drift_bps > policy.max_notional_drift_bps {
        return Err(ProgramError::Custom(ERR_NOTIONAL_DRIFT_EXCEEDS_CAP));
    }

    // 6. Perp leg leverage ceiling (<= 3.50x = 35,000 bps)
    if perp_lev_bps > policy.max_perp_leverage_bps {
        return Err(ProgramError::Custom(ERR_LEVERAGE_EXCEEDS_CAP));
    }

    let intents = read_u64(&data, OFF_VALIDATED_INTENTS)
        .checked_add(1)
        .ok_or(ProgramError::ArithmeticOverflow)?;
    write_i64(&mut data, OFF_LAST_INTENT_TS, now_ts);
    write_u64(&mut data, OFF_VALIDATED_INTENTS, intents);

    msg!(
        "BGG1 intent_ok={} venue={} usd={} spread={} basis={}",
        intents,
        venue_bit,
        account_usd,
        spread_bps,
        basis_bps
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Comprehensive Native Rust Security & Adversarial Test Suite
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use solana_program::{
        entrypoint::SUCCESS,
        program_stubs::{set_syscall_stubs, SyscallStubs},
        sysvar::instructions::{construct_instructions_data, BorrowedInstruction},
    };
    use std::sync::{Mutex, MutexGuard};

    static CLOCK_LOCK: Mutex<()> = Mutex::new(());
    static CPI_LOG: Mutex<Vec<(Pubkey, u32, usize)>> = Mutex::new(Vec::new());

    fn clear_cpi_log() {
        CPI_LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn take_cpi_log() -> Vec<(Pubkey, u32, usize)> {
        let mut g = CPI_LOG.lock().unwrap_or_else(|e| e.into_inner());
        let out = g.clone();
        g.clear();
        out
    }

    struct MockClockStubs {
        unix_timestamp: i64,
        fail_clock: bool,
    }

    impl SyscallStubs for MockClockStubs {
        fn sol_log(&self, _message: &str) {}
        fn sol_get_clock_sysvar(&self, var_addr: *mut u8) -> u64 {
            if self.fail_clock {
                return u64::from(ProgramError::UnsupportedSysvar);
            }
            let clock = Clock {
                slot: 475_000_000,
                epoch_start_timestamp: 1_795_000_000,
                epoch: 1098,
                leader_schedule_epoch: 1099,
                unix_timestamp: self.unix_timestamp,
            };
            unsafe {
                *(var_addr as *mut Clock) = clock;
            }
            SUCCESS
        }
        fn sol_get_rent_sysvar(&self, var_addr: *mut u8) -> u64 {
            let rent = Rent::default();
            unsafe {
                *(var_addr as *mut Rent) = rent;
            }
            SUCCESS
        }
        fn sol_invoke_signed(
            &self,
            instruction: &Instruction,
            _account_infos: &[AccountInfo],
            signers_seeds: &[&[&[u8]]],
        ) -> ProgramResult {
            let disc = if instruction.data.len() >= 4 {
                u32::from_le_bytes(instruction.data[0..4].try_into().unwrap())
            } else {
                u32::MAX
            };
            CPI_LOG
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((instruction.program_id, disc, signers_seeds.len()));
            Ok(())
        }
    }

    fn with_mock_clock(ts: i64) -> MutexGuard<'static, ()> {
        let guard = CLOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_syscall_stubs(Box::new(MockClockStubs {
            unix_timestamp: ts,
            fail_clock: false,
        }));
        guard
    }

    fn set_clock_ts(ts: i64) {
        set_syscall_stubs(Box::new(MockClockStubs {
            unix_timestamp: ts,
            fail_clock: false,
        }));
    }

    fn set_clock_failing() {
        set_syscall_stubs(Box::new(MockClockStubs {
            unix_timestamp: 0,
            fail_clock: true,
        }));
    }

    fn build_sysvar_ix_bytes(ixs: &[(&Pubkey, &[u8])]) -> Vec<u8> {
        let borrowed: Vec<BorrowedInstruction> = ixs
            .iter()
            .map(|(pid, data)| BorrowedInstruction {
                program_id: pid,
                accounts: Vec::new(),
                data,
            })
            .collect();
        construct_instructions_data(&borrowed)
    }

    fn build_intent_ix(
        valid_until_ts: i64,
        venue_bit: u16,
        spread_bps: u16,
        basis_bps: i16,
        drift_bps: u16,
        perp_lev_bps: u16,
        account_usd: u64,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(27);
        out.push(IX_VALIDATE_EXECUTION_INTENT);
        out.extend_from_slice(&valid_until_ts.to_le_bytes());
        out.extend_from_slice(&venue_bit.to_le_bytes());
        out.extend_from_slice(&spread_bps.to_le_bytes());
        out.extend_from_slice(&basis_bps.to_le_bytes());
        out.extend_from_slice(&drift_bps.to_le_bytes());
        out.extend_from_slice(&perp_lev_bps.to_le_bytes());
        out.extend_from_slice(&account_usd.to_le_bytes());
        out
    }

    fn build_propose_ix(
        valid_until_ts: i64,
        p: &PolicyParams,
        unpause_on_execute: u8,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(70);
        out.push(IX_PROPOSE_POLICY_CHANGE);
        out.extend_from_slice(&valid_until_ts.to_le_bytes());
        out.extend_from_slice(&p.operator);
        out.extend_from_slice(&p.max_spread_bps.to_le_bytes());
        out.extend_from_slice(&p.max_abs_basis_bps.to_le_bytes());
        out.extend_from_slice(&p.max_notional_drift_bps.to_le_bytes());
        out.extend_from_slice(&p.max_perp_leverage_bps.to_le_bytes());
        out.extend_from_slice(&p.min_account_usd.to_le_bytes());
        out.extend_from_slice(&p.allowed_venue_mask.to_le_bytes());
        out.push(unpause_on_execute);
        out.extend_from_slice(&p.timelock_secs.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn build_ts_only_ix(tag: u8, valid_until_ts: i64) -> Vec<u8> {
        let mut out = Vec::with_capacity(9);
        out.push(tag);
        out.extend_from_slice(&valid_until_ts.to_le_bytes());
        out
    }

    struct Harness {
        program_id: Pubkey,
        admin: Pubkey,
        operator: Pubkey,
        pda: Pubkey,
        pda_lamports: u64,
        pda_data: Vec<u8>,
        admin_lamports: u64,
        admin_data: Vec<u8>,
        op_lamports: u64,
        op_data: Vec<u8>,
        sysvar_lamports: u64,
        sysvar_data: Vec<u8>,
    }

    impl Harness {
        fn new() -> Self {
            let program_id = Pubkey::new_from_array([9u8; 32]);
            let admin = Pubkey::new_from_array([1u8; 32]);
            let operator = Pubkey::new_from_array([2u8; 32]);
            let (pda, _) = derive_guardian_pda(&program_id, &admin);
            let sysvar_data = build_sysvar_ix_bytes(&[(&program_id, &[IX_VALIDATE_EXECUTION_INTENT])]);
            Self {
                program_id,
                admin,
                operator,
                pda,
                pda_lamports: 1_000_000,
                pda_data: vec![0u8; GUARDIAN_STATE_LEN],
                admin_lamports: 1_000_000,
                admin_data: Vec::new(),
                op_lamports: 1_000_000,
                op_data: Vec::new(),
                sysvar_lamports: 1,
                sysvar_data,
            }
        }

        fn init_default(&mut self) -> ProgramResult {
            let mut ix = vec![IX_INITIALIZE];
            ix.extend_from_slice(&self.operator.to_bytes());
            let mut admin_lam = self.admin_lamports;
            let mut admin_dat = self.admin_data.clone();
            let mut pda_lam = self.pda_lamports;
            let sys_owner = system_program::ID;
            let accounts = [
                AccountInfo::new(
                    &self.admin,
                    true,
                    false,
                    &mut admin_lam,
                    &mut admin_dat,
                    &sys_owner,
                    false,
                    0,
                ),
                AccountInfo::new(
                    &self.pda,
                    false,
                    true,
                    &mut pda_lam,
                    &mut self.pda_data,
                    &self.program_id,
                    false,
                    0,
                ),
            ];
            process_instruction(&self.program_id, &accounts, &ix)
        }

        fn invoke_as(
            &mut self,
            use_operator: bool,
            signer_flag: bool,
            sysvar_key: &Pubkey,
            sysvar_override: Option<Vec<u8>>,
            ix_data: &[u8],
        ) -> ProgramResult {
            let mut auth_lam = if use_operator {
                self.op_lamports
            } else {
                self.admin_lamports
            };
            let mut auth_dat = if use_operator {
                self.op_data.clone()
            } else {
                self.admin_data.clone()
            };
            let auth_key = if use_operator {
                &self.operator
            } else {
                &self.admin
            };
            let mut pda_lam = self.pda_lamports;
            let mut sv_lam = self.sysvar_lamports;
            let mut sv_dat = sysvar_override.unwrap_or_else(|| self.sysvar_data.clone());
            let sys_owner = system_program::ID;
            let sv_owner = sysvar::ID;
            let accounts = [
                AccountInfo::new(
                    auth_key,
                    signer_flag,
                    false,
                    &mut auth_lam,
                    &mut auth_dat,
                    &sys_owner,
                    false,
                    0,
                ),
                AccountInfo::new(
                    &self.pda,
                    false,
                    true,
                    &mut pda_lam,
                    &mut self.pda_data,
                    &self.program_id,
                    false,
                    0,
                ),
                AccountInfo::new(
                    sysvar_key,
                    false,
                    false,
                    &mut sv_lam,
                    &mut sv_dat,
                    &sv_owner,
                    false,
                    0,
                ),
            ];
            process_instruction(&self.program_id, &accounts, ix_data)
        }
    }

    #[test]
    fn test_canonical_pda_init_and_duplicate_rejection() {
        let _lock = with_mock_clock(1_795_790_000);
        let mut h = Harness::new();

        // 1. Non-signer admin MUST fail
        {
            let mut a_lam = 1;
            let mut a_dat = Vec::new();
            let mut p_lam = 1;
            let mut p_dat = vec![0u8; GUARDIAN_STATE_LEN];
            let sys_owner = system_program::ID;
            let accts = [
                AccountInfo::new(&h.admin, false, false, &mut a_lam, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, true, &mut p_lam, &mut p_dat, &h.program_id, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &[IX_INITIALIZE]),
                Err(ProgramError::MissingRequiredSignature)
            );
        }

        // 2. Non-canonical spoofed PDA MUST fail (eliminates first-writer-wins hijack!)
        {
            let wrong_pda = Pubkey::new_from_array([77u8; 32]);
            let mut a_lam = 1;
            let mut a_dat = Vec::new();
            let mut p_lam = 1;
            let mut p_dat = vec![0u8; GUARDIAN_STATE_LEN];
            let sys_owner = system_program::ID;
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut a_lam, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&wrong_pda, false, true, &mut p_lam, &mut p_dat, &h.program_id, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &[IX_INITIALIZE]),
                Err(ProgramError::Custom(ERR_INVALID_PDA))
            );
        }

        // 3. Valid canonical PDA initialization succeeds
        h.init_default().unwrap();
        assert_eq!(&h.pda_data[0..4], GUARDIAN_MAGIC);
        assert_eq!(read_u16(&h.pda_data, OFF_MAX_SPREAD_BPS), 15);
        assert_eq!(read_u16(&h.pda_data, OFF_MAX_ABS_BASIS_BPS), 25);
        assert_eq!(read_u16(&h.pda_data, OFF_MAX_DRIFT_BPS), 11_000);
        assert_eq!(read_u16(&h.pda_data, OFF_MAX_LEV_BPS), 35_000);
        assert_eq!(read_u64(&h.pda_data, OFF_MIN_ACCOUNT_USD), 2_000);
        assert_eq!(read_u16(&h.pda_data, OFF_ALLOWED_VENUES), VENUE_PACIFICA | VENUE_HYPERLIQUID);

        // 4. Duplicate initialization MUST fail
        assert_eq!(h.init_default(), Err(ProgramError::AccountAlreadyInitialized));
    }

    #[test]
    fn test_durable_nonce_rejection_blocks_fake_sysvar_and_advance_nonce_ix() {
        let now = 1_795_790_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();

        let valid_ix = build_intent_ix(now + 60, VENUE_PACIFICA, 5, -4, 10_200, 23_300, 10_000);

        // 1. Fake 2-byte zeroed account with random pubkey (classic spoof attack) MUST FAIL
        let spoof_key = Pubkey::new_from_array([0xAAu8; 32]);
        assert_eq!(
            h.invoke_as(true, true, &spoof_key, Some(vec![0u8, 0u8]), &valid_ix),
            Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))
        );

        // 2. Real sysvar::instructions::ID with 2-byte zeroed data (num_ix=0) MUST FAIL
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, Some(vec![0u8, 0u8]), &valid_ix),
            Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))
        );

        // 3. Real sysvar::instructions::ID with 4-byte zeroed data (num_ix=0) MUST FAIL
        assert_eq!(
            h.invoke_as(
                true,
                true,
                &sysvar::instructions::ID,
                Some(vec![0u8, 0u8, 0u8, 0u8]),
                &valid_ix
            ),
            Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))
        );

        // 4. Real sysvar::instructions::ID containing SystemInstruction::AdvanceNonceAccount (4u32 LE) at ix[0] MUST FAIL
        let adv_nonce_sysvar = build_sysvar_ix_bytes(&[
            (&system_program::ID, &SYSTEM_ADVANCE_NONCE_DISC),
            (&h.program_id, &valid_ix),
        ]);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, Some(adv_nonce_sysvar), &valid_ix),
            Err(ProgramError::Custom(ERR_DURABLE_NONCE_FORBIDDEN))
        );

        // 5. AdvanceNonceAccount hidden at ix[1] (non-zero index) MUST ALSO FAIL
        let adv_nonce_ix1 = build_sysvar_ix_bytes(&[
            (&h.program_id, &valid_ix),
            (&system_program::ID, &SYSTEM_ADVANCE_NONCE_DISC),
        ]);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, Some(adv_nonce_ix1), &valid_ix),
            Err(ProgramError::Custom(ERR_DURABLE_NONCE_FORBIDDEN))
        );

        // 6. Clean transaction without AdvanceNonceAccount PASSES
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &valid_ix)
            .unwrap();
    }

    #[test]
    fn test_clock_fail_closed_and_valid_until_ts_bounds() {
        let now = 1_795_790_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();

        // 1. Stale valid_until_ts < now MUST FAIL
        let stale_ix = build_intent_ix(now - 1, VENUE_PACIFICA, 5, 0, 10_000, 23_300, 10_000);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &stale_ix),
            Err(ProgramError::Custom(ERR_DEADLINE_OUT_OF_BOUNDS))
        );

        // 2. Overly distant valid_until_ts > now + 300 MUST FAIL
        let distant_ix = build_intent_ix(now + 301, VENUE_PACIFICA, 5, 0, 10_000, 23_300, 10_000);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &distant_ix),
            Err(ProgramError::Custom(ERR_DEADLINE_OUT_OF_BOUNDS))
        );

        // 3. Exact boundary valid_until_ts == now + 300 PASSES
        let exact_ix = build_intent_ix(now + 300, VENUE_HYPERLIQUID, 5, 0, 10_000, 23_300, 10_000);
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &exact_ix)
            .unwrap();

        // 4. Unavailable Clock sysvar MUST FAIL CLOSED (never silently unwrap_or(0)!)
        set_clock_failing();
        assert!(h
            .invoke_as(true, true, &sysvar::instructions::ID, None, &exact_ix)
            .is_err());
    }

    #[test]
    fn test_execution_intent_guards_vacuum_sizing_drift_leverage_and_toxic_venues() {
        let now = 1_795_790_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();

        // 1. 2026-02-02 Pacifica 1,034 bps ask vacuum -> REJECTED!
        let vac_ix = build_intent_ix(now + 60, VENUE_PACIFICA, 1034, 0, 10_000, 23_300, 10_000);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &vac_ix),
            Err(ProgramError::Custom(ERR_SPREAD_EXCEEDS_CAP))
        );

        // 2. |basis| = 26 bps > 25 bps AND extreme i16::MIN (-32768, tests unsigned_abs no-panic!) -> REJECTED!
        let basis_ix = build_intent_ix(now + 60, VENUE_HYPERLIQUID, 5, -26, 10_000, 23_300, 10_000);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &basis_ix),
            Err(ProgramError::Custom(ERR_BASIS_EXCEEDS_CAP))
        );
        let min_basis_ix =
            build_intent_ix(now + 60, VENUE_HYPERLIQUID, 5, i16::MIN, 10_000, 23_300, 10_000);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &min_basis_ix),
            Err(ProgramError::Custom(ERR_BASIS_EXCEEDS_CAP))
        );

        // 3. Sweep@10% drift breach (11_001 bps > 11_000 bps) -> REJECTED!
        let drift_ix = build_intent_ix(now + 60, VENUE_PACIFICA, 5, 5, 11_001, 23_300, 10_000);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &drift_ix),
            Err(ProgramError::Custom(ERR_NOTIONAL_DRIFT_EXCEEDS_CAP))
        );

        // 4. Perp leverage breach (35_001 bps > 35_000 bps) -> REJECTED!
        let lev_ix = build_intent_ix(now + 60, VENUE_PACIFICA, 5, 5, 10_500, 35_001, 10_000);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &lev_ix),
            Err(ProgramError::Custom(ERR_LEVERAGE_EXCEEDS_CAP))
        );

        // 5. Sub-$2,000 sizing floor ($200 and $1,999) -> REJECTED!
        for sub_usd in [200u64, 500, 1_999] {
            let small_ix = build_intent_ix(now + 60, VENUE_PACIFICA, 5, 5, 10_500, 23_300, sub_usd);
            assert_eq!(
                h.invoke_as(true, true, &sysvar::instructions::ID, None, &small_ix),
                Err(ProgramError::Custom(ERR_ACCOUNT_BELOW_MIN_USD))
            );
        }

        // 6. Hard-blocked toxic venues (Legacy Drift, Velocity, Jupiter Perps, unknown bit) -> REJECTED!
        for toxic in [VENUE_LEGACY_DRIFT, VENUE_VELOCITY, VENUE_JUPITER_PERPS, 1u16 << 9] {
            let tox_ix = build_intent_ix(now + 60, toxic, 2, 1, 10_000, 23_300, 10_000);
            assert_eq!(
                h.invoke_as(true, true, &sysvar::instructions::ID, None, &tox_ix),
                Err(ProgramError::Custom(ERR_VENUE_HARD_BLOCKED))
            );
        }

        // 7. Multi-bit venue mask or zero mask -> REJECTED!
        for bad_mask in [0u16, VENUE_PACIFICA | VENUE_HYPERLIQUID] {
            let m_ix = build_intent_ix(now + 60, bad_mask, 2, 1, 10_000, 23_300, 10_000);
            assert_eq!(
                h.invoke_as(true, true, &sysvar::instructions::ID, None, &m_ix),
                Err(ProgramError::Custom(ERR_VENUE_NOT_ALLOWED))
            );
        }

        // 8. Valid Pacifica & Hyperliquid $2,000 and $10,000 intents -> PASS!
        let ok_pac = build_intent_ix(now + 60, VENUE_PACIFICA, 15, -25, 11_000, 35_000, 2_000);
        let ok_hl = build_intent_ix(now + 60, VENUE_HYPERLIQUID, 2, 4, 10_100, 23_300, 10_000);
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &ok_pac).unwrap();
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &ok_hl).unwrap();
        assert_eq!(read_u64(&h.pda_data, OFF_VALIDATED_INTENTS), 2);
    }

    #[test]
    fn test_timelocked_governance_and_freeze_only_emergency_pause() {
        let now = 1_795_790_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();

        // 1. Operator cannot propose policy changes (admin-only!)
        let valid_next = PolicyParams {
            operator: [3u8; 32],
            max_spread_bps: 12,
            max_abs_basis_bps: 20,
            max_notional_drift_bps: 10_800,
            max_perp_leverage_bps: 30_000,
            min_account_usd: 2_500,
            allowed_venue_mask: VENUE_PACIFICA,
            timelock_secs: 86_400,
        };
        let prop_ix = build_propose_ix(now + 60, &valid_next, 0);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &prop_ix),
            Err(ProgramError::Custom(ERR_UNAUTHORIZED))
        );

        // 2. Constitutional violations rejected at propose time: <24h timelock, <$2k floor, Jupiter Perps enabled!
        let short_tl = PolicyParams { timelock_secs: 86_399, ..valid_next };
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_propose_ix(now + 60, &short_tl, 0)),
            Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS))
        );
        let low_usd = PolicyParams { min_account_usd: 1_000, ..valid_next };
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_propose_ix(now + 60, &low_usd, 0)),
            Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS))
        );
        let toxic_venue = PolicyParams {
            allowed_venue_mask: VENUE_PACIFICA | VENUE_JUPITER_PERPS,
            ..valid_next
        };
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_propose_ix(now + 60, &toxic_venue, 0)),
            Err(ProgramError::Custom(ERR_VENUE_HARD_BLOCKED))
        );

        // 3. Operator triggers freeze-only EmergencyPause -> blocks ValidateExecutionIntent AND leaves caps untouched!
        let cap_snapshot_before = h.pda_data[OFF_ADMIN..OFF_POLICY_NONCE + 4].to_vec();
        h.invoke_as(
            true,
            true,
            &sysvar::instructions::ID,
            None,
            &build_ts_only_ix(IX_EMERGENCY_PAUSE, now + 60),
        )
        .unwrap();
        assert_eq!(h.pda_data[OFF_PAUSED], 1);
        assert_eq!(
            h.pda_data[OFF_ADMIN..OFF_POLICY_NONCE + 4],
            cap_snapshot_before,
            "EmergencyPause must be strictly freeze-only and never alter admin/operator/caps"
        );
        let ok_intent = build_intent_ix(now + 60, VENUE_PACIFICA, 5, 0, 10_000, 23_300, 10_000);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &ok_intent),
            Err(ProgramError::Custom(ERR_GUARDIAN_PAUSED))
        );

        // 4. Admin proposes policy update WITH unpause_on_execute=1 -> must wait full 48h active timelock!
        let prop_unpause = build_propose_ix(now + 60, &valid_next, 1);
        h.invoke_as(false, true, &sysvar::instructions::ID, None, &prop_unpause)
            .unwrap();
        assert_eq!(h.pda_data[OFF_HAS_PENDING], 1);
        let eta = read_i64(&h.pda_data, OFF_PENDING_ETA);
        assert_eq!(eta, now + DEFAULT_TIMELOCK_SECS);

        // Premature execution at eta - 1 MUST FAIL
        set_clock_ts(eta - 1);
        assert_eq!(
            h.invoke_as(
                false,
                true,
                &sysvar::instructions::ID,
                None,
                &build_ts_only_ix(IX_EXECUTE_POLICY_CHANGE, eta + 30)
            ),
            Err(ProgramError::Custom(ERR_TIMELOCK_NOT_MATURED))
        );

        // Durable-nonce Execution at eta MUST ALSO FAIL!
        set_clock_ts(eta);
        let exec_ix = build_ts_only_ix(IX_EXECUTE_POLICY_CHANGE, eta + 60);
        let adv_nonce_sv = build_sysvar_ix_bytes(&[
            (&system_program::ID, &SYSTEM_ADVANCE_NONCE_DISC),
            (&h.program_id, &exec_ix),
        ]);
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, Some(adv_nonce_sv), &exec_ix),
            Err(ProgramError::Custom(ERR_DURABLE_NONCE_FORBIDDEN))
        );

        // Clean Execution at eta PASSES -> updates policy, unpauses, increments nonce, clears pending!
        h.invoke_as(false, true, &sysvar::instructions::ID, None, &exec_ix)
            .unwrap();
        assert_eq!(h.pda_data[OFF_PAUSED], 0);
        assert_eq!(h.pda_data[OFF_HAS_PENDING], 0);
        assert_eq!(read_u32(&h.pda_data, OFF_POLICY_NONCE), 1);
        assert_eq!(read_u64(&h.pda_data, OFF_MIN_ACCOUNT_USD), 2_500);
        assert_eq!(read_u16(&h.pda_data, OFF_ALLOWED_VENUES), VENUE_PACIFICA);

        // Now HL is disabled by the newly executed policy, while Pacifica $2,500+ works!
        let hl_now_blocked = build_intent_ix(eta + 60, VENUE_HYPERLIQUID, 2, 0, 10_000, 23_300, 5_000);
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &hl_now_blocked),
            Err(ProgramError::Custom(ERR_VENUE_NOT_ALLOWED))
        );

        // 5. Propose + CancelPolicyChange clears pending cleanly
        h.invoke_as(
            false,
            true,
            &sysvar::instructions::ID,
            None,
            &build_propose_ix(eta + 60, &valid_next, 0),
        )
        .unwrap();
        assert_eq!(h.pda_data[OFF_HAS_PENDING], 1);
        h.invoke_as(
            false,
            true,
            &sysvar::instructions::ID,
            None,
            &build_ts_only_ix(IX_CANCEL_POLICY_CHANGE, eta + 60),
        )
        .unwrap();
        assert_eq!(h.pda_data[OFF_HAS_PENDING], 0);
    }

    #[test]
    fn test_publish_regime_checkpoint_monotonic_and_bounded() {
        let now = 1_795_790_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();

        let mut cp_ix = Vec::with_capacity(17);
        cp_ix.push(IX_PUBLISH_REGIME_CHECKPOINT);
        cp_ix.extend_from_slice(&(now + 60).to_le_bytes());
        cp_ix.extend_from_slice(&7_250u16.to_le_bytes()); // 72.50% P(7d carry > Kamino)
        cp_ix.extend_from_slice(&2u16.to_le_bytes());
        cp_ix.extend_from_slice(&(-5i16).to_le_bytes());
        cp_ix.extend_from_slice(&(VENUE_PACIFICA | VENUE_HYPERLIQUID).to_le_bytes());

        h.invoke_as(true, true, &sysvar::instructions::ID, None, &cp_ix)
            .unwrap();
        assert_eq!(read_u32(&h.pda_data, OFF_CP_COUNT), 1);
        assert_eq!(read_u16(&h.pda_data, OFF_CP_PROB_BPS), 7_250);

        // Clock rollback rejected!
        set_clock_ts(now - 10);
        let mut rollback_ix = cp_ix.clone();
        rollback_ix[1..9].copy_from_slice(&(now + 5).to_le_bytes());
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &rollback_ix),
            Err(ProgramError::Custom(ERR_CLOCK_ROLLBACK))
        );

        // Out-of-range probability (> 10_000 bps) & blocked venue mask rejected!
        set_clock_ts(now + 10);
        let mut bad_prob = cp_ix.clone();
        bad_prob[1..9].copy_from_slice(&(now + 60).to_le_bytes());
        bad_prob[9..11].copy_from_slice(&10_001u16.to_le_bytes());
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &bad_prob),
            Err(ProgramError::InvalidArgument)
        );
        let mut bad_venue = cp_ix.clone();
        bad_venue[1..9].copy_from_slice(&(now + 60).to_le_bytes());
        bad_venue[15..17].copy_from_slice(&VENUE_LEGACY_DRIFT.to_le_bytes());
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &bad_venue),
            Err(ProgramError::Custom(ERR_VENUE_HARD_BLOCKED))
        );
    }

    #[test]
    fn test_adversarial_edge_cases_uninitialized_unauthorized_and_duplicate_proposals() {
        let now = 1_795_790_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();

        // 1. ValidateExecutionIntent on uninitialized PDA -> UninitializedAccount
        let ok_intent = build_intent_ix(now + 60, VENUE_PACIFICA, 5, 0, 10_000, 23_300, 10_000);
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &ok_intent),
            Err(ProgramError::UninitializedAccount)
        );

        // 2. Initialize with all-zero operator [0u8; 32] -> ERR_INVALID_OPERATOR
        {
            let mut ix = vec![IX_INITIALIZE];
            ix.extend_from_slice(&[0u8; 32]);
            let mut a_lam = 1;
            let mut a_dat = Vec::new();
            let mut p_lam = 1;
            let mut p_dat = vec![0u8; GUARDIAN_STATE_LEN];
            let sys_owner = system_program::ID;
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut a_lam, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, true, &mut p_lam, &mut p_dat, &h.program_id, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix),
                Err(ProgramError::Custom(ERR_INVALID_OPERATOR))
            );
        }

        h.init_default().unwrap();

        // 3. Execute / Cancel with no pending proposal -> ERR_NO_PENDING_PROPOSAL
        assert_eq!(
            h.invoke_as(
                false,
                true,
                &sysvar::instructions::ID,
                None,
                &build_ts_only_ix(IX_EXECUTE_POLICY_CHANGE, now + 60)
            ),
            Err(ProgramError::Custom(ERR_NO_PENDING_PROPOSAL))
        );
        assert_eq!(
            h.invoke_as(
                false,
                true,
                &sysvar::instructions::ID,
                None,
                &build_ts_only_ix(IX_CANCEL_POLICY_CHANGE, now + 60)
            ),
            Err(ProgramError::Custom(ERR_NO_PENDING_PROPOSAL))
        );

        // 4. Duplicate ProposePolicyChange while pending -> ERR_PROPOSAL_ALREADY_PENDING
        let next_p = PolicyParams {
            operator: h.operator.to_bytes(),
            max_spread_bps: 15,
            max_abs_basis_bps: 25,
            max_notional_drift_bps: 11_000,
            max_perp_leverage_bps: 35_000,
            min_account_usd: 2_000,
            allowed_venue_mask: ALLOWED_UNIVERSE_MASK,
            timelock_secs: DEFAULT_TIMELOCK_SECS,
        };
        let prop = build_propose_ix(now + 60, &next_p, 0);
        h.invoke_as(false, true, &sysvar::instructions::ID, None, &prop).unwrap();
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &prop),
            Err(ProgramError::Custom(ERR_PROPOSAL_ALREADY_PENDING))
        );

        // 5. Random third-party attacker signer cannot pause or validate intents
        let attacker = Pubkey::new_from_array([0xEEu8; 32]);
        let mut att_lam = 1;
        let mut att_dat = Vec::new();
        let mut pda_lam = h.pda_lamports;
        let mut sv_lam = 1;
        let mut sv_dat = h.sysvar_data.clone();
        let sys_owner = system_program::ID;
        let sv_owner = sysvar::ID;
        let accts = [
            AccountInfo::new(&attacker, true, false, &mut att_lam, &mut att_dat, &sys_owner, false, 0),
            AccountInfo::new(&h.pda, false, true, &mut pda_lam, &mut h.pda_data, &h.program_id, false, 0),
            AccountInfo::new(
                &sysvar::instructions::ID,
                false,
                false,
                &mut sv_lam,
                &mut sv_dat,
                &sv_owner,
                false,
                0,
            ),
        ];
        assert_eq!(
            process_instruction(
                &h.program_id,
                &accts,
                &build_ts_only_ix(IX_EMERGENCY_PAUSE, now + 60)
            ),
            Err(ProgramError::Custom(ERR_UNAUTHORIZED))
        );
        assert_eq!(
            process_instruction(&h.program_id, &accts, &ok_intent),
            Err(ProgramError::Custom(ERR_UNAUTHORIZED))
        );
    }

    #[test]
    fn test_audit_regressions_unpause_disarm_sysvar_owner_zero_venue_and_intent_rollback() {
        let now = 1_795_790_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();

        // 1. Pre-emergency proposal with unpause_on_execute=1 MUST be disarmed by EmergencyPause
        let next_p = PolicyParams {
            operator: h.operator.to_bytes(),
            max_spread_bps: 14,
            max_abs_basis_bps: 20,
            max_notional_drift_bps: 10_900,
            max_perp_leverage_bps: 34_000,
            min_account_usd: 2_000,
            allowed_venue_mask: ALLOWED_UNIVERSE_MASK,
            timelock_secs: DEFAULT_TIMELOCK_SECS,
        };
        h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_propose_ix(now + 60, &next_p, 1))
            .unwrap();
        let eta = read_i64(&h.pda_data, OFF_PENDING_ETA);

        // EmergencyPause fires at eta - 10s -> sets paused=1 AND disarms OFF_PENDING_UNPAUSE=0!
        set_clock_ts(eta - 10);
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_EMERGENCY_PAUSE, eta + 60))
            .unwrap();
        assert_eq!(h.pda_data[OFF_PAUSED], 1);
        assert_eq!(h.pda_data[OFF_PENDING_UNPAUSE], 0);

        // Executing the stale pre-emergency proposal at eta MUST NOT unpause the guardian!
        set_clock_ts(eta);
        h.invoke_as(
            false,
            true,
            &sysvar::instructions::ID,
            None,
            &build_ts_only_ix(IX_EXECUTE_POLICY_CHANGE, eta + 60),
        )
        .unwrap();
        assert_eq!(
            h.pda_data[OFF_PAUSED], 1,
            "Stale pre-emergency proposal must NOT bypass post-emergency unpause timelock"
        );

        // 2. Real sysvar::instructions::ID pubkey with wrong owner (!= sysvar::ID) MUST FAIL
        {
            let mut op_lam = 1;
            let mut op_dat = Vec::new();
            let mut pda_lam = h.pda_lamports;
            let mut sv_lam = 1;
            let mut sv_dat = h.sysvar_data.clone();
            let sys_owner = system_program::ID;
            let wrong_owner = system_program::ID;
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut op_lam, &mut op_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, true, &mut pda_lam, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(
                    &sysvar::instructions::ID,
                    false,
                    false,
                    &mut sv_lam,
                    &mut sv_dat,
                    &wrong_owner,
                    false,
                    0,
                ),
            ];
            assert_eq!(
                process_instruction(
                    &h.program_id,
                    &accts,
                    &build_ts_only_ix(IX_EMERGENCY_PAUSE, eta + 60)
                ),
                Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))
            );
        }

        // 3. PublishRegimeCheckpoint with venue_mask=0 MUST FAIL with ERR_VENUE_NOT_ALLOWED
        let mut zero_cp = Vec::with_capacity(17);
        zero_cp.push(IX_PUBLISH_REGIME_CHECKPOINT);
        zero_cp.extend_from_slice(&(eta + 60).to_le_bytes());
        zero_cp.extend_from_slice(&5_000u16.to_le_bytes());
        zero_cp.extend_from_slice(&2u16.to_le_bytes());
        zero_cp.extend_from_slice(&0i16.to_le_bytes());
        zero_cp.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &zero_cp),
            Err(ProgramError::Custom(ERR_VENUE_NOT_ALLOWED))
        );

        // 4. ValidateExecutionIntent enforces monotonic clock (rejects rollback)
        let mut h2 = Harness::new();
        h2.init_default().unwrap();
        set_clock_ts(now + 100);
        let ok1 = build_intent_ix(now + 160, VENUE_PACIFICA, 5, 0, 10_000, 23_300, 10_000);
        h2.invoke_as(true, true, &sysvar::instructions::ID, None, &ok1).unwrap();
        set_clock_ts(now + 50); // rollback!
        let rollback_intent = build_intent_ix(now + 100, VENUE_PACIFICA, 5, 0, 10_000, 23_300, 10_000);
        assert_eq!(
            h2.invoke_as(true, true, &sysvar::instructions::ID, None, &rollback_intent),
            Err(ProgramError::Custom(ERR_CLOCK_ROLLBACK))
        );
    }

    #[test]
    fn test_cpi_pda_creation_and_dust_griefing_defense() {
        let _lock = with_mock_clock(1_795_790_000);
        let h = Harness::new();
        let sys_owner = system_program::ID;

        // 1. Unallocated PDA with non-writable admin MUST fail
        {
            let mut a_lam = 10_000_000;
            let mut a_dat = Vec::new();
            let mut p_lam = 0;
            let mut p_dat = Vec::new();
            let mut s_lam = 1;
            let mut s_dat = Vec::new();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut a_lam, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, true, &mut p_lam, &mut p_dat, &sys_owner, false, 0),
                AccountInfo::new(&system_program::ID, false, false, &mut s_lam, &mut s_dat, &sys_owner, true, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &[IX_INITIALIZE]),
                Err(ProgramError::InvalidAccountData)
            );
        }

        // 2. Unallocated PDA with wrong system_program pubkey MUST fail
        {
            let fake_sys = Pubkey::new_from_array([0x55u8; 32]);
            let mut a_lam = 10_000_000;
            let mut a_dat = Vec::new();
            let mut p_lam = 0;
            let mut p_dat = Vec::new();
            let mut s_lam = 1;
            let mut s_dat = Vec::new();
            let accts = [
                AccountInfo::new(&h.admin, true, true, &mut a_lam, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, true, &mut p_lam, &mut p_dat, &sys_owner, false, 0),
                AccountInfo::new(&fake_sys, false, false, &mut s_lam, &mut s_dat, &sys_owner, true, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &[IX_INITIALIZE]),
                Err(ProgramError::IncorrectProgramId)
            );
        }

        // 3. Fresh PDA (0 lamports) emits SystemInstruction::CreateAccount (disc=0) with PDA signer seed
        {
            clear_cpi_log();
            let mut a_lam = 10_000_000;
            let mut a_dat = Vec::new();
            let mut p_lam = 0;
            let mut p_dat = Vec::new();
            let mut s_lam = 1;
            let mut s_dat = Vec::new();
            let accts = [
                AccountInfo::new(&h.admin, true, true, &mut a_lam, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, true, &mut p_lam, &mut p_dat, &sys_owner, false, 0),
                AccountInfo::new(&system_program::ID, false, false, &mut s_lam, &mut s_dat, &sys_owner, true, 0),
            ];
            // Stub CPI does not resize AccountInfo buffer in-place, so post-CPI AccountDataTooSmall confirms full CPI execution
            assert_eq!(
                process_instruction(&h.program_id, &accts, &[IX_INITIALIZE]),
                Err(ProgramError::AccountDataTooSmall)
            );
            assert_eq!(take_cpi_log(), vec![(system_program::ID, 0u32, 1usize)]);
        }

        // 4. Dust-griefed PDA (1 lamport pre-funded) emits Transfer(2) + Allocate(8) + Assign(1)
        {
            clear_cpi_log();
            let mut a_lam = 10_000_000;
            let mut a_dat = Vec::new();
            let mut p_lam = 1;
            let mut p_dat = Vec::new();
            let mut s_lam = 1;
            let mut s_dat = Vec::new();
            let accts = [
                AccountInfo::new(&h.admin, true, true, &mut a_lam, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, true, &mut p_lam, &mut p_dat, &sys_owner, false, 0),
                AccountInfo::new(&system_program::ID, false, false, &mut s_lam, &mut s_dat, &sys_owner, true, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &[IX_INITIALIZE]),
                Err(ProgramError::AccountDataTooSmall)
            );
            assert_eq!(
                take_cpi_log(),
                vec![
                    (system_program::ID, 2u32, 0usize),
                    (system_program::ID, 8u32, 1usize),
                    (system_program::ID, 1u32, 1usize),
                ]
            );
        }

        // 5. Already rent-exempt pre-funded PDA emits only Allocate(8) + Assign(1) (no extra Transfer)
        {
            clear_cpi_log();
            let mut a_lam = 10_000_000;
            let mut a_dat = Vec::new();
            let mut p_lam = 50_000_000;
            let mut p_dat = Vec::new();
            let mut s_lam = 1;
            let mut s_dat = Vec::new();
            let accts = [
                AccountInfo::new(&h.admin, true, true, &mut a_lam, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, true, &mut p_lam, &mut p_dat, &sys_owner, false, 0),
                AccountInfo::new(&system_program::ID, false, false, &mut s_lam, &mut s_dat, &sys_owner, true, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &[IX_INITIALIZE]),
                Err(ProgramError::AccountDataTooSmall)
            );
            assert_eq!(
                take_cpi_log(),
                vec![
                    (system_program::ID, 8u32, 1usize),
                    (system_program::ID, 1u32, 1usize),
                ]
            );
        }
    }
}
