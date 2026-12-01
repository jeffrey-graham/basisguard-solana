//! Custodial Devnet SPL Vault (`BGV2` 192B + `BGR2` 80B)
//! =====================================================
//! Zero-dependency SPL `TransferChecked` custodial carry vault bound to a
//! `BasisGuard` `BGG2` guardian PDA:
//!   - `0x10 InitVault` — Admin initializes vault PDA (`["basisguard-vault-v2", guardian, mint]`)
//!     with strict SPL token validation and whitelisted venue destination.
//!   - `0x11 VaultDeposit` — Permissionless SPL deposit minting ERC-4626 virtual-offset `u128` shares
//!     into a canonical `VaultReceipt` PDA (`["basisguard-receipt-v2", vault, depositor]`).
//!   - `0x12 VaultAllocate` — Admin/operator allocates liquid SPL tokens to `allowed_venue_dest`
//!     ONLY when shared `validate_open_gate` passes and `allocated + amount <= max_allocation_raw`.
//!   - `0x13 VaultReturn` — Admin/operator returns principal + excess yield (works even when paused!).
//!   - `0x14 VaultWithdraw` — Depositor redeems shares for pro-rata SPL tokens (works even when paused!).
//!     Rejects with `ERR_INSUFFICIENT_LIQUIDITY (6026)` without burning shares if `payout > liquid_bal`.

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
    validate_spl_mint, validate_spl_token_account, verify_fresh_clock_and_deadline, write_u64,
    ERR_ALLOCATION_CAP_EXCEEDED, ERR_GUARDIAN_PAUSED, ERR_INSUFFICIENT_LIQUIDITY, ERR_INVALID_PDA,
    ERR_INVALID_TOKEN_ACCOUNT, ERR_UNAUTHORIZED, ERR_ZERO_AMOUNT, SPL_TOKEN_PROGRAM_ID,
    STATE_VERSION,
};

// ---------------------------------------------------------------------------
// Vault & Receipt Layout Constants
// ---------------------------------------------------------------------------
pub const VAULT_MAGIC: &[u8; 4] = b"BGV2";
pub const VAULT_SEED: &[u8] = b"basisguard-vault-v2";
pub const VAULT_STATE_LEN: usize = 192;

pub const RECEIPT_MAGIC: &[u8; 4] = b"BGR2";
pub const RECEIPT_SEED: &[u8] = b"basisguard-receipt-v2";
pub const RECEIPT_STATE_LEN: usize = 80;

// `BasisGuardVault` (`BGV2`, 192 bytes)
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

// `VaultReceipt` (`BGR2`, 80 bytes)
pub const R_OFF_MAGIC: usize = 0; // [0..4]
pub const R_OFF_VERSION: usize = 4; // [4]
pub const R_OFF_BUMP: usize = 5; // [5]
// [6..8] pad
pub const R_OFF_VAULT: usize = 8; // [8..40]
pub const R_OFF_DEPOSITOR: usize = 40; // [40..72]
pub const R_OFF_SHARES: usize = 72; // [72..80]

// ---------------------------------------------------------------------------
// Public PDA & ERC-4626 Virtual-Offset Share Math Helpers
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

/// ERC-4626 virtual-offset deposit shares (floor division in favor of existing LPs):
/// `shares = u128(amount) * (total_shares + 1) / (pre_bal + allocated_raw + 1)`
pub fn compute_deposit_shares(
    amount: u64,
    pre_bal: u64,
    allocated_raw: u64,
    total_shares: u64,
) -> Result<u64, ProgramError> {
    if amount == 0 {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }
    let total_assets = u128::from(pre_bal)
        .checked_add(u128::from(allocated_raw))
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let denom = total_assets
        .checked_add(1)
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let num = u128::from(amount)
        .checked_mul(
            u128::from(total_shares)
                .checked_add(1)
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
/// `payout = u128(shares_to_burn) * (liquid_bal + allocated_raw + 1) / (total_shares + 1)`
pub fn compute_withdraw_payout(
    shares_to_burn: u64,
    liquid_bal: u64,
    allocated_raw: u64,
    total_shares: u64,
) -> Result<u64, ProgramError> {
    if shares_to_burn == 0 {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }
    let total_assets = u128::from(liquid_bal)
        .checked_add(u128::from(allocated_raw))
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let num = u128::from(shares_to_burn)
        .checked_mul(
            total_assets
                .checked_add(1)
                .ok_or(ProgramError::ArithmeticOverflow)?,
        )
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let denom = u128::from(total_shares)
        .checked_add(1)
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
}

fn verify_initialized_vault(
    program_id: &Pubkey,
    vault_info: &AccountInfo,
    expected_guardian: &Pubkey,
    expected_mint: &Pubkey,
    expected_token_acct: &Pubkey,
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
    if mint != expected_mint.to_bytes() || token_account != expected_token_acct.to_bytes() {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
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
    })
}

// ---------------------------------------------------------------------------
// Vault Instruction Processors (`0x10..=0x14`)
// ---------------------------------------------------------------------------

/// `0x10 InitVault` (16 bytes payload; 17 bytes w/ tag):
/// `[0..8]`  valid_until_ts (i64)
/// `[8..16]` max_allocation_raw (u64, > 0)
///
/// Accounts:
///   0. `[signer, writable (if creating PDA)]` admin
///   1. `[]` guardian_pda (`BGG2`)
///   2. `[writable]` vault_pda (`["basisguard-vault-v2", guardian_pda, mint]`)
///   3. `[]` mint (SPL Token Mint)
///   4. `[]` vault_token_acct (SPL Token Account owned by `vault_pda`)
///   5. `[]` allowed_venue_dest (SPL Token Account for `VaultAllocate`)
///   6. `[]` ix_sysvar
///   7. `[]` system_program (required when creating `vault_pda`)
#[inline(never)]
pub fn process_init_vault(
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
    let _ = validate_spl_token_account(vault_token_info, mint_info.key, Some(vault_info.key))?;
    let _ = validate_spl_token_account(venue_dest_info, mint_info.key, None)?;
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
    } else if vault_info.owner != program_id {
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

    msg!(
        "BGV2 initialized bump={} decimals={} max_alloc={}",
        bump,
        decimals,
        max_allocation_raw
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
    let _now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;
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
        mint_info.key,
        vault_token_info.key,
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
    let depositor_bal =
        validate_spl_token_account(depositor_token_info, mint_info.key, Some(depositor_info.key))?;
    if depositor_bal < amount {
        return Err(ProgramError::InsufficientFunds);
    }
    let pre_bal =
        validate_spl_token_account(vault_token_info, mint_info.key, Some(vault_info.key))?;

    let minted_shares =
        compute_deposit_shares(amount, pre_bal, vault.allocated_raw, vault.total_shares)?;
    let new_total_shares = vault
        .total_shares
        .checked_add(minted_shares)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    if receipt_info.owner == &system_program::ID {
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
    } else if receipt_info.owner != program_id {
        return Err(ProgramError::IncorrectProgramId);
    }

    let (is_new_receipt, new_receipt_shares) = {
        let r_data = receipt_info.try_borrow_data()?;
        if r_data.len() < RECEIPT_STATE_LEN {
            return Err(ProgramError::AccountDataTooSmall);
        }
        if r_data[R_OFF_MAGIC..R_OFF_MAGIC + 4] == [0, 0, 0, 0] {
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
        write_u64(&mut v_data, V_OFF_DEPOSIT_COUNT, dep_count);
    }

    msg!(
        "BGV2 deposit amount={} shares={} total_shares={}",
        amount,
        minted_shares,
        new_total_shares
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
        mint_info.key,
        vault_token_info.key,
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
        validate_spl_token_account(vault_token_info, mint_info.key, Some(vault_info.key))?;
    let _ = validate_spl_token_account(venue_dest_info, mint_info.key, None)?;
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
    if amount > liquid_bal {
        return Err(ProgramError::Custom(ERR_INSUFFICIENT_LIQUIDITY));
    }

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
        write_u64(&mut v_data, V_OFF_ALLOCATE_COUNT, alloc_count);
    }

    msg!(
        "BGV2 allocate amount={} allocated_raw={} venue={}",
        amount,
        new_allocated,
        metrics.venue_bit
    );
    Ok(())
}

/// `0x13 VaultReturn` (16 bytes payload; 17 bytes w/ tag):
/// `[0..8]`  valid_until_ts (i64)
/// `[8..16]` amount (u64, > 0)
///
/// Works even when guardian is paused! Reduces `allocated_raw` and credits any excess
/// over `allocated_raw` to `realized_yield_raw`.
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
    let _now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;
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
        mint_info.key,
        vault_token_info.key,
    )?;
    if validate_spl_mint(mint_info)? != vault.decimals {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }

    if source_token_info.key == vault_token_info.key {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    let source_bal =
        validate_spl_token_account(source_token_info, mint_info.key, Some(authority_info.key))?;
    if source_bal < amount {
        return Err(ProgramError::InsufficientFunds);
    }
    let _ = validate_spl_token_account(vault_token_info, mint_info.key, Some(vault_info.key))?;

    let (new_allocated, new_yield) = if amount <= vault.allocated_raw {
        (vault.allocated_raw - amount, vault.realized_yield_raw)
    } else {
        let excess = amount - vault.allocated_raw;
        (
            0u64,
            vault
                .realized_yield_raw
                .checked_add(excess)
                .ok_or(ProgramError::ArithmeticOverflow)?,
        )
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
    }

    msg!(
        "BGV2 return amount={} allocated_raw={} realized_yield={}",
        amount,
        new_allocated,
        new_yield
    );
    Ok(())
}

/// `0x14 VaultWithdraw` (16 bytes payload; 17 bytes w/ tag):
/// `[0..8]`  valid_until_ts (i64)
/// `[8..16]` shares_to_burn (u64, > 0)
///
/// Works even when guardian is paused! Rejects with `ERR_INSUFFICIENT_LIQUIDITY (6026)`
/// if `payout > liquid_bal` WITHOUT burning any shares!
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
    let _now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;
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
        mint_info.key,
        vault_token_info.key,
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
        validate_spl_token_account(vault_token_info, mint_info.key, Some(vault_info.key))?;
    let _ =
        validate_spl_token_account(depositor_token_info, mint_info.key, Some(depositor_info.key))?;

    let payout = compute_withdraw_payout(
        shares_to_burn,
        liquid_bal,
        vault.allocated_raw,
        vault.total_shares,
    )?;
    if payout > liquid_bal {
        // CRITICAL: Never burn unredeemed shares when liquid balance cannot cover payout!
        return Err(ProgramError::Custom(ERR_INSUFFICIENT_LIQUIDITY));
    }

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
        write_u64(&mut v_data, V_OFF_WITHDRAW_COUNT, wd_count);
    }

    msg!(
        "BGV2 withdraw shares={} payout={} remaining_shares={}",
        shares_to_burn,
        payout,
        vault.total_shares - shares_to_burn
    );
    Ok(())
}
