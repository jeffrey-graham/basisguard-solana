//! BasisGuard v2 Policy Guardian (`BGG2`, 320 bytes, `STATE_VERSION = 2`)
//! ======================================================================
//! Canonical PDA (`["basisguard-guardian-v2", initial_admin]`) enforcing:
//!   - Shared `validate_open_gate` for both `0x06(OPEN)` and `0x12 VaultAllocate`
//!   - Explicit `OPEN (0)` vs `REDUCE_ONLY (1)` execution intent modes
//!   - Regime checkpoint binding (freshness, probability floor, venue match, worst-of spread/basis)
//!   - 0s-timelock `0x07 RevokeOperator` (clears operator, matching pending proposal & pending admin)
//!   - 2-step timelocked admin rotation (`0x08`..`0x0A`) with immutable `pda_seed_key[288..320]`
//!   - Tightened constitutional policy bounds

#[allow(deprecated)]
use solana_program::{
    account_info::{next_account_info, AccountInfo},
    entrypoint::ProgramResult,
    msg,
    program_error::ProgramError,
    pubkey::Pubkey,
    system_program,
};

use crate::{
    create_pda_account_dust_safe, read_i16, read_i64, read_u16, read_u32, read_u64,
    reject_durable_nonce, verify_fresh_clock_and_deadline, write_i16, write_i64, write_u16,
    write_u32, write_u64, ALLOWED_UNIVERSE_MASK, ERR_ACCOUNT_BELOW_MIN_USD, ERR_BASIS_EXCEEDS_CAP,
    ERR_CHECKPOINT_MISSING, ERR_CHECKPOINT_STALE, ERR_CLOCK_ROLLBACK, ERR_GUARDIAN_PAUSED,
    ERR_INVALID_ADMIN, ERR_INVALID_OPERATOR, ERR_INVALID_PDA, ERR_LEVERAGE_EXCEEDS_CAP,
    ERR_NOTIONAL_DRIFT_EXCEEDS_CAP, ERR_NO_PENDING_PROPOSAL, ERR_POLICY_OUT_OF_BOUNDS,
    ERR_PROPOSAL_ALREADY_PENDING, ERR_REGIME_PROB_BELOW_MIN, ERR_SPREAD_EXCEEDS_CAP,
    ERR_TIMELOCK_NOT_MATURED, ERR_UNAUTHORIZED, ERR_VENUE_HARD_BLOCKED,
    ERR_VENUE_NOT_ALLOWED, ERR_VENUE_NOT_IN_CHECKPOINT, EXPLICIT_BLOCKED_VENUE_MASK,
    HARD_BLOCKED_VENUE_MASK, STATE_VERSION,
};

// ---------------------------------------------------------------------------
// Guardian State Constants & Constitutional Bounds
// ---------------------------------------------------------------------------
pub const GUARDIAN_MAGIC: &[u8; 4] = b"BGG2";
pub const GUARDIAN_SEED: &[u8] = b"basisguard-guardian-v2";
pub const GUARDIAN_STATE_LEN: usize = 320;

// Execution intent modes (`0x06`)
pub const INTENT_MODE_OPEN: u8 = 0;
pub const INTENT_MODE_REDUCE_ONLY: u8 = 1;

// Default & immutable constitutional policy bounds
pub const DEFAULT_MAX_SPREAD_BPS: u16 = 15;
pub const HARD_MIN_SPREAD_BPS: u16 = 5;
pub const HARD_CAP_SPREAD_BPS: u16 = 50;

pub const DEFAULT_MAX_ABS_BASIS_BPS: u16 = 25;
pub const HARD_MIN_ABS_BASIS_BPS: u16 = 5;
pub const HARD_CAP_ABS_BASIS_BPS: u16 = 100;

pub const DEFAULT_MAX_NOTIONAL_DRIFT_BPS: u16 = 11_000; // 1.10x Sweep@10%
pub const HARD_MIN_DRIFT_BPS: u16 = 10_200; // 1.02x
pub const HARD_CAP_DRIFT_BPS: u16 = 12_000; // 1.20x

pub const DEFAULT_MAX_PERP_LEVERAGE_BPS: u16 = 35_000; // 3.50x
pub const HARD_MIN_LEVERAGE_BPS: u16 = 20_000; // 2.00x
pub const HARD_CAP_LEVERAGE_BPS: u16 = 50_000; // 5.00x

pub const DEFAULT_MIN_ACCOUNT_USD: u64 = 2_000;
pub const HARD_FLOOR_MIN_ACCOUNT_USD: u64 = 2_000;
pub const HARD_CAP_MIN_ACCOUNT_USD: u64 = 1_000_000;

pub const DEFAULT_MIN_CP_PROB_BPS: u16 = 5_000; // 50.00%
pub const HARD_MIN_CP_PROB_BPS: u16 = 3_000; // 30.00%
pub const HARD_CAP_CP_PROB_BPS: u16 = 9_000; // 90.00%

pub const DEFAULT_MAX_CP_AGE_SECS: u32 = 3_600; // 1h
pub const HARD_MIN_CP_AGE_SECS: u32 = 60; // 1m
pub const HARD_CAP_CP_AGE_SECS: u32 = 86_400; // 24h

pub const MIN_TIMELOCK_SECS: i64 = 86_400; // 24h
pub const DEFAULT_TIMELOCK_SECS: i64 = 172_800; // 48h
pub const MAX_TIMELOCK_SECS: i64 = 604_800; // 7d

// Fixed byte offsets inside the 320-byte `GuardianState` (`BGG2`) account
// [0..8] Header
pub const OFF_MAGIC: usize = 0; // [0..4]
pub const OFF_VERSION: usize = 4; // [4]
pub const OFF_BUMP: usize = 5; // [5]
pub const OFF_PAUSED: usize = 6; // [6]
pub const OFF_HAS_PENDING: usize = 7; // [7]

// [8..72] Authorities
pub const OFF_ADMIN: usize = 8; // [8..40]
pub const OFF_OPERATOR: usize = 40; // [40..72] ([0u8; 32] when revoked)

// [72..112] Active Policy
pub const OFF_MAX_SPREAD_BPS: usize = 72; // [72..74]
pub const OFF_MAX_ABS_BASIS_BPS: usize = 74; // [74..76]
pub const OFF_MAX_DRIFT_BPS: usize = 76; // [76..78]
pub const OFF_MAX_LEV_BPS: usize = 78; // [78..80]
pub const OFF_MIN_ACCOUNT_USD: usize = 80; // [80..88]
pub const OFF_ALLOWED_VENUES: usize = 88; // [88..90]
pub const OFF_MIN_CP_PROB_BPS: usize = 90; // [90..92]
pub const OFF_MAX_CP_AGE_SECS: usize = 92; // [92..96]
pub const OFF_TIMELOCK_SECS: usize = 96; // [96..104]
pub const OFF_POLICY_NONCE: usize = 104; // [104..108]
// [108..112] pad

// [112..192] Pending Policy Proposal
pub const OFF_PENDING_START: usize = 112;
pub const OFF_PENDING_ETA: usize = 112; // [112..120]
pub const OFF_PENDING_OPERATOR: usize = 120; // [120..152]
pub const OFF_PENDING_SPREAD: usize = 152; // [152..154]
pub const OFF_PENDING_BASIS: usize = 154; // [154..156]
pub const OFF_PENDING_DRIFT: usize = 156; // [156..158]
pub const OFF_PENDING_LEV: usize = 158; // [158..160]
pub const OFF_PENDING_MIN_USD: usize = 160; // [160..168]
pub const OFF_PENDING_VENUES: usize = 168; // [168..170]
pub const OFF_PENDING_UNPAUSE: usize = 170; // [170]
// [171] pad
pub const OFF_PENDING_MIN_CP_PROB_BPS: usize = 172; // [172..174]
// [174..176] pad
pub const OFF_PENDING_MAX_CP_AGE_SECS: usize = 176; // [176..180]
// [180..184] pad
pub const OFF_PENDING_TIMELOCK: usize = 184; // [184..192]
pub const OFF_PENDING_END: usize = 192;

// [192..216] Regime Checkpoint
pub const OFF_CP_TS: usize = 192; // [192..200]
pub const OFF_CP_PROB_BPS: usize = 200; // [200..202]
pub const OFF_CP_SPREAD_BPS: usize = 202; // [202..204]
pub const OFF_CP_BASIS_BPS: usize = 204; // [204..206] (i16)
pub const OFF_CP_VENUE_MASK: usize = 206; // [206..208]
pub const OFF_CP_COUNT: usize = 208; // [208..212]
// [212..216] pad

// [216..248] Counters
pub const OFF_LAST_INTENT_TS: usize = 216; // [216..224]
pub const OFF_VALIDATED_INTENTS: usize = 224; // [224..232]
pub const OFF_REDUCE_ONLY_INTENTS: usize = 232; // [232..240]
pub const OFF_PAUSE_COUNT: usize = 240; // [240..244]
pub const OFF_OP_REVOKE_COUNT: usize = 244; // [244..248]

// [248..320] Admin Transfer & Immutable PDA Seed Key
pub const OFF_PENDING_ADMIN: usize = 248; // [248..280]
pub const OFF_PENDING_ADMIN_ETA: usize = 280; // [280..288]
pub const OFF_PDA_SEED_KEY: usize = 288; // [288..320]

// ---------------------------------------------------------------------------
// Public Types & Helpers
// ---------------------------------------------------------------------------
pub fn derive_guardian_pda(program_id: &Pubkey, initial_admin: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[GUARDIAN_SEED, initial_admin.as_ref()], program_id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuardianAuth {
    pub admin: [u8; 32],
    pub operator: [u8; 32],
    pub pda_seed_key: [u8; 32],
    pub bump: u8,
}

#[inline]
pub fn is_authorized_admin_or_operator(signer: &[u8; 32], auth: &GuardianAuth) -> bool {
    signer == &auth.admin || (auth.operator != [0u8; 32] && signer == &auth.operator)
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
    pub min_cp_prob_bps: u16,
    pub max_cp_age_secs: u32,
    pub timelock_secs: i64,
}

impl PolicyParams {
    pub fn validate(&self) -> ProgramResult {
        if self.operator == [0u8; 32] {
            return Err(ProgramError::Custom(ERR_INVALID_OPERATOR));
        }
        if self.max_spread_bps < HARD_MIN_SPREAD_BPS || self.max_spread_bps > HARD_CAP_SPREAD_BPS {
            return Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS));
        }
        if self.max_abs_basis_bps < HARD_MIN_ABS_BASIS_BPS
            || self.max_abs_basis_bps > HARD_CAP_ABS_BASIS_BPS
        {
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
        if self.min_account_usd < HARD_FLOOR_MIN_ACCOUNT_USD
            || self.min_account_usd > HARD_CAP_MIN_ACCOUNT_USD
        {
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
        if self.min_cp_prob_bps < HARD_MIN_CP_PROB_BPS
            || self.min_cp_prob_bps > HARD_CAP_CP_PROB_BPS
        {
            return Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS));
        }
        if self.max_cp_age_secs < HARD_MIN_CP_AGE_SECS
            || self.max_cp_age_secs > HARD_CAP_CP_AGE_SECS
        {
            return Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS));
        }
        if self.timelock_secs < MIN_TIMELOCK_SECS || self.timelock_secs > MAX_TIMELOCK_SECS {
            return Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenIntentMetrics {
    pub venue_bit: u16,
    pub spread_bps: u16,
    pub basis_bps: i16,
    pub drift_bps: u16,
    pub perp_lev_bps: u16,
    pub account_usd: u64,
}

/// Verifies an initialized `BGG2` guardian PDA using immutable `pda_seed_key[288..320]`
/// so 2-step admin rotation never breaks canonical PDA verification.
pub fn verify_initialized_guardian_ro(
    program_id: &Pubkey,
    guardian_info: &AccountInfo,
    data: &[u8],
) -> Result<GuardianAuth, ProgramError> {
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
    let mut pda_seed_key = [0u8; 32];
    pda_seed_key.copy_from_slice(&data[OFF_PDA_SEED_KEY..OFF_PDA_SEED_KEY + 32]);
    let bump = data[OFF_BUMP];

    if pda_seed_key == [0u8; 32] {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }

    let expected_pda =
        Pubkey::create_program_address(&[GUARDIAN_SEED, &pda_seed_key, &[bump]], program_id)
            .map_err(|_| ProgramError::Custom(ERR_INVALID_PDA))?;
    if guardian_info.key != &expected_pda {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }

    Ok(GuardianAuth {
        admin,
        operator,
        pda_seed_key,
        bump,
    })
}

pub fn verify_initialized_guardian_rw(
    program_id: &Pubkey,
    guardian_info: &AccountInfo,
    data: &[u8],
) -> Result<GuardianAuth, ProgramError> {
    if !guardian_info.is_writable {
        return Err(ProgramError::InvalidAccountData);
    }
    verify_initialized_guardian_ro(program_id, guardian_info, data)
}

pub fn read_active_policy(data: &[u8]) -> PolicyParams {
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
        min_cp_prob_bps: read_u16(data, OFF_MIN_CP_PROB_BPS),
        max_cp_age_secs: read_u32(data, OFF_MAX_CP_AGE_SECS),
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
    write_u16(data, OFF_MIN_CP_PROB_BPS, p.min_cp_prob_bps);
    write_u32(data, OFF_MAX_CP_AGE_SECS, p.max_cp_age_secs);
    write_i64(data, OFF_TIMELOCK_SECS, p.timelock_secs);
}

/// Shared fail-closed `OPEN` risk gate invoked by BOTH `0x06 ValidateExecutionIntent(OPEN)`
/// and `0x12 VaultAllocate`.
///
/// Check ordering invariant:
///   1. Pause check (`6007`)
///   2. Constitutional hard-blocked venue mask (`6012`) BEFORE checkpoint freshness
///   3. Single-bit allowed venue whitelist (`6013`)
///   4. RegimeCheckpoint presence (`6021`), monotonicity (`6019`), freshness (`6022`),
///      min probability (`6023`), and checkpoint venue coverage (`6024`)
///   5. Worst-of-intent-and-checkpoint bounds: sizing floor (`6018`), spread (`6014`),
///      |basis| (`6015`), notional drift (`6016`), perp leverage (`6017`)
pub fn validate_open_gate(
    guardian_data: &[u8],
    now_ts: i64,
    m: &OpenIntentMetrics,
) -> ProgramResult {
    // 1. Freeze breaker
    if guardian_data[OFF_PAUSED] != 0 {
        return Err(ProgramError::Custom(ERR_GUARDIAN_PAUSED));
    }

    // 2. Constitutional toxic venue hard-block FIRST (even if checkpoint is missing/stale!)
    if (m.venue_bit & EXPLICIT_BLOCKED_VENUE_MASK) != 0
        || (m.venue_bit & HARD_BLOCKED_VENUE_MASK) != 0
    {
        return Err(ProgramError::Custom(ERR_VENUE_HARD_BLOCKED));
    }

    let policy = read_active_policy(guardian_data);

    // 3. Single-bit venue whitelist
    if m.venue_bit.count_ones() != 1 || (m.venue_bit & policy.allowed_venue_mask) == 0 {
        return Err(ProgramError::Custom(ERR_VENUE_NOT_ALLOWED));
    }

    // 4. RegimeCheckpoint binding
    let cp_count = read_u32(guardian_data, OFF_CP_COUNT);
    let cp_ts = read_i64(guardian_data, OFF_CP_TS);
    if cp_count == 0 || cp_ts <= 0 {
        return Err(ProgramError::Custom(ERR_CHECKPOINT_MISSING));
    }
    if now_ts < cp_ts {
        return Err(ProgramError::Custom(ERR_CLOCK_ROLLBACK));
    }
    let age_secs = now_ts
        .checked_sub(cp_ts)
        .ok_or(ProgramError::ArithmeticOverflow)?;
    if age_secs > i64::from(policy.max_cp_age_secs) {
        return Err(ProgramError::Custom(ERR_CHECKPOINT_STALE));
    }

    let cp_prob_bps = read_u16(guardian_data, OFF_CP_PROB_BPS);
    if cp_prob_bps < policy.min_cp_prob_bps {
        return Err(ProgramError::Custom(ERR_REGIME_PROB_BELOW_MIN));
    }

    let cp_venue_mask = read_u16(guardian_data, OFF_CP_VENUE_MASK);
    if (m.venue_bit & cp_venue_mask) == 0 {
        return Err(ProgramError::Custom(ERR_VENUE_NOT_IN_CHECKPOINT));
    }

    // 5. Worst-of-intent-and-checkpoint bounds
    if m.account_usd < policy.min_account_usd {
        return Err(ProgramError::Custom(ERR_ACCOUNT_BELOW_MIN_USD));
    }

    let cp_spread_bps = read_u16(guardian_data, OFF_CP_SPREAD_BPS);
    if m.spread_bps.max(cp_spread_bps) > policy.max_spread_bps {
        return Err(ProgramError::Custom(ERR_SPREAD_EXCEEDS_CAP));
    }

    let cp_basis_bps = read_i16(guardian_data, OFF_CP_BASIS_BPS);
    let worst_abs_basis = m.basis_bps.unsigned_abs().max(cp_basis_bps.unsigned_abs());
    if worst_abs_basis > policy.max_abs_basis_bps {
        return Err(ProgramError::Custom(ERR_BASIS_EXCEEDS_CAP));
    }

    if m.drift_bps > policy.max_notional_drift_bps {
        return Err(ProgramError::Custom(ERR_NOTIONAL_DRIFT_EXCEEDS_CAP));
    }

    if m.perp_lev_bps > policy.max_perp_leverage_bps {
        return Err(ProgramError::Custom(ERR_LEVERAGE_EXCEEDS_CAP));
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Guardian Instruction Processors (`0x00..=0x0A`)
// ---------------------------------------------------------------------------

/// `0x00 Initialize`: canonical PDA (`["basisguard-guardian-v2", admin]`), admin signer required.
/// Optional 32-byte payload sets initial `operator`; empty payload defaults `operator = admin`.
///
/// Accounts:
///   0. `[signer, writable (if creating PDA)]` admin
///   1. `[writable]` guardian PDA (`["basisguard-guardian-v2", admin]`)
///   2. `[]` system_program (required when creating an unallocated PDA via CPI)
#[inline(never)]
pub fn process_initialize(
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
    if admin_info.key.to_bytes() == [0u8; 32] {
        return Err(ProgramError::Custom(ERR_INVALID_ADMIN));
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
        min_cp_prob_bps: DEFAULT_MIN_CP_PROB_BPS,
        max_cp_age_secs: DEFAULT_MAX_CP_AGE_SECS,
        timelock_secs: DEFAULT_TIMELOCK_SECS,
    };
    default_policy.validate()?;

    if guardian_info.owner == &system_program::ID {
        let system_program_info = next_account_info(iter)?;
        let bump_seed = [bump];
        let signer_seeds: &[&[&[u8]]] = &[&[GUARDIAN_SEED, admin_info.key.as_ref(), &bump_seed]];
        create_pda_account_dust_safe(
            admin_info,
            guardian_info,
            system_program_info,
            program_id,
            GUARDIAN_STATE_LEN,
            signer_seeds,
        )?;
    } else if guardian_info.owner == program_id {
        #[cfg(not(test))]
        return Err(ProgramError::AccountAlreadyInitialized);
    } else {
        return Err(ProgramError::IncorrectProgramId);
    }

    let mut data = guardian_info.try_borrow_mut_data()?;
    if data.len() < GUARDIAN_STATE_LEN {
        return Err(ProgramError::AccountDataTooSmall);
    }
    if data[OFF_MAGIC..OFF_MAGIC + 4] != [0, 0, 0, 0] {
        return Err(ProgramError::AccountAlreadyInitialized);
    }

    data[0..GUARDIAN_STATE_LEN].fill(0);
    data[OFF_MAGIC..OFF_MAGIC + 4].copy_from_slice(GUARDIAN_MAGIC);
    data[OFF_VERSION] = STATE_VERSION;
    data[OFF_BUMP] = bump;
    data[OFF_PAUSED] = 0;
    data[OFF_HAS_PENDING] = 0;
    let admin_bytes = admin_info.key.to_bytes();
    data[OFF_ADMIN..OFF_ADMIN + 32].copy_from_slice(&admin_bytes);
    data[OFF_PDA_SEED_KEY..OFF_PDA_SEED_KEY + 32].copy_from_slice(&admin_bytes);
    write_active_policy(&mut data, &default_policy);

    msg!(
        "BGG2 initialized bump={} min_usd={} min_cp_prob={} max_cp_age={}",
        bump,
        DEFAULT_MIN_ACCOUNT_USD,
        DEFAULT_MIN_CP_PROB_BPS,
        DEFAULT_MAX_CP_AGE_SECS
    );
    Ok(())
}

/// `0x01 ProposePolicyChange` (75 bytes payload; 76 bytes w/ tag):
/// `[0..8]`   valid_until_ts (i64)
/// `[8..40]`  new_operator ([u8; 32])
/// `[40..42]` max_spread_bps (u16)
/// `[42..44]` max_abs_basis_bps (u16)
/// `[44..46]` max_notional_drift_bps (u16)
/// `[46..48]` max_perp_leverage_bps (u16)
/// `[48..56]` min_account_usd (u64)
/// `[56..58]` allowed_venue_mask (u16)
/// `[58]`     unpause_on_execute (u8: 0 or 1)
/// `[59..67]` new_timelock_secs (i64)
/// `[67..69]` min_cp_prob_bps (u16)
/// `[69..73]` max_cp_age_secs (u32)
/// `[73..75]` reserved (u16 == 0)
#[inline(never)]
pub fn process_propose_policy_change(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 75 {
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
    let reserved = read_u16(payload, 73);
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
        min_cp_prob_bps: read_u16(payload, 67),
        max_cp_age_secs: read_u32(payload, 69),
        timelock_secs: read_i64(payload, 59),
    };
    proposed.validate()?;

    let mut data = guardian_info.try_borrow_mut_data()?;
    let auth = verify_initialized_guardian_rw(program_id, guardian_info, &data)?;
    if admin_info.key.to_bytes() != auth.admin {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }
    if data[OFF_HAS_PENDING] != 0 {
        return Err(ProgramError::Custom(ERR_PROPOSAL_ALREADY_PENDING));
    }

    // Active timelock governs execution ETA (floored at MIN_TIMELOCK_SECS = 24h)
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
    write_u16(&mut data, OFF_PENDING_MIN_CP_PROB_BPS, proposed.min_cp_prob_bps);
    write_u32(&mut data, OFF_PENDING_MAX_CP_AGE_SECS, proposed.max_cp_age_secs);
    write_i64(&mut data, OFF_PENDING_TIMELOCK, proposed.timelock_secs);
    data[OFF_HAS_PENDING] = 1;

    msg!("BGG2 policy proposed eta={}", eta);
    Ok(())
}

/// `0x02 ExecutePolicyChange` (8 bytes payload: `valid_until_ts: i64 LE`).
#[inline(never)]
pub fn process_execute_policy_change(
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
    let auth = verify_initialized_guardian_rw(program_id, guardian_info, &data)?;
    if admin_info.key.to_bytes() != auth.admin {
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
        min_cp_prob_bps: read_u16(&data, OFF_PENDING_MIN_CP_PROB_BPS),
        max_cp_age_secs: read_u32(&data, OFF_PENDING_MAX_CP_AGE_SECS),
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

    msg!("BGG2 policy executed nonce={}", next_nonce);
    Ok(())
}

/// `0x03 CancelPolicyChange` (8 bytes payload: `valid_until_ts: i64 LE`).
#[inline(never)]
pub fn process_cancel_policy_change(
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
    let auth = verify_initialized_guardian_rw(program_id, guardian_info, &data)?;
    if admin_info.key.to_bytes() != auth.admin {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }
    if data[OFF_HAS_PENDING] != 1 {
        return Err(ProgramError::Custom(ERR_NO_PENDING_PROPOSAL));
    }

    data[OFF_HAS_PENDING] = 0;
    data[OFF_PENDING_START..OFF_PENDING_END].fill(0);
    msg!("BGG2 policy proposal cancelled");
    Ok(())
}

/// `0x04 EmergencyPause` (8 bytes payload: `valid_until_ts: i64 LE`).
/// Strictly freeze-only: sets `paused = 1` and disarms any pending `unpause_on_execute`.
#[inline(never)]
pub fn process_emergency_pause(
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
    let auth = verify_initialized_guardian_rw(program_id, guardian_info, &data)?;
    let signer = authority_info.key.to_bytes();
    if !is_authorized_admin_or_operator(&signer, &auth) {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }

    data[OFF_PAUSED] = 1;
    // Disarm any stale pre-emergency pending unpause flag!
    data[OFF_PENDING_UNPAUSE] = 0;
    let pause_count = read_u32(&data, OFF_PAUSE_COUNT).saturating_add(1);
    write_u32(&mut data, OFF_PAUSE_COUNT, pause_count);
    msg!("BGG2 emergency pause count={}", pause_count);
    Ok(())
}

/// `0x05 PublishRegimeCheckpoint` (16 bytes payload):
/// `[0..8]`   valid_until_ts (i64)
/// `[8..10]`  prob_7d_bps (u16, 0..=10_000)
/// `[10..12]` spread_bps (u16)
/// `[12..14]` basis_bps (i16)
/// `[14..16]` venue_mask (u16, non-zero, no blocked bits)
#[inline(never)]
pub fn process_publish_regime_checkpoint(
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
    let basis_bps = read_i16(payload, 12);
    let venue_mask = read_u16(payload, 14);

    if prob_7d_bps > 10_000 {
        return Err(ProgramError::InvalidArgument);
    }
    if (venue_mask & EXPLICIT_BLOCKED_VENUE_MASK) != 0
        || (venue_mask & HARD_BLOCKED_VENUE_MASK) != 0
    {
        return Err(ProgramError::Custom(ERR_VENUE_HARD_BLOCKED));
    }
    if venue_mask == 0 {
        return Err(ProgramError::Custom(ERR_VENUE_NOT_ALLOWED));
    }

    let mut data = guardian_info.try_borrow_mut_data()?;
    let auth = verify_initialized_guardian_rw(program_id, guardian_info, &data)?;
    let signer = authority_info.key.to_bytes();
    if !is_authorized_admin_or_operator(&signer, &auth) {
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
        "BGG2 checkpoint={} prob_bps={} spread_bps={} basis_bps={}",
        count,
        prob_7d_bps,
        spread_bps,
        basis_bps
    );
    Ok(())
}

/// `0x06 ValidateExecutionIntent` (27 bytes payload; 28 bytes w/ tag):
/// `[0..8]`   valid_until_ts (i64)
/// `[8..10]`  venue_bit (u16, single venue bit)
/// `[10..12]` spread_bps (u16)
/// `[12..14]` basis_bps (i16)
/// `[14..16]` post_trade_notional_drift_bps (u16)
/// `[16..18]` perp_leverage_bps (u16)
/// `[18..26]` account_usd (u64)
/// `[26]`     intent_mode (u8: `0 = OPEN`, `1 = REDUCE_ONLY`)
#[inline(never)]
pub fn process_validate_execution_intent(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 27 {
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

    let intent_mode = payload[26];
    if intent_mode > INTENT_MODE_REDUCE_ONLY {
        return Err(ProgramError::InvalidInstructionData);
    }

    let metrics = OpenIntentMetrics {
        venue_bit: read_u16(payload, 8),
        spread_bps: read_u16(payload, 10),
        basis_bps: read_i16(payload, 12),
        drift_bps: read_u16(payload, 14),
        perp_lev_bps: read_u16(payload, 16),
        account_usd: read_u64(payload, 18),
    };

    let mut data = guardian_info.try_borrow_mut_data()?;
    let auth = verify_initialized_guardian_rw(program_id, guardian_info, &data)?;
    let signer = authority_info.key.to_bytes();
    if !is_authorized_admin_or_operator(&signer, &auth) {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }

    let prev_intent_ts = read_i64(&data, OFF_LAST_INTENT_TS);
    if now_ts < prev_intent_ts {
        return Err(ProgramError::Custom(ERR_CLOCK_ROLLBACK));
    }

    if intent_mode == INTENT_MODE_OPEN {
        validate_open_gate(&data, now_ts, &metrics)?;

        let intents = read_u64(&data, OFF_VALIDATED_INTENTS)
            .checked_add(1)
            .ok_or(ProgramError::ArithmeticOverflow)?;
        write_i64(&mut data, OFF_LAST_INTENT_TS, now_ts);
        write_u64(&mut data, OFF_VALIDATED_INTENTS, intents);

        msg!(
            "BGG2 intent_open={} venue={} usd={} spread={} basis={}",
            intents,
            metrics.venue_bit,
            metrics.account_usd,
            metrics.spread_bps,
            metrics.basis_bps
        );
    } else {
        // `REDUCE_ONLY`: emergency unwind path — enforces non-revoked signer,
        // zero-copy durable-nonce rejection, fresh clock/deadline, monotonic `last_intent_ts`,
        // and single-bit non-hard-blocked venue while bypassing pause, checkpoint staleness/bounds,
        // and tightened risk caps.
        if (metrics.venue_bit & EXPLICIT_BLOCKED_VENUE_MASK) != 0
            || (metrics.venue_bit & HARD_BLOCKED_VENUE_MASK) != 0
        {
            return Err(ProgramError::Custom(ERR_VENUE_HARD_BLOCKED));
        }
        if metrics.venue_bit.count_ones() != 1 {
            return Err(ProgramError::Custom(ERR_VENUE_NOT_ALLOWED));
        }

        let ro_intents = read_u64(&data, OFF_REDUCE_ONLY_INTENTS)
            .checked_add(1)
            .ok_or(ProgramError::ArithmeticOverflow)?;
        write_i64(&mut data, OFF_LAST_INTENT_TS, now_ts);
        write_u64(&mut data, OFF_REDUCE_ONLY_INTENTS, ro_intents);

        msg!(
            "BGG2 intent_reduce_only={} venue={}",
            ro_intents,
            metrics.venue_bit
        );
    }

    Ok(())
}

/// `0x07 RevokeOperator` (8 bytes payload: `valid_until_ts: i64 LE`).
/// 0s timelock, admin-only, works even when paused. Clears `OFF_OPERATOR = [0; 32]`,
/// cancels any pending policy proposal that would re-enable the revoked operator,
/// and cancels any pending admin transfer targeting the revoked operator.
#[inline(never)]
pub fn process_revoke_operator(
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
    let auth = verify_initialized_guardian_rw(program_id, guardian_info, &data)?;
    if admin_info.key.to_bytes() != auth.admin {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }

    let revoked_op = auth.operator;
    data[OFF_OPERATOR..OFF_OPERATOR + 32].fill(0);

    // Clear any pending proposal whose pending_operator matches the revoked operator
    // so executing a stale proposal cannot silently reinstate a compromised operator!
    if data[OFF_HAS_PENDING] == 1
        && revoked_op != [0u8; 32]
        && data[OFF_PENDING_OPERATOR..OFF_PENDING_OPERATOR + 32] == revoked_op
    {
        data[OFF_HAS_PENDING] = 0;
        data[OFF_PENDING_START..OFF_PENDING_END].fill(0);
    }

    // Clear any pending admin transfer targeting the revoked operator so a
    // compromised operator key cannot later accept admin authority.
    if revoked_op != [0u8; 32]
        && data[OFF_PENDING_ADMIN..OFF_PENDING_ADMIN + 32] == revoked_op
    {
        data[OFF_PENDING_ADMIN..OFF_PENDING_ADMIN + 32].fill(0);
        write_i64(&mut data, OFF_PENDING_ADMIN_ETA, 0);
    }

    let revoke_count = read_u32(&data, OFF_OP_REVOKE_COUNT).saturating_add(1);
    write_u32(&mut data, OFF_OP_REVOKE_COUNT, revoke_count);

    msg!("BGG2 operator revoked count={}", revoke_count);
    Ok(())
}

/// `0x08 ProposeAdminTransfer` (40 bytes payload; 41 bytes w/ tag):
/// `[0..8]`  valid_until_ts (i64)
/// `[8..40]` new_admin ([u8; 32])
#[inline(never)]
pub fn process_propose_admin_transfer(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 40 {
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

    let mut new_admin = [0u8; 32];
    new_admin.copy_from_slice(&payload[8..40]);
    if new_admin == [0u8; 32] {
        return Err(ProgramError::Custom(ERR_INVALID_ADMIN));
    }

    let mut data = guardian_info.try_borrow_mut_data()?;
    let auth = verify_initialized_guardian_rw(program_id, guardian_info, &data)?;
    if admin_info.key.to_bytes() != auth.admin {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }
    if new_admin == auth.admin {
        return Err(ProgramError::Custom(ERR_INVALID_ADMIN));
    }
    if data[OFF_PENDING_ADMIN..OFF_PENDING_ADMIN + 32] != [0u8; 32] {
        return Err(ProgramError::Custom(ERR_PROPOSAL_ALREADY_PENDING));
    }

    let active_delay = read_i64(&data, OFF_TIMELOCK_SECS).max(MIN_TIMELOCK_SECS);
    let eta = now_ts
        .checked_add(active_delay)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    data[OFF_PENDING_ADMIN..OFF_PENDING_ADMIN + 32].copy_from_slice(&new_admin);
    write_i64(&mut data, OFF_PENDING_ADMIN_ETA, eta);

    msg!("BGG2 admin transfer proposed eta={}", eta);
    Ok(())
}

/// `0x09 AcceptAdminTransfer` (8 bytes payload: `valid_until_ts: i64 LE`).
/// Must be signed by `pending_admin` strictly at or after `pending_admin_eta`.
/// Works even when paused. Preserves immutable `pda_seed_key[288..320]` and strips
/// implicit operator authority if `operator == old_admin` (while preserving a distinct
/// dedicated hot operator key).
#[inline(never)]
pub fn process_accept_admin_transfer(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 8 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let pending_admin_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !pending_admin_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;

    let mut data = guardian_info.try_borrow_mut_data()?;
    let auth = verify_initialized_guardian_rw(program_id, guardian_info, &data)?;

    let mut pending_admin = [0u8; 32];
    pending_admin.copy_from_slice(&data[OFF_PENDING_ADMIN..OFF_PENDING_ADMIN + 32]);
    let eta = read_i64(&data, OFF_PENDING_ADMIN_ETA);

    if pending_admin == [0u8; 32] || eta <= 0 {
        return Err(ProgramError::Custom(ERR_NO_PENDING_PROPOSAL));
    }
    if pending_admin_info.key.to_bytes() != pending_admin {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }
    if now_ts < eta {
        return Err(ProgramError::Custom(ERR_TIMELOCK_NOT_MATURED));
    }

    let old_admin = auth.admin;
    data[OFF_ADMIN..OFF_ADMIN + 32].copy_from_slice(&pending_admin);
    data[OFF_PENDING_ADMIN..OFF_PENDING_ADMIN + 32].fill(0);
    write_i64(&mut data, OFF_PENDING_ADMIN_ETA, 0);

    // Strip implicit operator authority if the rotated-out admin was also the active operator
    // (e.g. default empty-payload `Initialize`), and disarm any pending policy proposal that
    // would reinstate `old_admin` as operator — while preserving distinct dedicated bot keys.
    if auth.operator == old_admin {
        data[OFF_OPERATOR..OFF_OPERATOR + 32].fill(0);
    }
    if data[OFF_HAS_PENDING] == 1
        && data[OFF_PENDING_OPERATOR..OFF_PENDING_OPERATOR + 32] == old_admin
    {
        data[OFF_HAS_PENDING] = 0;
        data[OFF_PENDING_START..OFF_PENDING_END].fill(0);
    }

    msg!("BGG2 admin transfer accepted");
    Ok(())
}

/// `0x0A CancelAdminTransfer` (8 bytes payload: `valid_until_ts: i64 LE`).
/// Admin-only cancellation of a pending admin transfer; works even when paused.
#[inline(never)]
pub fn process_cancel_admin_transfer(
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
    let auth = verify_initialized_guardian_rw(program_id, guardian_info, &data)?;
    if admin_info.key.to_bytes() != auth.admin {
        return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
    }
    if data[OFF_PENDING_ADMIN..OFF_PENDING_ADMIN + 32] == [0u8; 32] {
        return Err(ProgramError::Custom(ERR_NO_PENDING_PROPOSAL));
    }

    data[OFF_PENDING_ADMIN..OFF_PENDING_ADMIN + 32].fill(0);
    write_i64(&mut data, OFF_PENDING_ADMIN_ETA, 0);

    msg!("BGG2 admin transfer cancelled");
    Ok(())
}
