//! BasisGuard v2 — Hardened Zero-Heap Solana SBFv3 On-Chain Policy Guardian,
//! Custodial SPL Carry Vault & Funding-Regime Binary Prediction Market
//! =========================================================================
//! Single zero-dependency SBFv3 program (`solana-program = "=2.3.0"`) comprising:
//!
//!   Guardian (`guardian.rs`, `BGG2` 320B, seed `b"basisguard-guardian-v2"`):
//!     0x00 `Initialize`              — Canonical PDA init with immutable `pda_seed_key[288..320]`.
//!     0x01 `ProposePolicyChange`     — 75B payload (`76B` w/ tag), timelocked & constitutionally bounded.
//!     0x02 `ExecutePolicyChange`     — Timelocked activation after `now >= eta`.
//!     0x03 `CancelPolicyChange`      — Admin cancellation of pending proposal.
//!     0x04 `EmergencyPause`          — Strictly freeze-only breaker; disarms pending unpause.
//!     0x05 `PublishRegimeCheckpoint` — Calibrated 7-day funding-regime & microstructure checkpoint.
//!     0x06 `ValidateExecutionIntent` — 27B payload (`28B` w/ tag): `OPEN (0)` via shared
//!                                      `validate_open_gate`, or `REDUCE_ONLY (1)` emergency unwind.
//!     0x07 `RevokeOperator`          — 0s-timelock operator kill-switch clearing matching pending proposal & pending admin.
//!     0x08 `ProposeAdminTransfer`    — Timelocked 2-step admin rotation proposal.
//!     0x09 `AcceptAdminTransfer`     — Pending admin acceptance preserving `pda_seed_key`.
//!     0x0A `CancelAdminTransfer`     — Admin cancellation of pending admin transfer.
//!
//!   Custodial SPL Vault (`vault.rs`, `BGV2` 224B + `BGR2` 80B):
//!     0x10 `InitVault`               — 25B wire: initialize custodial SPL vault + yield vesting window.
//!     0x11 `VaultDeposit`            — ERC-4626 (`10^3` virtual offset) `u128` shares via internal ledger.
//!     0x12 `VaultAllocate`           — Shared `validate_open_gate` + cap + managed liquid guard.
//!     0x13 `VaultReturn`             — Principal recall & linearly vested yield accrual (works paused).
//!     0x14 `VaultWithdraw`           — Vested share redemption (works paused; full-exit orphan guard).
//!     0x15 `VaultRealizeLoss`        — 17B wire: admin-only realized-loss write-down (works paused).
//!
//!   Funding-Regime Binary Prediction Market (`market.rs`, `BGM2` 224B + `BGP2` 96B):
//!     0x20 `CreateMarket`            — Initialize pari-mutuel funding-regime market PDA.
//!     0x21 `PlaceBet`                — YES/NO SPL stake before `close_ts`.
//!     0x22 `ResolveMarket`           — Admin-only settlement with `target_carry_bps` consistency.
//!     0x23 `ClaimPayout`             — Exact `u128` pro-rata payout or full refund (works when paused).

#![allow(unexpected_cfgs)]

pub mod guardian;
pub mod market;
pub mod vault;

#[allow(deprecated)]
use solana_program::{
    account_info::AccountInfo,
    clock::Clock,
    entrypoint::ProgramResult,
    instruction::{AccountMeta, Instruction},
    program::{invoke, invoke_signed},
    program_error::ProgramError,
    pubkey,
    pubkey::Pubkey,
    rent::Rent,
    system_program,
    sysvar::{self, Sysvar},
};

pub use guardian::{
    derive_guardian_pda, is_authorized_admin_or_operator, read_active_policy, validate_open_gate,
    verify_initialized_guardian_ro, verify_initialized_guardian_rw, GuardianAuth,
    OpenIntentMetrics, PolicyParams, DEFAULT_MAX_ABS_BASIS_BPS, DEFAULT_MAX_CP_AGE_SECS,
    DEFAULT_MAX_NOTIONAL_DRIFT_BPS, DEFAULT_MAX_PERP_LEVERAGE_BPS, DEFAULT_MAX_SPREAD_BPS,
    DEFAULT_MIN_ACCOUNT_USD, DEFAULT_MIN_CP_PROB_BPS, DEFAULT_TIMELOCK_SECS, GUARDIAN_MAGIC,
    GUARDIAN_SEED, GUARDIAN_STATE_LEN, HARD_CAP_ABS_BASIS_BPS, HARD_CAP_CP_AGE_SECS,
    HARD_CAP_CP_PROB_BPS, HARD_CAP_DRIFT_BPS, HARD_CAP_LEVERAGE_BPS, HARD_CAP_MIN_ACCOUNT_USD,
    HARD_CAP_SPREAD_BPS, HARD_FLOOR_MIN_ACCOUNT_USD, HARD_MIN_ABS_BASIS_BPS, HARD_MIN_CP_AGE_SECS,
    HARD_MIN_CP_PROB_BPS, HARD_MIN_DRIFT_BPS, HARD_MIN_LEVERAGE_BPS, HARD_MIN_SPREAD_BPS,
    INTENT_MODE_OPEN, INTENT_MODE_REDUCE_ONLY, MAX_TIMELOCK_SECS, MIN_TIMELOCK_SECS,
};
pub use market::{
    compute_market_payout, derive_market_pda, derive_position_pda, MARKET_MAGIC, MARKET_SEED,
    MARKET_STATE_LEN, OUTCOME_INVALID, OUTCOME_NO, OUTCOME_UNRESOLVED, OUTCOME_YES,
    POSITION_MAGIC, POSITION_SEED, POSITION_STATE_LEN, SIDE_NO, SIDE_YES,
};
pub use vault::{
    clamp_locked_yield_preserving_deadline, compute_deposit_shares, compute_withdraw_payout,
    current_locked_yield, derive_receipt_pda, derive_vault_pda, MAX_YIELD_VESTING_SECS,
    RECEIPT_MAGIC, RECEIPT_SEED, RECEIPT_STATE_LEN, VAULT_MAGIC, VAULT_SEED, VAULT_STATE_LEN,
    VIRTUAL_ASSETS, VIRTUAL_SHARES,
};

#[cfg(not(feature = "no-entrypoint"))]
solana_program::entrypoint!(process_instruction);

// ---------------------------------------------------------------------------
// Global Version, Instruction Tags, Venue Masks & SPL Constants
// ---------------------------------------------------------------------------
pub const STATE_VERSION: u8 = 2;

// Guardian instruction tags (`0x00..=0x0A`)
pub const IX_INITIALIZE: u8 = 0x00;
pub const IX_PROPOSE_POLICY_CHANGE: u8 = 0x01;
pub const IX_EXECUTE_POLICY_CHANGE: u8 = 0x02;
pub const IX_CANCEL_POLICY_CHANGE: u8 = 0x03;
pub const IX_EMERGENCY_PAUSE: u8 = 0x04;
pub const IX_PUBLISH_REGIME_CHECKPOINT: u8 = 0x05;
pub const IX_VALIDATE_EXECUTION_INTENT: u8 = 0x06;
pub const IX_REVOKE_OPERATOR: u8 = 0x07;
pub const IX_PROPOSE_ADMIN_TRANSFER: u8 = 0x08;
pub const IX_ACCEPT_ADMIN_TRANSFER: u8 = 0x09;
pub const IX_CANCEL_ADMIN_TRANSFER: u8 = 0x0A;

// Vault instruction tags (`0x10..=0x15`)
pub const IX_INIT_VAULT: u8 = 0x10;
pub const IX_VAULT_DEPOSIT: u8 = 0x11;
pub const IX_VAULT_ALLOCATE: u8 = 0x12;
pub const IX_VAULT_RETURN: u8 = 0x13;
pub const IX_VAULT_WITHDRAW: u8 = 0x14;
pub const IX_VAULT_REALIZE_LOSS: u8 = 0x15;

// Market instruction tags (`0x20..=0x23`)
pub const IX_CREATE_MARKET: u8 = 0x20;
pub const IX_PLACE_BET: u8 = 0x21;
pub const IX_RESOLVE_MARKET: u8 = 0x22;
pub const IX_CLAIM_PAYOUT: u8 = 0x23;

// SystemInstruction::AdvanceNonceAccount discriminant (4u32 LE)
pub const SYSTEM_ADVANCE_NONCE_DISC: [u8; 4] = 4u32.to_le_bytes();

// Canonical SPL Token Program ID & binary layouts
pub const SPL_TOKEN_PROGRAM_ID: Pubkey = pubkey!("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
pub const SPL_TOKEN_ACCOUNT_LEN: usize = 165;
pub const SPL_MINT_LEN: usize = 82;
pub const SPL_TRANSFER_CHECKED_TAG: u8 = 0x0C;

// Venue bitmask constants
pub const VENUE_PACIFICA: u16 = 1 << 0;
pub const VENUE_HYPERLIQUID: u16 = 1 << 1;
pub const VENUE_LEGACY_DRIFT: u16 = 1 << 2;
pub const VENUE_VELOCITY: u16 = 1 << 3;
pub const VENUE_JUPITER_PERPS: u16 = 1 << 4;

/// Only Pacifica & Hyperliquid are permitted in the BasisGuard v2 universe.
pub const ALLOWED_UNIVERSE_MASK: u16 = VENUE_PACIFICA | VENUE_HYPERLIQUID;
/// Named toxic venues + every unknown bit outside the verified universe are hard-blocked fail-closed.
pub const EXPLICIT_BLOCKED_VENUE_MASK: u16 =
    VENUE_LEGACY_DRIFT | VENUE_VELOCITY | VENUE_JUPITER_PERPS;
pub const HARD_BLOCKED_VENUE_MASK: u16 = !ALLOWED_UNIVERSE_MASK;

pub const MAX_VALID_UNTIL_WINDOW_SECS: i64 = 300; // 5 min strict replay/freshness bound

// Custom ProgramError codes (`6000..=6033`)
pub const ERR_INVALID_ADMIN: u32 = 6000;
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
pub const ERR_CHECKPOINT_MISSING: u32 = 6021;
pub const ERR_CHECKPOINT_STALE: u32 = 6022;
pub const ERR_REGIME_PROB_BELOW_MIN: u32 = 6023;
pub const ERR_VENUE_NOT_IN_CHECKPOINT: u32 = 6024;
pub const ERR_INVALID_TOKEN_ACCOUNT: u32 = 6025;
pub const ERR_INSUFFICIENT_LIQUIDITY: u32 = 6026;
pub const ERR_ALLOCATION_CAP_EXCEEDED: u32 = 6027;
pub const ERR_MARKET_CLOSED: u32 = 6028;
pub const ERR_MARKET_NOT_RESOLVABLE: u32 = 6029;
pub const ERR_MARKET_ALREADY_RESOLVED: u32 = 6030;
pub const ERR_ALREADY_CLAIMED: u32 = 6031;
pub const ERR_ZERO_AMOUNT: u32 = 6032;
pub const ERR_LOSS_EXCEEDS_ALLOCATED: u32 = 6033;

// ---------------------------------------------------------------------------
// Entrypoint Instruction Dispatcher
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
        // Guardian (`0x00..=0x0A`)
        IX_INITIALIZE => guardian::process_initialize(program_id, accounts, payload),
        IX_PROPOSE_POLICY_CHANGE => {
            guardian::process_propose_policy_change(program_id, accounts, payload)
        }
        IX_EXECUTE_POLICY_CHANGE => {
            guardian::process_execute_policy_change(program_id, accounts, payload)
        }
        IX_CANCEL_POLICY_CHANGE => {
            guardian::process_cancel_policy_change(program_id, accounts, payload)
        }
        IX_EMERGENCY_PAUSE => guardian::process_emergency_pause(program_id, accounts, payload),
        IX_PUBLISH_REGIME_CHECKPOINT => {
            guardian::process_publish_regime_checkpoint(program_id, accounts, payload)
        }
        IX_VALIDATE_EXECUTION_INTENT => {
            guardian::process_validate_execution_intent(program_id, accounts, payload)
        }
        IX_REVOKE_OPERATOR => guardian::process_revoke_operator(program_id, accounts, payload),
        IX_PROPOSE_ADMIN_TRANSFER => {
            guardian::process_propose_admin_transfer(program_id, accounts, payload)
        }
        IX_ACCEPT_ADMIN_TRANSFER => {
            guardian::process_accept_admin_transfer(program_id, accounts, payload)
        }
        IX_CANCEL_ADMIN_TRANSFER => {
            guardian::process_cancel_admin_transfer(program_id, accounts, payload)
        }

        // Custodial SPL Vault (`0x10..=0x15`)
        IX_INIT_VAULT => vault::process_init_vault(program_id, accounts, payload),
        IX_VAULT_DEPOSIT => vault::process_vault_deposit(program_id, accounts, payload),
        IX_VAULT_ALLOCATE => vault::process_vault_allocate(program_id, accounts, payload),
        IX_VAULT_RETURN => vault::process_vault_return(program_id, accounts, payload),
        IX_VAULT_WITHDRAW => vault::process_vault_withdraw(program_id, accounts, payload),
        IX_VAULT_REALIZE_LOSS => vault::process_vault_realize_loss(program_id, accounts, payload),

        // Funding-Regime Binary Prediction Market (`0x20..=0x23`)
        IX_CREATE_MARKET => market::process_create_market(program_id, accounts, payload),
        IX_PLACE_BET => market::process_place_bet(program_id, accounts, payload),
        IX_RESOLVE_MARKET => market::process_resolve_market(program_id, accounts, payload),
        IX_CLAIM_PAYOUT => market::process_claim_payout(program_id, accounts, payload),

        _ => Err(ProgramError::InvalidInstructionData),
    }
}

// ---------------------------------------------------------------------------
// Zero-Copy Raw-Slice `Sysvar1nstructions` Parser (0 Heap Allocations!)
// ---------------------------------------------------------------------------

/// Unbypassable, **zero-heap-allocation** durable-nonce rejection parsing the raw
/// `Sysvar1nstructions` byte slice directly (immune to 32 KiB Solana bump-heap OOM
/// on large transactions with >32 KiB combined instruction payloads).
///
/// Enforces:
///   1. Exact sysvar pubkey (`Sysvar1nstructions1111111111111111111111111`) AND `owner == sysvar::ID`.
///   2. `num_ix >= 1`, valid `[2 .. 2 + 2 * num_ix]` `u16` offset table, and `cur_idx < num_ix`.
///   3. Strictly contiguous, non-overlapping instruction offsets starting at `2 + 2 * num_ix`
///      and terminating at EXACTLY `data.len() - 2` (rejects overlaps, gaps, truncation,
///      and trailing garbage with `ERR_INVALID_INSTRUCTIONS_SYSVAR 6002`).
///   4. Rejects any `SystemInstruction::AdvanceNonceAccount` (`4u32 LE`) at ANY instruction
///      index in the transaction with `ERR_DURABLE_NONCE_FORBIDDEN (6003)`.
pub fn reject_durable_nonce(ix_sysvar: &AccountInfo) -> ProgramResult {
    if !sysvar::instructions::check_id(ix_sysvar.key) || ix_sysvar.owner != &sysvar::ID {
        return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
    }

    let data = ix_sysvar
        .try_borrow_data()
        .map_err(|_| ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))?;

    // Minimum header: 2B num_ix + 2B offset[0] + 2B trailing current_index = 6B
    if data.len() < 6 {
        return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
    }

    let num_ix = usize::from(read_u16(&data, 0));
    if num_ix == 0 {
        return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
    }

    let table_bytes = num_ix
        .checked_mul(2)
        .ok_or(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))?;
    let table_end = 2usize
        .checked_add(table_bytes)
        .ok_or(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))?;
    let body_end = data
        .len()
        .checked_sub(2)
        .ok_or(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))?;

    if table_end >= body_end {
        return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
    }

    let cur_idx = usize::from(read_u16(&data, body_end));
    if cur_idx >= num_ix {
        return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
    }

    let sys_pid = system_program::ID.to_bytes();
    let mut expected_off = table_end;
    let mut found_advance_nonce = false;

    for i in 0..num_ix {
        let off = usize::from(read_u16(&data, 2 + i * 2));
        // Strictly contiguous & non-overlapping: rejects gaps, backwards jumps, and aliasing!
        if off != expected_off {
            return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
        }

        // Serialized instruction wire layout:
        //   [off..off+2]: num_accounts (u16 LE)
        //   [off+2 .. off+2+num_accounts*33]: (flags: u8, pubkey: [u8; 32]) * num_accounts
        //   [pid_off .. pid_off+32]: program_id ([u8; 32])
        //   [data_len_off .. data_len_off+2]: ix_data_len (u16 LE)
        //   [data_off .. data_off+ix_data_len]: ix_data
        let accts_start = off
            .checked_add(2)
            .ok_or(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))?;
        if accts_start > body_end {
            return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
        }
        let num_accts = usize::from(read_u16(&data, off));
        let accts_len = num_accts
            .checked_mul(33)
            .ok_or(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))?;
        let pid_off = accts_start
            .checked_add(accts_len)
            .ok_or(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))?;
        let data_len_off = pid_off
            .checked_add(32)
            .ok_or(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))?;
        let data_off = data_len_off
            .checked_add(2)
            .ok_or(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))?;
        if data_off > body_end {
            return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
        }

        let ix_data_len = usize::from(read_u16(&data, data_len_off));
        let next_off = data_off
            .checked_add(ix_data_len)
            .ok_or(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))?;
        if next_off > body_end {
            return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
        }

        if data[pid_off..data_len_off] == sys_pid
            && ix_data_len >= 4
            && data[data_off..data_off + 4] == SYSTEM_ADVANCE_NONCE_DISC
        {
            found_advance_nonce = true;
        }

        expected_off = next_off;
    }

    // Zero trailing garbage allowed between end of final instruction and current_index!
    if expected_off != body_end {
        return Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR));
    }

    if found_advance_nonce {
        return Err(ProgramError::Custom(ERR_DURABLE_NONCE_FORBIDDEN));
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

// ---------------------------------------------------------------------------
// Dust-Safe PDA Creation Helper (System Program CPI)
// ---------------------------------------------------------------------------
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

/// Creates a rent-exempt PDA even if an attacker pre-funded it with lamport dust
/// (falling back from `CreateAccount` to `Transfer` (if needed) + `Allocate` + `Assign`).
#[inline(never)]
pub fn create_pda_account_dust_safe<'a>(
    payer: &AccountInfo<'a>,
    pda: &AccountInfo<'a>,
    system_program_info: &AccountInfo<'a>,
    owner: &Pubkey,
    space: usize,
    signer_seeds: &[&[&[u8]]],
) -> ProgramResult {
    if !pda.data_is_empty() {
        return Err(ProgramError::AccountAlreadyInitialized);
    }
    if !payer.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !payer.is_writable || !pda.is_writable {
        return Err(ProgramError::InvalidAccountData);
    }
    if system_program_info.key != &system_program::ID {
        return Err(ProgramError::IncorrectProgramId);
    }

    let rent_lamports = Rent::get()?.minimum_balance(space);
    let existing_lamports = pda.lamports();
    if existing_lamports == 0 {
        let create_ix =
            build_sys_create_account_ix(payer.key, pda.key, rent_lamports, space as u64, owner);
        invoke_signed(
            &create_ix,
            &[payer.clone(), pda.clone(), system_program_info.clone()],
            signer_seeds,
        )?;
    } else {
        let needed = rent_lamports.saturating_sub(existing_lamports);
        if needed > 0 {
            let xfer_ix = build_sys_transfer_ix(payer.key, pda.key, needed);
            invoke(
                &xfer_ix,
                &[payer.clone(), pda.clone(), system_program_info.clone()],
            )?;
        }
        let alloc_ix = build_sys_allocate_ix(pda.key, space as u64);
        invoke_signed(
            &alloc_ix,
            &[pda.clone(), system_program_info.clone()],
            signer_seeds,
        )?;
        let assign_ix = build_sys_assign_ix(pda.key, owner);
        invoke_signed(
            &assign_ix,
            &[pda.clone(), system_program_info.clone()],
            signer_seeds,
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Zero-Dependency Raw SPL Token Account Validator & `TransferChecked` CPI
// ---------------------------------------------------------------------------

/// Validates an initialized SPL Token Mint (`owner == SPL_TOKEN_PROGRAM_ID`, `len == 82`,
/// `is_initialized == 1`) and returns `decimals`.
pub fn validate_spl_mint(mint_info: &AccountInfo) -> Result<u8, ProgramError> {
    if mint_info.owner != &SPL_TOKEN_PROGRAM_ID {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    let data = mint_info
        .try_borrow_data()
        .map_err(|_| ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))?;
    if data.len() != SPL_MINT_LEN || data[45] != 1 {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    Ok(data[44])
}

/// Validates an SPL Token Account (`spl_token::state::Account`, 165 bytes):
///   - `owner == SPL_TOKEN_PROGRAM_ID`
///   - `data.len() == 165`
///   - `mint == expected_mint`
///   - `owner == expected_owner` (if `Some`)
///   - `state == 1` (Initialized; rejects Uninitialized `0` and Frozen `2`)
///   - When `strict_custodial == true` (for program-custodied `vault_token_acct` and
///     `escrow_token_acct`), ALSO enforces:
///       - `delegate_option == 0` and `delegated_amount == 0` (blocks delegated drain)
///       - `close_authority_option == 0` (None — blocks external close)
///
/// Returns the current SPL token balance (`amount: u64`).
pub fn validate_spl_token_account(
    acct: &AccountInfo,
    expected_mint: &Pubkey,
    expected_owner: Option<&Pubkey>,
    strict_custodial: bool,
) -> Result<u64, ProgramError> {
    if acct.owner != &SPL_TOKEN_PROGRAM_ID {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    let data = acct
        .try_borrow_data()
        .map_err(|_| ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))?;
    if data.len() != SPL_TOKEN_ACCOUNT_LEN {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    if &data[0..32] != expected_mint.as_ref() {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    if let Some(exp_owner) = expected_owner {
        if &data[32..64] != exp_owner.as_ref() {
            return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
        }
    }
    // [108] AccountState::Initialized == 1
    if data[108] != 1 {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    if strict_custodial {
        // [72..76] delegate_option (COption::None == 0)
        if read_u32(&data, 72) != 0 {
            return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
        }
        // [121..129] delegated_amount == 0
        if read_u64(&data, 121) != 0 {
            return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
        }
        // [129..133] close_authority_option (COption::None == 0)
        if read_u32(&data, 129) != 0 {
            return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
        }
    }
    Ok(read_u64(&data, 64))
}

/// Zero-dependency raw SPL `TransferChecked` CPI (`0x0C + amount: u64 LE + decimals: u8`).
/// Rejects self-transfer (`src.key == dst.key`) fail-closed before invoking CPI.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub fn invoke_spl_transfer_checked<'a>(
    src: &AccountInfo<'a>,
    mint: &AccountInfo<'a>,
    dst: &AccountInfo<'a>,
    authority: &AccountInfo<'a>,
    token_program: &AccountInfo<'a>,
    amount: u64,
    decimals: u8,
    signer_seeds: &[&[&[u8]]],
) -> ProgramResult {
    if src.key == dst.key {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    if token_program.key != &SPL_TOKEN_PROGRAM_ID {
        return Err(ProgramError::IncorrectProgramId);
    }

    let mut data = Vec::with_capacity(10);
    data.push(SPL_TRANSFER_CHECKED_TAG);
    data.extend_from_slice(&amount.to_le_bytes());
    data.push(decimals);

    let ix = Instruction {
        program_id: SPL_TOKEN_PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(*src.key, false),
            AccountMeta::new_readonly(*mint.key, false),
            AccountMeta::new(*dst.key, false),
            AccountMeta::new_readonly(*authority.key, true),
        ],
        data,
    };

    let infos = [
        src.clone(),
        mint.clone(),
        dst.clone(),
        authority.clone(),
        token_program.clone(),
    ];

    if signer_seeds.is_empty() {
        invoke(&ix, &infos)
    } else {
        invoke_signed(&ix, &infos, signer_seeds)
    }
}

// ---------------------------------------------------------------------------
// Little-Endian Fixed-Buffer Helpers
// ---------------------------------------------------------------------------
#[inline]
pub(crate) fn read_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
pub(crate) fn read_i16(buf: &[u8], off: usize) -> i16 {
    i16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
pub(crate) fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
pub(crate) fn read_u64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

#[inline]
pub(crate) fn read_i64(buf: &[u8], off: usize) -> i64 {
    i64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

#[inline]
pub(crate) fn write_u16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn write_i16(buf: &mut [u8], off: usize, v: i16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn write_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn write_u64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn write_i64(buf: &mut [u8], off: usize, v: i64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

// ---------------------------------------------------------------------------
// Comprehensive Native Rust Security, Zero-Copy, Vault & Market Test Suite
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use crate::guardian::*;
    use crate::market::*;
    use crate::vault::*;
    use solana_program::{
        entrypoint::SUCCESS,
        program_stubs::{set_syscall_stubs, SyscallStubs},
        sysvar::instructions::{
            construct_instructions_data, BorrowedAccountMeta, BorrowedInstruction,
        },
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

    const TEST_PROGRAM_ID: Pubkey = Pubkey::new_from_array([9u8; 32]);

    struct MockSyscallStubs {
        unix_timestamp: i64,
        fail_clock: bool,
        program_id: Pubkey,
    }

    impl SyscallStubs for MockSyscallStubs {
        fn sol_log(&self, _message: &str) {}
        fn sol_get_clock_sysvar(&self, var_addr: *mut u8) -> u64 {
            if self.fail_clock {
                return u64::from(ProgramError::UnsupportedSysvar);
            }
            let clock = Clock {
                slot: 480_000_000,
                epoch_start_timestamp: 1_796_000_000,
                epoch: 1110,
                leader_schedule_epoch: 1111,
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
            account_infos: &[AccountInfo],
            signers_seeds: &[&[&[u8]]],
        ) -> ProgramResult {
            // 1. Real Solana SVM PDA signer-seed derivation check: every seed tuple MUST derive a valid PDA!
            let mut derived_pda_signers: Vec<Pubkey> = Vec::with_capacity(signers_seeds.len());
            for seeds in signers_seeds {
                let pda = Pubkey::create_program_address(seeds, &self.program_id)
                    .expect("CPI signer_seeds failed create_program_address!");
                derived_pda_signers.push(pda);
            }

            // 2. Real Solana SVM AccountMeta privilege enforcement (writable & signer escalation checks!)
            for meta in &instruction.accounts {
                let info = account_infos
                    .iter()
                    .find(|ai| ai.key == &meta.pubkey)
                    .expect("CPI AccountMeta pubkey missing from account_infos!");
                if meta.is_writable {
                    assert!(
                        info.is_writable,
                        "CPI writable privilege escalation for {}",
                        meta.pubkey
                    );
                }
                if meta.is_signer {
                    assert!(
                        info.is_signer || derived_pda_signers.contains(info.key),
                        "CPI signer privilege escalation for {} (not tx signer and not derived from signer_seeds!)",
                        meta.pubkey
                    );
                }
            }

            // 3. Simulate real SPL Token TransferChecked balance movements & account validation!
            if instruction.program_id == SPL_TOKEN_PROGRAM_ID
                && instruction.data.len() == 10
                && instruction.data[0] == SPL_TRANSFER_CHECKED_TAG
            {
                let amount = u64::from_le_bytes(instruction.data[1..9].try_into().unwrap());
                let decimals = instruction.data[9];
                assert_eq!(instruction.accounts.len(), 4, "TransferChecked requires 4 metas");
                assert!(instruction.accounts[0].is_writable, "src must be writable");
                assert!(!instruction.accounts[1].is_writable, "mint should be readonly");
                assert!(instruction.accounts[2].is_writable, "dst must be writable");
                assert!(instruction.accounts[3].is_signer, "authority must be signer");
                assert!(account_infos.len() >= 4, "TransferChecked needs >=4 accounts");
                assert_ne!(account_infos[0].key, account_infos[2].key, "self-transfer in CPI");
                let mint_key = account_infos[1].key;
                let auth_key = account_infos[3].key;
                {
                    let mint_data = account_infos[1].try_borrow_data()?;
                    assert_eq!(mint_data.len(), SPL_MINT_LEN);
                    assert_eq!(mint_data[45], 1, "TransferChecked mint uninitialized");
                    assert_eq!(mint_data[44], decimals, "TransferChecked decimals mismatch");
                }
                {
                    let mut src_data = account_infos[0].try_borrow_mut_data()?;
                    assert_eq!(src_data.len(), SPL_TOKEN_ACCOUNT_LEN);
                    assert_eq!(&src_data[0..32], mint_key.as_ref(), "src mint mismatch");
                    assert_eq!(&src_data[32..64], auth_key.as_ref(), "src owner != authority");
                    assert_eq!(src_data[108], 1, "src account not initialized");
                    let src_bal = read_u64(&src_data, 64);
                    if src_bal < amount {
                        return Err(ProgramError::InsufficientFunds);
                    }
                    write_u64(&mut src_data, 64, src_bal - amount);
                }
                {
                    let mut dst_data = account_infos[2].try_borrow_mut_data()?;
                    assert_eq!(dst_data.len(), SPL_TOKEN_ACCOUNT_LEN);
                    assert_eq!(&dst_data[0..32], mint_key.as_ref(), "dst mint mismatch");
                    assert_eq!(dst_data[108], 1, "dst account not initialized");
                    let dst_bal = read_u64(&dst_data, 64);
                    write_u64(
                        &mut dst_data,
                        64,
                        dst_bal
                            .checked_add(amount)
                            .ok_or(ProgramError::ArithmeticOverflow)?,
                    );
                }
                CPI_LOG.lock().unwrap_or_else(|e| e.into_inner()).push((
                    instruction.program_id,
                    u32::from(SPL_TRANSFER_CHECKED_TAG),
                    signers_seeds.len(),
                ));
                return Ok(());
            }

            // 4. Verify System Program wire formats
            let disc = if instruction.data.len() >= 4 {
                u32::from_le_bytes(instruction.data[0..4].try_into().unwrap())
            } else {
                u32::MAX
            };
            if instruction.program_id == system_program::ID {
                match disc {
                    0 => {
                        assert_eq!(instruction.data.len(), 52, "CreateAccount must be 52B");
                        assert_eq!(instruction.accounts.len(), 2);
                    }
                    1 => {
                        assert_eq!(instruction.data.len(), 36, "Assign must be 36B");
                        assert_eq!(instruction.accounts.len(), 1);
                    }
                    2 => {
                        assert_eq!(instruction.data.len(), 12, "Transfer must be 12B");
                        assert_eq!(instruction.accounts.len(), 2);
                    }
                    8 => {
                        assert_eq!(instruction.data.len(), 12, "Allocate must be 12B");
                        assert_eq!(instruction.accounts.len(), 1);
                    }
                    other => panic!("Unexpected SystemInstruction discriminant {}", other),
                }
            }
            CPI_LOG.lock().unwrap_or_else(|e| e.into_inner()).push((
                instruction.program_id,
                disc,
                signers_seeds.len(),
            ));
            Ok(())
        }
    }

    fn with_mock_clock(ts: i64) -> MutexGuard<'static, ()> {
        let guard = CLOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_syscall_stubs(Box::new(MockSyscallStubs {
            unix_timestamp: ts,
            fail_clock: false,
            program_id: TEST_PROGRAM_ID,
        }));
        guard
    }

    fn set_clock_ts(ts: i64) {
        set_syscall_stubs(Box::new(MockSyscallStubs {
            unix_timestamp: ts,
            fail_clock: false,
            program_id: TEST_PROGRAM_ID,
        }));
    }

    fn set_clock_failing() {
        set_syscall_stubs(Box::new(MockSyscallStubs {
            unix_timestamp: 0,
            fail_clock: true,
            program_id: TEST_PROGRAM_ID,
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

    fn make_spl_mint_bytes(decimals: u8, initialized: bool) -> Vec<u8> {
        let mut buf = vec![0u8; SPL_MINT_LEN];
        buf[44] = decimals;
        buf[45] = u8::from(initialized);
        buf
    }

    fn make_spl_token_acct_bytes(
        mint: &Pubkey,
        owner: &Pubkey,
        amount: u64,
        state: u8,
        delegate_opt: u32,
        close_auth_opt: u32,
    ) -> Vec<u8> {
        let mut buf = vec![0u8; SPL_TOKEN_ACCOUNT_LEN];
        buf[0..32].copy_from_slice(mint.as_ref());
        buf[32..64].copy_from_slice(owner.as_ref());
        write_u64(&mut buf, 64, amount);
        write_u32(&mut buf, 72, delegate_opt);
        buf[108] = state;
        write_u32(&mut buf, 129, close_auth_opt);
        buf
    }

    fn read_spl_balance(buf: &[u8]) -> u64 {
        read_u64(buf, 64)
    }

    fn build_ts_only_ix(tag: u8, valid_until_ts: i64) -> Vec<u8> {
        let mut out = Vec::with_capacity(9);
        out.push(tag);
        out.extend_from_slice(&valid_until_ts.to_le_bytes());
        out
    }

    fn build_propose_ix(
        valid_until_ts: i64,
        p: &PolicyParams,
        unpause_on_execute: u8,
        reserved: u16,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(76);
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
        out.extend_from_slice(&p.min_cp_prob_bps.to_le_bytes());
        out.extend_from_slice(&p.max_cp_age_secs.to_le_bytes());
        out.extend_from_slice(&reserved.to_le_bytes());
        assert_eq!(out.len(), 76);
        out
    }

    fn build_checkpoint_ix(
        valid_until_ts: i64,
        prob_7d_bps: u16,
        spread_bps: u16,
        basis_bps: i16,
        venue_mask: u16,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(17);
        out.push(IX_PUBLISH_REGIME_CHECKPOINT);
        out.extend_from_slice(&valid_until_ts.to_le_bytes());
        out.extend_from_slice(&prob_7d_bps.to_le_bytes());
        out.extend_from_slice(&spread_bps.to_le_bytes());
        out.extend_from_slice(&basis_bps.to_le_bytes());
        out.extend_from_slice(&venue_mask.to_le_bytes());
        assert_eq!(out.len(), 17);
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn build_intent_ix(
        valid_until_ts: i64,
        venue_bit: u16,
        spread_bps: u16,
        basis_bps: i16,
        drift_bps: u16,
        perp_lev_bps: u16,
        account_usd: u64,
        intent_mode: u8,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(28);
        out.push(IX_VALIDATE_EXECUTION_INTENT);
        out.extend_from_slice(&valid_until_ts.to_le_bytes());
        out.extend_from_slice(&venue_bit.to_le_bytes());
        out.extend_from_slice(&spread_bps.to_le_bytes());
        out.extend_from_slice(&basis_bps.to_le_bytes());
        out.extend_from_slice(&drift_bps.to_le_bytes());
        out.extend_from_slice(&perp_lev_bps.to_le_bytes());
        out.extend_from_slice(&account_usd.to_le_bytes());
        out.push(intent_mode);
        assert_eq!(out.len(), 28);
        out
    }

    fn build_propose_admin_transfer_ix(valid_until_ts: i64, new_admin: [u8; 32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(41);
        out.push(IX_PROPOSE_ADMIN_TRANSFER);
        out.extend_from_slice(&valid_until_ts.to_le_bytes());
        out.extend_from_slice(&new_admin);
        assert_eq!(out.len(), 41);
        out
    }

    fn build_u64_ix(tag: u8, valid_until_ts: i64, val: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(17);
        out.push(tag);
        out.extend_from_slice(&valid_until_ts.to_le_bytes());
        out.extend_from_slice(&val.to_le_bytes());
        assert_eq!(out.len(), 17);
        out
    }

    fn build_init_vault_ix(
        valid_until_ts: i64,
        max_allocation_raw: u64,
        yield_vesting_secs: u64,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(25);
        out.push(IX_INIT_VAULT);
        out.extend_from_slice(&valid_until_ts.to_le_bytes());
        out.extend_from_slice(&max_allocation_raw.to_le_bytes());
        out.extend_from_slice(&yield_vesting_secs.to_le_bytes());
        assert_eq!(out.len(), 25);
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn build_vault_allocate_ix(
        valid_until_ts: i64,
        amount: u64,
        venue_bit: u16,
        spread_bps: u16,
        basis_bps: i16,
        drift_bps: u16,
        perp_lev_bps: u16,
        account_usd: u64,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(35);
        out.push(IX_VAULT_ALLOCATE);
        out.extend_from_slice(&valid_until_ts.to_le_bytes());
        out.extend_from_slice(&amount.to_le_bytes());
        out.extend_from_slice(&venue_bit.to_le_bytes());
        out.extend_from_slice(&spread_bps.to_le_bytes());
        out.extend_from_slice(&basis_bps.to_le_bytes());
        out.extend_from_slice(&drift_bps.to_le_bytes());
        out.extend_from_slice(&perp_lev_bps.to_le_bytes());
        out.extend_from_slice(&account_usd.to_le_bytes());
        assert_eq!(out.len(), 35);
        out
    }

    fn build_create_market_ix(
        valid_until_ts: i64,
        market_id: u64,
        close_ts: i64,
        resolve_ts: i64,
        target_carry_bps: i64,
        question_hash: [u8; 32],
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(73);
        out.push(IX_CREATE_MARKET);
        out.extend_from_slice(&valid_until_ts.to_le_bytes());
        out.extend_from_slice(&market_id.to_le_bytes());
        out.extend_from_slice(&close_ts.to_le_bytes());
        out.extend_from_slice(&resolve_ts.to_le_bytes());
        out.extend_from_slice(&target_carry_bps.to_le_bytes());
        out.extend_from_slice(&question_hash);
        assert_eq!(out.len(), 73);
        out
    }

    fn build_place_bet_ix(valid_until_ts: i64, side: u8, amount: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(18);
        out.push(IX_PLACE_BET);
        out.extend_from_slice(&valid_until_ts.to_le_bytes());
        out.push(side);
        out.extend_from_slice(&amount.to_le_bytes());
        assert_eq!(out.len(), 18);
        out
    }

    fn build_resolve_market_ix(
        valid_until_ts: i64,
        outcome: u8,
        realized_carry_bps: i64,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(18);
        out.push(IX_RESOLVE_MARKET);
        out.extend_from_slice(&valid_until_ts.to_le_bytes());
        out.push(outcome);
        out.extend_from_slice(&realized_carry_bps.to_le_bytes());
        assert_eq!(out.len(), 18);
        out
    }

    struct Harness {
        program_id: Pubkey,
        admin: Pubkey,
        operator: Pubkey,
        pda: Pubkey,
        pda_lamports: u64,
        pda_data: Vec<u8>,
        sysvar_data: Vec<u8>,
    }

    impl Harness {
        fn new() -> Self {
            let program_id = Pubkey::new_from_array([9u8; 32]);
            let admin = Pubkey::new_from_array([1u8; 32]);
            let operator = Pubkey::new_from_array([2u8; 32]);
            let (pda, _) = derive_guardian_pda(&program_id, &admin);
            let sysvar_data =
                build_sysvar_ix_bytes(&[(&program_id, &[IX_VALIDATE_EXECUTION_INTENT])]);
            Self {
                program_id,
                admin,
                operator,
                pda,
                pda_lamports: 5_000_000,
                pda_data: vec![0u8; GUARDIAN_STATE_LEN],
                sysvar_data,
            }
        }

        fn init_default(&mut self) -> ProgramResult {
            let mut ix = vec![IX_INITIALIZE];
            ix.extend_from_slice(&self.operator.to_bytes());
            let mut admin_lam = 1_000_000;
            let mut admin_dat = Vec::new();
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

        fn publish_fresh_checkpoint(&mut self, now: i64) -> ProgramResult {
            let cp_ix = build_checkpoint_ix(now + 60, 7_250, 3, -4, ALLOWED_UNIVERSE_MASK);
            self.invoke_with_signer(
                &self.operator.clone(),
                true,
                &sysvar::instructions::ID,
                None,
                &cp_ix,
            )
        }

        fn invoke_with_signer(
            &mut self,
            signer_key: &Pubkey,
            is_signer: bool,
            sysvar_key: &Pubkey,
            sysvar_override: Option<Vec<u8>>,
            ix_data: &[u8],
        ) -> ProgramResult {
            let mut auth_lam = 1_000_000;
            let mut auth_dat = Vec::new();
            let mut pda_lam = self.pda_lamports;
            let mut sv_lam = 1;
            let mut sv_dat = sysvar_override.unwrap_or_else(|| self.sysvar_data.clone());
            let sys_owner = system_program::ID;
            let sv_owner = sysvar::ID;
            let accounts = [
                AccountInfo::new(
                    signer_key,
                    is_signer,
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

        fn invoke_as(
            &mut self,
            use_operator: bool,
            signer_flag: bool,
            sysvar_key: &Pubkey,
            sysvar_override: Option<Vec<u8>>,
            ix_data: &[u8],
        ) -> ProgramResult {
            let key = if use_operator {
                self.operator
            } else {
                self.admin
            };
            self.invoke_with_signer(&key, signer_flag, sysvar_key, sysvar_override, ix_data)
        }
    }

    // -----------------------------------------------------------------------
    // 1. Byte-Offset Non-Overlap & Alignment Proofs for ALL 5 Account Layouts
    // -----------------------------------------------------------------------
    fn assert_non_overlapping_ranges(total_len: usize, fields: &[(&str, usize, usize, usize)]) {
        let mut occupied = vec![false; total_len];
        for &(name, off, size, align) in fields {
            assert_eq!(
                off % align,
                0,
                "Field {} at offset {} violates {}-byte alignment",
                name,
                off,
                align
            );
            assert!(
                off + size <= total_len,
                "Field {} [{}..{}] exceeds account length {}",
                name,
                off,
                off + size,
                total_len
            );
            for (b, slot) in occupied.iter_mut().enumerate().skip(off).take(size) {
                assert!(!*slot, "Byte offset {} overlapped by field {}", b, name);
                *slot = true;
            }
        }
    }

    #[test]
    fn test_all_account_layouts_zero_overlap_and_exact_alignment() {
        // GuardianState (BGG2, 320B)
        assert_non_overlapping_ranges(
            GUARDIAN_STATE_LEN,
            &[
                ("magic", OFF_MAGIC, 4, 1),
                ("version", OFF_VERSION, 1, 1),
                ("bump", OFF_BUMP, 1, 1),
                ("paused", OFF_PAUSED, 1, 1),
                ("has_pending", OFF_HAS_PENDING, 1, 1),
                ("admin", OFF_ADMIN, 32, 1),
                ("operator", OFF_OPERATOR, 32, 1),
                ("max_spread_bps", OFF_MAX_SPREAD_BPS, 2, 2),
                ("max_abs_basis_bps", OFF_MAX_ABS_BASIS_BPS, 2, 2),
                ("max_drift_bps", OFF_MAX_DRIFT_BPS, 2, 2),
                ("max_lev_bps", OFF_MAX_LEV_BPS, 2, 2),
                ("min_account_usd", OFF_MIN_ACCOUNT_USD, 8, 8),
                ("allowed_venues", OFF_ALLOWED_VENUES, 2, 2),
                ("min_cp_prob_bps", OFF_MIN_CP_PROB_BPS, 2, 2),
                ("max_cp_age_secs", OFF_MAX_CP_AGE_SECS, 4, 4),
                ("timelock_secs", OFF_TIMELOCK_SECS, 8, 8),
                ("policy_nonce", OFF_POLICY_NONCE, 4, 4),
                ("pending_eta", OFF_PENDING_ETA, 8, 8),
                ("pending_operator", OFF_PENDING_OPERATOR, 32, 1),
                ("pending_spread", OFF_PENDING_SPREAD, 2, 2),
                ("pending_basis", OFF_PENDING_BASIS, 2, 2),
                ("pending_drift", OFF_PENDING_DRIFT, 2, 2),
                ("pending_lev", OFF_PENDING_LEV, 2, 2),
                ("pending_min_usd", OFF_PENDING_MIN_USD, 8, 8),
                ("pending_venues", OFF_PENDING_VENUES, 2, 2),
                ("pending_unpause", OFF_PENDING_UNPAUSE, 1, 1),
                ("pending_min_cp_prob_bps", OFF_PENDING_MIN_CP_PROB_BPS, 2, 2),
                ("pending_max_cp_age_secs", OFF_PENDING_MAX_CP_AGE_SECS, 4, 4),
                ("pending_timelock", OFF_PENDING_TIMELOCK, 8, 8),
                ("cp_ts", OFF_CP_TS, 8, 8),
                ("cp_prob_bps", OFF_CP_PROB_BPS, 2, 2),
                ("cp_spread_bps", OFF_CP_SPREAD_BPS, 2, 2),
                ("cp_basis_bps", OFF_CP_BASIS_BPS, 2, 2),
                ("cp_venue_mask", OFF_CP_VENUE_MASK, 2, 2),
                ("cp_count", OFF_CP_COUNT, 4, 4),
                ("last_intent_ts", OFF_LAST_INTENT_TS, 8, 8),
                ("validated_intents", OFF_VALIDATED_INTENTS, 8, 8),
                ("reduce_only_intents", OFF_REDUCE_ONLY_INTENTS, 8, 8),
                ("pause_count", OFF_PAUSE_COUNT, 4, 4),
                ("op_revoke_count", OFF_OP_REVOKE_COUNT, 4, 4),
                ("pending_admin", OFF_PENDING_ADMIN, 32, 1),
                ("pending_admin_eta", OFF_PENDING_ADMIN_ETA, 8, 8),
                ("pda_seed_key", OFF_PDA_SEED_KEY, 32, 1),
            ],
        );

        // BasisGuardVault (BGV2, 224B)
        assert_non_overlapping_ranges(
            VAULT_STATE_LEN,
            &[
                ("magic", V_OFF_MAGIC, 4, 1),
                ("version", V_OFF_VERSION, 1, 1),
                ("bump", V_OFF_BUMP, 1, 1),
                ("decimals", V_OFF_DECIMALS, 1, 1),
                ("guardian", V_OFF_GUARDIAN, 32, 1),
                ("mint", V_OFF_MINT, 32, 1),
                ("token_account", V_OFF_TOKEN_ACCOUNT, 32, 1),
                ("allowed_venue_dest", V_OFF_ALLOWED_VENUE_DEST, 32, 1),
                ("max_allocation_raw", V_OFF_MAX_ALLOCATION_RAW, 8, 8),
                ("total_shares", V_OFF_TOTAL_SHARES, 8, 8),
                ("allocated_raw", V_OFF_ALLOCATED_RAW, 8, 8),
                ("realized_yield_raw", V_OFF_REALIZED_YIELD_RAW, 8, 8),
                ("deposit_count", V_OFF_DEPOSIT_COUNT, 8, 8),
                ("allocate_count", V_OFF_ALLOCATE_COUNT, 8, 8),
                ("withdraw_count", V_OFF_WITHDRAW_COUNT, 8, 8),
                ("managed_liquid_raw", V_OFF_MANAGED_LIQUID_RAW, 8, 8),
                ("locked_yield_raw", V_OFF_LOCKED_YIELD_RAW, 8, 8),
                ("yield_lock_ts", V_OFF_YIELD_LOCK_TS, 8, 8),
                ("yield_vesting_secs", V_OFF_YIELD_VESTING_SECS, 8, 8),
            ],
        );

        // VaultReceipt (BGR2, 80B)
        assert_non_overlapping_ranges(
            RECEIPT_STATE_LEN,
            &[
                ("magic", R_OFF_MAGIC, 4, 1),
                ("version", R_OFF_VERSION, 1, 1),
                ("bump", R_OFF_BUMP, 1, 1),
                ("vault", R_OFF_VAULT, 32, 1),
                ("depositor", R_OFF_DEPOSITOR, 32, 1),
                ("shares", R_OFF_SHARES, 8, 8),
            ],
        );

        // BasisMarket (BGM2, 224B)
        assert_non_overlapping_ranges(
            MARKET_STATE_LEN,
            &[
                ("magic", M_OFF_MAGIC, 4, 1),
                ("version", M_OFF_VERSION, 1, 1),
                ("bump", M_OFF_BUMP, 1, 1),
                ("decimals", M_OFF_DECIMALS, 1, 1),
                ("outcome", M_OFF_OUTCOME, 1, 1),
                ("guardian", M_OFF_GUARDIAN, 32, 1),
                ("mint", M_OFF_MINT, 32, 1),
                ("escrow_token_account", M_OFF_ESCROW_TOKEN_ACCOUNT, 32, 1),
                ("market_id", M_OFF_MARKET_ID, 8, 8),
                ("close_ts", M_OFF_CLOSE_TS, 8, 8),
                ("resolve_ts", M_OFF_RESOLVE_TS, 8, 8),
                ("yes_pool", M_OFF_YES_POOL, 8, 8),
                ("no_pool", M_OFF_NO_POOL, 8, 8),
                ("claimed_raw", M_OFF_CLAIMED_RAW, 8, 8),
                ("target_carry_bps", M_OFF_TARGET_CARRY_BPS, 8, 8),
                ("realized_carry_bps", M_OFF_REALIZED_CARRY_BPS, 8, 8),
                ("resolved_at_ts", M_OFF_RESOLVED_AT_TS, 8, 8),
                ("bet_count", M_OFF_BET_COUNT, 8, 8),
                ("claim_count", M_OFF_CLAIM_COUNT, 8, 8),
                ("question_hash", M_OFF_QUESTION_HASH, 32, 1),
            ],
        );

        // MarketPosition (BGP2, 96B)
        assert_non_overlapping_ranges(
            POSITION_STATE_LEN,
            &[
                ("magic", P_OFF_MAGIC, 4, 1),
                ("version", P_OFF_VERSION, 1, 1),
                ("bump", P_OFF_BUMP, 1, 1),
                ("claimed", P_OFF_CLAIMED, 1, 1),
                ("market", P_OFF_MARKET, 32, 1),
                ("bettor", P_OFF_BETTOR, 32, 1),
                ("yes_stake", P_OFF_YES_STAKE, 8, 8),
                ("no_stake", P_OFF_NO_STAKE, 8, 8),
                ("claimed_amount", P_OFF_CLAIMED_AMOUNT, 8, 8),
            ],
        );
    }

    // -----------------------------------------------------------------------
    // 2. Zero-Copy `Sysvar1nstructions` Parser: 32 x 1,200B (>32 KiB) & Corruption
    // -----------------------------------------------------------------------
    #[test]
    fn test_zero_copy_sysvar_32x1200b_over_32kib_and_adversarial_corruption() {
        let pid = Pubkey::new_from_array([9u8; 32]);
        let payload_1200 = vec![0x42u8; 1_200];

        // 1. 32 instructions x 1,200B = 39,620B (> 32 KiB Solana bump heap!) -> PASS with 0 heap allocs!
        let mut big_ixs: Vec<(&Pubkey, &[u8])> = Vec::with_capacity(32);
        for _ in 0..32 {
            big_ixs.push((&pid, &payload_1200));
        }
        let mut big_buf = build_sysvar_ix_bytes(&big_ixs);
        assert_eq!(big_buf.len(), 39_620);
        assert!(big_buf.len() > 32_768);
        {
            let mut lam = 1;
            let owner = sysvar::ID;
            let info = AccountInfo::new(
                &sysvar::instructions::ID,
                false,
                false,
                &mut lam,
                &mut big_buf,
                &owner,
                false,
                0,
            );
            reject_durable_nonce(&info).unwrap();
        }

        // 2. 32 x 1,200B with AdvanceNonceAccount buried at ix[31] -> ERR_DURABLE_NONCE_FORBIDDEN (6003)
        let mut big_nonce_payload = vec![0u8; 1_200];
        big_nonce_payload[0..4].copy_from_slice(&SYSTEM_ADVANCE_NONCE_DISC);
        let mut big_ixs_nonce = big_ixs.clone();
        big_ixs_nonce[31] = (&system_program::ID, &big_nonce_payload);
        let mut big_nonce_buf = build_sysvar_ix_bytes(&big_ixs_nonce);
        assert_eq!(big_nonce_buf.len(), 39_620);
        {
            let mut lam = 1;
            let owner = sysvar::ID;
            let info = AccountInfo::new(
                &sysvar::instructions::ID,
                false,
                false,
                &mut lam,
                &mut big_nonce_buf,
                &owner,
                false,
                0,
            );
            assert_eq!(
                reject_durable_nonce(&info),
                Err(ProgramError::Custom(ERR_DURABLE_NONCE_FORBIDDEN))
            );
        }

        // 3. Instructions with populated account metas parse cleanly
        let acct_a = Pubkey::new_from_array([0x11u8; 32]);
        let acct_b = Pubkey::new_from_array([0x22u8; 32]);
        let make_metas = || {
            vec![
                BorrowedAccountMeta {
                    pubkey: &acct_a,
                    is_signer: true,
                    is_writable: true,
                },
                BorrowedAccountMeta {
                    pubkey: &acct_b,
                    is_signer: false,
                    is_writable: false,
                },
            ]
        };
        let mut with_metas = construct_instructions_data(&[
            BorrowedInstruction {
                program_id: &pid,
                accounts: make_metas(),
                data: &[1, 2, 3],
            },
            BorrowedInstruction {
                program_id: &pid,
                accounts: make_metas(),
                data: &[4, 5, 6, 7],
            },
        ]);
        {
            let mut lam = 1;
            let owner = sysvar::ID;
            let info = AccountInfo::new(
                &sysvar::instructions::ID,
                false,
                false,
                &mut lam,
                &mut with_metas,
                &owner,
                false,
                0,
            );
            reject_durable_nonce(&info).unwrap();
        }

        // 4. Overlapping offset attack (offset[1] points back into ix[0]) -> 6002
        let base_two = build_sysvar_ix_bytes(&[(&pid, &[1, 2, 3, 4]), (&pid, &[5, 6, 7, 8])]);
        {
            let mut overlap = base_two.clone();
            let off0 = read_u16(&overlap, 2);
            write_u16(&mut overlap, 4, off0); // alias offset[1] == offset[0]!
            let mut lam = 1;
            let owner = sysvar::ID;
            let info = AccountInfo::new(
                &sysvar::instructions::ID,
                false,
                false,
                &mut lam,
                &mut overlap,
                &owner,
                false,
                0,
            );
            assert_eq!(
                reject_durable_nonce(&info),
                Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))
            );
        }

        // 5. Gap offset attack (offset[0] shifted forward by 1 byte) -> 6002
        {
            let mut gap = base_two.clone();
            let off0 = read_u16(&gap, 2);
            write_u16(&mut gap, 2, off0 + 1);
            let mut lam = 1;
            let owner = sysvar::ID;
            let info = AccountInfo::new(
                &sysvar::instructions::ID,
                false,
                false,
                &mut lam,
                &mut gap,
                &owner,
                false,
                0,
            );
            assert_eq!(
                reject_durable_nonce(&info),
                Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))
            );
        }

        // 6. Truncated instruction data (cut 3 bytes off body) -> 6002
        {
            let mut trunc = base_two[..base_two.len() - 3].to_vec();
            let mut lam = 1;
            let owner = sysvar::ID;
            let info = AccountInfo::new(
                &sysvar::instructions::ID,
                false,
                false,
                &mut lam,
                &mut trunc,
                &owner,
                false,
                0,
            );
            assert_eq!(
                reject_durable_nonce(&info),
                Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))
            );
        }

        // 7. Trailing garbage bytes inserted before trailing cur_idx -> 6002
        {
            let mut garbage = base_two[..base_two.len() - 2].to_vec();
            garbage.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]); // 4 trailing garbage bytes
            garbage.extend_from_slice(&0u16.to_le_bytes()); // cur_idx = 0
            let mut lam = 1;
            let owner = sysvar::ID;
            let info = AccountInfo::new(
                &sysvar::instructions::ID,
                false,
                false,
                &mut lam,
                &mut garbage,
                &owner,
                false,
                0,
            );
            assert_eq!(
                reject_durable_nonce(&info),
                Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))
            );
        }

        // 8. Out-of-range cur_idx == num_ix -> 6002
        {
            let mut bad_cur = base_two.clone();
            let tail = bad_cur.len() - 2;
            write_u16(&mut bad_cur, tail, 2); // num_ix == 2, cur_idx == 2 invalid!
            let mut lam = 1;
            let owner = sysvar::ID;
            let info = AccountInfo::new(
                &sysvar::instructions::ID,
                false,
                false,
                &mut lam,
                &mut bad_cur,
                &owner,
                false,
                0,
            );
            assert_eq!(
                reject_durable_nonce(&info),
                Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))
            );
        }

        // 9. Wrong pubkey, wrong owner, short buffers (<6B), num_ix=0 -> 6002
        for (key, owner, mut buf) in [
            (Pubkey::new_from_array([0xAA; 32]), sysvar::ID, base_two.clone()),
            (sysvar::instructions::ID, system_program::ID, base_two.clone()),
            (sysvar::instructions::ID, sysvar::ID, vec![0u8; 2]),
            (sysvar::instructions::ID, sysvar::ID, vec![0u8; 4]),
            (sysvar::instructions::ID, sysvar::ID, vec![0u8; 6]),
        ] {
            let mut lam = 1;
            let info = AccountInfo::new(&key, false, false, &mut lam, &mut buf, &owner, false, 0);
            assert_eq!(
                reject_durable_nonce(&info),
                Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))
            );
        }
    }

    // -----------------------------------------------------------------------
    // 3. Guardian Init, Shared `validate_open_gate`, Checkpoint Binding & `REDUCE_ONLY`
    // -----------------------------------------------------------------------
    #[test]
    fn test_guardian_init_checkpoint_binding_and_open_vs_reduce_only() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();

        // Zero admin pubkey rejected with ERR_INVALID_ADMIN (6000)
        {
            let zero_admin = Pubkey::new_from_array([0u8; 32]);
            let (z_pda, _) = derive_guardian_pda(&h.program_id, &zero_admin);
            let mut a_lam = 1;
            let mut a_dat = Vec::new();
            let mut p_lam = 1;
            let mut p_dat = vec![0u8; GUARDIAN_STATE_LEN];
            let sys_owner = system_program::ID;
            let accts = [
                AccountInfo::new(&zero_admin, true, false, &mut a_lam, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&z_pda, false, true, &mut p_lam, &mut p_dat, &h.program_id, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &[IX_INITIALIZE]),
                Err(ProgramError::Custom(ERR_INVALID_ADMIN))
            );
        }

        // Non-canonical PDA -> ERR_INVALID_PDA (6001)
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

        // Zero operator -> ERR_INVALID_OPERATOR (6020)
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
        assert_eq!(&h.pda_data[0..4], GUARDIAN_MAGIC);
        assert_eq!(h.pda_data[OFF_VERSION], STATE_VERSION);
        assert_eq!(read_u16(&h.pda_data, OFF_MIN_CP_PROB_BPS), DEFAULT_MIN_CP_PROB_BPS);
        assert_eq!(read_u32(&h.pda_data, OFF_MAX_CP_AGE_SECS), DEFAULT_MAX_CP_AGE_SECS);
        assert_eq!(
            &h.pda_data[OFF_PDA_SEED_KEY..OFF_PDA_SEED_KEY + 32],
            h.admin.as_ref()
        );
        assert_eq!(h.init_default(), Err(ProgramError::AccountAlreadyInitialized));

        // 1. BEFORE any checkpoint exists: Drift/Jupiter MUST STILL fire 6012 (NOT 6021)!
        for toxic in [VENUE_LEGACY_DRIFT, VENUE_VELOCITY, VENUE_JUPITER_PERPS, 1u16 << 11] {
            let tox_ix = build_intent_ix(now + 60, toxic, 2, 0, 10_000, 23_000, 10_000, INTENT_MODE_OPEN);
            assert_eq!(
                h.invoke_as(true, true, &sysvar::instructions::ID, None, &tox_ix),
                Err(ProgramError::Custom(ERR_VENUE_HARD_BLOCKED))
            );
        }

        // 2. Valid venue with NO checkpoint yet -> ERR_CHECKPOINT_MISSING (6021)
        let ok_pac = build_intent_ix(now + 60, VENUE_PACIFICA, 5, -4, 10_200, 23_300, 10_000, INTENT_MODE_OPEN);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &ok_pac),
            Err(ProgramError::Custom(ERR_CHECKPOINT_MISSING))
        );

        // 3. Publish checkpoint covering ONLY Pacifica with prob=4999 (< 5000 min) -> 6023
        let low_prob_cp = build_checkpoint_ix(now + 60, 4_999, 3, -4, VENUE_PACIFICA);
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &low_prob_cp).unwrap();
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &ok_pac),
            Err(ProgramError::Custom(ERR_REGIME_PROB_BELOW_MIN))
        );

        // 4. Publish checkpoint covering ONLY Pacifica with prob=7250 -> HL fails 6024, PAC passes!
        let pac_only_cp = build_checkpoint_ix(now + 60, 7_250, 3, -4, VENUE_PACIFICA);
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &pac_only_cp).unwrap();
        let ok_hl = build_intent_ix(now + 60, VENUE_HYPERLIQUID, 3, -4, 10_200, 23_300, 10_000, INTENT_MODE_OPEN);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &ok_hl),
            Err(ProgramError::Custom(ERR_VENUE_NOT_IN_CHECKPOINT))
        );
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &ok_pac).unwrap();
        assert_eq!(read_u64(&h.pda_data, OFF_VALIDATED_INTENTS), 1);

        // 5. Worst-of-intent-and-checkpoint spread/basis: checkpoint has spread=20 (> 15) even when intent claims 2 -> 6014!
        let wide_cp = build_checkpoint_ix(now + 60, 7_250, 20, -4, ALLOWED_UNIVERSE_MASK);
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &wide_cp).unwrap();
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &ok_pac),
            Err(ProgramError::Custom(ERR_SPREAD_EXCEEDS_CAP))
        );
        // Checkpoint has basis=-30 (> 25) even when intent claims 0 -> 6015!
        let wide_basis_cp = build_checkpoint_ix(now + 60, 7_250, 3, -30, ALLOWED_UNIVERSE_MASK);
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &wide_basis_cp).unwrap();
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &ok_pac),
            Err(ProgramError::Custom(ERR_BASIS_EXCEEDS_CAP))
        );

        // 6. Fresh healthy checkpoint -> exact staleness boundary + stale failure (6022) + Drift STILL 6012 when stale!
        h.publish_fresh_checkpoint(now).unwrap();
        set_clock_ts(now + 3_600); // exact max_cp_age_secs boundary -> PASS!
        let boundary_ok = build_intent_ix(now + 3_660, VENUE_PACIFICA, 15, -25, 11_000, 35_000, 2_000, INTENT_MODE_OPEN);
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &boundary_ok).unwrap();

        set_clock_ts(now + 3_601); // 1 second stale!
        let stale_open = build_intent_ix(now + 3_661, VENUE_PACIFICA, 3, 0, 10_200, 23_000, 10_000, INTENT_MODE_OPEN);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &stale_open),
            Err(ProgramError::Custom(ERR_CHECKPOINT_STALE))
        );
        // Drift while checkpoint is stale STILL returns 6012!
        let stale_drift = build_intent_ix(now + 3_661, VENUE_LEGACY_DRIFT, 3, 0, 10_200, 23_000, 10_000, INTENT_MODE_OPEN);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &stale_drift),
            Err(ProgramError::Custom(ERR_VENUE_HARD_BLOCKED))
        );

        // 7. Pause -> OPEN fails (6007), REDUCE_ONLY PASSES even paused + stale + extreme vacuum/basis/lev/dust!
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_EMERGENCY_PAUSE, now + 3_661)).unwrap();
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &stale_open),
            Err(ProgramError::Custom(ERR_GUARDIAN_PAUSED))
        );
        let ro_unwind = build_intent_ix(now + 3_661, VENUE_PACIFICA, 1034, i16::MIN, 60_000, 60_000, 1, INTENT_MODE_REDUCE_ONLY);
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &ro_unwind).unwrap();
        assert_eq!(read_u64(&h.pda_data, OFF_REDUCE_ONLY_INTENTS), 1);
        assert_eq!(read_u64(&h.pda_data, OFF_VALIDATED_INTENTS), 2);

        // REDUCE_ONLY still rejects Drift (6012), multi-bit mask (6013), durable nonce (6003), rollback (6019), invalid mode (2)!
        let ro_drift = build_intent_ix(now + 3_661, VENUE_JUPITER_PERPS, 5, 0, 10_000, 20_000, 10_000, INTENT_MODE_REDUCE_ONLY);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &ro_drift),
            Err(ProgramError::Custom(ERR_VENUE_HARD_BLOCKED))
        );
        let ro_multi = build_intent_ix(now + 3_661, ALLOWED_UNIVERSE_MASK, 5, 0, 10_000, 20_000, 10_000, INTENT_MODE_REDUCE_ONLY);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &ro_multi),
            Err(ProgramError::Custom(ERR_VENUE_NOT_ALLOWED))
        );
        let ro_bad_mode = build_intent_ix(now + 3_661, VENUE_PACIFICA, 5, 0, 10_000, 20_000, 10_000, 2);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &ro_bad_mode),
            Err(ProgramError::InvalidInstructionData)
        );
        let adv_sv = build_sysvar_ix_bytes(&[
            (&system_program::ID, &SYSTEM_ADVANCE_NONCE_DISC),
            (&h.program_id, &ro_unwind),
        ]);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, Some(adv_sv), &ro_unwind),
            Err(ProgramError::Custom(ERR_DURABLE_NONCE_FORBIDDEN))
        );
        // Clock rollback on REDUCE_ONLY -> 6019
        set_clock_ts(now + 3_500);
        let ro_rollback = build_intent_ix(now + 3_560, VENUE_PACIFICA, 5, 0, 10_000, 20_000, 10_000, INTENT_MODE_REDUCE_ONLY);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &ro_rollback),
            Err(ProgramError::Custom(ERR_CLOCK_ROLLBACK))
        );

        // Clock <= 0 -> ERR_INVALID_CLOCK (6004); clock unavailable -> err; deadline out of bounds -> 6005
        set_clock_ts(0);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_EMERGENCY_PAUSE, 60)),
            Err(ProgramError::Custom(ERR_INVALID_CLOCK))
        );
        set_clock_ts(now + 4_000);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_EMERGENCY_PAUSE, now + 4_301)),
            Err(ProgramError::Custom(ERR_DEADLINE_OUT_OF_BOUNDS))
        );
        set_clock_failing();
        assert!(h
            .invoke_as(true, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_EMERGENCY_PAUSE, now + 4_060))
            .is_err());
    }

    // -----------------------------------------------------------------------
    // 4. Constitutional Policy Bounds, `0x07 RevokeOperator`, and 2-Step Admin Rotation
    // -----------------------------------------------------------------------
    #[test]
    fn test_constitutional_bounds_revoke_operator_and_2step_admin_transfer_pda_survival() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();

        let base = PolicyParams {
            operator: h.operator.to_bytes(),
            max_spread_bps: 15,
            max_abs_basis_bps: 25,
            max_notional_drift_bps: 11_000,
            max_perp_leverage_bps: 35_000,
            min_account_usd: 2_000,
            allowed_venue_mask: ALLOWED_UNIVERSE_MASK,
            min_cp_prob_bps: 5_000,
            max_cp_age_secs: 3_600,
            timelock_secs: DEFAULT_TIMELOCK_SECS,
        };
        assert!(base.validate().is_ok());

        // Every constitutional lower & upper bound enforced (`6008`)
        let bad_cases = [
            PolicyParams { max_spread_bps: 4, ..base },
            PolicyParams { max_spread_bps: 51, ..base },
            PolicyParams { max_abs_basis_bps: 4, ..base },
            PolicyParams { max_abs_basis_bps: 101, ..base },
            PolicyParams { max_notional_drift_bps: 10_199, ..base },
            PolicyParams { max_notional_drift_bps: 12_001, ..base },
            PolicyParams { max_perp_leverage_bps: 19_999, ..base },
            PolicyParams { max_perp_leverage_bps: 50_001, ..base },
            PolicyParams { min_account_usd: 1_999, ..base },
            PolicyParams { min_account_usd: 1_000_001, ..base },
            PolicyParams { min_cp_prob_bps: 2_999, ..base },
            PolicyParams { min_cp_prob_bps: 9_001, ..base },
            PolicyParams { max_cp_age_secs: 59, ..base },
            PolicyParams { max_cp_age_secs: 86_401, ..base },
            PolicyParams { timelock_secs: 86_399, ..base },
            PolicyParams { timelock_secs: 604_801, ..base },
        ];
        for p in bad_cases {
            assert_eq!(p.validate(), Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS)));
        }
        // Extreme valid min & max bounds PASS!
        let min_ok = PolicyParams {
            max_spread_bps: 5,
            max_abs_basis_bps: 5,
            max_notional_drift_bps: 10_200,
            max_perp_leverage_bps: 20_000,
            min_account_usd: 2_000,
            min_cp_prob_bps: 3_000,
            max_cp_age_secs: 60,
            timelock_secs: 86_400,
            ..base
        };
        let max_ok = PolicyParams {
            max_spread_bps: 50,
            max_abs_basis_bps: 100,
            max_notional_drift_bps: 12_000,
            max_perp_leverage_bps: 50_000,
            min_account_usd: 1_000_000,
            min_cp_prob_bps: 9_000,
            max_cp_age_secs: 86_400,
            timelock_secs: 604_800,
            ..base
        };
        assert!(min_ok.validate().is_ok());
        assert!(max_ok.validate().is_ok());

        // Non-zero reserved byte in 0x01 rejected
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_propose_ix(now + 60, &base, 0, 1)),
            Err(ProgramError::InvalidInstructionData)
        );

        // 1. Propose policy keeping current operator `h.operator`, pause, then RevokeOperator (0s timelock!)
        h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_propose_ix(now + 60, &base, 1, 0)).unwrap();
        assert_eq!(h.pda_data[OFF_HAS_PENDING], 1);
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_EMERGENCY_PAUSE, now + 60)).unwrap();
        assert_eq!(h.pda_data[OFF_PAUSED], 1);
        assert_eq!(h.pda_data[OFF_PENDING_UNPAUSE], 0); // disarmed by pause!

        // Operator cannot revoke itself
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_REVOKE_OPERATOR, now + 60)),
            Err(ProgramError::Custom(ERR_UNAUTHORIZED))
        );

        // Admin revokes operator while paused -> clears operator AND clears matching pending proposal!
        h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_REVOKE_OPERATOR, now + 60)).unwrap();
        assert_eq!(&h.pda_data[OFF_OPERATOR..OFF_OPERATOR + 32], &[0u8; 32]);
        assert_eq!(h.pda_data[OFF_HAS_PENDING], 0, "Matching pending proposal must be cleared!");
        assert_eq!(read_u32(&h.pda_data, OFF_OP_REVOKE_COUNT), 1);

        // Revoked operator IMMEDIATELY locked out of Pause, Checkpoint, and REDUCE_ONLY!
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_EMERGENCY_PAUSE, now + 60)),
            Err(ProgramError::Custom(ERR_UNAUTHORIZED))
        );
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &build_checkpoint_ix(now + 60, 7_000, 3, 0, 3)),
            Err(ProgramError::Custom(ERR_UNAUTHORIZED))
        );
        assert_eq!(
            h.invoke_as(
                true,
                true,
                &sysvar::instructions::ID,
                None,
                &build_intent_ix(now + 60, VENUE_PACIFICA, 3, 0, 10_200, 23_000, 10_000, INTENT_MODE_REDUCE_ONLY)
            ),
            Err(ProgramError::Custom(ERR_UNAUTHORIZED))
        );
        // Zero-key spoof cannot match revoked [0; 32] operator!
        let zero_key = Pubkey::new_from_array([0u8; 32]);
        assert_eq!(
            h.invoke_with_signer(
                &zero_key,
                true,
                &sysvar::instructions::ID,
                None,
                &build_ts_only_ix(IX_EMERGENCY_PAUSE, now + 60)
            ),
            Err(ProgramError::Custom(ERR_UNAUTHORIZED))
        );

        // 2. 2-step Timelocked Admin Transfer (works while paused!) + PDA seed survival
        let new_admin = Pubkey::new_from_array([0x77u8; 32]);
        let admin_3 = Pubkey::new_from_array([0x88u8; 32]);
        // Invalid new_admin ([0;32] or same as current admin) -> ERR_INVALID_ADMIN (6000)
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_propose_admin_transfer_ix(now + 60, [0u8; 32])),
            Err(ProgramError::Custom(ERR_INVALID_ADMIN))
        );
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_propose_admin_transfer_ix(now + 60, h.admin.to_bytes())),
            Err(ProgramError::Custom(ERR_INVALID_ADMIN))
        );
        // Accept/Cancel with no pending transfer -> 6010
        assert_eq!(
            h.invoke_with_signer(&new_admin, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_ACCEPT_ADMIN_TRANSFER, now + 60)),
            Err(ProgramError::Custom(ERR_NO_PENDING_PROPOSAL))
        );
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_CANCEL_ADMIN_TRANSFER, now + 60)),
            Err(ProgramError::Custom(ERR_NO_PENDING_PROPOSAL))
        );

        // Propose -> duplicate rejected (6009) -> Cancel -> Re-propose
        h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_propose_admin_transfer_ix(now + 60, new_admin.to_bytes())).unwrap();
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_propose_admin_transfer_ix(now + 60, admin_3.to_bytes())),
            Err(ProgramError::Custom(ERR_PROPOSAL_ALREADY_PENDING))
        );
        h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_CANCEL_ADMIN_TRANSFER, now + 60)).unwrap();
        assert_eq!(&h.pda_data[OFF_PENDING_ADMIN..OFF_PENDING_ADMIN + 32], &[0u8; 32]);

        h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_propose_admin_transfer_ix(now + 60, new_admin.to_bytes())).unwrap();
        let eta = read_i64(&h.pda_data, OFF_PENDING_ADMIN_ETA);
        assert_eq!(eta, now + DEFAULT_TIMELOCK_SECS);

        // Premature accept by new_admin -> ERR_TIMELOCK_NOT_MATURED (6011)
        set_clock_ts(eta - 1);
        assert_eq!(
            h.invoke_with_signer(&new_admin, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_ACCEPT_ADMIN_TRANSFER, eta + 30)),
            Err(ProgramError::Custom(ERR_TIMELOCK_NOT_MATURED))
        );

        // At eta, wrong signer (old admin) gets 6006; pending_admin succeeds even while paused!
        set_clock_ts(eta);
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_ACCEPT_ADMIN_TRANSFER, eta + 60)),
            Err(ProgramError::Custom(ERR_UNAUTHORIZED))
        );
        h.invoke_with_signer(&new_admin, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_ACCEPT_ADMIN_TRANSFER, eta + 60)).unwrap();
        assert_eq!(&h.pda_data[OFF_ADMIN..OFF_ADMIN + 32], new_admin.as_ref());
        // Immutable pda_seed_key STILL holds original admin so PDA never bricks!
        assert_eq!(&h.pda_data[OFF_PDA_SEED_KEY..OFF_PDA_SEED_KEY + 32], h.admin.as_ref());

        // Old admin immediately loses authority; new_admin can propose + execute policy + unpause!
        let new_op = Pubkey::new_from_array([0x33u8; 32]);
        let next_policy = PolicyParams {
            operator: new_op.to_bytes(),
            min_cp_prob_bps: 6_000,
            max_cp_age_secs: 1_800,
            timelock_secs: 86_400,
            ..base
        };
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_propose_ix(eta + 60, &next_policy, 1, 0)),
            Err(ProgramError::Custom(ERR_UNAUTHORIZED))
        );
        h.invoke_with_signer(&new_admin, true, &sysvar::instructions::ID, None, &build_propose_ix(eta + 60, &next_policy, 1, 0)).unwrap();
        let policy_eta = read_i64(&h.pda_data, OFF_PENDING_ETA);
        set_clock_ts(policy_eta);
        h.invoke_with_signer(&new_admin, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_EXECUTE_POLICY_CHANGE, policy_eta + 60)).unwrap();
        assert_eq!(h.pda_data[OFF_PAUSED], 0);
        assert_eq!(read_u16(&h.pda_data, OFF_MIN_CP_PROB_BPS), 6_000);
        assert_eq!(read_u32(&h.pda_data, OFF_MAX_CP_AGE_SECS), 1_800);
        assert_eq!(read_u32(&h.pda_data, OFF_POLICY_NONCE), 1);

        // Chained 2nd admin transfer (new_admin -> admin_3) ALSO preserves original pda_seed_key!
        h.invoke_with_signer(&new_admin, true, &sysvar::instructions::ID, None, &build_propose_admin_transfer_ix(policy_eta + 60, admin_3.to_bytes())).unwrap();
        let eta2 = read_i64(&h.pda_data, OFF_PENDING_ADMIN_ETA);
        assert_eq!(eta2, policy_eta + 86_400); // uses updated 24h timelock!
        set_clock_ts(eta2);
        h.invoke_with_signer(&admin_3, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_ACCEPT_ADMIN_TRANSFER, eta2 + 60)).unwrap();
        assert_eq!(&h.pda_data[OFF_ADMIN..OFF_ADMIN + 32], admin_3.as_ref());
        assert_eq!(&h.pda_data[OFF_PDA_SEED_KEY..OFF_PDA_SEED_KEY + 32], h.admin.as_ref());
    }

    // -----------------------------------------------------------------------
    // 5. Custodial SPL Vault (`0x10..=0x14`): ERC-4626, Open Gate, Illiquidity & Yield
    // -----------------------------------------------------------------------
    #[test]
    fn test_custodial_spl_vault_erc4626_open_gate_illiquidity_self_transfer_and_yield() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();
        h.publish_fresh_checkpoint(now).unwrap();

        let mint = Pubkey::new_from_array([0xA0u8; 32]);
        let (vault_pda, _) = derive_vault_pda(&h.program_id, &h.pda, &mint);
        let vault_tok = Pubkey::new_from_array([0xA1u8; 32]);
        let venue_dest = Pubkey::new_from_array([0xA2u8; 32]);
        let bad_dest = Pubkey::new_from_array([0xA3u8; 32]);
        let alice = Pubkey::new_from_array([0xB1u8; 32]);
        let alice_tok = Pubkey::new_from_array([0xB2u8; 32]);
        let bob = Pubkey::new_from_array([0xB3u8; 32]);
        let bob_tok = Pubkey::new_from_array([0xB4u8; 32]);
        let (alice_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_pda, &alice);
        let (bob_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_pda, &bob);

        let mut mint_dat = make_spl_mint_bytes(6, true);
        let mut vault_dat = vec![0u8; VAULT_STATE_LEN];
        let mut vault_tok_dat = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 0, 0);
        let mut venue_dest_dat = make_spl_token_acct_bytes(&mint, &h.operator, 500_000, 1, 0, 0);
        let mut bad_dest_dat = make_spl_token_acct_bytes(&mint, &h.operator, 0, 1, 0, 0);
        let mut alice_tok_dat = make_spl_token_acct_bytes(&mint, &alice, 10_000_000, 1, 0, 0);
        let mut bob_tok_dat = make_spl_token_acct_bytes(&mint, &bob, 10_000_000, 1, 0, 0);
        let mut alice_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];
        let mut bob_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];

        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // 1. Strict custodial SPL token validation rejects delegated / close_auth / frozen / wrong-len accounts (`6025`),
        //    while non-custodial validation (`strict_custodial = false`) permits user delegates / close_auth!
        {
            let mut bad_delegated = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 1, 0);
            let mut lam = 1;
            let info = AccountInfo::new(&vault_tok, false, false, &mut lam, &mut bad_delegated, &spl_owner, false, 0);
            assert_eq!(
                validate_spl_token_account(&info, &mint, Some(&vault_pda), true),
                Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))
            );
            assert_eq!(
                validate_spl_token_account(&info, &mint, Some(&vault_pda), false),
                Ok(0)
            );
            let mut bad_close = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 0, 1);
            let info2 = AccountInfo::new(&vault_tok, false, false, &mut lam, &mut bad_close, &spl_owner, false, 0);
            assert_eq!(
                validate_spl_token_account(&info2, &mint, Some(&vault_pda), true),
                Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))
            );
            assert_eq!(
                validate_spl_token_account(&info2, &mint, Some(&vault_pda), false),
                Ok(0)
            );
            let mut frozen = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 2, 0, 0);
            let info3 = AccountInfo::new(&vault_tok, false, false, &mut lam, &mut frozen, &spl_owner, false, 0);
            assert_eq!(
                validate_spl_token_account(&info3, &mint, Some(&vault_pda), true),
                Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))
            );
            assert_eq!(
                validate_spl_token_account(&info3, &mint, Some(&vault_pda), false),
                Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))
            );
            let mut short = vec![0u8; 164];
            let info4 = AccountInfo::new(&vault_tok, false, false, &mut lam, &mut short, &spl_owner, false, 0);
            assert_eq!(
                validate_spl_token_account(&info4, &mint, Some(&vault_pda), true),
                Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))
            );
        }

        // 2. InitVault (`0x10`, 25B wire: max_allocation_raw = 800_000, yield_vesting_secs = 0)
        {
            let ix_zero = build_init_vault_ix(now + 60, 0, 0);
            let ix_bad_vest = build_init_vault_ix(now + 60, 800_000, MAX_YIELD_VESTING_SECS + 1);
            let ix_ok = build_init_vault_ix(now + 60, 800_000, 0);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6) = (1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, false, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, false, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_zero),
                Err(ProgramError::Custom(ERR_ZERO_AMOUNT))
            );
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_bad_vest),
                Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS))
            );
            process_instruction(&h.program_id, &accts, &ix_ok).unwrap();
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_ok),
                Err(ProgramError::AccountAlreadyInitialized)
            );
            assert_eq!(read_u64(&vault_dat, V_OFF_MANAGED_LIQUID_RAW), 0);
            assert_eq!(read_u64(&vault_dat, V_OFF_YIELD_VESTING_SECS), 0);
        }

        // 3. Self-transfer deposit attempt (`src == dst`) -> ERR_INVALID_TOKEN_ACCOUNT (6025)
        {
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 1_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut d_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let mut dup_tok = vault_tok_dat.clone();
            let accts = [
                AccountInfo::new(&alice, true, false, &mut l0, &mut d_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&alice_rcpt, false, true, &mut l3, &mut alice_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut dup_tok, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix),
                Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))
            );
        }

        // 4. Alice deposits 1_000_000 -> mints 1_000_000_000 shares (10^3 ERC-4626 virtual offset)
        {
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 1_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut d_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&alice, true, false, &mut l0, &mut d_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&alice_rcpt, false, true, &mut l3, &mut alice_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&alice_tok, false, true, &mut l5, &mut alice_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
            assert_eq!(read_u64(&alice_rcpt_dat, R_OFF_SHARES), 1_000_000_000);
            assert_eq!(read_u64(&vault_dat, V_OFF_TOTAL_SHARES), 1_000_000_000);
            assert_eq!(read_u64(&vault_dat, V_OFF_MANAGED_LIQUID_RAW), 1_000_000);
            assert_eq!(read_spl_balance(&vault_tok_dat), 1_000_000);
            assert_eq!(read_spl_balance(&alice_tok_dat), 9_000_000);
        }

        // 5. VaultAllocate (`0x12`): invokes shared `validate_open_gate` + checks dest & cap (`6027`)
        {
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            // Vacuum spread (1034 bps) blocked via shared validate_open_gate -> 6014!
            let ix_vac = build_vault_allocate_ix(now + 60, 700_000, VENUE_PACIFICA, 1034, 0, 10_200, 23_300, 10_000);
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_vac),
                Err(ProgramError::Custom(ERR_SPREAD_EXCEEDS_CAP))
            );
            // Drift blocked via shared validate_open_gate -> 6012!
            let ix_drift = build_vault_allocate_ix(now + 60, 700_000, VENUE_LEGACY_DRIFT, 3, 0, 10_200, 23_300, 10_000);
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_drift),
                Err(ProgramError::Custom(ERR_VENUE_HARD_BLOCKED))
            );
            // Exceeds max_allocation_raw (800_001 > 800_000) -> ERR_ALLOCATION_CAP_EXCEEDED (6027)!
            let ix_cap = build_vault_allocate_ix(now + 60, 800_001, VENUE_PACIFICA, 3, 0, 10_200, 23_300, 10_000);
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_cap),
                Err(ProgramError::Custom(ERR_ALLOCATION_CAP_EXCEEDED))
            );
            // Valid allocation of 700_000 PASSES (leaves 300_000 liquid in vault)!
            let ix_ok = build_vault_allocate_ix(now + 60, 700_000, VENUE_PACIFICA, 3, 0, 10_200, 23_300, 10_000);
            process_instruction(&h.program_id, &accts, &ix_ok).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_ALLOCATED_RAW), 700_000);
            assert_eq!(read_u64(&vault_dat, V_OFF_MANAGED_LIQUID_RAW), 300_000);
            assert_eq!(read_spl_balance(&vault_tok_dat), 300_000);
            assert_eq!(read_spl_balance(&venue_dest_dat), 1_200_000);
        }

        // Unwhitelisted venue dest -> ERR_INVALID_TOKEN_ACCOUNT (6025)
        {
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&bad_dest, false, true, &mut l5, &mut bad_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            let ix_ok = build_vault_allocate_ix(now + 60, 50_000, VENUE_PACIFICA, 3, 0, 10_200, 23_300, 10_000);
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_ok),
                Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))
            );
        }

        // 6. Illiquid withdraw (`payout 500_000 > managed_liquid 300_000`) -> `6026` AND ZERO shares burned!
        {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, now + 60, 500_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&alice, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&alice_rcpt, false, true, &mut l3, &mut alice_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&alice_tok, false, true, &mut l6, &mut alice_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_wd),
                Err(ProgramError::Custom(ERR_INSUFFICIENT_LIQUIDITY))
            );
            assert_eq!(
                read_u64(&alice_rcpt_dat, R_OFF_SHARES),
                1_000_000_000,
                "Failed illiquid withdraw must NEVER burn shares!"
            );
            assert_eq!(read_u64(&vault_dat, V_OFF_TOTAL_SHARES), 1_000_000_000);
        }

        // 7. Bob deposits 1_000_000 while 700_000 is allocated (total_assets = 300k + 700k = 1_000_000)
        //    -> Bob ALSO gets 1_000_000_000 shares (proves allocated_raw included in NAV)!
        {
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 1_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut b_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&bob, true, false, &mut l0, &mut b_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&bob_rcpt, false, true, &mut l3, &mut bob_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&bob_tok, false, true, &mut l5, &mut bob_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
            assert_eq!(read_u64(&bob_rcpt_dat, R_OFF_SHARES), 1_000_000_000);
            assert_eq!(read_u64(&vault_dat, V_OFF_TOTAL_SHARES), 2_000_000_000);
            assert_eq!(read_u64(&vault_dat, V_OFF_MANAGED_LIQUID_RAW), 1_300_000);
        }

        // 8. Pause guardian -> VaultReturn (`0x13`) with +200_000 yield AND VaultWithdraw (`0x14`) STILL WORK!
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_EMERGENCY_PAUSE, now + 60)).unwrap();
        {
            // Return 900_000 (700_000 principal + 200_000 realized yield) while paused!
            let ix_ret = build_u64_ix(IX_VAULT_RETURN, now + 60, 900_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l4, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_ret).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_ALLOCATED_RAW), 0);
            assert_eq!(read_u64(&vault_dat, V_OFF_REALIZED_YIELD_RAW), 200_000);
            assert_eq!(read_u64(&vault_dat, V_OFF_MANAGED_LIQUID_RAW), 2_200_000);
            assert_eq!(read_spl_balance(&vault_tok_dat), 2_200_000);
        }

        // Both Alice & Bob withdraw all shares while paused -> each receives ~1_100_000 (+100_000 fair yield)!
        for (user, user_tok, user_tok_dat, rcpt, rcpt_dat) in [
            (alice, alice_tok, &mut alice_tok_dat, alice_rcpt, &mut alice_rcpt_dat),
            (bob, bob_tok, &mut bob_tok_dat, bob_rcpt, &mut bob_rcpt_dat),
        ] {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, now + 60, 1_000_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&user, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&rcpt, false, true, &mut l3, rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&user_tok, false, true, &mut l6, user_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd).unwrap();
            assert_eq!(read_u64(rcpt_dat, R_OFF_SHARES), 0);
            let bal = read_spl_balance(user_tok_dat);
            assert!(
                (10_099_999..=10_100_000).contains(&bal),
                "Expected fair +100k yield, got final balance {}",
                bal
            );
        }
        assert_eq!(read_u64(&vault_dat, V_OFF_TOTAL_SHARES), 0);
        assert_eq!(read_u64(&vault_dat, V_OFF_MANAGED_LIQUID_RAW), 1);

        // 9. ERC-4626 Anti-Inflation Unit Proof (`VIRTUAL_SHARES = 1_000`):
        //    Tiny sub-rounding deposit (`1 * 1_000 / 1_001 = 0`) rejected with `ERR_ZERO_AMOUNT (6032)`!
        assert_eq!(
            compute_deposit_shares(1, 1_000, 0, 0),
            Err(ProgramError::Custom(ERR_ZERO_AMOUNT))
        );
        //    Even if attacker seeds 1 unit (1_000 shares) + inflates internal assets to 1_000_001,
        //    victim depositing 1_000_000 gets 1_999 shares and attacker loses ~50% of capital!
        let victim_shares = compute_deposit_shares(1_000_000, 1_000_001, 0, 1_000).unwrap();
        assert_eq!(victim_shares, 1_999);
        let attacker_out = compute_withdraw_payout(1_000, 2_000_001, 0, 0, 2_999).unwrap();
        assert!(
            attacker_out < 600_000,
            "Inflation attacker must suffer massive loss (got {} vs 1_000_001 spent)",
            attacker_out
        );
    }

    // -----------------------------------------------------------------------
    // 6. Funding-Regime Binary Prediction Market (`0x20..=0x23`)
    // -----------------------------------------------------------------------
    #[test]
    fn test_basis_market_pro_rata_invalid_one_sided_double_claim_and_pause_safety() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();

        let mint = Pubkey::new_from_array([0xC0u8; 32]);
        let alice = Pubkey::new_from_array([0xD1u8; 32]);
        let bob = Pubkey::new_from_array([0xD2u8; 32]);
        let carol = Pubkey::new_from_array([0xD3u8; 32]);
        let alice_tok = Pubkey::new_from_array([0xD4u8; 32]);
        let bob_tok = Pubkey::new_from_array([0xD5u8; 32]);
        let carol_tok = Pubkey::new_from_array([0xD6u8; 32]);

        let mut mint_dat = make_spl_mint_bytes(6, true);
        let mut alice_tok_dat = make_spl_token_acct_bytes(&mint, &alice, 5_000_000, 1, 0, 0);
        let mut bob_tok_dat = make_spl_token_acct_bytes(&mint, &bob, 5_000_000, 1, 0, 0);
        let mut carol_tok_dat = make_spl_token_acct_bytes(&mint, &carol, 5_000_000, 1, 0, 0);

        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // --- Market #1: Pro-rata YES wins (Alice 300k YES, Bob 100k YES, Carol 600k NO -> total 1M) ---
        let m1_id = 1u64;
        let (m1_pda, _) = derive_market_pda(&h.program_id, &h.pda, m1_id);
        let m1_escrow = Pubkey::new_from_array([0xC1u8; 32]);
        let mut m1_dat = vec![0u8; MARKET_STATE_LEN];
        let mut m1_escrow_dat = make_spl_token_acct_bytes(&mint, &m1_pda, 0, 1, 0, 0);
        let (a_pos, _) = derive_position_pda(&h.program_id, &m1_pda, &alice);
        let (b_pos, _) = derive_position_pda(&h.program_id, &m1_pda, &bob);
        let (c_pos, _) = derive_position_pda(&h.program_id, &m1_pda, &carol);
        let mut a_pos_dat = vec![0u8; POSITION_STATE_LEN];
        let mut b_pos_dat = vec![0u8; POSITION_STATE_LEN];
        let mut c_pos_dat = vec![0u8; POSITION_STATE_LEN];

        let close_ts = now + 3_600;
        let resolve_ts = now + 7_200;
        {
            let ix = build_create_market_ix(now + 60, m1_id, close_ts, resolve_ts, 409, [0x5Au8; 32]);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5) = (1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m1_pda, false, true, &mut l2, &mut m1_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&m1_escrow, false, false, &mut l4, &mut m1_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l5, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }

        // Place bets on Market #1 (including Alice's second YES top-up on the same MarketPosition PDA)
        let mut place_bet = |bettor: Pubkey,
                             b_tok: Pubkey,
                             b_tok_dat: &mut Vec<u8>,
                             pos: Pubkey,
                             pos_dat: &mut Vec<u8>,
                             side: u8,
                             amt: u64| {
            let ix = build_place_bet_ix(now + 60, side, amt);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&bettor, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m1_pda, false, true, &mut l2, &mut m1_dat, &h.program_id, false, 0),
                AccountInfo::new(&pos, false, true, &mut l3, pos_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&b_tok, false, true, &mut l5, b_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&m1_escrow, false, true, &mut l6, &mut m1_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        };
        place_bet(alice, alice_tok, &mut alice_tok_dat, a_pos, &mut a_pos_dat, SIDE_YES, 200_000);
        place_bet(alice, alice_tok, &mut alice_tok_dat, a_pos, &mut a_pos_dat, SIDE_YES, 100_000);
        place_bet(bob, bob_tok, &mut bob_tok_dat, b_pos, &mut b_pos_dat, SIDE_YES, 100_000);
        place_bet(carol, carol_tok, &mut carol_tok_dat, c_pos, &mut c_pos_dat, SIDE_NO, 600_000);
        assert_eq!(read_u64(&m1_dat, M_OFF_YES_POOL), 400_000);
        assert_eq!(read_u64(&m1_dat, M_OFF_NO_POOL), 600_000);
        assert_eq!(read_spl_balance(&m1_escrow_dat), 1_000_000);

        // Self-transfer bet (`bettor_tok == escrow`) -> 6025
        {
            let ix = build_place_bet_ix(now + 60, SIDE_YES, 10_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let mut dup_esc = m1_escrow_dat.clone();
            let accts = [
                AccountInfo::new(&alice, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m1_pda, false, true, &mut l2, &mut m1_dat, &h.program_id, false, 0),
                AccountInfo::new(&a_pos, false, true, &mut l3, &mut a_pos_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&m1_escrow, false, true, &mut l5, &mut m1_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&m1_escrow, false, true, &mut l6, &mut dup_esc, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix),
                Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))
            );
        }

        // Bet at/after close_ts -> ERR_MARKET_CLOSED (6028)
        set_clock_ts(close_ts);
        {
            let ix = build_place_bet_ix(close_ts + 60, SIDE_YES, 10_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&alice, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m1_pda, false, true, &mut l2, &mut m1_dat, &h.program_id, false, 0),
                AccountInfo::new(&a_pos, false, true, &mut l3, &mut a_pos_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&alice_tok, false, true, &mut l5, &mut alice_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&m1_escrow, false, true, &mut l6, &mut m1_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix),
                Err(ProgramError::Custom(ERR_MARKET_CLOSED))
            );
        }

        // Premature Resolve before resolve_ts -> ERR_MARKET_NOT_RESOLVABLE (6029)
        {
            let ix = build_resolve_market_ix(close_ts + 60, OUTCOME_YES, 650);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m1_pda, false, true, &mut l2, &mut m1_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix),
                Err(ProgramError::Custom(ERR_MARKET_NOT_RESOLVABLE))
            );
        }

        // Resolve at resolve_ts (YES wins, admin-only), then duplicate resolve -> ERR_MARKET_ALREADY_RESOLVED (6030)
        set_clock_ts(resolve_ts);
        {
            let ix = build_resolve_market_ix(resolve_ts + 60, OUTCOME_YES, 650);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m1_pda, false, true, &mut l2, &mut m1_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix),
                Err(ProgramError::Custom(ERR_MARKET_ALREADY_RESOLVED))
            );
        }

        // Pause guardian -> ClaimPayout STILL WORKS!
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_EMERGENCY_PAUSE, resolve_ts + 60)).unwrap();

        // Alice claims 750_000 (300k/400k * 1M), second claim -> 6031; Bob claims 250_000; Carol (loser) -> 6032!
        let claim_ix = build_ts_only_ix(IX_CLAIM_PAYOUT, resolve_ts + 60);
        {
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&alice, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m1_pda, false, true, &mut l2, &mut m1_dat, &h.program_id, false, 0),
                AccountInfo::new(&a_pos, false, true, &mut l3, &mut a_pos_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&m1_escrow, false, true, &mut l5, &mut m1_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&alice_tok, false, true, &mut l6, &mut alice_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &claim_ix).unwrap();
            // Double claim -> ERR_ALREADY_CLAIMED (6031)!
            assert_eq!(
                process_instruction(&h.program_id, &accts, &claim_ix),
                Err(ProgramError::Custom(ERR_ALREADY_CLAIMED))
            );
        }
        assert_eq!(read_spl_balance(&alice_tok_dat), 5_000_000 - 300_000 + 750_000);
        assert_eq!(read_u64(&a_pos_dat, P_OFF_CLAIMED_AMOUNT), 750_000);
        {
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&bob, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m1_pda, false, true, &mut l2, &mut m1_dat, &h.program_id, false, 0),
                AccountInfo::new(&b_pos, false, true, &mut l3, &mut b_pos_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&m1_escrow, false, true, &mut l5, &mut m1_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&bob_tok, false, true, &mut l6, &mut bob_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &claim_ix).unwrap();
            assert_eq!(read_spl_balance(&bob_tok_dat), 5_000_000 - 100_000 + 250_000);
            assert_eq!(read_spl_balance(&m1_escrow_dat), 0);
        }
        {
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&carol, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m1_pda, false, true, &mut l2, &mut m1_dat, &h.program_id, false, 0),
                AccountInfo::new(&c_pos, false, true, &mut l3, &mut c_pos_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&m1_escrow, false, true, &mut l5, &mut m1_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&carol_tok, false, true, &mut l6, &mut carol_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &claim_ix),
                Err(ProgramError::Custom(ERR_ZERO_AMOUNT))
            );
        }

        // --- Payout math proofs for INVALID, one-sided winning pool == 0, and large u128 stakes ---
        assert_eq!(
            compute_market_payout(OUTCOME_INVALID, 400_000, 600_000, 120_000, 80_000).unwrap(),
            200_000
        );
        // One-sided: everyone bet NO (yes_pool == 0), market resolves YES -> full refund!
        assert_eq!(
            compute_market_payout(OUTCOME_YES, 0, 600_000, 0, 250_000).unwrap(),
            250_000
        );
        // One-sided: everyone bet YES (no_pool == 0), market resolves NO -> full refund!
        assert_eq!(
            compute_market_payout(OUTCOME_NO, 500_000, 0, 500_000, 0).unwrap(),
            500_000
        );
        // Large 10^15 stakes use u128 intermediate math without u64 multiplication overflow!
        let big = 1_000_000_000_000_000u64;
        assert_eq!(
            compute_market_payout(OUTCOME_NO, big, big, 0, big).unwrap(),
            2 * big
        );
    }

    // -----------------------------------------------------------------------
    // 7. Dust-Safe PDA Creation CPI Tests + All 34 Error Codes (`6000..=6033`) Sanity
    // -----------------------------------------------------------------------
    #[test]
    fn test_dust_safe_pda_creation_and_all_error_codes_distinct() {
        let _lock = with_mock_clock(1_796_130_000);
        let h = Harness::new();
        let sys_owner = system_program::ID;

        // Verify all 34 error codes 6000..=6033 are contiguous & unique
        let codes = [
            ERR_INVALID_ADMIN,
            ERR_INVALID_PDA,
            ERR_INVALID_INSTRUCTIONS_SYSVAR,
            ERR_DURABLE_NONCE_FORBIDDEN,
            ERR_INVALID_CLOCK,
            ERR_DEADLINE_OUT_OF_BOUNDS,
            ERR_UNAUTHORIZED,
            ERR_GUARDIAN_PAUSED,
            ERR_POLICY_OUT_OF_BOUNDS,
            ERR_PROPOSAL_ALREADY_PENDING,
            ERR_NO_PENDING_PROPOSAL,
            ERR_TIMELOCK_NOT_MATURED,
            ERR_VENUE_HARD_BLOCKED,
            ERR_VENUE_NOT_ALLOWED,
            ERR_SPREAD_EXCEEDS_CAP,
            ERR_BASIS_EXCEEDS_CAP,
            ERR_NOTIONAL_DRIFT_EXCEEDS_CAP,
            ERR_LEVERAGE_EXCEEDS_CAP,
            ERR_ACCOUNT_BELOW_MIN_USD,
            ERR_CLOCK_ROLLBACK,
            ERR_INVALID_OPERATOR,
            ERR_CHECKPOINT_MISSING,
            ERR_CHECKPOINT_STALE,
            ERR_REGIME_PROB_BELOW_MIN,
            ERR_VENUE_NOT_IN_CHECKPOINT,
            ERR_INVALID_TOKEN_ACCOUNT,
            ERR_INSUFFICIENT_LIQUIDITY,
            ERR_ALLOCATION_CAP_EXCEEDED,
            ERR_MARKET_CLOSED,
            ERR_MARKET_NOT_RESOLVABLE,
            ERR_MARKET_ALREADY_RESOLVED,
            ERR_ALREADY_CLAIMED,
            ERR_ZERO_AMOUNT,
            ERR_LOSS_EXCEEDS_ALLOCATED,
        ];
        assert_eq!(codes.len(), 34);
        for (idx, &code) in codes.iter().enumerate() {
            assert_eq!(code, 6000 + idx as u32);
        }

        // Fresh PDA (0 lamports) emits CreateAccount(0) with 1 PDA signer seed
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
            assert_eq!(
                process_instruction(&h.program_id, &accts, &[IX_INITIALIZE]),
                Err(ProgramError::AccountDataTooSmall)
            );
            assert_eq!(take_cpi_log(), vec![(system_program::ID, 0u32, 1usize)]);
        }

        // Dust-griefed PDA (1 lamport) emits Transfer(2) + Allocate(8) + Assign(1)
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

        // Already rent-exempt pre-funded PDA emits only Allocate(8) + Assign(1)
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

    // -----------------------------------------------------------------------
    // 8. All Open-Gate Risk Caps (6016, 6017, 6018), CancelPolicyChange (0x03)
    //    & Non-AdvanceNonce System Instruction Coexistence
    // -----------------------------------------------------------------------
    #[test]
    fn test_open_gate_drift_leverage_sizing_cancel_policy_and_benign_system_ix() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();
        h.publish_fresh_checkpoint(now).unwrap();

        // 1. Notional drift breach (11_001 > 11_000) -> 6016
        let bad_drift =
            build_intent_ix(now + 60, VENUE_PACIFICA, 5, 0, 11_001, 23_000, 10_000, INTENT_MODE_OPEN);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &bad_drift),
            Err(ProgramError::Custom(ERR_NOTIONAL_DRIFT_EXCEEDS_CAP))
        );

        // 2. Leverage breach (35_001 > 35_000) -> 6017
        let bad_lev =
            build_intent_ix(now + 60, VENUE_PACIFICA, 5, 0, 10_500, 35_001, 10_000, INTENT_MODE_OPEN);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &bad_lev),
            Err(ProgramError::Custom(ERR_LEVERAGE_EXCEEDS_CAP))
        );

        // 3. Sizing floor breach ($1,999 < $2,000) -> 6018
        let bad_usd =
            build_intent_ix(now + 60, VENUE_PACIFICA, 5, 0, 10_500, 23_000, 1_999, INTENT_MODE_OPEN);
        assert_eq!(
            h.invoke_as(true, true, &sysvar::instructions::ID, None, &bad_usd),
            Err(ProgramError::Custom(ERR_ACCOUNT_BELOW_MIN_USD))
        );

        // 4. Benign SystemInstruction::Transfer (disc=2) + short 3B System data coexist cleanly with zero-copy parser
        let ok_intent =
            build_intent_ix(now + 60, VENUE_PACIFICA, 5, 0, 10_500, 23_000, 10_000, INTENT_MODE_OPEN);
        let transfer_disc = 2u32.to_le_bytes();
        let short_sys = [4u8, 0, 0];
        let benign_sv = build_sysvar_ix_bytes(&[
            (&system_program::ID, &transfer_disc),
            (&system_program::ID, &short_sys),
            (&h.program_id, &ok_intent),
        ]);
        h.invoke_as(true, true, &sysvar::instructions::ID, Some(benign_sv), &ok_intent)
            .unwrap();

        // 5. Propose -> CancelPolicyChange (0x03) clears pending cleanly; second cancel -> 6010
        let prop_p = PolicyParams {
            operator: [0x55u8; 32],
            max_spread_bps: 12,
            max_abs_basis_bps: 20,
            max_notional_drift_bps: 10_800,
            max_perp_leverage_bps: 30_000,
            min_account_usd: 2_500,
            allowed_venue_mask: VENUE_PACIFICA,
            min_cp_prob_bps: 5_500,
            max_cp_age_secs: 1_800,
            timelock_secs: 86_400,
        };
        h.invoke_as(
            false,
            true,
            &sysvar::instructions::ID,
            None,
            &build_propose_ix(now + 60, &prop_p, 0, 0),
        )
        .unwrap();
        assert_eq!(h.pda_data[OFF_HAS_PENDING], 1);
        h.invoke_as(
            false,
            true,
            &sysvar::instructions::ID,
            None,
            &build_ts_only_ix(IX_CANCEL_POLICY_CHANGE, now + 60),
        )
        .unwrap();
        assert_eq!(h.pda_data[OFF_HAS_PENDING], 0);
        assert_eq!(
            h.invoke_as(
                false,
                true,
                &sysvar::instructions::ID,
                None,
                &build_ts_only_ix(IX_CANCEL_POLICY_CHANGE, now + 60),
            ),
            Err(ProgramError::Custom(ERR_NO_PENDING_PROPOSAL))
        );
    }

    // -----------------------------------------------------------------------
    // 9. RevokeOperator Preserves Non-Matching Replacement Proposal & Locks Out
    //    Old Operator Across VaultAllocate, VaultReturn, and ResolveMarket
    // -----------------------------------------------------------------------
    #[test]
    fn test_revoke_operator_lockout_across_vault_market_and_preserves_replacement_proposal() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();
        h.publish_fresh_checkpoint(now).unwrap();

        let replacement_op = Pubkey::new_from_array([0x99u8; 32]);
        let replace_policy = PolicyParams {
            operator: replacement_op.to_bytes(),
            max_spread_bps: 15,
            max_abs_basis_bps: 25,
            max_notional_drift_bps: 11_000,
            max_perp_leverage_bps: 35_000,
            min_account_usd: 2_000,
            allowed_venue_mask: ALLOWED_UNIVERSE_MASK,
            min_cp_prob_bps: 5_000,
            max_cp_age_secs: 3_600,
            timelock_secs: DEFAULT_TIMELOCK_SECS,
        };
        // Queue replacement operator proposal, THEN revoke compromised old operator
        h.invoke_as(
            false,
            true,
            &sysvar::instructions::ID,
            None,
            &build_propose_ix(now + 60, &replace_policy, 0, 0),
        )
        .unwrap();
        h.invoke_as(
            false,
            true,
            &sysvar::instructions::ID,
            None,
            &build_ts_only_ix(IX_REVOKE_OPERATOR, now + 60),
        )
        .unwrap();
        // Old operator zeroed, BUT non-matching replacement proposal preserved!
        assert_eq!(&h.pda_data[OFF_OPERATOR..OFF_OPERATOR + 32], &[0u8; 32]);
        assert_eq!(h.pda_data[OFF_HAS_PENDING], 1);

        // Setup a Vault + Market to verify revoked operator gets 6006 on VaultAllocate, VaultReturn & ResolveMarket
        let mint = Pubkey::new_from_array([0xE0u8; 32]);
        let (vault_pda, _) = derive_vault_pda(&h.program_id, &h.pda, &mint);
        let vault_tok = Pubkey::new_from_array([0xE1u8; 32]);
        let venue_dest = Pubkey::new_from_array([0xE2u8; 32]);
        let mut mint_dat = make_spl_mint_bytes(6, true);
        let mut vault_dat = vec![0u8; VAULT_STATE_LEN];
        let mut vault_tok_dat = make_spl_token_acct_bytes(&mint, &vault_pda, 500_000, 1, 0, 0);
        let mut venue_dest_dat = make_spl_token_acct_bytes(&mint, &h.operator, 500_000, 1, 0, 0);
        let (m_pda, _) = derive_market_pda(&h.program_id, &h.pda, 7);
        let m_escrow = Pubkey::new_from_array([0xE3u8; 32]);
        let mut m_dat = vec![0u8; MARKET_STATE_LEN];
        let mut m_escrow_dat = make_spl_token_acct_bytes(&mint, &m_pda, 0, 1, 0, 0);
        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // InitVault rejects venue_dest owned by vault_pda itself (`6025`)
        {
            let bad_self_owned = Pubkey::new_from_array([0xE9u8; 32]);
            let mut bad_self_dat = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 0, 0);
            let ix = build_init_vault_ix(now + 60, 500_000, 0);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6) = (1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, false, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&bad_self_owned, false, false, &mut l5, &mut bad_self_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix),
                Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))
            );
        }

        // Valid InitVault + CreateMarket
        {
            let ix = build_init_vault_ix(now + 60, 500_000, 0);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6) = (1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, false, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, false, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }
        {
            let ix = build_create_market_ix(now + 60, 7, now + 100, now + 100, 409, [0x77u8; 32]);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5) = (1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&m_escrow, false, false, &mut l4, &mut m_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l5, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }

        // Revoked operator blocked with 6006 on VaultAllocate, VaultReturn & ResolveMarket!
        {
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            let ix_alloc = build_vault_allocate_ix(now + 60, 100_000, VENUE_PACIFICA, 3, 0, 10_200, 23_000, 10_000);
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_alloc),
                Err(ProgramError::Custom(ERR_UNAUTHORIZED))
            );
            let ix_ret = build_u64_ix(IX_VAULT_RETURN, now + 60, 100_000);
            let ret_accts = [
                accts[0].clone(),
                accts[1].clone(),
                accts[2].clone(),
                accts[3].clone(),
                accts[5].clone(),
                accts[4].clone(),
                accts[6].clone(),
                accts[7].clone(),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &ret_accts, &ix_ret),
                Err(ProgramError::Custom(ERR_UNAUTHORIZED))
            );
        }
        set_clock_ts(now + 100);
        {
            let ix_res = build_resolve_market_ix(now + 160, OUTCOME_INVALID, 0);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_res),
                Err(ProgramError::Custom(ERR_UNAUTHORIZED))
            );
        }
    }

    // -----------------------------------------------------------------------
    // 10. End-to-End `BasisMarket` INVALID & One-Sided Winning-Pool==0 Refunds
    // -----------------------------------------------------------------------
    #[test]
    fn test_basis_market_invalid_and_one_sided_end_to_end_refunds() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();

        let mint = Pubkey::new_from_array([0xF0u8; 32]);
        let alice = Pubkey::new_from_array([0xF1u8; 32]);
        let alice_tok = Pubkey::new_from_array([0xF2u8; 32]);
        let mut mint_dat = make_spl_mint_bytes(6, true);
        let mut alice_tok_dat = make_spl_token_acct_bytes(&mint, &alice, 1_000_000, 1, 0, 0);
        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // Case A: Market #20 -> Alice bets BOTH YES (150k) & NO (250k) -> Resolved INVALID -> exact 400k refund!
        // Case B: Market #21 -> Alice bets ONLY NO (300k), yes_pool == 0 -> Resolved YES (realized 500 >= target 409) -> exact 300k refund!
        for (market_id, bets, resolve_outcome, realized_carry, expected_refund) in [
            (20u64, vec![(SIDE_YES, 150_000u64), (SIDE_NO, 250_000u64)], OUTCOME_INVALID, 0i64, 400_000u64),
            (21u64, vec![(SIDE_NO, 300_000u64)], OUTCOME_YES, 500i64, 300_000u64),
        ] {
            set_clock_ts(now);
            let bal_before = read_spl_balance(&alice_tok_dat);
            let (m_pda, _) = derive_market_pda(&h.program_id, &h.pda, market_id);
            let m_escrow = Pubkey::new_from_array([0xF5u8 + (market_id as u8 & 3); 32]);
            let (pos_pda, _) = derive_position_pda(&h.program_id, &m_pda, &alice);
            let mut m_dat = vec![0u8; MARKET_STATE_LEN];
            let mut m_escrow_dat = make_spl_token_acct_bytes(&mint, &m_pda, 0, 1, 0, 0);
            let mut pos_dat = vec![0u8; POSITION_STATE_LEN];

            {
                let ix = build_create_market_ix(now + 60, market_id, now + 500, now + 500, 409, [0x11u8; 32]);
                let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5) = (1, 1, 1, 1, 1, 1);
                let mut a_dat = Vec::new();
                let mut sv = h.sysvar_data.clone();
                let accts = [
                    AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                    AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                    AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                    AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                    AccountInfo::new(&m_escrow, false, false, &mut l4, &mut m_escrow_dat, &spl_owner, false, 0),
                    AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l5, &mut sv, &sv_owner, false, 0),
                ];
                process_instruction(&h.program_id, &accts, &ix).unwrap();
            }

            for (side, amt) in bets {
                let ix = build_place_bet_ix(now + 60, side, amt);
                let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                    (1, 1, 1, 1, 1, 1, 1, 1, 1);
                let mut u_dat = Vec::new();
                let mut tp_dat = Vec::new();
                let mut sv = h.sysvar_data.clone();
                let accts = [
                    AccountInfo::new(&alice, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                    AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                    AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                    AccountInfo::new(&pos_pda, false, true, &mut l3, &mut pos_dat, &h.program_id, false, 0),
                    AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                    AccountInfo::new(&alice_tok, false, true, &mut l5, &mut alice_tok_dat, &spl_owner, false, 0),
                    AccountInfo::new(&m_escrow, false, true, &mut l6, &mut m_escrow_dat, &spl_owner, false, 0),
                    AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                    AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
                ];
                process_instruction(&h.program_id, &accts, &ix).unwrap();
            }

            set_clock_ts(now + 500);
            {
                let ix = build_resolve_market_ix(now + 560, resolve_outcome, realized_carry);
                let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
                let mut a_dat = Vec::new();
                let mut sv = h.sysvar_data.clone();
                let accts = [
                    AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                    AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                    AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                    AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
                ];
                process_instruction(&h.program_id, &accts, &ix).unwrap();
            }
            {
                let ix = build_ts_only_ix(IX_CLAIM_PAYOUT, now + 560);
                let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                    (1, 1, 1, 1, 1, 1, 1, 1, 1);
                let mut u_dat = Vec::new();
                let mut tp_dat = Vec::new();
                let mut sv = h.sysvar_data.clone();
                let accts = [
                    AccountInfo::new(&alice, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                    AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                    AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                    AccountInfo::new(&pos_pda, false, true, &mut l3, &mut pos_dat, &h.program_id, false, 0),
                    AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                    AccountInfo::new(&m_escrow, false, true, &mut l5, &mut m_escrow_dat, &spl_owner, false, 0),
                    AccountInfo::new(&alice_tok, false, true, &mut l6, &mut alice_tok_dat, &spl_owner, false, 0),
                    AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                    AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
                ];
                process_instruction(&h.program_id, &accts, &ix).unwrap();
            }
            assert_eq!(read_u64(&pos_dat, P_OFF_CLAIMED_AMOUNT), expected_refund);
            assert_eq!(read_spl_balance(&alice_tok_dat), bal_before);
            assert_eq!(read_spl_balance(&m_escrow_dat), 0);
        }
    }

    // -----------------------------------------------------------------------
    // 11. Dust-Safe PDA Creation Across Vault (`0x10`) and Market (`0x20`)
    // -----------------------------------------------------------------------
    #[test]
    fn test_dust_safe_pda_creation_vault_and_market() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();

        let mint = Pubkey::new_from_array([0x61u8; 32]);
        let (vault_pda, _) = derive_vault_pda(&h.program_id, &h.pda, &mint);
        let vault_tok = Pubkey::new_from_array([0x62u8; 32]);
        let venue_dest = Pubkey::new_from_array([0x63u8; 32]);
        let (m_pda, _) = derive_market_pda(&h.program_id, &h.pda, 99);
        let m_escrow = Pubkey::new_from_array([0x64u8; 32]);
        let mut mint_dat = make_spl_mint_bytes(6, true);
        let mut vault_tok_dat = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 0, 0);
        let mut venue_dest_dat = make_spl_token_acct_bytes(&mint, &h.operator, 0, 1, 0, 0);
        let mut m_escrow_dat = make_spl_token_acct_bytes(&mint, &m_pda, 0, 1, 0, 0);
        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // Dust-griefed Vault PDA (1 lamport) -> Transfer(2) + Allocate(8) + Assign(1)
        {
            clear_cpi_log();
            let ix = build_init_vault_ix(now + 60, 100_000, 3_600);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (10_000_000, 1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut v_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let mut sys_dat = Vec::new();
            let accts = [
                AccountInfo::new(&h.admin, true, true, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut v_dat, &sys_owner, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, false, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, false, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
                AccountInfo::new(&system_program::ID, false, false, &mut l7, &mut sys_dat, &sys_owner, true, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix),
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

        // Fresh Market PDA (0 lamports) -> CreateAccount(0) with 1 PDA signer seed
        {
            clear_cpi_log();
            let ix = build_create_market_ix(now + 60, 99, now + 500, now + 600, 409, [0x22u8; 32]);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6) =
                (10_000_000, 1, 0, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut m_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let mut sys_dat = Vec::new();
            let accts = [
                AccountInfo::new(&h.admin, true, true, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &sys_owner, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&m_escrow, false, false, &mut l4, &mut m_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l5, &mut sv, &sv_owner, false, 0),
                AccountInfo::new(&system_program::ID, false, false, &mut l6, &mut sys_dat, &sys_owner, true, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix),
                Err(ProgramError::AccountDataTooSmall)
            );
            assert_eq!(take_cpi_log(), vec![(system_program::ID, 0u32, 1usize)]);
        }
    }

    // -----------------------------------------------------------------------
    // 12. AdminTransfer Strips Outgoing Admin's Implicit Operator Privilege
    //     While Preserving Distinct Dedicated Bot Operators
    // -----------------------------------------------------------------------
    #[test]
    fn test_admin_transfer_strips_old_admin_implicit_operator_and_preserves_distinct_bot() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);

        // Case A: Default empty-payload `Initialize` -> `operator == admin`!
        let mut h = Harness::new();
        {
            let mut admin_lam = 1_000_000;
            let mut admin_dat = Vec::new();
            let mut pda_lam = h.pda_lamports;
            let sys_owner = system_program::ID;
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut admin_lam, &mut admin_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, true, &mut pda_lam, &mut h.pda_data, &h.program_id, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &[IX_INITIALIZE]).unwrap();
        }
        assert_eq!(&h.pda_data[OFF_OPERATOR..OFF_OPERATOR + 32], h.admin.as_ref());

        // Queue a pending policy proposal whose pending_operator is old admin, plus an admin transfer
        let stale_policy = PolicyParams {
            operator: h.admin.to_bytes(),
            max_spread_bps: 15,
            max_abs_basis_bps: 25,
            max_notional_drift_bps: 11_000,
            max_perp_leverage_bps: 35_000,
            min_account_usd: 2_000,
            allowed_venue_mask: ALLOWED_UNIVERSE_MASK,
            min_cp_prob_bps: 5_000,
            max_cp_age_secs: 3_600,
            timelock_secs: DEFAULT_TIMELOCK_SECS,
        };
        h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_propose_ix(now + 60, &stale_policy, 0, 0))
            .unwrap();
        let new_admin = Pubkey::new_from_array([0x7Au8; 32]);
        h.invoke_as(
            false,
            true,
            &sysvar::instructions::ID,
            None,
            &build_propose_admin_transfer_ix(now + 60, new_admin.to_bytes()),
        )
        .unwrap();
        let eta = read_i64(&h.pda_data, OFF_PENDING_ADMIN_ETA);
        set_clock_ts(eta);

        // NewAdmin accepts -> OldAdmin's implicit operator AND stale pending proposal are BOTH stripped!
        h.invoke_with_signer(
            &new_admin,
            true,
            &sysvar::instructions::ID,
            None,
            &build_ts_only_ix(IX_ACCEPT_ADMIN_TRANSFER, eta + 60),
        )
        .unwrap();
        assert_eq!(&h.pda_data[OFF_ADMIN..OFF_ADMIN + 32], new_admin.as_ref());
        assert_eq!(&h.pda_data[OFF_OPERATOR..OFF_OPERATOR + 32], &[0u8; 32]);
        assert_eq!(h.pda_data[OFF_HAS_PENDING], 0);
        // OldAdmin is immediately locked out of Pause, Checkpoint & Intent!
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_EMERGENCY_PAUSE, eta + 60)),
            Err(ProgramError::Custom(ERR_UNAUTHORIZED))
        );
        assert_eq!(
            h.invoke_as(false, true, &sysvar::instructions::ID, None, &build_checkpoint_ix(eta + 60, 7_000, 3, 0, 3)),
            Err(ProgramError::Custom(ERR_UNAUTHORIZED))
        );
        // NewAdmin still holds full admin + operator capabilities even with OFF_OPERATOR == [0; 32]!
        h.invoke_with_signer(
            &new_admin,
            true,
            &sysvar::instructions::ID,
            None,
            &build_checkpoint_ix(eta + 60, 7_500, 3, -2, ALLOWED_UNIVERSE_MASK),
        )
        .unwrap();

        // Case B: Distinct dedicated hot operator (`h2.operator != h2.admin`) is PRESERVED across admin rotation!
        set_clock_ts(now);
        let mut h2 = Harness::new();
        h2.init_default().unwrap();
        h2.invoke_as(
            false,
            true,
            &sysvar::instructions::ID,
            None,
            &build_propose_admin_transfer_ix(now + 60, new_admin.to_bytes()),
        )
        .unwrap();
        let eta2 = read_i64(&h2.pda_data, OFF_PENDING_ADMIN_ETA);
        set_clock_ts(eta2);
        h2.invoke_with_signer(
            &new_admin,
            true,
            &sysvar::instructions::ID,
            None,
            &build_ts_only_ix(IX_ACCEPT_ADMIN_TRANSFER, eta2 + 60),
        )
        .unwrap();
        assert_eq!(&h2.pda_data[OFF_OPERATOR..OFF_OPERATOR + 32], h2.operator.as_ref());
        // Dedicated bot can keep publishing checkpoints without interruption
        h2.publish_fresh_checkpoint(eta2).unwrap();
    }

    // -----------------------------------------------------------------------
    // 13. Vault Post-InitVault `SetAuthority` Hijack Defense, `delegated_amount`,
    //     Mint Decimals Guard & 1-Wei Dust Vault Re-Deposit Round-Trip
    // -----------------------------------------------------------------------
    #[test]
    fn test_vault_set_authority_hijack_defense_delegated_amount_and_1wei_dust_redeposit() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();
        h.publish_fresh_checkpoint(now).unwrap();

        let mint = Pubkey::new_from_array([0x51u8; 32]);
        let (vault_pda, _) = derive_vault_pda(&h.program_id, &h.pda, &mint);
        let vault_tok = Pubkey::new_from_array([0x52u8; 32]);
        let venue_dest = Pubkey::new_from_array([0x53u8; 32]);
        let alice = Pubkey::new_from_array([0x54u8; 32]);
        let alice_tok = Pubkey::new_from_array([0x55u8; 32]);
        let bob = Pubkey::new_from_array([0x56u8; 32]);
        let bob_tok = Pubkey::new_from_array([0x57u8; 32]);
        let carol = Pubkey::new_from_array([0x58u8; 32]);
        let carol_tok = Pubkey::new_from_array([0x59u8; 32]);
        let (alice_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_pda, &alice);
        let (bob_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_pda, &bob);
        let (carol_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_pda, &carol);

        let mut mint_dat = make_spl_mint_bytes(6, true);
        let mut vault_dat = vec![0u8; VAULT_STATE_LEN];
        let mut vault_tok_dat = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 0, 0);
        let mut venue_dest_dat = make_spl_token_acct_bytes(&mint, &h.operator, 500_000, 1, 0, 0);
        let mut alice_tok_dat = make_spl_token_acct_bytes(&mint, &alice, 2_000_000, 1, 0, 0);
        let mut bob_tok_dat = make_spl_token_acct_bytes(&mint, &bob, 2_000_000, 1, 0, 0);
        let mut carol_tok_dat = make_spl_token_acct_bytes(&mint, &carol, 2_000_000, 1, 0, 0);
        let mut alice_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];
        let mut bob_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];
        let mut carol_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];

        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // 1. `validate_spl_token_account` (`strict_custodial = true`) rejects non-zero `delegated_amount`
        //    even when `delegate_option == 0`
        {
            let mut bad_del_amt = make_spl_token_acct_bytes(&mint, &vault_pda, 100, 1, 0, 0);
            write_u64(&mut bad_del_amt, 121, 50);
            let mut lam = 1;
            let info = AccountInfo::new(&vault_tok, false, false, &mut lam, &mut bad_del_amt, &spl_owner, false, 0);
            assert_eq!(
                validate_spl_token_account(&info, &mint, Some(&vault_pda), true),
                Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))
            );
            assert_eq!(
                validate_spl_token_account(&info, &mint, Some(&vault_pda), false),
                Ok(100)
            );
        }

        // 2. InitVault (vesting = 0) + Alice & Bob each deposit 1_000_000
        {
            let ix = build_init_vault_ix(now + 60, 1_000_000, 0);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6) = (1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, false, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, false, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }
        for (u, ut, utd, ur, urd) in [
            (alice, alice_tok, &mut alice_tok_dat, alice_rcpt, &mut alice_rcpt_dat),
            (bob, bob_tok, &mut bob_tok_dat, bob_rcpt, &mut bob_rcpt_dat),
        ] {
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 1_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&u, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&ur, false, true, &mut l3, urd, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&ut, false, true, &mut l5, utd, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }

        // 3. Post-InitVault `SetAuthority` attack: `venue_dest` owner switched to `vault_pda` -> VaultAllocate MUST REJECT (6025)!
        {
            let mut hijacked_dest_dat = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 0, 0);
            let ix_alloc = build_vault_allocate_ix(now + 60, 100_000, VENUE_PACIFICA, 3, 0, 10_200, 23_000, 10_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l5, &mut hijacked_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_alloc),
                Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))
            );
        }

        // 4. Return +200_000 yield, then Alice & Bob both drain all shares -> leaves exact 1-wei virtual dust!
        {
            let ix_ret = build_u64_ix(IX_VAULT_RETURN, now + 60, 200_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l4, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_ret).unwrap();
        }
        for (u, ut, utd, ur, urd) in [
            (alice, alice_tok, &mut alice_tok_dat, alice_rcpt, &mut alice_rcpt_dat),
            (bob, bob_tok, &mut bob_tok_dat, bob_rcpt, &mut bob_rcpt_dat),
        ] {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, now + 60, 1_000_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&u, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&ur, false, true, &mut l3, urd, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&ut, false, true, &mut l6, utd, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd).unwrap();
        }
        assert_eq!(read_u64(&vault_dat, V_OFF_TOTAL_SHARES), 0);
        assert_eq!(read_u64(&vault_dat, V_OFF_MANAGED_LIQUID_RAW), 1);
        assert_eq!(read_spl_balance(&vault_tok_dat), 1, "Exact 1-wei virtual share dust remains");

        // 5. Carol re-deposits into 1-wei-dust/0-share vault (`VIRTUAL_SHARES = 1_000`):
        //    - amount == 1 mints 500 shares (no deposit DoS!) and withdraws exact 1 (cannot steal dust!)
        //    - amount == 1_000_000 mints 500_000_000 shares -> full withdraw recovers exact 1_000_000!
        {
            let ix_dust = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 1);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut c_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&carol, true, false, &mut l0, &mut c_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&carol_rcpt, false, true, &mut l3, &mut carol_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&carol_tok, false, true, &mut l5, &mut carol_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_dust).unwrap();
            assert_eq!(read_u64(&carol_rcpt_dat, R_OFF_SHARES), 500);
        }
        {
            let ix_wd1 = build_u64_ix(IX_VAULT_WITHDRAW, now + 60, 500);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut c_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&carol, true, false, &mut l0, &mut c_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&carol_rcpt, false, true, &mut l3, &mut carol_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&carol_tok, false, true, &mut l6, &mut carol_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd1).unwrap();
            assert_eq!(read_spl_balance(&carol_tok_dat), 2_000_000, "Carol gets back exact 1 without stealing dust");
            assert_eq!(read_spl_balance(&vault_tok_dat), 1);
        }
        {
            let ix_big = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 1_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut c_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&carol, true, false, &mut l0, &mut c_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&carol_rcpt, false, true, &mut l3, &mut carol_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&carol_tok, false, true, &mut l5, &mut carol_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_big).unwrap();
            assert_eq!(read_u64(&carol_rcpt_dat, R_OFF_SHARES), 500_000_000);
        }
        {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, now + 60, 500_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut c_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&carol, true, false, &mut l0, &mut c_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&carol_rcpt, false, true, &mut l3, &mut carol_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&carol_tok, false, true, &mut l6, &mut carol_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd).unwrap();
            assert_eq!(read_spl_balance(&carol_tok_dat), 2_000_000, "Carol recovers exact 100% of deposit!");
            assert_eq!(read_spl_balance(&vault_tok_dat), 1);
        }
    }

    // -----------------------------------------------------------------------
    // 14. Dust-Safe PDA Creation for `VaultReceipt` (`0x11`) & `MarketPosition` (`0x21`)
    //     (With Full Real PDA Seed Derivation Verification in MockSyscallStubs)
    // -----------------------------------------------------------------------
    #[test]
    fn test_dust_safe_pda_creation_receipt_and_position() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();

        let mint = Pubkey::new_from_array([0x41u8; 32]);
        let (vault_pda, _) = derive_vault_pda(&h.program_id, &h.pda, &mint);
        let vault_tok = Pubkey::new_from_array([0x42u8; 32]);
        let venue_dest = Pubkey::new_from_array([0x43u8; 32]);
        let (m_pda, _) = derive_market_pda(&h.program_id, &h.pda, 42);
        let m_escrow = Pubkey::new_from_array([0x44u8; 32]);
        let user = Pubkey::new_from_array([0x45u8; 32]);
        let user_tok = Pubkey::new_from_array([0x46u8; 32]);
        let (rcpt_pda, _) = derive_receipt_pda(&h.program_id, &vault_pda, &user);
        let (pos_pda, _) = derive_position_pda(&h.program_id, &m_pda, &user);

        let mut mint_dat = make_spl_mint_bytes(6, true);
        let mut vault_dat = vec![0u8; VAULT_STATE_LEN];
        let mut vault_tok_dat = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 0, 0);
        let mut venue_dest_dat = make_spl_token_acct_bytes(&mint, &h.operator, 0, 1, 0, 0);
        let mut m_dat = vec![0u8; MARKET_STATE_LEN];
        let mut m_escrow_dat = make_spl_token_acct_bytes(&mint, &m_pda, 0, 1, 0, 0);
        let mut user_tok_dat = make_spl_token_acct_bytes(&mint, &user, 500_000, 1, 0, 0);
        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // Init vault & market first
        {
            let ix = build_init_vault_ix(now + 60, 500_000, 0);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6) = (1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, false, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, false, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }
        {
            let ix = build_create_market_ix(now + 60, 42, now + 500, now + 600, 409, [0x42u8; 32]);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5) = (1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&m_escrow, false, false, &mut l4, &mut m_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l5, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }

        // VaultDeposit (`0x11`) with dust-griefed `receipt_pda` (1 lamport) -> Transfer(2) + Allocate(8) + Assign(1)
        {
            clear_cpi_log();
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 100_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8, mut l9) =
                (10_000_000, 1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut rcpt_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let mut sys_dat = Vec::new();
            let accts = [
                AccountInfo::new(&user, true, true, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&rcpt_pda, false, true, &mut l3, &mut rcpt_dat, &sys_owner, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&user_tok, false, true, &mut l5, &mut user_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
                AccountInfo::new(&system_program::ID, false, false, &mut l9, &mut sys_dat, &sys_owner, true, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix),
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

        // PlaceBet (`0x21`) with fresh `position_pda` (0 lamports) -> CreateAccount(0) with verified PDA signer seed
        {
            clear_cpi_log();
            let ix = build_place_bet_ix(now + 60, SIDE_YES, 100_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8, mut l9) =
                (10_000_000, 1, 1, 0, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut pos_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let mut sys_dat = Vec::new();
            let accts = [
                AccountInfo::new(&user, true, true, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                AccountInfo::new(&pos_pda, false, true, &mut l3, &mut pos_dat, &sys_owner, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&user_tok, false, true, &mut l5, &mut user_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&m_escrow, false, true, &mut l6, &mut m_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
                AccountInfo::new(&system_program::ID, false, false, &mut l9, &mut sys_dat, &sys_owner, true, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix),
                Err(ProgramError::AccountDataTooSmall)
            );
            assert_eq!(take_cpi_log(), vec![(system_program::ID, 0u32, 1usize)]);
        }
    }

    // -----------------------------------------------------------------------
    // 15. Zero-Copy `Sysvar1nstructions` Extreme Boundaries (`cur_idx = 31`,
    //     `ix[0]` AdvanceNonce, `u16::MAX` Overflow Fuzzing & Nonce+Garbage)
    // -----------------------------------------------------------------------
    #[test]
    fn test_zero_copy_sysvar_extreme_boundaries_and_overflow_guards() {
        let pid = TEST_PROGRAM_ID;
        let payload_1200 = vec![0x33u8; 1_200];
        let mut big_ixs: Vec<(&Pubkey, &[u8])> = Vec::with_capacity(32);
        for _ in 0..32 {
            big_ixs.push((&pid, &payload_1200));
        }

        // 1. 32 x 1,200B with cur_idx = 31 (last instruction) -> PASS
        let mut buf_cur31 = build_sysvar_ix_bytes(&big_ixs);
        let tail = buf_cur31.len() - 2;
        write_u16(&mut buf_cur31, tail, 31);
        {
            let mut lam = 1;
            let owner = sysvar::ID;
            let info = AccountInfo::new(
                &sysvar::instructions::ID,
                false,
                false,
                &mut lam,
                &mut buf_cur31,
                &owner,
                false,
                0,
            );
            reject_durable_nonce(&info).unwrap();
        }

        // 2. AdvanceNonceAccount at canonical ix[0] + trailing garbage -> structural corruption (6002)
        let mut nonce_and_garbage = build_sysvar_ix_bytes(&[
            (&system_program::ID, &SYSTEM_ADVANCE_NONCE_DISC),
            (&pid, &[1, 2, 3]),
        ]);
        let body_len = nonce_and_garbage.len() - 2;
        nonce_and_garbage.truncate(body_len);
        nonce_and_garbage.push(0xFF); // 1 trailing garbage byte
        nonce_and_garbage.extend_from_slice(&1u16.to_le_bytes()); // cur_idx = 1
        {
            let mut lam = 1;
            let owner = sysvar::ID;
            let info = AccountInfo::new(
                &sysvar::instructions::ID,
                false,
                false,
                &mut lam,
                &mut nonce_and_garbage,
                &owner,
                false,
                0,
            );
            assert_eq!(
                reject_durable_nonce(&info),
                Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))
            );
        }

        // 3. Extreme u16::MAX field values (num_ix, num_accts, ix_data_len) -> cleanly 6002 (zero panics!)
        let max_num_ix = vec![0xFFu8, 0xFF, 0, 0, 0, 0, 0, 0];
        let mut max_num_accts = build_sysvar_ix_bytes(&[(&pid, &[1, 2])]);
        let off0 = usize::from(read_u16(&max_num_accts, 2));
        write_u16(&mut max_num_accts, off0, u16::MAX);
        let mut max_data_len = build_sysvar_ix_bytes(&[(&pid, &[1, 2])]);
        let data_len_off = off0 + 2 + 32;
        write_u16(&mut max_data_len, data_len_off, u16::MAX);

        for mut bad_buf in [max_num_ix, max_num_accts, max_data_len] {
            let mut lam = 1;
            let owner = sysvar::ID;
            let info = AccountInfo::new(
                &sysvar::instructions::ID,
                false,
                false,
                &mut lam,
                &mut bad_buf,
                &owner,
                false,
                0,
            );
            assert_eq!(
                reject_durable_nonce(&info),
                Err(ProgramError::Custom(ERR_INVALID_INSTRUCTIONS_SYSVAR))
            );
        }
    }

    // -----------------------------------------------------------------------
    // 16. HIGH-1: Managed-Liquid Ledger Donation Immunity, Empty-Vault Return
    //     Guard, 9-Dec JitoSOL Scaling & Multi-Victim `VIRTUAL_SHARES = 1_000`
    // -----------------------------------------------------------------------
    #[test]
    fn test_high1_managed_liquid_donation_immunity_jitosol_9dec_scaling_and_empty_return_block() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();
        h.publish_fresh_checkpoint(now).unwrap();

        let mint = Pubkey::new_from_array([0x71u8; 32]);
        let (vault_pda, _) = derive_vault_pda(&h.program_id, &h.pda, &mint);
        let vault_tok = Pubkey::new_from_array([0x72u8; 32]);
        let venue_dest = Pubkey::new_from_array([0x73u8; 32]);
        let attacker = Pubkey::new_from_array([0x74u8; 32]);
        let attacker_tok = Pubkey::new_from_array([0x75u8; 32]);
        let (attacker_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_pda, &attacker);

        let mut mint_dat = make_spl_mint_bytes(6, true);
        let mut vault_dat = vec![0u8; VAULT_STATE_LEN];
        // Pre-fund vault_token_acct with an unsolicited 50M SPL donation BEFORE InitVault!
        let mut vault_tok_dat = make_spl_token_acct_bytes(&mint, &vault_pda, 50_000_000, 1, 0, 0);
        let mut venue_dest_dat = make_spl_token_acct_bytes(&mint, &h.operator, 10_000_000, 1, 0, 0);
        let mut attacker_tok_dat = make_spl_token_acct_bytes(&mint, &attacker, 10_000_000, 1, 0, 0);
        let mut attacker_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];

        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // 1. InitVault with pre-existing unsolicited 50M SPL balance -> managed_liquid_raw MUST start at 0!
        {
            let ix = build_init_vault_ix(now + 60, 100_000_000, 0);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6) = (1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, false, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, false, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_MANAGED_LIQUID_RAW), 0);
        }

        // 2. VaultReturn into 0-share empty vault rejected with ERR_ZERO_AMOUNT (prevents stranding yield!)
        {
            let ix_ret = build_u64_ix(IX_VAULT_RETURN, now + 60, 1_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l4, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_ret),
                Err(ProgramError::Custom(ERR_ZERO_AMOUNT))
            );
        }

        // 3. Attacker deposits 1 wei + sends ANOTHER 50M unsolicited SPL donation directly into vault_tok!
        {
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 1);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&attacker, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&attacker_rcpt, false, true, &mut l3, &mut attacker_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&attacker_tok, false, true, &mut l5, &mut attacker_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
            assert_eq!(read_u64(&attacker_rcpt_dat, R_OFF_SHARES), 1_000);
            assert_eq!(read_u64(&vault_dat, V_OFF_MANAGED_LIQUID_RAW), 1);
        }
        // Simulate raw SPL transfer donation of +50_000_000 directly to vault_tok (now 100_000_001 SPL!)
        let donated_bal = read_spl_balance(&vault_tok_dat) + 50_000_000;
        write_u64(&mut vault_tok_dat, 64, donated_bal);
        assert_eq!(read_spl_balance(&vault_tok_dat), 100_000_001);

        // 4. 5 consecutive victims deposit 1_000_000 each -> EVERY victim gets exact 1_000_000_000 shares!
        let mut victims = Vec::new();
        for i in 0..5u8 {
            let v = Pubkey::new_from_array([0x80u8 + i; 32]);
            let v_tok = Pubkey::new_from_array([0x90u8 + i; 32]);
            let (v_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_pda, &v);
            let mut v_tok_dat = make_spl_token_acct_bytes(&mint, &v, 1_000_000, 1, 0, 0);
            let mut v_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 1_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&v, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&v_rcpt, false, true, &mut l3, &mut v_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&v_tok, false, true, &mut l5, &mut v_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
            assert_eq!(read_u64(&v_rcpt_dat, R_OFF_SHARES), 1_000_000_000);
            victims.push((v, v_tok, v_tok_dat, v_rcpt, v_rcpt_dat));
        }
        assert_eq!(read_u64(&vault_dat, V_OFF_MANAGED_LIQUID_RAW), 5_000_001);

        // 5. VaultAllocate MUST reject spending unsolicited SPL donations (`5_000_002 > managed_liquid 5_000_001`)!
        {
            let ix_alloc = build_vault_allocate_ix(now + 60, 5_000_002, VENUE_PACIFICA, 3, 0, 10_200, 23_000, 10_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_alloc),
                Err(ProgramError::Custom(ERR_INSUFFICIENT_LIQUIDITY))
            );
        }

        // 6. Attacker withdraws 1_000 shares -> gets EXACT 1 wei back (ZERO stolen from donations or victims!)
        {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, now + 60, 1_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&attacker, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&attacker_rcpt, false, true, &mut l3, &mut attacker_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&attacker_tok, false, true, &mut l6, &mut attacker_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd).unwrap();
            assert_eq!(read_spl_balance(&attacker_tok_dat), 10_000_000);
        }

        // 7. Every victim withdraws 1_000_000_000 shares -> recovers EXACT 1_000_000!
        for (v, v_tok, mut v_tok_dat, v_rcpt, mut v_rcpt_dat) in victims {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, now + 60, 1_000_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&v, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&v_rcpt, false, true, &mut l3, &mut v_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&v_tok, false, true, &mut l6, &mut v_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd).unwrap();
            assert_eq!(read_spl_balance(&v_tok_dat), 1_000_000);
        }
        assert_eq!(read_u64(&vault_dat, V_OFF_MANAGED_LIQUID_RAW), 0);
        assert_eq!(read_u64(&vault_dat, V_OFF_TOTAL_SHARES), 0);

        // 8. 9-dec JitoSOL scaling: 18M JitoSOL (`18_000_000 * 10^9` raw lamports) round-trips cleanly without u64 overflow!
        let jitosol_18m: u64 = 18_000_000u64 * 1_000_000_000u64;
        let shares_18m = compute_deposit_shares(jitosol_18m, 0, 0, 0).unwrap();
        assert_eq!(shares_18m, 18_000_000_000_000_000_000u64);
        let payout_18m = compute_withdraw_payout(shares_18m, jitosol_18m, 0, 0, shares_18m).unwrap();
        assert_eq!(payout_18m, jitosol_18m);

        // 9. Multi-victim internal-offset inflation stress proof (10 consecutive victims):
        //    Even if attacker somehow controlled internal assets = 1_000_001 with 1_000 shares,
        //    after 10 victims deposit 1_000_000 each, attacker STILL loses ~50% of donated capital!
        let mut assets = 1_000_001u64;
        let mut total_shares = 1_000u64;
        for _ in 0..10 {
            let s = compute_deposit_shares(1_000_000, assets, 0, total_shares).unwrap();
            assert!(s >= 1_900);
            assets += 1_000_000;
            total_shares += s;
        }
        let attacker_exit = compute_withdraw_payout(1_000, assets, 0, 0, total_shares).unwrap();
        assert!(
            attacker_exit < 550_000,
            "Multi-victim attacker must lose capital (got {} vs 1_000_001 spent)",
            attacker_exit
        );
    }

    // -----------------------------------------------------------------------
    // 17. HIGH-2: `0x15 VaultRealizeLoss` — Admin-Only, Pause Survival,
    //     Pro-Rata Loss Socialization & Locked-Yield Clamping
    // -----------------------------------------------------------------------
    #[test]
    fn test_high2_vault_realize_loss_socialization_pause_survival_and_locked_yield_clamping() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();
        h.publish_fresh_checkpoint(now).unwrap();

        let mint = Pubkey::new_from_array([0x31u8; 32]);
        let (vault_pda, _) = derive_vault_pda(&h.program_id, &h.pda, &mint);
        let vault_tok = Pubkey::new_from_array([0x32u8; 32]);
        let venue_dest = Pubkey::new_from_array([0x33u8; 32]);
        let alice = Pubkey::new_from_array([0x34u8; 32]);
        let alice_tok = Pubkey::new_from_array([0x35u8; 32]);
        let bob = Pubkey::new_from_array([0x36u8; 32]);
        let bob_tok = Pubkey::new_from_array([0x37u8; 32]);
        let (alice_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_pda, &alice);
        let (bob_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_pda, &bob);

        let mut mint_dat = make_spl_mint_bytes(6, true);
        let mut vault_dat = vec![0u8; VAULT_STATE_LEN];
        let mut vault_tok_dat = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 0, 0);
        let mut venue_dest_dat = make_spl_token_acct_bytes(&mint, &h.operator, 500_000, 1, 0, 0);
        let mut alice_tok_dat = make_spl_token_acct_bytes(&mint, &alice, 1_000_000, 1, 0, 0);
        let mut bob_tok_dat = make_spl_token_acct_bytes(&mint, &bob, 1_000_000, 1, 0, 0);
        let mut alice_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];
        let mut bob_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];

        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // InitVault (vesting = 100s) + Alice & Bob deposit 1_000_000 each
        {
            let ix = build_init_vault_ix(now + 60, 2_000_000, 100);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6) = (1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, false, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, false, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }
        for (u, ut, utd, ur, urd) in [
            (alice, alice_tok, &mut alice_tok_dat, alice_rcpt, &mut alice_rcpt_dat),
            (bob, bob_tok, &mut bob_tok_dat, bob_rcpt, &mut bob_rcpt_dat),
        ] {
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 1_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&u, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&ur, false, true, &mut l3, urd, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&ut, false, true, &mut l5, utd, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }

        // Allocate 800_000 to venue
        {
            let ix_alloc = build_vault_allocate_ix(now + 60, 800_000, VENUE_PACIFICA, 3, 0, 10_200, 23_000, 10_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_alloc).unwrap();
        }

        // Pause Guardian -> `0x15 VaultRealizeLoss` enforces admin-only, non-zero, <= allocated, no durable nonce, AND works while paused!
        h.invoke_as(true, true, &sysvar::instructions::ID, None, &build_ts_only_ix(IX_EMERGENCY_PAUSE, now + 60)).unwrap();
        {
            // Operator rejected -> ERR_UNAUTHORIZED (6006)
            let ix = build_u64_ix(IX_VAULT_REALIZE_LOSS, now + 60, 200_000);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix),
                Err(ProgramError::Custom(ERR_UNAUTHORIZED))
            );
        }
        {
            // Admin: durable nonce rejected (6003), 0 rejected (6032), > allocated rejected (6033), 200_000 SUCCEEDS while paused!
            let ix_zero = build_u64_ix(IX_VAULT_REALIZE_LOSS, now + 60, 0);
            let ix_over = build_u64_ix(IX_VAULT_REALIZE_LOSS, now + 60, 800_001);
            let ix_ok = build_u64_ix(IX_VAULT_REALIZE_LOSS, now + 60, 200_000);
            let mut adv_sv = build_sysvar_ix_bytes(&[
                (&system_program::ID, &SYSTEM_ADVANCE_NONCE_DISC),
                (&h.program_id, &ix_ok),
            ]);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let accts_nonce = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut adv_sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts_nonce, &ix_ok),
                Err(ProgramError::Custom(ERR_DURABLE_NONCE_FORBIDDEN))
            );

            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_zero),
                Err(ProgramError::Custom(ERR_ZERO_AMOUNT))
            );
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_over),
                Err(ProgramError::Custom(ERR_LOSS_EXCEEDS_ALLOCATED))
            );
            process_instruction(&h.program_id, &accts, &ix_ok).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_ALLOCATED_RAW), 600_000);
        }

        // Return remaining 600_000 principal while paused -> Alice & Bob withdraw pro-rata (~900_000 each)!
        {
            let ix_ret = build_u64_ix(IX_VAULT_RETURN, now + 60, 600_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l4, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_ret).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_ALLOCATED_RAW), 0);
            assert_eq!(read_u64(&vault_dat, V_OFF_MANAGED_LIQUID_RAW), 1_800_000);
        }
        for (u, ut, utd, ur, urd) in [
            (alice, alice_tok, &mut alice_tok_dat, alice_rcpt, &mut alice_rcpt_dat),
            (bob, bob_tok, &mut bob_tok_dat, bob_rcpt, &mut bob_rcpt_dat),
        ] {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, now + 60, 1_000_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&u, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&ur, false, true, &mut l3, urd, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&ut, false, true, &mut l6, utd, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd).unwrap();
            let bal = read_spl_balance(utd);
            assert!(
                (899_999..=900_000).contains(&bal),
                "Expected 50/50 pro-rata loss socialization (~900k), got {}",
                bal
            );
        }

        // Locked-yield clamping cases under `0x15 VaultRealizeLoss`:
        // Setup synthetic vault state: managed_liquid=100_000, allocated=900_000, locked_yield=200_000 at t=now (vesting=100s)
        write_u64(&mut vault_dat, V_OFF_MANAGED_LIQUID_RAW, 100_000);
        write_u64(&mut vault_dat, V_OFF_ALLOCATED_RAW, 900_000);
        write_u64(&mut vault_dat, V_OFF_LOCKED_YIELD_RAW, 200_000);
        write_i64(&mut vault_dat, V_OFF_YIELD_LOCK_TS, now);

        // Case A at t = now + 20 (cur_locked = 160_000): small loss 100_000 -> new_total = 900_000 > 160_000 -> preserves schedule (no double-decay!)
        set_clock_ts(now + 20);
        {
            let ix = build_u64_ix(IX_VAULT_REALIZE_LOSS, now + 80, 100_000);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_ALLOCATED_RAW), 800_000);
            assert_eq!(read_u64(&vault_dat, V_OFF_LOCKED_YIELD_RAW), 200_000);
            assert_eq!(read_i64(&vault_dat, V_OFF_YIELD_LOCK_TS), now);
        }

        // Case B at t = now + 20 (cur_locked = 160_000): huge loss 750_000 -> new_total = 150_000 < 160_000
        // Clamps active locked yield to EXACT 150_000 at `now + 20` WITHOUT extending the original deadline (`now + 100`)!
        {
            let ix = build_u64_ix(IX_VAULT_REALIZE_LOSS, now + 80, 750_000);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_ALLOCATED_RAW), 50_000);
            let new_locked = read_u64(&vault_dat, V_OFF_LOCKED_YIELD_RAW);
            let new_ts = read_i64(&vault_dat, V_OFF_YIELD_LOCK_TS);
            assert_eq!(new_locked, 187_500);
            assert_eq!(new_ts, now, "Realized-loss clamp must NEVER extend yield_lock_ts!");
            assert_eq!(current_locked_yield(new_locked, new_ts, 100, now + 20), 150_000);
            assert_eq!(current_locked_yield(new_locked, new_ts, 100, now + 60), 75_000);
            assert_eq!(current_locked_yield(new_locked, new_ts, 100, now + 100), 0);
        }

        // Case C: 100% wipeout (managed_liquid=0, allocated=50_000, loss=50_000) -> locked_yield_raw=0, yield_lock_ts=0
        write_u64(&mut vault_dat, V_OFF_MANAGED_LIQUID_RAW, 0);
        {
            let ix = build_u64_ix(IX_VAULT_REALIZE_LOSS, now + 80, 50_000);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_ALLOCATED_RAW), 0);
            assert_eq!(read_u64(&vault_dat, V_OFF_LOCKED_YIELD_RAW), 0);
            assert_eq!(read_i64(&vault_dat, V_OFF_YIELD_LOCK_TS), 0);
        }
    }

    // -----------------------------------------------------------------------
    // 18. HIGH-3: Full LP Exit Blocked While `allocated_raw > 0` or `locked_yield > 0`
    // -----------------------------------------------------------------------
    #[test]
    fn test_high3_full_exit_blocked_when_allocated_or_locked_yield_nonzero() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();
        h.publish_fresh_checkpoint(now).unwrap();

        let mint = Pubkey::new_from_array([0x21u8; 32]);
        let (vault_pda, _) = derive_vault_pda(&h.program_id, &h.pda, &mint);
        let vault_tok = Pubkey::new_from_array([0x22u8; 32]);
        let venue_dest = Pubkey::new_from_array([0x23u8; 32]);
        let alice = Pubkey::new_from_array([0x24u8; 32]);
        let alice_tok = Pubkey::new_from_array([0x25u8; 32]);
        let (alice_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_pda, &alice);

        let mut mint_dat = make_spl_mint_bytes(6, true);
        let mut vault_dat = vec![0u8; VAULT_STATE_LEN];
        let mut vault_tok_dat = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 0, 0);
        let mut venue_dest_dat = make_spl_token_acct_bytes(&mint, &h.operator, 500_000, 1, 0, 0);
        let mut alice_tok_dat = make_spl_token_acct_bytes(&mint, &alice, 2_000_000, 1, 0, 0);
        let mut alice_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];

        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // InitVault (vesting = 1_000s), Alice deposits 1_000_000, return +200_000 yield, allocate 100_000
        // State: managed_liquid = 1_100_000, allocated = 100_000, locked_yield = 200_000 -> vested = 1_000_000 <= liquid!
        {
            let ix = build_init_vault_ix(now + 60, 1_000_000, 1_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6) = (1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, false, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, false, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }
        {
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 1_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&alice, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&alice_rcpt, false, true, &mut l3, &mut alice_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&alice_tok, false, true, &mut l5, &mut alice_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }
        {
            let ix_ret = build_u64_ix(IX_VAULT_RETURN, now + 60, 200_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l4, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_ret).unwrap();
        }
        {
            let ix_alloc = build_vault_allocate_ix(now + 60, 100_000, VENUE_PACIFICA, 3, 0, 10_200, 23_000, 10_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_alloc).unwrap();
        }

        // 1. Full exit (1_000_000_000 == total_shares) blocked with `6026` even though vested payout (1M) <= liquid (1.1M)!
        {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, now + 60, 1_000_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&alice, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&alice_rcpt, false, true, &mut l3, &mut alice_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&alice_tok, false, true, &mut l6, &mut alice_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_wd),
                Err(ProgramError::Custom(ERR_INSUFFICIENT_LIQUIDITY))
            );
            assert_eq!(read_u64(&alice_rcpt_dat, R_OFF_SHARES), 1_000_000_000);
        }

        // 2. Return 100_000 principal (`allocated_raw == 0`, `locked_yield == 200_000 > 0`):
        //    Full exit is STILL blocked (`6026`), while partial exit succeeds!
        {
            let ix_ret = build_u64_ix(IX_VAULT_RETURN, now + 60, 100_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l4, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_ret).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_ALLOCATED_RAW), 0);
        }
        {
            let ix_full = build_u64_ix(IX_VAULT_WITHDRAW, now + 60, 1_000_000_000);
            let ix_part = build_u64_ix(IX_VAULT_WITHDRAW, now + 60, 500_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&alice, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&alice_rcpt, false, true, &mut l3, &mut alice_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&alice_tok, false, true, &mut l6, &mut alice_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_full),
                Err(ProgramError::Custom(ERR_INSUFFICIENT_LIQUIDITY))
            );
            process_instruction(&h.program_id, &accts, &ix_part).unwrap();
            assert_eq!(read_u64(&alice_rcpt_dat, R_OFF_SHARES), 500_000_000);
            assert_eq!(read_spl_balance(&alice_tok_dat), 1_500_000);
        }

        // 3. Advance past yield_vesting_secs (locked_yield == 0, allocated_raw == 0) -> full exit SUCCEEDS!
        set_clock_ts(now + 1_000);
        {
            let ix_full = build_u64_ix(IX_VAULT_WITHDRAW, now + 1_060, 500_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&alice, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&alice_rcpt, false, true, &mut l3, &mut alice_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&alice_tok, false, true, &mut l6, &mut alice_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_full).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_TOTAL_SHARES), 0);
            let bal = read_spl_balance(&alice_tok_dat);
            assert!(
                (2_199_998..=2_200_000).contains(&bal),
                "Alice must capture full +200k vested yield, got {}",
                bal
            );
        }
    }

    // -----------------------------------------------------------------------
    // 19. MEDIUM-1: Asymmetric Linear Yield Vesting Blocks BOTH Front-Run and
    //     Back-Run JIT Sandwiches + `current_locked_yield` Ceiling Boundaries
    // -----------------------------------------------------------------------
    #[test]
    fn test_medium1_asymmetric_linear_yield_vesting_blocks_front_and_back_run_jit_sandwich() {
        // Unit boundary checks for `current_locked_yield`
        assert_eq!(current_locked_yield(0, 1000, 100, 1050), 0);
        assert_eq!(current_locked_yield(500, 1000, 0, 1050), 0);
        assert_eq!(current_locked_yield(500, 1000, 100, 1000), 500);
        assert_eq!(current_locked_yield(500, 1000, 100, 995), 500); // backward clock skew fail-safe!
        assert_eq!(current_locked_yield(101, 1000, 10, 1003), 71); // ceil(101 * 7 / 10) == 71!
        assert_eq!(current_locked_yield(101, 1000, 10, 1009), 11); // ceil(101 * 1 / 10) == 11!
        assert_eq!(current_locked_yield(101, 1000, 10, 1010), 0);
        assert_eq!(current_locked_yield(u64::MAX, 1000, u64::MAX, 1001), u64::MAX - 1);

        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();

        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // --- Scenario A: Front-Run JIT Sandwich Blocked ---
        let mint_a = Pubkey::new_from_array([0xA8u8; 32]);
        let (vault_a, _) = derive_vault_pda(&h.program_id, &h.pda, &mint_a);
        let vault_tok_a = Pubkey::new_from_array([0xA9u8; 32]);
        let venue_a = Pubkey::new_from_array([0xAAu8; 32]);
        let alice = Pubkey::new_from_array([0xABu8; 32]);
        let alice_tok = Pubkey::new_from_array([0xACu8; 32]);
        let jit = Pubkey::new_from_array([0xADu8; 32]);
        let jit_tok = Pubkey::new_from_array([0xAEu8; 32]);
        let (alice_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_a, &alice);
        let (jit_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_a, &jit);

        let mut mint_a_dat = make_spl_mint_bytes(6, true);
        let mut vault_a_dat = vec![0u8; VAULT_STATE_LEN];
        let mut vault_tok_a_dat = make_spl_token_acct_bytes(&mint_a, &vault_a, 0, 1, 0, 0);
        let mut venue_a_dat = make_spl_token_acct_bytes(&mint_a, &h.operator, 1_000_000, 1, 0, 0);
        let mut alice_tok_dat = make_spl_token_acct_bytes(&mint_a, &alice, 1_000_000, 1, 0, 0);
        let mut jit_tok_dat = make_spl_token_acct_bytes(&mint_a, &jit, 9_000_000, 1, 0, 0);
        let mut alice_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];
        let mut jit_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];

        // InitVault with 86_400s vesting
        {
            let ix = build_init_vault_ix(now + 60, 10_000_000, 86_400);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6) = (1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_a, false, true, &mut l2, &mut vault_a_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint_a, false, false, &mut l3, &mut mint_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok_a, false, false, &mut l4, &mut vault_tok_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_a, false, false, &mut l5, &mut venue_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }
        // Alice deposits 1M; JIT front-runner deposits 9M right before VaultReturn(+200k)!
        for (u, ut, utd, ur, urd, amt) in [
            (alice, alice_tok, &mut alice_tok_dat, alice_rcpt, &mut alice_rcpt_dat, 1_000_000u64),
            (jit, jit_tok, &mut jit_tok_dat, jit_rcpt, &mut jit_rcpt_dat, 9_000_000u64),
        ] {
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, amt);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&u, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_a, false, true, &mut l2, &mut vault_a_dat, &h.program_id, false, 0),
                AccountInfo::new(&ur, false, true, &mut l3, urd, &h.program_id, false, 0),
                AccountInfo::new(&mint_a, false, false, &mut l4, &mut mint_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&ut, false, true, &mut l5, utd, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok_a, false, true, &mut l6, &mut vault_tok_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }
        // VaultReturn(+200k yield) locks 200k over 86_400s
        {
            let ix_ret = build_u64_ix(IX_VAULT_RETURN, now + 60, 200_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_a, false, true, &mut l2, &mut vault_a_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint_a, false, false, &mut l3, &mut mint_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_a, false, true, &mut l4, &mut venue_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok_a, false, true, &mut l5, &mut vault_tok_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_ret).unwrap();
            assert_eq!(read_u64(&vault_a_dat, V_OFF_LOCKED_YIELD_RAW), 200_000);
            assert_eq!(read_i64(&vault_a_dat, V_OFF_YIELD_LOCK_TS), now);
        }
        // Front-runner immediately exits at same second `now` -> gets ZERO yield (exact 9_000_000)!
        {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, now + 60, 9_000_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&jit, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_a, false, true, &mut l2, &mut vault_a_dat, &h.program_id, false, 0),
                AccountInfo::new(&jit_rcpt, false, true, &mut l3, &mut jit_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint_a, false, false, &mut l4, &mut mint_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok_a, false, true, &mut l5, &mut vault_tok_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&jit_tok, false, true, &mut l6, &mut jit_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd).unwrap();
            assert_eq!(read_spl_balance(&jit_tok_dat), 9_000_000, "Front-run JIT must steal 0 yield!");
        }
        // Second VaultReturn(+50_000) halfway through vesting (`now + 43_200`) stacks `prev_locked (100k) + 50k = 150k`!
        set_clock_ts(now + 43_200);
        {
            let ix_ret2 = build_u64_ix(IX_VAULT_RETURN, now + 43_260, 50_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_a, false, true, &mut l2, &mut vault_a_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint_a, false, false, &mut l3, &mut mint_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_a, false, true, &mut l4, &mut venue_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok_a, false, true, &mut l5, &mut vault_tok_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_ret2).unwrap();
            assert_eq!(read_u64(&vault_a_dat, V_OFF_LOCKED_YIELD_RAW), 150_000);
            assert_eq!(read_i64(&vault_a_dat, V_OFF_YIELD_LOCK_TS), now + 43_200);
        }

        // --- Scenario B: Back-Run JIT Sandwich Blocked (`full_assets` deposit pricing!) ---
        // JIT tries to back-run at `now + 43_201` by depositing 1_250_000 while 150k is still unvested!
        // Because `VaultDeposit` prices against `full_assets = 1_250_000` (INCLUDING locked yield),
        // JIT pays full post-yield NAV and steals ZERO yield from Alice even after waiting full vesting!
        set_clock_ts(now + 43_201);
        {
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 43_261, 1_250_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&jit, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_a, false, true, &mut l2, &mut vault_a_dat, &h.program_id, false, 0),
                AccountInfo::new(&jit_rcpt, false, true, &mut l3, &mut jit_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint_a, false, false, &mut l4, &mut mint_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&jit_tok, false, true, &mut l5, &mut jit_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok_a, false, true, &mut l6, &mut vault_tok_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }
        // Advance past full vesting (`now + 43_200 + 86_400`) -> JIT withdraws <= 1_250_000 (0 profit), Alice captures full +250_000!
        let fully_vested_ts = now + 43_200 + 86_400;
        set_clock_ts(fully_vested_ts);
        let jit_shares = read_u64(&jit_rcpt_dat, R_OFF_SHARES);
        {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, fully_vested_ts + 60, jit_shares);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&jit, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_a, false, true, &mut l2, &mut vault_a_dat, &h.program_id, false, 0),
                AccountInfo::new(&jit_rcpt, false, true, &mut l3, &mut jit_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint_a, false, false, &mut l4, &mut mint_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok_a, false, true, &mut l5, &mut vault_tok_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&jit_tok, false, true, &mut l6, &mut jit_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd).unwrap();
            assert!(
                read_spl_balance(&jit_tok_dat) <= 9_000_000,
                "Back-run JIT must steal 0 yield (got final bal {})",
                read_spl_balance(&jit_tok_dat)
            );
        }
        {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, fully_vested_ts + 60, 1_000_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&alice, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_a, false, true, &mut l2, &mut vault_a_dat, &h.program_id, false, 0),
                AccountInfo::new(&alice_rcpt, false, true, &mut l3, &mut alice_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint_a, false, false, &mut l4, &mut mint_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok_a, false, true, &mut l5, &mut vault_tok_a_dat, &spl_owner, false, 0),
                AccountInfo::new(&alice_tok, false, true, &mut l6, &mut alice_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd).unwrap();
            let alice_bal = read_spl_balance(&alice_tok_dat);
            assert!(
                (1_249_998..=1_250_000).contains(&alice_bal),
                "Honest LP Alice must claim full +250k yield, got {}",
                alice_bal
            );
        }
    }

    // -----------------------------------------------------------------------
    // 20. MEDIUM-2: `0x22 ResolveMarket` Admin-Only + `target_carry_bps` Consistency
    // -----------------------------------------------------------------------
    #[test]
    fn test_medium2_resolve_market_admin_only_and_target_carry_consistency() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();

        let mint = Pubkey::new_from_array([0xB0u8; 32]);
        let mut mint_dat = make_spl_mint_bytes(6, true);
        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // Create 3 markets with negative target_carry_bps = -50
        let mut make_market = |h: &mut Harness, id: u64, target: i64| -> (Pubkey, Vec<u8>) {
            let (m_pda, _) = derive_market_pda(&h.program_id, &h.pda, id);
            let escrow = Pubkey::new_from_array([0xB1u8.wrapping_add(id as u8); 32]);
            let mut m_dat = vec![0u8; MARKET_STATE_LEN];
            let mut esc_dat = make_spl_token_acct_bytes(&mint, &m_pda, 0, 1, 0, 0);
            let ix = build_create_market_ix(now + 60, id, now + 100, now + 100, target, [id as u8; 32]);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5) = (1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&escrow, false, false, &mut l4, &mut esc_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l5, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
            (m_pda, m_dat)
        };

        let (m1, mut m1_dat) = make_market(&mut h, 101, -50);
        let (m2, mut m2_dat) = make_market(&mut h, 102, -50);
        let (m3, mut m3_dat) = make_market(&mut h, 103, 409);

        set_clock_ts(now + 100);

        // 1. Active (non-revoked!) operator CANNOT resolve market -> ERR_UNAUTHORIZED (6006)!
        {
            let ix = build_resolve_market_ix(now + 160, OUTCOME_YES, -50);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m1, false, true, &mut l2, &mut m1_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix),
                Err(ProgramError::Custom(ERR_UNAUTHORIZED))
            );
        }

        // 2. Contradictory outcome vs `target_carry_bps` (-50) rejected with `InvalidArgument`;
        //    exact boundary `realized == -50` succeeds for `OUTCOME_YES`!
        {
            let ix_bad_yes = build_resolve_market_ix(now + 160, OUTCOME_YES, -51);
            let ix_bad_no = build_resolve_market_ix(now + 160, OUTCOME_NO, -50);
            let ix_ok_yes = build_resolve_market_ix(now + 160, OUTCOME_YES, -50);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m1, false, true, &mut l2, &mut m1_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_bad_yes),
                Err(ProgramError::InvalidArgument)
            );
            assert_eq!(
                process_instruction(&h.program_id, &accts, &ix_bad_no),
                Err(ProgramError::InvalidArgument)
            );
            process_instruction(&h.program_id, &accts, &ix_ok_yes).unwrap();
            assert_eq!(m1_dat[M_OFF_OUTCOME], OUTCOME_YES);
        }

        // 3. Exact boundary `realized == -51 < -50` succeeds for `OUTCOME_NO`!
        {
            let ix_ok_no = build_resolve_market_ix(now + 160, OUTCOME_NO, -51);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m2, false, true, &mut l2, &mut m2_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_ok_no).unwrap();
            assert_eq!(m2_dat[M_OFF_OUTCOME], OUTCOME_NO);
        }

        // 4. `OUTCOME_INVALID` accepts any `realized_carry_bps` (e.g. `i64::MIN`)!
        {
            let ix_inv = build_resolve_market_ix(now + 160, OUTCOME_INVALID, i64::MIN);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m3, false, true, &mut l2, &mut m3_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_inv).unwrap();
            assert_eq!(m3_dat[M_OFF_OUTCOME], OUTCOME_INVALID);
        }
    }

    // -----------------------------------------------------------------------
    // 21. MEDIUM-3: `strict_custodial` Allows Delegated/Close-Auth User & Venue
    //     ATAs While Strictly Blocking Delegated Custodial Vault/Escrow Accounts
    // -----------------------------------------------------------------------
    #[test]
    fn test_medium3_strict_custodial_allows_delegated_user_atas_and_blocks_delegated_vault_escrow() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();
        h.publish_fresh_checkpoint(now).unwrap();

        let mint = Pubkey::new_from_array([0x11u8; 32]);
        let (vault_pda, _) = derive_vault_pda(&h.program_id, &h.pda, &mint);
        let vault_tok = Pubkey::new_from_array([0x12u8; 32]);
        let venue_dest = Pubkey::new_from_array([0x13u8; 32]);
        let user = Pubkey::new_from_array([0x14u8; 32]);
        let user_tok = Pubkey::new_from_array([0x15u8; 32]);
        let (user_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_pda, &user);

        let (m_pda, _) = derive_market_pda(&h.program_id, &h.pda, 77);
        let m_escrow = Pubkey::new_from_array([0x16u8; 32]);
        let (u_pos, _) = derive_position_pda(&h.program_id, &m_pda, &user);

        let mut mint_dat = make_spl_mint_bytes(6, true);
        let mut vault_dat = vec![0u8; VAULT_STATE_LEN];
        let mut vault_tok_dat = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 0, 0);
        // External venue_dest & user_tok have BOTH delegate_option=1, delegated_amount=500, and close_authority=1!
        let mut venue_dest_dat = make_spl_token_acct_bytes(&mint, &h.operator, 500_000, 1, 1, 1);
        write_u64(&mut venue_dest_dat, 121, 500);
        let mut user_tok_dat = make_spl_token_acct_bytes(&mint, &user, 2_000_000, 1, 1, 1);
        write_u64(&mut user_tok_dat, 121, 500);
        let mut user_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];

        let mut m_dat = vec![0u8; MARKET_STATE_LEN];
        let mut m_escrow_dat = make_spl_token_acct_bytes(&mint, &m_pda, 0, 1, 0, 0);
        let mut u_pos_dat = vec![0u8; POSITION_STATE_LEN];

        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // 1. Delegated `vault_token_acct` rejected in InitVault (`6025`), while delegated `allowed_venue_dest` SUCCEEDS!
        {
            let ix = build_init_vault_ix(now + 60, 1_000_000, 0);
            let mut bad_vault_tok = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 1, 0);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6) = (1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let bad_accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, false, &mut l4, &mut bad_vault_tok, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, false, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &bad_accts, &ix),
                Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))
            );

            let ok_accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, false, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, false, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &ok_accts, &ix).unwrap();
        }

        // 2. Delegated user ATA succeeds across VaultDeposit -> VaultAllocate -> VaultReturn -> VaultWithdraw!
        {
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 500_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&user, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&user_rcpt, false, true, &mut l3, &mut user_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&user_tok, false, true, &mut l5, &mut user_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }
        {
            let ix_alloc = build_vault_allocate_ix(now + 60, 200_000, VENUE_PACIFICA, 3, 0, 10_200, 23_000, 10_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_alloc).unwrap();
        }
        {
            let ix_ret = build_u64_ix(IX_VAULT_RETURN, now + 60, 200_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l4, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_ret).unwrap();
        }
        {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, now + 60, 500_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&user, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&user_rcpt, false, true, &mut l3, &mut user_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&user_tok, false, true, &mut l6, &mut user_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd).unwrap();
            assert_eq!(read_spl_balance(&user_tok_dat), 2_000_000);
        }

        // 3. Delegated `escrow_token_acct` rejected (`6025`), while delegated `bettor_token_acct` succeeds in PlaceBet & ClaimPayout!
        {
            let ix = build_create_market_ix(now + 60, 77, now + 100, now + 100, 400, [0x77u8; 32]);
            let mut bad_esc = make_spl_token_acct_bytes(&mint, &m_pda, 0, 1, 0, 1);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5) = (1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let bad_accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&m_escrow, false, false, &mut l4, &mut bad_esc, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l5, &mut sv, &sv_owner, false, 0),
            ];
            assert_eq!(
                process_instruction(&h.program_id, &bad_accts, &ix),
                Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT))
            );

            let ok_accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&m_escrow, false, false, &mut l4, &mut m_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l5, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &ok_accts, &ix).unwrap();
        }
        {
            let ix_bet = build_place_bet_ix(now + 60, SIDE_YES, 250_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&user, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                AccountInfo::new(&u_pos, false, true, &mut l3, &mut u_pos_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&user_tok, false, true, &mut l5, &mut user_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&m_escrow, false, true, &mut l6, &mut m_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_bet).unwrap();
        }
        set_clock_ts(now + 100);
        {
            let ix_res = build_resolve_market_ix(now + 160, OUTCOME_YES, 400);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_res).unwrap();
        }
        {
            let ix_claim = build_ts_only_ix(IX_CLAIM_PAYOUT, now + 160);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&user, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&m_pda, false, true, &mut l2, &mut m_dat, &h.program_id, false, 0),
                AccountInfo::new(&u_pos, false, true, &mut l3, &mut u_pos_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&m_escrow, false, true, &mut l5, &mut m_escrow_dat, &spl_owner, false, 0),
                AccountInfo::new(&user_tok, false, true, &mut l6, &mut user_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_claim).unwrap();
            assert_eq!(read_spl_balance(&user_tok_dat), 2_000_000);
        }
    }

    // -----------------------------------------------------------------------
    // 22. LOW-1 (`RevokeOperator` Clears Matching `pending_admin`) &
    //     LOW-3 (`realized_yield_raw.saturating_add`)
    // -----------------------------------------------------------------------
    #[test]
    fn test_low1_revoke_operator_clears_matching_pending_admin_and_low3_saturating_yield_counter() {
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);

        // LOW-1A: pending_admin == revoked operator -> BOTH pending_admin & eta cleared!
        let mut h = Harness::new();
        h.init_default().unwrap();
        h.invoke_as(
            false,
            true,
            &sysvar::instructions::ID,
            None,
            &build_propose_admin_transfer_ix(now + 60, h.operator.to_bytes()),
        )
        .unwrap();
        let eta = read_i64(&h.pda_data, OFF_PENDING_ADMIN_ETA);
        assert!(eta > now);
        assert_eq!(&h.pda_data[OFF_PENDING_ADMIN..OFF_PENDING_ADMIN + 32], h.operator.as_ref());

        h.invoke_as(
            false,
            true,
            &sysvar::instructions::ID,
            None,
            &build_ts_only_ix(IX_REVOKE_OPERATOR, now + 60),
        )
        .unwrap();
        assert_eq!(&h.pda_data[OFF_OPERATOR..OFF_OPERATOR + 32], &[0u8; 32]);
        assert_eq!(&h.pda_data[OFF_PENDING_ADMIN..OFF_PENDING_ADMIN + 32], &[0u8; 32]);
        assert_eq!(read_i64(&h.pda_data, OFF_PENDING_ADMIN_ETA), 0);

        // Even after timelock matures, revoked operator cannot accept admin transfer (`6010`)!
        set_clock_ts(eta);
        assert_eq!(
            h.invoke_with_signer(
                &h.operator.clone(),
                true,
                &sysvar::instructions::ID,
                None,
                &build_ts_only_ix(IX_ACCEPT_ADMIN_TRANSFER, eta + 60),
            ),
            Err(ProgramError::Custom(ERR_NO_PENDING_PROPOSAL))
        );

        // LOW-1B: pending_admin != revoked operator -> unrelated pending_admin PRESERVED!
        set_clock_ts(now);
        let mut h2 = Harness::new();
        h2.init_default().unwrap();
        let other_admin = Pubkey::new_from_array([0xDDu8; 32]);
        h2.invoke_as(
            false,
            true,
            &sysvar::instructions::ID,
            None,
            &build_propose_admin_transfer_ix(now + 60, other_admin.to_bytes()),
        )
        .unwrap();
        h2.invoke_as(
            false,
            true,
            &sysvar::instructions::ID,
            None,
            &build_ts_only_ix(IX_REVOKE_OPERATOR, now + 60),
        )
        .unwrap();
        assert_eq!(&h2.pda_data[OFF_PENDING_ADMIN..OFF_PENDING_ADMIN + 32], other_admin.as_ref());
        assert!(read_i64(&h2.pda_data, OFF_PENDING_ADMIN_ETA) > now);

        // LOW-3: `realized_yield_raw` saturates at `u64::MAX` instead of DoS-ing `0x13 VaultReturn`!
        let mint = Pubkey::new_from_array([0xDEu8; 32]);
        let (vault_pda, _) = derive_vault_pda(&h2.program_id, &h2.pda, &mint);
        let vault_tok = Pubkey::new_from_array([0xDFu8; 32]);
        let venue_dest = Pubkey::new_from_array([0xE4u8; 32]);
        let lp = Pubkey::new_from_array([0xE5u8; 32]);
        let lp_tok = Pubkey::new_from_array([0xE6u8; 32]);
        let (lp_rcpt, _) = derive_receipt_pda(&h2.program_id, &vault_pda, &lp);
        let mut mint_dat = make_spl_mint_bytes(6, true);
        let mut vault_dat = vec![0u8; VAULT_STATE_LEN];
        let mut vault_tok_dat = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 0, 0);
        let mut venue_dest_dat = make_spl_token_acct_bytes(&mint, &h2.admin, 1_000, 1, 0, 0);
        let mut lp_tok_dat = make_spl_token_acct_bytes(&mint, &lp, 1_000, 1, 0, 0);
        let mut lp_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];
        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        {
            let ix = build_init_vault_ix(now + 60, 1_000_000, 0);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6) = (1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h2.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h2.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h2.pda, false, false, &mut l1, &mut h2.pda_data, &h2.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h2.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, false, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, false, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h2.program_id, &accts, &ix).unwrap();
        }
        {
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 1_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h2.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&lp, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h2.pda, false, false, &mut l1, &mut h2.pda_data, &h2.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h2.program_id, false, 0),
                AccountInfo::new(&lp_rcpt, false, true, &mut l3, &mut lp_rcpt_dat, &h2.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&lp_tok, false, true, &mut l5, &mut lp_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h2.program_id, &accts, &ix).unwrap();
        }
        // Pre-fill telemetry counter near u64::MAX and return +100 excess -> saturates at u64::MAX!
        write_u64(&mut vault_dat, V_OFF_REALIZED_YIELD_RAW, u64::MAX - 10);
        {
            let ix_ret = build_u64_ix(IX_VAULT_RETURN, now + 60, 100);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h2.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h2.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h2.pda, false, false, &mut l1, &mut h2.pda_data, &h2.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h2.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l4, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h2.program_id, &accts, &ix_ret).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_REALIZED_YIELD_RAW), u64::MAX);
        }
    }

    // -----------------------------------------------------------------------
    // 23. Adversarial Vault Vesting: Deadline-Preserving Loss Clamp Property,
    //     Solana 1s Backward Clock Jitter Ghost-Lock Defense & Interleaved Lifecycle
    // -----------------------------------------------------------------------
    #[test]
    fn test_adversarial_loss_clamp_preserves_deadline_ghost_lock_jitter_and_interleaved_lifecycle() {
        // 1. Property & extreme-boundary checks for `clamp_locked_yield_preserving_deadline`:
        //    For EVERY `(old_locked, dur, elapsed, new_total)` with `0 < new_total < cur_locked`,
        //    rescaling MUST satisfy:
        //      - `new_ts == lock_ts` (NEVER extends deadline!)
        //      - `new_locked < old_locked` (fits in u64 without overflow)
        //      - `current_locked_yield(new_locked, new_ts, dur, lock_ts + elapsed) == new_total`
        //      - `current_locked_yield(new_locked, new_ts, dur, lock_ts + dur) == 0`
        let lock_ts = 1_796_130_000i64;
        for &dur in &[3u64, 7, 10, 97, 100, 86_400, MAX_YIELD_VESTING_SECS] {
            for &old_locked in &[101u64, 1_000, 200_000, 10_000_000_000, u64::MAX] {
                for &elapsed in &[0u64, 1, dur / 2, dur - 1] {
                    let t = lock_ts + elapsed as i64;
                    let cur = current_locked_yield(old_locked, lock_ts, dur, t);
                    assert!(cur > 0);
                    for &target in &[1u64, cur / 2, cur - 1] {
                        if target == 0 || target >= cur {
                            continue;
                        }
                        let (clamped, ts) = clamp_locked_yield_preserving_deadline(
                            old_locked,
                            lock_ts,
                            dur,
                            t,
                            u128::from(target),
                        );
                        assert_eq!(ts, lock_ts, "must preserve original lock_ts (dur={dur}, elapsed={elapsed})");
                        assert!(clamped < old_locked, "rescaled intercept must strictly shrink");
                        assert_eq!(
                            current_locked_yield(clamped, ts, dur, t),
                            target,
                            "active locked yield at now_ts must equal exact target"
                        );
                        assert_eq!(
                            current_locked_yield(clamped, ts, dur, lock_ts + dur as i64),
                            0,
                            "vesting must finish on original deadline"
                        );
                    }
                }
            }
        }
        // Backward clock skew (`now_ts < lock_ts`) & 100% wipeout (`new_total == 0`)
        assert_eq!(
            clamp_locked_yield_preserving_deadline(500, lock_ts, 100, lock_ts - 5, 200),
            (200, lock_ts)
        );
        assert_eq!(
            clamp_locked_yield_preserving_deadline(500, lock_ts, 100, lock_ts + 50, 0),
            (0, 0)
        );

        // 2. Solana 1s backward Clock jitter ghost-lock resurrection defense:
        //    Alice deposits -> +200k yield locks for 100s (expires at `now + 100`) ->
        //    At `t = now + 100`, Alice full-exits -> expired `(locked_yield_raw, yield_lock_ts)`
        //    MUST be cleared to `(0, 0)` so a 1s backward Clock jitter to `now + 99` on the next
        //    slot CANNOT resurrect phantom locked yield and block Bob's principal withdrawal (`6026`)!
        let now = 1_796_130_000i64;
        let _lock = with_mock_clock(now);
        let mut h = Harness::new();
        h.init_default().unwrap();
        h.publish_fresh_checkpoint(now).unwrap();

        let mint = Pubkey::new_from_array([0x41u8; 32]);
        let (vault_pda, _) = derive_vault_pda(&h.program_id, &h.pda, &mint);
        let vault_tok = Pubkey::new_from_array([0x42u8; 32]);
        let venue_dest = Pubkey::new_from_array([0x43u8; 32]);
        let alice = Pubkey::new_from_array([0x44u8; 32]);
        let alice_tok = Pubkey::new_from_array([0x45u8; 32]);
        let bob = Pubkey::new_from_array([0x46u8; 32]);
        let bob_tok = Pubkey::new_from_array([0x47u8; 32]);
        let (alice_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_pda, &alice);
        let (bob_rcpt, _) = derive_receipt_pda(&h.program_id, &vault_pda, &bob);

        let mut mint_dat = make_spl_mint_bytes(6, true);
        let mut vault_dat = vec![0u8; VAULT_STATE_LEN];
        let mut vault_tok_dat = make_spl_token_acct_bytes(&mint, &vault_pda, 0, 1, 0, 0);
        let mut venue_dest_dat = make_spl_token_acct_bytes(&mint, &h.operator, 1_000_000, 1, 0, 0);
        let mut alice_tok_dat = make_spl_token_acct_bytes(&mint, &alice, 1_000_000, 1, 0, 0);
        let mut bob_tok_dat = make_spl_token_acct_bytes(&mint, &bob, 1_000_000, 1, 0, 0);
        let mut alice_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];
        let mut bob_rcpt_dat = vec![0u8; RECEIPT_STATE_LEN];

        let sys_owner = system_program::ID;
        let spl_owner = SPL_TOKEN_PROGRAM_ID;
        let sv_owner = sysvar::ID;

        // InitVault (vesting = 100s) + Alice deposits 1M + VaultReturn(+200k yield)
        {
            let ix = build_init_vault_ix(now + 60, 2_000_000, 100);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6) = (1, 1, 1, 1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, false, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, false, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l6, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }
        {
            let ix = build_u64_ix(IX_VAULT_DEPOSIT, now + 60, 1_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&alice, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&alice_rcpt, false, true, &mut l3, &mut alice_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&alice_tok, false, true, &mut l5, &mut alice_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix).unwrap();
        }
        {
            let ix_ret = build_u64_ix(IX_VAULT_RETURN, now + 60, 200_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l4, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_ret).unwrap();
        }

        // At exact expiry `now + 100`, Alice full-exits -> expired lock header MUST be zeroed!
        set_clock_ts(now + 100);
        {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, now + 160, 1_000_000_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&alice, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&alice_rcpt, false, true, &mut l3, &mut alice_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&alice_tok, false, true, &mut l6, &mut alice_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_LOCKED_YIELD_RAW), 0);
            assert_eq!(read_i64(&vault_dat, V_OFF_YIELD_LOCK_TS), 0);
        }

        // Next slot jitters backward 1 second to `now + 99`: Bob deposits 100_000 and immediately
        // full-exits -> succeeds cleanly with ZERO ghost-lock `6026` resurrection!
        set_clock_ts(now + 99);
        {
            let ix_dep = build_u64_ix(IX_VAULT_DEPOSIT, now + 159, 100_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&bob, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&bob_rcpt, false, true, &mut l3, &mut bob_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&bob_tok, false, true, &mut l5, &mut bob_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_dep).unwrap();
        }
        let bob_shares = read_u64(&bob_rcpt_dat, R_OFF_SHARES);
        {
            let ix_wd = build_u64_ix(IX_VAULT_WITHDRAW, now + 159, bob_shares);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&bob, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&bob_rcpt, false, true, &mut l3, &mut bob_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&bob_tok, false, true, &mut l6, &mut bob_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd).unwrap();
            assert_eq!(read_spl_balance(&bob_tok_dat), 1_000_000);
        }

        // 3. Interleaved Allocate -> Return(+yield) -> Allocate -> RealizeLoss(clamp) ->
        //    Allocate -> Return(recovery) -> Full Exit, checking vault invariants at EVERY step!
        let check_invariants = |v_dat: &[u8], tok_dat: &[u8], ts: i64| {
            let ml = read_u64(v_dat, V_OFF_MANAGED_LIQUID_RAW);
            let al = read_u64(v_dat, V_OFF_ALLOCATED_RAW);
            let ly = read_u64(v_dat, V_OFF_LOCKED_YIELD_RAW);
            let lt = read_i64(v_dat, V_OFF_YIELD_LOCK_TS);
            let dur = read_u64(v_dat, V_OFF_YIELD_VESTING_SECS);
            let spl_bal = read_spl_balance(tok_dat);
            assert!(ml <= spl_bal, "managed_liquid ({ml}) > spl_bal ({spl_bal})");
            let cur_ly = current_locked_yield(ly, lt, dur, ts);
            assert!(
                u128::from(cur_ly) <= u128::from(ml) + u128::from(al),
                "cur_locked ({cur_ly}) > total_assets ({})",
                u128::from(ml) + u128::from(al)
            );
        };

        let t0 = now + 200;
        set_clock_ts(t0);
        h.publish_fresh_checkpoint(t0).unwrap();
        // Bob deposits 500_000
        {
            let ix_dep = build_u64_ix(IX_VAULT_DEPOSIT, t0 + 60, 500_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&bob, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&bob_rcpt, false, true, &mut l3, &mut bob_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&bob_tok, false, true, &mut l5, &mut bob_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l6, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_dep).unwrap();
            check_invariants(&vault_dat, &vault_tok_dat, t0);
        }
        // Return +200_000 yield -> Allocate 650_000 -> at t0+50 RealizeLoss(620_000) clamps cur_locked (100k -> 80k) without extending t0+100!
        {
            let ix_ret = build_u64_ix(IX_VAULT_RETURN, t0 + 60, 200_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l4, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_ret).unwrap();
            check_invariants(&vault_dat, &vault_tok_dat, t0);
        }
        {
            let ix_alloc = build_vault_allocate_ix(t0 + 60, 650_000, VENUE_PACIFICA, 3, 0, 10_200, 23_000, 10_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_alloc).unwrap();
            check_invariants(&vault_dat, &vault_tok_dat, t0);
        }
        set_clock_ts(t0 + 50);
        {
            let ix_loss = build_u64_ix(IX_VAULT_REALIZE_LOSS, t0 + 110, 620_000);
            let (mut l0, mut l1, mut l2, mut l3) = (1, 1, 1, 1);
            let mut a_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.admin, true, false, &mut l0, &mut a_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l3, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_loss).unwrap();
            check_invariants(&vault_dat, &vault_tok_dat, t0 + 50);
            assert_eq!(read_i64(&vault_dat, V_OFF_YIELD_LOCK_TS), t0);
        }
        // Second allocate (20_000) -> Return(60_000) covering remaining 50_000 allocated + 10_000 recovery
        {
            let ix_alloc2 = build_vault_allocate_ix(t0 + 110, 20_000, VENUE_PACIFICA, 3, 0, 10_200, 23_000, 10_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_alloc2).unwrap();
            check_invariants(&vault_dat, &vault_tok_dat, t0 + 50);
        }
        {
            let ix_ret2 = build_u64_ix(IX_VAULT_RETURN, t0 + 110, 60_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l4, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_ret2).unwrap();
            check_invariants(&vault_dat, &vault_tok_dat, t0 + 50);
        }
        // Principal-only `VaultReturn` after vesting expires (`t0 + 150`) clears expired lock header!
        set_clock_ts(t0 + 150);
        h.publish_fresh_checkpoint(t0 + 150).unwrap();
        {
            // Allocate 10_000 at t0+150 -> expired lock header cleared by `VaultAllocate`!
            let ix_alloc3 = build_vault_allocate_ix(t0 + 210, 10_000, VENUE_PACIFICA, 3, 0, 10_200, 23_000, 10_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l4, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l5, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_alloc3).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_LOCKED_YIELD_RAW), 0);
            assert_eq!(read_i64(&vault_dat, V_OFF_YIELD_LOCK_TS), 0);
            check_invariants(&vault_dat, &vault_tok_dat, t0 + 150);
        }
        // Return 10_000 principal and Bob full-exits cleanly
        {
            let ix_ret3 = build_u64_ix(IX_VAULT_RETURN, t0 + 210, 10_000);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7) =
                (1, 1, 1, 1, 1, 1, 1, 1);
            let mut o_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&h.operator, true, false, &mut l0, &mut o_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l3, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&venue_dest, false, true, &mut l4, &mut venue_dest_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l6, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l7, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_ret3).unwrap();
            check_invariants(&vault_dat, &vault_tok_dat, t0 + 150);
        }
        let bob_shares_final = read_u64(&bob_rcpt_dat, R_OFF_SHARES);
        {
            let ix_wd_final = build_u64_ix(IX_VAULT_WITHDRAW, t0 + 210, bob_shares_final);
            let (mut l0, mut l1, mut l2, mut l3, mut l4, mut l5, mut l6, mut l7, mut l8) =
                (1, 1, 1, 1, 1, 1, 1, 1, 1);
            let mut u_dat = Vec::new();
            let mut tp_dat = Vec::new();
            let mut sv = h.sysvar_data.clone();
            let accts = [
                AccountInfo::new(&bob, true, false, &mut l0, &mut u_dat, &sys_owner, false, 0),
                AccountInfo::new(&h.pda, false, false, &mut l1, &mut h.pda_data, &h.program_id, false, 0),
                AccountInfo::new(&vault_pda, false, true, &mut l2, &mut vault_dat, &h.program_id, false, 0),
                AccountInfo::new(&bob_rcpt, false, true, &mut l3, &mut bob_rcpt_dat, &h.program_id, false, 0),
                AccountInfo::new(&mint, false, false, &mut l4, &mut mint_dat, &spl_owner, false, 0),
                AccountInfo::new(&vault_tok, false, true, &mut l5, &mut vault_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&bob_tok, false, true, &mut l6, &mut bob_tok_dat, &spl_owner, false, 0),
                AccountInfo::new(&SPL_TOKEN_PROGRAM_ID, false, false, &mut l7, &mut tp_dat, &sys_owner, true, 0),
                AccountInfo::new(&sysvar::instructions::ID, false, false, &mut l8, &mut sv, &sv_owner, false, 0),
            ];
            process_instruction(&h.program_id, &accts, &ix_wd_final).unwrap();
            assert_eq!(read_u64(&vault_dat, V_OFF_TOTAL_SHARES), 0);
            check_invariants(&vault_dat, &vault_tok_dat, t0 + 150);
        }

        // 4. Documented ERC-4626 `VIRTUAL_SHARES = 1_000` dust-share dilution math check:
        //    Leaving `total_shares == 1` while `200_000` vests leaves `1_000 / 1_001` (~99.9%)
        //    owned by virtual shares (`payout == 199`, NOT net-zero loss for sole LP!).
        assert_eq!(compute_withdraw_payout(1, 200_001, 0, 0, 1).unwrap(), 199);
    }
}
