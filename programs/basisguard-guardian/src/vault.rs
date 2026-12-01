//! Custodial Devnet SPL Vault (`BGV2` 224B + `BGR2` 80B)
//! =====================================================
//! Zero-dependency SPL `TransferChecked` custodial carry vault bound to a
//! `BasisGuard` `BGG2` guardian PDA:
//!   - `0x10 InitVault` — Admin initializes vault PDA (`["basisguard-vault-v2", guardian, mint]`)
//!     with strict custodial SPL validation, whitelisted venue destination, and yield vesting window.
//!   - `0x11 VaultDeposit` — Permissionless SPL deposit minting ERC-4626 virtual-offset (`10^3`) `u128`
//!     shares priced against `managed_liquid_raw + allocated_raw` (immune to direct SPL donations and
//!     back-run JIT yield theft) into a canonical `VaultReceipt` PDA.
//!   - `0x12 VaultAllocate` — Admin/operator allocates liquid SPL tokens to `allowed_venue_dest`
//!     ONLY when shared `validate_open_gate` passes, `allocated + amount <= max_allocation_raw`,
//!     and `amount <= managed_liquid_raw.min(liquid_bal)`.
//!   - `0x13 VaultReturn` — Admin/operator returns principal + excess yield (works even when paused!),
//!     locking excess yield over `yield_vesting_secs` to neutralize JIT sandwich theft.
//!   - `0x14 VaultWithdraw` — Depositor redeems shares for pro-rata vested SPL tokens (works even when
//!     paused!). Rejects with `ERR_INSUFFICIENT_LIQUIDITY (6026)` without burning shares if
//!     `payout > managed_liquid_raw.min(liquid_bal)` or if a full LP exit would orphan allocated
//!     principal or unvested yield.
//!   - `0x15 VaultRealizeLoss` — Admin-only realized-loss write-down (works even when paused!) that
//!     socializes off-vault bad debt cleanly across shares and clamps unvested yield.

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
    create_pda_account_dust_safe,
    guardian::{
        is_authorized_admin_or_operator, validate_open_gate, verify_initialized_guardian_ro,
        OpenIntentMetrics, OFF_PAUSED,
    },
    invoke_spl_transfer_checked, read_i16, read_i64, read_u16, read_u64, reject_durable_nonce,
    validate_spl_mint, validate_spl_token_account, verify_fresh_clock_and_deadline, write_i64,
    write_u64, ERR_ALLOCATION_CAP_EXCEEDED, ERR_GUARDIAN_PAUSED, ERR_INSUFFICIENT_LIQUIDITY,
    ERR_INVALID_PDA, ERR_INVALID_TOKEN_ACCOUNT, ERR_LOSS_EXCEEDS_ALLOCATED,
    ERR_POLICY_OUT_OF_BOUNDS, ERR_UNAUTHORIZED, ERR_ZERO_AMOUNT, SPL_TOKEN_PROGRAM_ID,
    STATE_VERSION,
};

// ---------------------------------------------------------------------------
// Vault & Receipt Layout Constants
// ---------------------------------------------------------------------------
pub const VAULT_MAGIC: &[u8; 4] = b"BGV2";
pub const VAULT_SEED: &[u8] = b"basisguard-vault-v2";
pub const VAULT_STATE_LEN: usize = 224;

pub const RECEIPT_MAGIC: &[u8; 4] = b"BGR2";
pub const RECEIPT_SEED: &[u8] = b"basisguard-receipt-v2";
pub const RECEIPT_STATE_LEN: usize = 80;

/// Maximum configurable linear yield vesting window (7 days).
pub const MAX_YIELD_VESTING_SECS: u64 = 604_800;

/// ERC-4626 virtual share/asset offsets (`10^3` shares, `1` asset):
/// Safe for BOTH 9-decimal JitoSOL (up to ~18.4M SOL) and 6-decimal USDC (up to ~$18.4B)
/// while neutralizing multi-victim inflation theft, 50% griefing, deposit DoS, and dust escalation.
pub const VIRTUAL_SHARES: u128 = 1_000;
pub const VIRTUAL_ASSETS: u128 = 1;

// `BasisGuardVault` (`BGV2`, 224 bytes, naturally 8-byte aligned)
pub const V_OFF_MAGIC: usize = 0; // [0..4]
pub const V_OFF_VERSION: usize = 4; // [4]
pub const V_OFF_BUMP: usize = 5; // [5]
pub const V_OFF_DECIMALS: usize = 6; // [6]
// [7] pad
pub const V_OFF_GUARDIAN: usize = 8; // [8..40]
pub const V_OFF_MINT: usize = 40; // [40..72]
pub const V_OFF_TOKEN_ACCOUNT: usize = 72; // [72..104]
pub const V_OFF_ALLOWED_VENUE_DEST: usize = 104; // [104..136]
pub const V_OFF_MAX_ALLOCATION_RAW: usize = 136; // [136..144]
pub const V_OFF_TOTAL_SHARES: usize = 144; // [144..152]
pub const V_OFF_ALLOCATED_RAW: usize = 152; // [152..160]
pub const V_OFF_REALIZED_YIELD_RAW: usize = 160; // [160..168]
pub const V_OFF_DEPOSIT_COUNT: usize = 168; // [168..176]
pub const V_OFF_ALLOCATE_COUNT: usize = 176; // [176..184]
pub const V_OFF_WITHDRAW_COUNT: usize = 184; // [184..192]
pub const V_OFF_MANAGED_LIQUID_RAW: usize = 192; // [192..200]
pub const V_OFF_LOCKED_YIELD_RAW: usize = 200; // [200..208]
pub const V_OFF_YIELD_LOCK_TS: usize = 208; // [208..216] (i64)
pub const V_OFF_YIELD_VESTING_SECS: usize = 216; // [216..224]

// `VaultReceipt` (`BGR2`, 80 bytes)
pub const R_OFF_MAGIC: usize = 0; // [0..4]
pub const R_OFF_VERSION: usize = 4; // [4]
pub const R_OFF_BUMP: usize = 5; // [5]
// [6..8] pad
pub const R_OFF_VAULT: usize = 8; // [8..40]
pub const R_OFF_DEPOSITOR: usize = 40; // [40..72]
pub const R_OFF_SHARES: usize = 72; // [72..80]

// ---------------------------------------------------------------------------
// Public PDA, Linear Yield Vesting & ERC-4626 Virtual-Offset Share Helpers
// ---------------------------------------------------------------------------
pub fn derive_vault_pda(program_id: &Pubkey, guardian: &Pubkey, mint: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[VAULT_SEED, guardian.as_ref(), mint.as_ref()], program_id)
}

pub fn derive_receipt_pda(
    program_id: &Pubkey,
    vault: &Pubkey,
    depositor: &Pubkey,
) -> (Pubkey, u8) {
    Pubkey::find_program_address(
        &[RECEIPT_SEED, vault.as_ref(), depositor.as_ref()],
        program_id,
    )
}

/// Computes remaining locked (unvested) yield at `now_ts` using linear vesting rounded UP
/// (`ceil(locked_yield_raw * remaining_secs / yield_vesting_secs)`) so zero dust leaks early.
pub fn current_locked_yield(
    locked_yield_raw: u64,
    yield_lock_ts: i64,
    yield_vesting_secs: u64,
    now_ts: i64,
) -> u64 {
    if locked_yield_raw == 0 || yield_vesting_secs == 0 {
        return 0;
    }
    if now_ts <= yield_lock_ts {
        return locked_yield_raw;
    }
    let elapsed = now_ts.abs_diff(yield_lock_ts);
    if elapsed >= yield_vesting_secs {
        return 0;
    }
    let remaining_secs = yield_vesting_secs - elapsed;
    let dur = u128::from(yield_vesting_secs);
    let num = u128::from(locked_yield_raw) * u128::from(remaining_secs) + (dur - 1);
    let locked = num / dur;
    u64::try_from(locked).unwrap_or(locked_yield_raw)
}

/// Clamps an active linear yield-vesting schedule against `new_total_assets` without
/// extending the original vesting deadline (`yield_lock_ts + yield_vesting_secs`):
///   - If already fully vested (`cur_locked == 0`) or wiped out (`new_total_assets == 0`),
///     clears `(0, 0)`.
///   - If `cur_locked > new_total_assets`, rescales the linear intercept to
///     `floor(new_total_assets * yield_vesting_secs / remaining_secs)` while keeping
///     `yield_lock_ts`, which guarantees exact `current_locked_yield == new_total_assets`
///     at `now_ts`, `< locked_yield_raw <= u64::MAX` (zero overflow), and on-time expiry.
///   - Otherwise preserves `(locked_yield_raw, yield_lock_ts)` without double-decay.
pub fn clamp_locked_yield_preserving_deadline(
    locked_yield_raw: u64,
    yield_lock_ts: i64,
    yield_vesting_secs: u64,
    now_ts: i64,
    new_total_assets: u128,
) -> (u64, i64) {
    let cur_locked = current_locked_yield(locked_yield_raw, yield_lock_ts, yield_vesting_secs, now_ts);
    if cur_locked == 0 || new_total_assets == 0 {
        return (0u64, 0i64);
    }
    if u128::from(cur_locked) <= new_total_assets {
        return (locked_yield_raw, yield_lock_ts);
    }
    // Here `0 < new_total_assets <= cur_locked - 1 < locked_yield_raw * rem / dur`,
    // so `rem >= 1`, `new_total_assets * dur < (2^64)^2 = 2^128`, and
    // `floor(new_total_assets * dur / rem) < locked_yield_raw <= u64::MAX`.
    let rem = if now_ts <= yield_lock_ts {
        yield_vesting_secs
    } else {
        yield_vesting_secs - now_ts.abs_diff(yield_lock_ts)
    };
    let scaled = (new_total_assets * u128::from(yield_vesting_secs)) / u128::from(rem);
    let clamped = u64::try_from(scaled).unwrap_or(locked_yield_raw);
    if clamped == 0 {
        (0u64, 0i64)
    } else {
        (clamped, yield_lock_ts)
    }
}


/// ERC-4626 virtual-offset deposit shares (floor division in favor of existing LPs):
/// Prices against `full_assets = managed_liquid_raw + allocated_raw` (INCLUDING unvested
/// `locked_yield`, neutralizing back-run JIT yield theft):
/// `shares = u128(amount) * (total_shares + VIRTUAL_SHARES) / (full_assets + VIRTUAL_ASSETS)`
pub fn compute_deposit_shares(
    amount: u64,
    managed_liquid_raw: u64,
    allocated_raw: u64,
    total_shares: u64,
) -> Result<u64, ProgramError> {
    if amount == 0 {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }
    let total_assets = u128::from(managed_liquid_raw)
        .checked_add(u128::from(allocated_raw))
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let denom = total_assets
        .checked_add(VIRTUAL_ASSETS)
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let num = u128::from(amount)
        .checked_mul(
            u128::from(total_shares)
                .checked_add(VIRTUAL_SHARES)
                .ok_or(ProgramError::ArithmeticOverflow)?,
        )
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let shares_u128 = num / denom;
    if shares_u128 == 0 {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }
    u64::try_from(shares_u128).map_err(|_| ProgramError::ArithmeticOverflow)
}

/// ERC-4626 virtual-offset redemption payout (floor division in favor of vault):
/// Prices against `vested_assets = (managed_liquid_raw + allocated_raw).saturating_sub(locked_yield)`
/// (EXCLUDING unvested `locked_yield`, neutralizing front-run JIT yield theft):
/// `payout = u128(shares_to_burn) * (vested_assets + VIRTUAL_ASSETS) / (total_shares + VIRTUAL_SHARES)`
pub fn compute_withdraw_payout(
    shares_to_burn: u64,
    managed_liquid_raw: u64,
    allocated_raw: u64,
    locked_yield: u64,
    total_shares: u64,
) -> Result<u64, ProgramError> {
    if shares_to_burn == 0 {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }
    let total_assets = u128::from(managed_liquid_raw)
        .checked_add(u128::from(allocated_raw))
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let vested_assets = total_assets.saturating_sub(u128::from(locked_yield));
    let num = u128::from(shares_to_burn)
        .checked_mul(
            vested_assets
                .checked_add(VIRTUAL_ASSETS)
                .ok_or(ProgramError::ArithmeticOverflow)?,
        )
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let denom = u128::from(total_shares)
        .checked_add(VIRTUAL_SHARES)
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let payout_u128 = num / denom;
    if payout_u128 == 0 {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }
    u64::try_from(payout_u128).map_err(|_| ProgramError::ArithmeticOverflow)
}

#[derive(Clone, Copy)]
struct VaultMeta {
    bump: u8,
    decimals: u8,
    guardian: [u8; 32],
    mint: [u8; 32],
    allowed_venue_dest: [u8; 32],
    max_allocation_raw: u64,
    total_shares: u64,
    allocated_raw: u64,
    realized_yield_raw: u64,
    managed_liquid_raw: u64,
    locked_yield_raw: u64,
    yield_lock_ts: i64,
    yield_vesting_secs: u64,
}

fn verify_initialized_vault(
    program_id: &Pubkey,
    vault_info: &AccountInfo,
    expected_guardian: &Pubkey,
    expected_mint: Option<&Pubkey>,
    expected_token_acct: Option<&Pubkey>,
) -> Result<VaultMeta, ProgramError> {
    if !vault_info.is_writable {
        return Err(ProgramError::InvalidAccountData);
    }
    if vault_info.owner != program_id {
        return Err(ProgramError::IncorrectProgramId);
    }
    let data = vault_info.try_borrow_data()?;
    if data.len() < VAULT_STATE_LEN {
        return Err(ProgramError::AccountDataTooSmall);
    }
    if &data[V_OFF_MAGIC..V_OFF_MAGIC + 4] != VAULT_MAGIC || data[V_OFF_VERSION] != STATE_VERSION {
        return Err(ProgramError::UninitializedAccount);
    }

    let mut guardian = [0u8; 32];
    guardian.copy_from_slice(&data[V_OFF_GUARDIAN..V_OFF_GUARDIAN + 32]);
    let mut mint = [0u8; 32];
    mint.copy_from_slice(&data[V_OFF_MINT..V_OFF_MINT + 32]);
    let mut token_account = [0u8; 32];
    token_account.copy_from_slice(&data[V_OFF_TOKEN_ACCOUNT..V_OFF_TOKEN_ACCOUNT + 32]);
    let mut allowed_venue_dest = [0u8; 32];
    allowed_venue_dest
        .copy_from_slice(&data[V_OFF_ALLOWED_VENUE_DEST..V_OFF_ALLOWED_VENUE_DEST + 32]);
    let bump = data[V_OFF_BUMP];

    if guardian != expected_guardian.to_bytes() {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }
    if let Some(m) = expected_mint {
        if mint != m.to_bytes() {
            return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
        }
    }
    if let Some(t) = expected_token_acct {
        if token_account != t.to_bytes() {
            return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
        }
    }

    let expected_pda =
        Pubkey::create_program_address(&[VAULT_SEED, &guardian, &mint, &[bump]], program_id)
            .map_err(|_| ProgramError::Custom(ERR_INVALID_PDA))?;
    if vault_info.key != &expected_pda {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }

    Ok(VaultMeta {
        bump,
        decimals: data[V_OFF_DECIMALS],
        guardian,
        mint,
        allowed_venue_dest,
        max_allocation_raw: read_u64(&data, V_OFF_MAX_ALLOCATION_RAW),
        total_shares: read_u64(&data, V_OFF_TOTAL_SHARES),
        allocated_raw: read_u64(&data, V_OFF_ALLOCATED_RAW),
        realized_yield_raw: read_u64(&data, V_OFF_REALIZED_YIELD_RAW),
        managed_liquid_raw: read_u64(&data, V_OFF_MANAGED_LIQUID_RAW),
        locked_yield_raw: read_u64(&data, V_OFF_LOCKED_YIELD_RAW),
        yield_lock_ts: read_i64(&data, V_OFF_YIELD_LOCK_TS),
        yield_vesting_secs: read_u64(&data, V_OFF_YIELD_VESTING_SECS),
    })
}

// ---------------------------------------------------------------------------
// Vault Instruction Processors (`0x10..=0x15`)
// ---------------------------------------------------------------------------

/// `0x10 InitVault` (24 bytes payload; 25 bytes w/ tag):
/// `[0..8]`   valid_until_ts (i64)
/// `[8..16]`  max_allocation_raw (u64, > 0)
/// `[16..24]` yield_vesting_secs (u64, `<= MAX_YIELD_VESTING_SECS` [604_800])
///
/// Accounts:
///   0. `[signer, writable (if creating PDA)]` admin
///   1. `[]` guardian_pda (`BGG2`)
///   2. `[writable]` vault_pda (`["basisguard-vault-v2", guardian_pda, mint]`)
///   3. `[]` mint (SPL Token Mint)
///   4. `[]` vault_token_acct (SPL Token Account owned by `vault_pda`, strict custodial)
///   5. `[]` allowed_venue_dest (SPL Token Account for `VaultAllocate`, non-custodial)
///   6. `[]` ix_sysvar
///   7. `[]` system_program (required when creating `vault_pda`)
#[inline(never)]
pub fn process_init_vault(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 24 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let admin_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let vault_info = next_account_info(iter)?;
    let mint_info = next_account_info(iter)?;
    let vault_token_info = next_account_info(iter)?;
    let venue_dest_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !admin_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !vault_info.is_writable {
        return Err(ProgramError::InvalidAccountData);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let _now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;
    let max_allocation_raw = read_u64(payload, 8);
    if max_allocation_raw == 0 {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }
    let yield_vesting_secs = read_u64(payload, 16);
    if yield_vesting_secs > MAX_YIELD_VESTING_SECS {
        return Err(ProgramError::Custom(ERR_POLICY_OUT_OF_BOUNDS));
    }

    {
        let g_data = guardian_info.try_borrow_data()?;
        let auth = verify_initialized_guardian_ro(program_id, guardian_info, &g_data)?;
        if admin_info.key.to_bytes() != auth.admin {
            return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
        }
        if g_data[OFF_PAUSED] != 0 {
            return Err(ProgramError::Custom(ERR_GUARDIAN_PAUSED));
        }
    }

    let (expected_vault_pda, bump) =
        derive_vault_pda(program_id, guardian_info.key, mint_info.key);
    if vault_info.key != &expected_vault_pda {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }

    let decimals = validate_spl_mint(mint_info)?;
    if vault_token_info.key == venue_dest_info.key {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    let _ =
        validate_spl_token_account(vault_token_info, mint_info.key, Some(vault_info.key), true)?;
    let _ = validate_spl_token_account(venue_dest_info, mint_info.key, None, false)?;
    {
        let dest_data = venue_dest_info.try_borrow_data()?;
        if &dest_data[32..64] == vault_info.key.as_ref() {
            return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
        }
    }

    if vault_info.owner == &system_program::ID {
        let system_program_info = next_account_info(iter)?;
        let bump_seed = [bump];
        let signer_seeds: &[&[&[u8]]] = &[&[
            VAULT_SEED,
            guardian_info.key.as_ref(),
            mint_info.key.as_ref(),
            &bump_seed,
        ]];
        create_pda_account_dust_safe(
            admin_info,
            vault_info,
            system_program_info,
            program_id,
            VAULT_STATE_LEN,
            signer_seeds,
        )?;
    } else if vault_info.owner == program_id {
        #[cfg(not(test))]
        return Err(ProgramError::AccountAlreadyInitialized);
    } else {
        return Err(ProgramError::IncorrectProgramId);
    }

    let mut v_data = vault_info.try_borrow_mut_data()?;
    if v_data.len() < VAULT_STATE_LEN {
        return Err(ProgramError::AccountDataTooSmall);
    }
    if v_data[V_OFF_MAGIC..V_OFF_MAGIC + 4] != [0, 0, 0, 0] {
        return Err(ProgramError::AccountAlreadyInitialized);
    }

    v_data[0..VAULT_STATE_LEN].fill(0);
    v_data[V_OFF_MAGIC..V_OFF_MAGIC + 4].copy_from_slice(VAULT_MAGIC);
    v_data[V_OFF_VERSION] = STATE_VERSION;
    v_data[V_OFF_BUMP] = bump;
    v_data[V_OFF_DECIMALS] = decimals;
    v_data[V_OFF_GUARDIAN..V_OFF_GUARDIAN + 32].copy_from_slice(guardian_info.key.as_ref());
    v_data[V_OFF_MINT..V_OFF_MINT + 32].copy_from_slice(mint_info.key.as_ref());
    v_data[V_OFF_TOKEN_ACCOUNT..V_OFF_TOKEN_ACCOUNT + 32]
        .copy_from_slice(vault_token_info.key.as_ref());
    v_data[V_OFF_ALLOWED_VENUE_DEST..V_OFF_ALLOWED_VENUE_DEST + 32]
        .copy_from_slice(venue_dest_info.key.as_ref());
    write_u64(&mut v_data, V_OFF_MAX_ALLOCATION_RAW, max_allocation_raw);
    write_u64(&mut v_data, V_OFF_MANAGED_LIQUID_RAW, 0);
    write_u64(&mut v_data, V_OFF_LOCKED_YIELD_RAW, 0);
    write_i64(&mut v_data, V_OFF_YIELD_LOCK_TS, 0);
    write_u64(&mut v_data, V_OFF_YIELD_VESTING_SECS, yield_vesting_secs);

    msg!(
        "BGV2 initialized bump={} decimals={} max_alloc={} vesting_secs={}",
        bump,
        decimals,
        max_allocation_raw,
        yield_vesting_secs
    );
    Ok(())
}

/// `0x11 VaultDeposit` (16 bytes payload; 17 bytes w/ tag):
/// `[0..8]`  valid_until_ts (i64)
/// `[8..16]` amount (u64, > 0)
///
/// Accounts:
///   0. `[signer, writable (if creating receipt PDA)]` depositor
///   1. `[]` guardian_pda (`BGG2`)
///   2. `[writable]` vault_pda (`BGV2`)
///   3. `[writable]` receipt_pda (`["basisguard-receipt-v2", vault_pda, depositor]`)
///   4. `[]` mint
///   5. `[writable]` depositor_token_acct
///   6. `[writable]` vault_token_acct
///   7. `[]` token_program (`SPL_TOKEN_PROGRAM_ID`)
///   8. `[]` ix_sysvar
///   9. `[]` system_program (required if `receipt_pda` is unallocated)
#[inline(never)]
pub fn process_vault_deposit(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 16 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let depositor_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let vault_info = next_account_info(iter)?;
    let receipt_info = next_account_info(iter)?;
    let mint_info = next_account_info(iter)?;
    let depositor_token_info = next_account_info(iter)?;
    let vault_token_info = next_account_info(iter)?;
    let token_program_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !depositor_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !receipt_info.is_writable
        || !depositor_token_info.is_writable
        || !vault_token_info.is_writable
    {
        return Err(ProgramError::InvalidAccountData);
    }
    if token_program_info.key != &SPL_TOKEN_PROGRAM_ID {
        return Err(ProgramError::IncorrectProgramId);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;
    let amount = read_u64(payload, 8);
    if amount == 0 {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }

    {
        let g_data = guardian_info.try_borrow_data()?;
        let _auth = verify_initialized_guardian_ro(program_id, guardian_info, &g_data)?;
        if g_data[OFF_PAUSED] != 0 {
            return Err(ProgramError::Custom(ERR_GUARDIAN_PAUSED));
        }
    }

    let vault = verify_initialized_vault(
        program_id,
        vault_info,
        guardian_info.key,
        Some(mint_info.key),
        Some(vault_token_info.key),
    )?;
    if validate_spl_mint(mint_info)? != vault.decimals {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }

    let (expected_receipt_pda, receipt_bump) =
        derive_receipt_pda(program_id, vault_info.key, depositor_info.key);
    if receipt_info.key != &expected_receipt_pda {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }

    // Strict self-transfer & SPL token account checks
    if depositor_token_info.key == vault_token_info.key {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    let depositor_bal = validate_spl_token_account(
        depositor_token_info,
        mint_info.key,
        Some(depositor_info.key),
        false,
    )?;
    if depositor_bal < amount {
        return Err(ProgramError::InsufficientFunds);
    }
    // Validate custodial vault token account strictly, but price shares against
    // internal `vault.managed_liquid_raw` (ignoring unsolicited SPL donations!).
    let _ =
        validate_spl_token_account(vault_token_info, mint_info.key, Some(vault_info.key), true)?;

    let minted_shares = compute_deposit_shares(
        amount,
        vault.managed_liquid_raw,
        vault.allocated_raw,
        vault.total_shares,
    )?;
    let new_total_shares = vault
        .total_shares
        .checked_add(minted_shares)
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let new_managed_liquid = vault
        .managed_liquid_raw
        .checked_add(amount)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    let created_pda = if receipt_info.owner == &system_program::ID {
        let system_program_info = next_account_info(iter)?;
        let bump_seed = [receipt_bump];
        let signer_seeds: &[&[&[u8]]] = &[&[
            RECEIPT_SEED,
            vault_info.key.as_ref(),
            depositor_info.key.as_ref(),
            &bump_seed,
        ]];
        create_pda_account_dust_safe(
            depositor_info,
            receipt_info,
            system_program_info,
            program_id,
            RECEIPT_STATE_LEN,
            signer_seeds,
        )?;
        true
    } else if receipt_info.owner == program_id {
        false
    } else {
        return Err(ProgramError::IncorrectProgramId);
    };

    let (is_new_receipt, new_receipt_shares) = {
        let r_data = receipt_info.try_borrow_data()?;
        if r_data.len() < RECEIPT_STATE_LEN {
            return Err(ProgramError::AccountDataTooSmall);
        }
        if r_data[R_OFF_MAGIC..R_OFF_MAGIC + 4] == [0, 0, 0, 0] {
            #[cfg(not(test))]
            if !created_pda {
                return Err(ProgramError::UninitializedAccount);
            }
            #[cfg(test)]
            let _ = created_pda;
            (true, minted_shares)
        } else {
            if &r_data[R_OFF_MAGIC..R_OFF_MAGIC + 4] != RECEIPT_MAGIC
                || r_data[R_OFF_VERSION] != STATE_VERSION
                || r_data[R_OFF_VAULT..R_OFF_VAULT + 32] != vault_info.key.to_bytes()
                || r_data[R_OFF_DEPOSITOR..R_OFF_DEPOSITOR + 32] != depositor_info.key.to_bytes()
            {
                return Err(ProgramError::InvalidAccountData);
            }
            let cur = read_u64(&r_data, R_OFF_SHARES);
            let updated = cur
                .checked_add(minted_shares)
                .ok_or(ProgramError::ArithmeticOverflow)?;
            (false, updated)
        }
    };

    // Execute raw SPL TransferChecked CPI (all account data borrows dropped!)
    invoke_spl_transfer_checked(
        depositor_token_info,
        mint_info,
        vault_token_info,
        depositor_info,
        token_program_info,
        amount,
        vault.decimals,
        &[],
    )?;

    {
        let mut r_data = receipt_info.try_borrow_mut_data()?;
        if is_new_receipt {
            r_data[0..RECEIPT_STATE_LEN].fill(0);
            r_data[R_OFF_MAGIC..R_OFF_MAGIC + 4].copy_from_slice(RECEIPT_MAGIC);
            r_data[R_OFF_VERSION] = STATE_VERSION;
            r_data[R_OFF_BUMP] = receipt_bump;
            r_data[R_OFF_VAULT..R_OFF_VAULT + 32].copy_from_slice(vault_info.key.as_ref());
            r_data[R_OFF_DEPOSITOR..R_OFF_DEPOSITOR + 32]
                .copy_from_slice(depositor_info.key.as_ref());
        }
        write_u64(&mut r_data, R_OFF_SHARES, new_receipt_shares);
    }
    {
        let mut v_data = vault_info.try_borrow_mut_data()?;
        let dep_count = read_u64(&v_data, V_OFF_DEPOSIT_COUNT)
            .checked_add(1)
            .ok_or(ProgramError::ArithmeticOverflow)?;
        write_u64(&mut v_data, V_OFF_TOTAL_SHARES, new_total_shares);
        write_u64(&mut v_data, V_OFF_MANAGED_LIQUID_RAW, new_managed_liquid);
        write_u64(&mut v_data, V_OFF_DEPOSIT_COUNT, dep_count);
        if (vault.locked_yield_raw != 0 || vault.yield_lock_ts != 0)
            && current_locked_yield(
                vault.locked_yield_raw,
                vault.yield_lock_ts,
                vault.yield_vesting_secs,
                now_ts,
            ) == 0
        {
            write_u64(&mut v_data, V_OFF_LOCKED_YIELD_RAW, 0);
            write_i64(&mut v_data, V_OFF_YIELD_LOCK_TS, 0);
        }
    }

    msg!(
        "BGV2 deposit amount={} shares={} total_shares={} managed_liquid={}",
        amount,
        minted_shares,
        new_total_shares,
        new_managed_liquid
    );
    Ok(())
}

/// `0x12 VaultAllocate` (34 bytes payload; 35 bytes w/ tag):
/// `[0..8]`   valid_until_ts (i64)
/// `[8..16]`  amount (u64, > 0)
/// `[16..18]` venue_bit (u16)
/// `[18..20]` spread_bps (u16)
/// `[20..22]` basis_bps (i16)
/// `[22..24]` drift_bps (u16)
/// `[24..26]` perp_lev_bps (u16)
/// `[26..34]` account_usd (u64)
///
/// Accounts:
///   0. `[signer]` authority (admin or non-revoked operator)
///   1. `[]` guardian_pda (`BGG2`, read-only — invokes shared `validate_open_gate`)
///   2. `[writable]` vault_pda (`BGV2`)
///   3. `[]` mint
///   4. `[writable]` vault_token_acct
///   5. `[writable]` venue_dest_token_acct (must match `vault.allowed_venue_dest`)
///   6. `[]` token_program (`SPL_TOKEN_PROGRAM_ID`)
///   7. `[]` ix_sysvar
#[inline(never)]
pub fn process_vault_allocate(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 34 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let authority_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let vault_info = next_account_info(iter)?;
    let mint_info = next_account_info(iter)?;
    let vault_token_info = next_account_info(iter)?;
    let venue_dest_info = next_account_info(iter)?;
    let token_program_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !authority_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !vault_token_info.is_writable || !venue_dest_info.is_writable {
        return Err(ProgramError::InvalidAccountData);
    }
    if token_program_info.key != &SPL_TOKEN_PROGRAM_ID {
        return Err(ProgramError::IncorrectProgramId);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;
    let amount = read_u64(payload, 8);
    if amount == 0 {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }

    let metrics = OpenIntentMetrics {
        venue_bit: read_u16(payload, 16),
        spread_bps: read_u16(payload, 18),
        basis_bps: read_i16(payload, 20),
        drift_bps: read_u16(payload, 22),
        perp_lev_bps: read_u16(payload, 24),
        account_usd: read_u64(payload, 26),
    };

    {
        let g_data = guardian_info.try_borrow_data()?;
        let auth = verify_initialized_guardian_ro(program_id, guardian_info, &g_data)?;
        let signer = authority_info.key.to_bytes();
        if !is_authorized_admin_or_operator(&signer, &auth) {
            return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
        }
        validate_open_gate(&g_data, now_ts, &metrics)?;
    }

    let vault = verify_initialized_vault(
        program_id,
        vault_info,
        guardian_info.key,
        Some(mint_info.key),
        Some(vault_token_info.key),
    )?;
    if validate_spl_mint(mint_info)? != vault.decimals {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }

    if venue_dest_info.key.to_bytes() != vault.allowed_venue_dest
        || vault_token_info.key == venue_dest_info.key
    {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }

    let liquid_bal =
        validate_spl_token_account(vault_token_info, mint_info.key, Some(vault_info.key), true)?;
    let _ = validate_spl_token_account(venue_dest_info, mint_info.key, None, false)?;
    // Re-verify post-InitVault that `allowed_venue_dest` was not SetAuthority-hijacked to `vault_pda`
    // (which would permanently trap allocated LP tokens with no PDA-signed sweep path).
    {
        let dest_data = venue_dest_info.try_borrow_data()?;
        if &dest_data[32..64] == vault_info.key.as_ref() {
            return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
        }
    }

    let new_allocated = vault
        .allocated_raw
        .checked_add(amount)
        .ok_or(ProgramError::ArithmeticOverflow)?;
    if new_allocated > vault.max_allocation_raw {
        return Err(ProgramError::Custom(ERR_ALLOCATION_CAP_EXCEEDED));
    }
    if amount > vault.managed_liquid_raw.min(liquid_bal) {
        return Err(ProgramError::Custom(ERR_INSUFFICIENT_LIQUIDITY));
    }
    let new_managed_liquid = vault
        .managed_liquid_raw
        .checked_sub(amount)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    let bump_seed = [vault.bump];
    let signer_seeds: &[&[&[u8]]] = &[&[
        VAULT_SEED,
        vault.guardian.as_ref(),
        vault.mint.as_ref(),
        &bump_seed,
    ]];
    invoke_spl_transfer_checked(
        vault_token_info,
        mint_info,
        venue_dest_info,
        vault_info,
        token_program_info,
        amount,
        vault.decimals,
        signer_seeds,
    )?;

    {
        let mut v_data = vault_info.try_borrow_mut_data()?;
        let alloc_count = read_u64(&v_data, V_OFF_ALLOCATE_COUNT)
            .checked_add(1)
            .ok_or(ProgramError::ArithmeticOverflow)?;
        write_u64(&mut v_data, V_OFF_ALLOCATED_RAW, new_allocated);
        write_u64(&mut v_data, V_OFF_MANAGED_LIQUID_RAW, new_managed_liquid);
        write_u64(&mut v_data, V_OFF_ALLOCATE_COUNT, alloc_count);
        if (vault.locked_yield_raw != 0 || vault.yield_lock_ts != 0)
            && current_locked_yield(
                vault.locked_yield_raw,
                vault.yield_lock_ts,
                vault.yield_vesting_secs,
                now_ts,
            ) == 0
        {
            write_u64(&mut v_data, V_OFF_LOCKED_YIELD_RAW, 0);
            write_i64(&mut v_data, V_OFF_YIELD_LOCK_TS, 0);
        }
    }

    msg!(
        "BGV2 allocate amount={} allocated_raw={} managed_liquid={} venue={}",
        amount,
        new_allocated,
        new_managed_liquid,
        metrics.venue_bit
    );
    Ok(())
}

/// `0x13 VaultReturn` (16 bytes payload; 17 bytes w/ tag):
/// `[0..8]`  valid_until_ts (i64)
/// `[8..16]` amount (u64, > 0)
///
/// Works even when guardian is paused! Reduces `allocated_raw`, increments `managed_liquid_raw`,
/// credits any excess over `allocated_raw` to `realized_yield_raw` (saturating), and locks excess
/// yield linearly over `yield_vesting_secs` to neutralize JIT sandwich theft.
/// Rejects excess yield when `total_shares == 0` (`ERR_ZERO_AMOUNT`).
///
/// Accounts:
///   0. `[signer]` authority (admin or non-revoked operator, owner of `source_token_acct`)
///   1. `[]` guardian_pda (`BGG2`)
///   2. `[writable]` vault_pda (`BGV2`)
///   3. `[]` mint
///   4. `[writable]` source_token_acct
///   5. `[writable]` vault_token_acct
///   6. `[]` token_program (`SPL_TOKEN_PROGRAM_ID`)
///   7. `[]` ix_sysvar
#[inline(never)]
pub fn process_vault_return(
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
    let vault_info = next_account_info(iter)?;
    let mint_info = next_account_info(iter)?;
    let source_token_info = next_account_info(iter)?;
    let vault_token_info = next_account_info(iter)?;
    let token_program_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !authority_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !source_token_info.is_writable || !vault_token_info.is_writable {
        return Err(ProgramError::InvalidAccountData);
    }
    if token_program_info.key != &SPL_TOKEN_PROGRAM_ID {
        return Err(ProgramError::IncorrectProgramId);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;
    let amount = read_u64(payload, 8);
    if amount == 0 {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }

    {
        let g_data = guardian_info.try_borrow_data()?;
        let auth = verify_initialized_guardian_ro(program_id, guardian_info, &g_data)?;
        let signer = authority_info.key.to_bytes();
        if !is_authorized_admin_or_operator(&signer, &auth) {
            return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
        }
        // Intentionally bypasses `OFF_PAUSED` so capital recall always works!
    }

    let vault = verify_initialized_vault(
        program_id,
        vault_info,
        guardian_info.key,
        Some(mint_info.key),
        Some(vault_token_info.key),
    )?;
    if validate_spl_mint(mint_info)? != vault.decimals {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }

    if source_token_info.key == vault_token_info.key {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    let source_bal = validate_spl_token_account(
        source_token_info,
        mint_info.key,
        Some(authority_info.key),
        false,
    )?;
    if source_bal < amount {
        return Err(ProgramError::InsufficientFunds);
    }
    let _ =
        validate_spl_token_account(vault_token_info, mint_info.key, Some(vault_info.key), true)?;

    // Prevent stranding yield into an empty (0-share) vault
    if vault.total_shares == 0 && amount > vault.allocated_raw {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }

    let new_managed_liquid = vault
        .managed_liquid_raw
        .checked_add(amount)
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let (new_allocated, excess) = if amount <= vault.allocated_raw {
        (vault.allocated_raw - amount, 0u64)
    } else {
        (0u64, amount - vault.allocated_raw)
    };
    let new_yield = vault.realized_yield_raw.saturating_add(excess);

    let prev_locked = current_locked_yield(
        vault.locked_yield_raw,
        vault.yield_lock_ts,
        vault.yield_vesting_secs,
        now_ts,
    );
    let (new_locked_yield, new_yield_lock_ts) = if excess > 0 && vault.yield_vesting_secs > 0 {
        let max_total_assets = u128::from(new_managed_liquid)
            .checked_add(u128::from(new_allocated))
            .ok_or(ProgramError::ArithmeticOverflow)?;
        let raw_locked = u128::from(prev_locked)
            .checked_add(u128::from(excess))
            .ok_or(ProgramError::ArithmeticOverflow)?;
        let clamped = u64::try_from(raw_locked.min(max_total_assets))
            .map_err(|_| ProgramError::ArithmeticOverflow)?;
        (clamped, now_ts)
    } else if prev_locked == 0 {
        (0u64, 0i64)
    } else {
        (vault.locked_yield_raw, vault.yield_lock_ts)
    };

    invoke_spl_transfer_checked(
        source_token_info,
        mint_info,
        vault_token_info,
        authority_info,
        token_program_info,
        amount,
        vault.decimals,
        &[],
    )?;

    {
        let mut v_data = vault_info.try_borrow_mut_data()?;
        write_u64(&mut v_data, V_OFF_ALLOCATED_RAW, new_allocated);
        write_u64(&mut v_data, V_OFF_REALIZED_YIELD_RAW, new_yield);
        write_u64(&mut v_data, V_OFF_MANAGED_LIQUID_RAW, new_managed_liquid);
        write_u64(&mut v_data, V_OFF_LOCKED_YIELD_RAW, new_locked_yield);
        write_i64(&mut v_data, V_OFF_YIELD_LOCK_TS, new_yield_lock_ts);
    }

    msg!(
        "BGV2 return amount={} allocated_raw={} managed_liquid={} locked_yield={}",
        amount,
        new_allocated,
        new_managed_liquid,
        new_locked_yield
    );
    Ok(())
}

/// `0x14 VaultWithdraw` (16 bytes payload; 17 bytes w/ tag):
/// `[0..8]`  valid_until_ts (i64)
/// `[8..16]` shares_to_burn (u64, > 0)
///
/// Works even when guardian is paused! Rejects with `ERR_INSUFFICIENT_LIQUIDITY (6026)`
/// WITHOUT burning any shares if:
///   - `shares_to_burn == vault.total_shares && (vault.allocated_raw > 0 || locked_yield > 0)`
///     (prevents orphaning allocated principal or unvested yield on full LP exit)
///   - `payout > vault.managed_liquid_raw.min(liquid_bal)`
///
/// Accounts:
///   0. `[signer]` depositor
///   1. `[]` guardian_pda (`BGG2`)
///   2. `[writable]` vault_pda (`BGV2`)
///   3. `[writable]` receipt_pda (`BGR2`)
///   4. `[]` mint
///   5. `[writable]` vault_token_acct
///   6. `[writable]` depositor_token_acct
///   7. `[]` token_program (`SPL_TOKEN_PROGRAM_ID`)
///   8. `[]` ix_sysvar
#[inline(never)]
pub fn process_vault_withdraw(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 16 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let depositor_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let vault_info = next_account_info(iter)?;
    let receipt_info = next_account_info(iter)?;
    let mint_info = next_account_info(iter)?;
    let vault_token_info = next_account_info(iter)?;
    let depositor_token_info = next_account_info(iter)?;
    let token_program_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !depositor_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !receipt_info.is_writable
        || !vault_token_info.is_writable
        || !depositor_token_info.is_writable
    {
        return Err(ProgramError::InvalidAccountData);
    }
    if token_program_info.key != &SPL_TOKEN_PROGRAM_ID {
        return Err(ProgramError::IncorrectProgramId);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;
    let shares_to_burn = read_u64(payload, 8);
    if shares_to_burn == 0 {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }

    {
        let g_data = guardian_info.try_borrow_data()?;
        let _auth = verify_initialized_guardian_ro(program_id, guardian_info, &g_data)?;
        // Intentionally bypasses `OFF_PAUSED` so depositors are never trapped!
    }

    let vault = verify_initialized_vault(
        program_id,
        vault_info,
        guardian_info.key,
        Some(mint_info.key),
        Some(vault_token_info.key),
    )?;
    if validate_spl_mint(mint_info)? != vault.decimals {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }

    let (expected_receipt_pda, _) =
        derive_receipt_pda(program_id, vault_info.key, depositor_info.key);
    if receipt_info.key != &expected_receipt_pda {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }
    if receipt_info.owner != program_id {
        return Err(ProgramError::IncorrectProgramId);
    }

    let receipt_shares = {
        let r_data = receipt_info.try_borrow_data()?;
        if r_data.len() < RECEIPT_STATE_LEN {
            return Err(ProgramError::AccountDataTooSmall);
        }
        if &r_data[R_OFF_MAGIC..R_OFF_MAGIC + 4] != RECEIPT_MAGIC
            || r_data[R_OFF_VERSION] != STATE_VERSION
        {
            return Err(ProgramError::UninitializedAccount);
        }
        if r_data[R_OFF_VAULT..R_OFF_VAULT + 32] != vault_info.key.to_bytes()
            || r_data[R_OFF_DEPOSITOR..R_OFF_DEPOSITOR + 32] != depositor_info.key.to_bytes()
        {
            return Err(ProgramError::InvalidAccountData);
        }
        read_u64(&r_data, R_OFF_SHARES)
    };

    if shares_to_burn > receipt_shares || shares_to_burn > vault.total_shares {
        return Err(ProgramError::InsufficientFunds);
    }

    if vault_token_info.key == depositor_token_info.key {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    let liquid_bal =
        validate_spl_token_account(vault_token_info, mint_info.key, Some(vault_info.key), true)?;
    let _ = validate_spl_token_account(
        depositor_token_info,
        mint_info.key,
        Some(depositor_info.key),
        false,
    )?;

    let locked_yield = current_locked_yield(
        vault.locked_yield_raw,
        vault.yield_lock_ts,
        vault.yield_vesting_secs,
        now_ts,
    );

    // Prevent orphaning allocated principal or unvested yield when the last LP exits!
    if shares_to_burn == vault.total_shares && (vault.allocated_raw > 0 || locked_yield > 0) {
        return Err(ProgramError::Custom(ERR_INSUFFICIENT_LIQUIDITY));
    }

    let payout = compute_withdraw_payout(
        shares_to_burn,
        vault.managed_liquid_raw,
        vault.allocated_raw,
        locked_yield,
        vault.total_shares,
    )?;
    if payout > vault.managed_liquid_raw.min(liquid_bal) {
        // CRITICAL: Never burn unredeemed shares when liquid balance cannot cover payout!
        return Err(ProgramError::Custom(ERR_INSUFFICIENT_LIQUIDITY));
    }
    let new_managed_liquid = vault
        .managed_liquid_raw
        .checked_sub(payout)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    let bump_seed = [vault.bump];
    let signer_seeds: &[&[&[u8]]] = &[&[
        VAULT_SEED,
        vault.guardian.as_ref(),
        vault.mint.as_ref(),
        &bump_seed,
    ]];
    invoke_spl_transfer_checked(
        vault_token_info,
        mint_info,
        depositor_token_info,
        vault_info,
        token_program_info,
        payout,
        vault.decimals,
        signer_seeds,
    )?;

    {
        let mut r_data = receipt_info.try_borrow_mut_data()?;
        write_u64(&mut r_data, R_OFF_SHARES, receipt_shares - shares_to_burn);
    }
    {
        let mut v_data = vault_info.try_borrow_mut_data()?;
        let wd_count = read_u64(&v_data, V_OFF_WITHDRAW_COUNT)
            .checked_add(1)
            .ok_or(ProgramError::ArithmeticOverflow)?;
        write_u64(
            &mut v_data,
            V_OFF_TOTAL_SHARES,
            vault.total_shares - shares_to_burn,
        );
        write_u64(&mut v_data, V_OFF_MANAGED_LIQUID_RAW, new_managed_liquid);
        write_u64(&mut v_data, V_OFF_WITHDRAW_COUNT, wd_count);
        if locked_yield == 0 && (vault.locked_yield_raw != 0 || vault.yield_lock_ts != 0) {
            write_u64(&mut v_data, V_OFF_LOCKED_YIELD_RAW, 0);
            write_i64(&mut v_data, V_OFF_YIELD_LOCK_TS, 0);
        }
    }

    msg!(
        "BGV2 withdraw shares={} payout={} remaining_shares={} managed_liquid={}",
        shares_to_burn,
        payout,
        vault.total_shares - shares_to_burn,
        new_managed_liquid
    );
    Ok(())
}

/// `0x15 VaultRealizeLoss` (16 bytes payload; 17 bytes w/ tag):
/// `[0..8]`  valid_until_ts (i64)
/// `[8..16]` loss_raw (u64, `> 0`, `<= vault.allocated_raw`)
///
/// Admin-only realized-loss write-down. Works even when Guardian is paused!
/// Decrements `allocated_raw -= loss_raw` and clamps any active `locked_yield_raw`
/// via [`clamp_locked_yield_preserving_deadline`] so `vested_assets` can never underflow
/// and the original vesting deadline is never extended.
///
/// Accounts:
///   0. `[signer]` admin
///   1. `[]` guardian_pda (`BGG2`)
///   2. `[writable]` vault_pda (`BGV2`)
///   3. `[]` ix_sysvar
#[inline(never)]
pub fn process_vault_realize_loss(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 16 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let admin_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let vault_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !admin_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;
    let loss_raw = read_u64(payload, 8);
    if loss_raw == 0 {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }

    {
        let g_data = guardian_info.try_borrow_data()?;
        let auth = verify_initialized_guardian_ro(program_id, guardian_info, &g_data)?;
        if admin_info.key.to_bytes() != auth.admin {
            return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
        }
        // Intentionally bypasses `OFF_PAUSED` so bad-debt write-down always works!
    }

    let vault = verify_initialized_vault(program_id, vault_info, guardian_info.key, None, None)?;
    if loss_raw > vault.allocated_raw {
        return Err(ProgramError::Custom(ERR_LOSS_EXCEEDS_ALLOCATED));
    }

    let new_allocated = vault.allocated_raw - loss_raw;
    let new_total_assets = u128::from(vault.managed_liquid_raw)
        .checked_add(u128::from(new_allocated))
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let (new_locked_yield, new_yield_lock_ts) = clamp_locked_yield_preserving_deadline(
        vault.locked_yield_raw,
        vault.yield_lock_ts,
        vault.yield_vesting_secs,
        now_ts,
        new_total_assets,
    );

    {
        let mut v_data = vault_info.try_borrow_mut_data()?;
        write_u64(&mut v_data, V_OFF_ALLOCATED_RAW, new_allocated);
        write_u64(&mut v_data, V_OFF_LOCKED_YIELD_RAW, new_locked_yield);
        write_i64(&mut v_data, V_OFF_YIELD_LOCK_TS, new_yield_lock_ts);
    }

    msg!(
        "BGV2 realize_loss loss={} allocated_raw={} locked_yield={}",
        loss_raw,
        new_allocated,
        new_locked_yield
    );
    Ok(())
}
