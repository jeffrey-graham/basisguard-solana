//! On-Chain Funding-Regime Binary Prediction Market (`BGM2` 224B + `BGP2` 96B)
//! ===========================================================================
//! Pari-mutuel SPL-collateralized binary market tied to BasisGuard carry regime outcomes:
//!   - `0x20 CreateMarket`  — Admin creates canonical market PDA (`["basisguard-market-v2", guardian, market_id]`)
//!   - `0x21 PlaceBet`      — Permissionless YES/NO SPL bet before `close_ts` while unpaused & unresolved
//!   - `0x22 ResolveMarket` — Admin settles market at/after `resolve_ts` (YES/NO/INVALID),
//!     enforcing `realized_carry_bps` consistency against `target_carry_bps`
//!   - `0x23 ClaimPayout` — Bettor claims exact `u128` pro-rata payout (or full stake refund on INVALID or
//!     one-sided winning pool == 0). Works even when paused; double-claim -> `6031`.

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
    guardian::{verify_initialized_guardian_ro, OFF_PAUSED},
    invoke_spl_transfer_checked, read_i64, read_u64, reject_durable_nonce, validate_spl_mint,
    validate_spl_token_account, verify_fresh_clock_and_deadline, write_i64, write_u64,
    ERR_ALREADY_CLAIMED, ERR_GUARDIAN_PAUSED, ERR_INSUFFICIENT_LIQUIDITY, ERR_INVALID_PDA,
    ERR_INVALID_TOKEN_ACCOUNT, ERR_MARKET_ALREADY_RESOLVED, ERR_MARKET_CLOSED,
    ERR_MARKET_NOT_RESOLVABLE, ERR_UNAUTHORIZED, ERR_ZERO_AMOUNT, SPL_TOKEN_PROGRAM_ID,
    STATE_VERSION,
};

// ---------------------------------------------------------------------------
// Market & Position Layout Constants
// ---------------------------------------------------------------------------
pub const MARKET_MAGIC: &[u8; 4] = b"BGM2";
pub const MARKET_SEED: &[u8] = b"basisguard-market-v2";
pub const MARKET_STATE_LEN: usize = 224;

pub const POSITION_MAGIC: &[u8; 4] = b"BGP2";
pub const POSITION_SEED: &[u8] = b"basisguard-position-v2";
pub const POSITION_STATE_LEN: usize = 96;

pub const OUTCOME_UNRESOLVED: u8 = 0;
pub const OUTCOME_YES: u8 = 1;
pub const OUTCOME_NO: u8 = 2;
pub const OUTCOME_INVALID: u8 = 3;

pub const SIDE_YES: u8 = 1;
pub const SIDE_NO: u8 = 2;

// `BasisMarket` (`BGM2`, 224 bytes)
pub const M_OFF_MAGIC: usize = 0; // [0..4]
pub const M_OFF_VERSION: usize = 4; // [4]
pub const M_OFF_BUMP: usize = 5; // [5]
pub const M_OFF_DECIMALS: usize = 6; // [6]
pub const M_OFF_OUTCOME: usize = 7; // [7]
pub const M_OFF_GUARDIAN: usize = 8; // [8..40]
pub const M_OFF_MINT: usize = 40; // [40..72]
pub const M_OFF_ESCROW_TOKEN_ACCOUNT: usize = 72; // [72..104]
pub const M_OFF_MARKET_ID: usize = 104; // [104..112]
pub const M_OFF_CLOSE_TS: usize = 112; // [112..120]
pub const M_OFF_RESOLVE_TS: usize = 120; // [120..128]
pub const M_OFF_YES_POOL: usize = 128; // [128..136]
pub const M_OFF_NO_POOL: usize = 136; // [136..144]
pub const M_OFF_CLAIMED_RAW: usize = 144; // [144..152]
pub const M_OFF_TARGET_CARRY_BPS: usize = 152; // [152..160]
pub const M_OFF_REALIZED_CARRY_BPS: usize = 160; // [160..168]
pub const M_OFF_RESOLVED_AT_TS: usize = 168; // [168..176]
pub const M_OFF_BET_COUNT: usize = 176; // [176..184]
pub const M_OFF_CLAIM_COUNT: usize = 184; // [184..192]
pub const M_OFF_QUESTION_HASH: usize = 192; // [192..224]

// `MarketPosition` (`BGP2`, 96 bytes)
pub const P_OFF_MAGIC: usize = 0; // [0..4]
pub const P_OFF_VERSION: usize = 4; // [4]
pub const P_OFF_BUMP: usize = 5; // [5]
pub const P_OFF_CLAIMED: usize = 6; // [6]
// [7] pad
pub const P_OFF_MARKET: usize = 8; // [8..40]
pub const P_OFF_BETTOR: usize = 40; // [40..72]
pub const P_OFF_YES_STAKE: usize = 72; // [72..80]
pub const P_OFF_NO_STAKE: usize = 80; // [80..88]
pub const P_OFF_CLAIMED_AMOUNT: usize = 88; // [88..96]

// ---------------------------------------------------------------------------
// Public PDA & Payout Helpers
// ---------------------------------------------------------------------------
pub fn derive_market_pda(program_id: &Pubkey, guardian: &Pubkey, market_id: u64) -> (Pubkey, u8) {
    Pubkey::find_program_address(
        &[MARKET_SEED, guardian.as_ref(), &market_id.to_le_bytes()],
        program_id,
    )
}

pub fn derive_position_pda(program_id: &Pubkey, market: &Pubkey, bettor: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(
        &[POSITION_SEED, market.as_ref(), bettor.as_ref()],
        program_id,
    )
}

/// Computes exact `u128` pro-rata pari-mutuel payout (floor division so escrow can never
/// suffer rounding insolvency), or full stake refund on `OUTCOME_INVALID` or one-sided
/// winning pool == 0.
pub fn compute_market_payout(
    outcome: u8,
    yes_pool: u64,
    no_pool: u64,
    yes_stake: u64,
    no_stake: u64,
) -> Result<u64, ProgramError> {
    let total_user_stake = yes_stake
        .checked_add(no_stake)
        .ok_or(ProgramError::ArithmeticOverflow)?;
    let total_pool = u128::from(yes_pool)
        .checked_add(u128::from(no_pool))
        .ok_or(ProgramError::ArithmeticOverflow)?;

    match outcome {
        OUTCOME_INVALID => Ok(total_user_stake),
        OUTCOME_YES => {
            if yes_pool == 0 {
                Ok(total_user_stake)
            } else {
                let payout = u128::from(yes_stake)
                    .checked_mul(total_pool)
                    .ok_or(ProgramError::ArithmeticOverflow)?
                    / u128::from(yes_pool);
                u64::try_from(payout).map_err(|_| ProgramError::ArithmeticOverflow)
            }
        }
        OUTCOME_NO => {
            if no_pool == 0 {
                Ok(total_user_stake)
            } else {
                let payout = u128::from(no_stake)
                    .checked_mul(total_pool)
                    .ok_or(ProgramError::ArithmeticOverflow)?
                    / u128::from(no_pool);
                u64::try_from(payout).map_err(|_| ProgramError::ArithmeticOverflow)
            }
        }
        _ => Err(ProgramError::Custom(ERR_MARKET_NOT_RESOLVABLE)),
    }
}

#[derive(Clone, Copy)]
struct MarketMeta {
    bump: u8,
    decimals: u8,
    outcome: u8,
    guardian: [u8; 32],
    market_id: u64,
    close_ts: i64,
    resolve_ts: i64,
    yes_pool: u64,
    no_pool: u64,
    claimed_raw: u64,
    target_carry_bps: i64,
}

fn verify_initialized_market(
    program_id: &Pubkey,
    market_info: &AccountInfo,
    expected_guardian: &Pubkey,
    expected_mint: Option<&Pubkey>,
    expected_escrow: Option<&Pubkey>,
) -> Result<MarketMeta, ProgramError> {
    if !market_info.is_writable {
        return Err(ProgramError::InvalidAccountData);
    }
    if market_info.owner != program_id {
        return Err(ProgramError::IncorrectProgramId);
    }
    let data = market_info.try_borrow_data()?;
    if data.len() < MARKET_STATE_LEN {
        return Err(ProgramError::AccountDataTooSmall);
    }
    if &data[M_OFF_MAGIC..M_OFF_MAGIC + 4] != MARKET_MAGIC || data[M_OFF_VERSION] != STATE_VERSION
    {
        return Err(ProgramError::UninitializedAccount);
    }

    let mut guardian = [0u8; 32];
    guardian.copy_from_slice(&data[M_OFF_GUARDIAN..M_OFF_GUARDIAN + 32]);
    let mut mint = [0u8; 32];
    mint.copy_from_slice(&data[M_OFF_MINT..M_OFF_MINT + 32]);
    let mut escrow_token_account = [0u8; 32];
    escrow_token_account
        .copy_from_slice(&data[M_OFF_ESCROW_TOKEN_ACCOUNT..M_OFF_ESCROW_TOKEN_ACCOUNT + 32]);
    let bump = data[M_OFF_BUMP];
    let market_id = read_u64(&data, M_OFF_MARKET_ID);

    if guardian != expected_guardian.to_bytes() {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }
    if let Some(m) = expected_mint {
        if mint != m.to_bytes() {
            return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
        }
    }
    if let Some(e) = expected_escrow {
        if escrow_token_account != e.to_bytes() {
            return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
        }
    }

    let id_bytes = market_id.to_le_bytes();
    let expected_pda = Pubkey::create_program_address(
        &[MARKET_SEED, &guardian, &id_bytes, &[bump]],
        program_id,
    )
    .map_err(|_| ProgramError::Custom(ERR_INVALID_PDA))?;
    if market_info.key != &expected_pda {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }

    Ok(MarketMeta {
        bump,
        decimals: data[M_OFF_DECIMALS],
        outcome: data[M_OFF_OUTCOME],
        guardian,
        market_id,
        close_ts: read_i64(&data, M_OFF_CLOSE_TS),
        resolve_ts: read_i64(&data, M_OFF_RESOLVE_TS),
        yes_pool: read_u64(&data, M_OFF_YES_POOL),
        no_pool: read_u64(&data, M_OFF_NO_POOL),
        claimed_raw: read_u64(&data, M_OFF_CLAIMED_RAW),
        target_carry_bps: read_i64(&data, M_OFF_TARGET_CARRY_BPS),
    })
}

// ---------------------------------------------------------------------------
// Market Instruction Processors (`0x20..=0x23`)
// ---------------------------------------------------------------------------

/// `0x20 CreateMarket` (72 bytes payload; 73 bytes w/ tag):
/// `[0..8]`   valid_until_ts (i64)
/// `[8..16]`  market_id (u64)
/// `[16..24]` close_ts (i64, strictly `> now_ts`)
/// `[24..32]` resolve_ts (i64, `>= close_ts`)
/// `[32..40]` target_carry_bps (i64)
/// `[40..72]` question_hash ([u8; 32])
///
/// Accounts:
///   0. `[signer, writable (if creating PDA)]` admin
///   1. `[]` guardian_pda (`BGG2`)
///   2. `[writable]` market_pda (`["basisguard-market-v2", guardian_pda, market_id]`)
///   3. `[]` mint (SPL Token Mint)
///   4. `[]` escrow_token_acct (SPL Token Account owned by `market_pda`)
///   5. `[]` ix_sysvar
///   6. `[]` system_program (required if `market_pda` is unallocated)
#[inline(never)]
pub fn process_create_market(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 72 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let admin_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let market_info = next_account_info(iter)?;
    let mint_info = next_account_info(iter)?;
    let escrow_token_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !admin_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !market_info.is_writable {
        return Err(ProgramError::InvalidAccountData);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;

    let market_id = read_u64(payload, 8);
    let close_ts = read_i64(payload, 16);
    let resolve_ts = read_i64(payload, 24);
    let target_carry_bps = read_i64(payload, 32);

    if close_ts <= now_ts || resolve_ts < close_ts {
        return Err(ProgramError::InvalidArgument);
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

    let (expected_market_pda, bump) =
        derive_market_pda(program_id, guardian_info.key, market_id);
    if market_info.key != &expected_market_pda {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }

    let decimals = validate_spl_mint(mint_info)?;
    let _ =
        validate_spl_token_account(escrow_token_info, mint_info.key, Some(market_info.key), true)?;

    if market_info.owner == &system_program::ID {
        let system_program_info = next_account_info(iter)?;
        let id_bytes = market_id.to_le_bytes();
        let bump_seed = [bump];
        let signer_seeds: &[&[&[u8]]] = &[&[
            MARKET_SEED,
            guardian_info.key.as_ref(),
            &id_bytes,
            &bump_seed,
        ]];
        create_pda_account_dust_safe(
            admin_info,
            market_info,
            system_program_info,
            program_id,
            MARKET_STATE_LEN,
            signer_seeds,
        )?;
    } else if market_info.owner == program_id {
        #[cfg(not(test))]
        return Err(ProgramError::AccountAlreadyInitialized);
    } else {
        return Err(ProgramError::IncorrectProgramId);
    }

    let mut m_data = market_info.try_borrow_mut_data()?;
    if m_data.len() < MARKET_STATE_LEN {
        return Err(ProgramError::AccountDataTooSmall);
    }
    if m_data[M_OFF_MAGIC..M_OFF_MAGIC + 4] != [0, 0, 0, 0] {
        return Err(ProgramError::AccountAlreadyInitialized);
    }

    m_data[0..MARKET_STATE_LEN].fill(0);
    m_data[M_OFF_MAGIC..M_OFF_MAGIC + 4].copy_from_slice(MARKET_MAGIC);
    m_data[M_OFF_VERSION] = STATE_VERSION;
    m_data[M_OFF_BUMP] = bump;
    m_data[M_OFF_DECIMALS] = decimals;
    m_data[M_OFF_OUTCOME] = OUTCOME_UNRESOLVED;
    m_data[M_OFF_GUARDIAN..M_OFF_GUARDIAN + 32].copy_from_slice(guardian_info.key.as_ref());
    m_data[M_OFF_MINT..M_OFF_MINT + 32].copy_from_slice(mint_info.key.as_ref());
    m_data[M_OFF_ESCROW_TOKEN_ACCOUNT..M_OFF_ESCROW_TOKEN_ACCOUNT + 32]
        .copy_from_slice(escrow_token_info.key.as_ref());
    write_u64(&mut m_data, M_OFF_MARKET_ID, market_id);
    write_i64(&mut m_data, M_OFF_CLOSE_TS, close_ts);
    write_i64(&mut m_data, M_OFF_RESOLVE_TS, resolve_ts);
    write_i64(&mut m_data, M_OFF_TARGET_CARRY_BPS, target_carry_bps);
    m_data[M_OFF_QUESTION_HASH..M_OFF_QUESTION_HASH + 32].copy_from_slice(&payload[40..72]);

    msg!(
        "BGM2 created id={} close_ts={} resolve_ts={}",
        market_id,
        close_ts,
        resolve_ts
    );
    Ok(())
}

/// `0x21 PlaceBet` (17 bytes payload; 18 bytes w/ tag):
/// `[0..8]`  valid_until_ts (i64)
/// `[8]`     side (u8: `1 = YES`, `2 = NO`)
/// `[9..17]` amount (u64, > 0)
///
/// Accounts:
///   0. `[signer, writable (if creating position PDA)]` bettor
///   1. `[]` guardian_pda (`BGG2`)
///   2. `[writable]` market_pda (`BGM2`)
///   3. `[writable]` position_pda (`["basisguard-position-v2", market_pda, bettor]`)
///   4. `[]` mint
///   5. `[writable]` bettor_token_acct
///   6. `[writable]` escrow_token_acct
///   7. `[]` token_program (`SPL_TOKEN_PROGRAM_ID`)
///   8. `[]` ix_sysvar
///   9. `[]` system_program (required if `position_pda` is unallocated)
#[inline(never)]
pub fn process_place_bet(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 17 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let bettor_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let market_info = next_account_info(iter)?;
    let position_info = next_account_info(iter)?;
    let mint_info = next_account_info(iter)?;
    let bettor_token_info = next_account_info(iter)?;
    let escrow_token_info = next_account_info(iter)?;
    let token_program_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !bettor_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !position_info.is_writable
        || !bettor_token_info.is_writable
        || !escrow_token_info.is_writable
    {
        return Err(ProgramError::InvalidAccountData);
    }
    if token_program_info.key != &SPL_TOKEN_PROGRAM_ID {
        return Err(ProgramError::IncorrectProgramId);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;
    let side = payload[8];
    if side != SIDE_YES && side != SIDE_NO {
        return Err(ProgramError::InvalidInstructionData);
    }
    let amount = read_u64(payload, 9);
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

    let market = verify_initialized_market(
        program_id,
        market_info,
        guardian_info.key,
        Some(mint_info.key),
        Some(escrow_token_info.key),
    )?;
    if validate_spl_mint(mint_info)? != market.decimals {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    if market.outcome != OUTCOME_UNRESOLVED {
        return Err(ProgramError::Custom(ERR_MARKET_ALREADY_RESOLVED));
    }
    if now_ts >= market.close_ts {
        return Err(ProgramError::Custom(ERR_MARKET_CLOSED));
    }

    let (expected_pos_pda, pos_bump) =
        derive_position_pda(program_id, market_info.key, bettor_info.key);
    if position_info.key != &expected_pos_pda {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }

    if bettor_token_info.key == escrow_token_info.key {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    let bettor_bal = validate_spl_token_account(
        bettor_token_info,
        mint_info.key,
        Some(bettor_info.key),
        false,
    )?;
    if bettor_bal < amount {
        return Err(ProgramError::InsufficientFunds);
    }
    let _ =
        validate_spl_token_account(escrow_token_info, mint_info.key, Some(market_info.key), true)?;

    let (new_yes_pool, new_no_pool) = if side == SIDE_YES {
        (
            market
                .yes_pool
                .checked_add(amount)
                .ok_or(ProgramError::ArithmeticOverflow)?,
            market.no_pool,
        )
    } else {
        (
            market.yes_pool,
            market
                .no_pool
                .checked_add(amount)
                .ok_or(ProgramError::ArithmeticOverflow)?,
        )
    };
    // Ensure combined pool fits in u64 without overflowing accounting
    let _ = new_yes_pool
        .checked_add(new_no_pool)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    let created_pda = if position_info.owner == &system_program::ID {
        let system_program_info = next_account_info(iter)?;
        let bump_seed = [pos_bump];
        let signer_seeds: &[&[&[u8]]] = &[&[
            POSITION_SEED,
            market_info.key.as_ref(),
            bettor_info.key.as_ref(),
            &bump_seed,
        ]];
        create_pda_account_dust_safe(
            bettor_info,
            position_info,
            system_program_info,
            program_id,
            POSITION_STATE_LEN,
            signer_seeds,
        )?;
        true
    } else if position_info.owner == program_id {
        false
    } else {
        return Err(ProgramError::IncorrectProgramId);
    };

    let (is_new_pos, new_yes_stake, new_no_stake) = {
        let p_data = position_info.try_borrow_data()?;
        if p_data.len() < POSITION_STATE_LEN {
            return Err(ProgramError::AccountDataTooSmall);
        }
        if p_data[P_OFF_MAGIC..P_OFF_MAGIC + 4] == [0, 0, 0, 0] {
            #[cfg(not(test))]
            if !created_pda {
                return Err(ProgramError::UninitializedAccount);
            }
            #[cfg(test)]
            let _ = created_pda;
            if side == SIDE_YES {
                (true, amount, 0u64)
            } else {
                (true, 0u64, amount)
            }
        } else {
            if &p_data[P_OFF_MAGIC..P_OFF_MAGIC + 4] != POSITION_MAGIC
                || p_data[P_OFF_VERSION] != STATE_VERSION
                || p_data[P_OFF_MARKET..P_OFF_MARKET + 32] != market_info.key.to_bytes()
                || p_data[P_OFF_BETTOR..P_OFF_BETTOR + 32] != bettor_info.key.to_bytes()
            {
                return Err(ProgramError::InvalidAccountData);
            }
            if p_data[P_OFF_CLAIMED] != 0 {
                return Err(ProgramError::Custom(ERR_ALREADY_CLAIMED));
            }
            let ys = read_u64(&p_data, P_OFF_YES_STAKE);
            let ns = read_u64(&p_data, P_OFF_NO_STAKE);
            if side == SIDE_YES {
                (
                    false,
                    ys.checked_add(amount)
                        .ok_or(ProgramError::ArithmeticOverflow)?,
                    ns,
                )
            } else {
                (
                    false,
                    ys,
                    ns.checked_add(amount)
                        .ok_or(ProgramError::ArithmeticOverflow)?,
                )
            }
        }
    };

    invoke_spl_transfer_checked(
        bettor_token_info,
        mint_info,
        escrow_token_info,
        bettor_info,
        token_program_info,
        amount,
        market.decimals,
        &[],
    )?;

    {
        let mut p_data = position_info.try_borrow_mut_data()?;
        if is_new_pos {
            p_data[0..POSITION_STATE_LEN].fill(0);
            p_data[P_OFF_MAGIC..P_OFF_MAGIC + 4].copy_from_slice(POSITION_MAGIC);
            p_data[P_OFF_VERSION] = STATE_VERSION;
            p_data[P_OFF_BUMP] = pos_bump;
            p_data[P_OFF_CLAIMED] = 0;
            p_data[P_OFF_MARKET..P_OFF_MARKET + 32].copy_from_slice(market_info.key.as_ref());
            p_data[P_OFF_BETTOR..P_OFF_BETTOR + 32].copy_from_slice(bettor_info.key.as_ref());
        }
        write_u64(&mut p_data, P_OFF_YES_STAKE, new_yes_stake);
        write_u64(&mut p_data, P_OFF_NO_STAKE, new_no_stake);
    }
    {
        let mut m_data = market_info.try_borrow_mut_data()?;
        let bet_count = read_u64(&m_data, M_OFF_BET_COUNT)
            .checked_add(1)
            .ok_or(ProgramError::ArithmeticOverflow)?;
        write_u64(&mut m_data, M_OFF_YES_POOL, new_yes_pool);
        write_u64(&mut m_data, M_OFF_NO_POOL, new_no_pool);
        write_u64(&mut m_data, M_OFF_BET_COUNT, bet_count);
    }

    msg!(
        "BGM2 bet id={} side={} amount={} yes_pool={} no_pool={}",
        market.market_id,
        side,
        amount,
        new_yes_pool,
        new_no_pool
    );
    Ok(())
}

/// `0x22 ResolveMarket` (17 bytes payload; 18 bytes w/ tag):
/// `[0..8]`  valid_until_ts (i64)
/// `[8]`     outcome (u8: `1 = YES`, `2 = NO`, `3 = INVALID`)
/// `[9..17]` realized_carry_bps (i64)
///
/// Admin-only (matching `0x20 CreateMarket`). Enforces:
///   - `OUTCOME_YES` requires `realized_carry_bps >= market.target_carry_bps`
///   - `OUTCOME_NO`  requires `realized_carry_bps < market.target_carry_bps`
///   - `OUTCOME_INVALID` accepts any `realized_carry_bps`
///
/// Accounts:
///   0. `[signer]` admin
///   1. `[]` guardian_pda (`BGG2`)
///   2. `[writable]` market_pda (`BGM2`)
///   3. `[]` ix_sysvar
#[inline(never)]
pub fn process_resolve_market(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 17 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let authority_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let market_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !authority_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;
    let outcome = payload[8];
    if outcome != OUTCOME_YES && outcome != OUTCOME_NO && outcome != OUTCOME_INVALID {
        return Err(ProgramError::InvalidInstructionData);
    }
    let realized_carry_bps = read_i64(payload, 9);

    {
        let g_data = guardian_info.try_borrow_data()?;
        let auth = verify_initialized_guardian_ro(program_id, guardian_info, &g_data)?;
        if authority_info.key.to_bytes() != auth.admin {
            return Err(ProgramError::Custom(ERR_UNAUTHORIZED));
        }
        // Works even when paused so markets can settle cleanly during an incident.
    }

    let market = verify_initialized_market(program_id, market_info, guardian_info.key, None, None)?;
    if market.outcome != OUTCOME_UNRESOLVED {
        return Err(ProgramError::Custom(ERR_MARKET_ALREADY_RESOLVED));
    }
    if now_ts < market.resolve_ts {
        return Err(ProgramError::Custom(ERR_MARKET_NOT_RESOLVABLE));
    }
    match outcome {
        OUTCOME_YES => {
            if realized_carry_bps < market.target_carry_bps {
                return Err(ProgramError::InvalidArgument);
            }
        }
        OUTCOME_NO => {
            if realized_carry_bps >= market.target_carry_bps {
                return Err(ProgramError::InvalidArgument);
            }
        }
        OUTCOME_INVALID => {}
        _ => return Err(ProgramError::InvalidInstructionData),
    }

    {
        let mut m_data = market_info.try_borrow_mut_data()?;
        m_data[M_OFF_OUTCOME] = outcome;
        write_i64(&mut m_data, M_OFF_REALIZED_CARRY_BPS, realized_carry_bps);
        write_i64(&mut m_data, M_OFF_RESOLVED_AT_TS, now_ts);
    }

    msg!(
        "BGM2 resolved id={} outcome={} realized_carry_bps={}",
        market.market_id,
        outcome,
        realized_carry_bps
    );
    Ok(())
}

/// `0x23 ClaimPayout` (8 bytes payload: `valid_until_ts: i64 LE`).
/// Works even when guardian is paused! Exact `u128` pro-rata payout; full stake refund
/// on `OUTCOME_INVALID` or one-sided winning pool == 0; rejects double-claim (`6031`).
///
/// Accounts:
///   0. `[signer]` bettor
///   1. `[]` guardian_pda (`BGG2`)
///   2. `[writable]` market_pda (`BGM2`)
///   3. `[writable]` position_pda (`BGP2`)
///   4. `[]` mint
///   5. `[writable]` escrow_token_acct
///   6. `[writable]` bettor_token_acct
///   7. `[]` token_program (`SPL_TOKEN_PROGRAM_ID`)
///   8. `[]` ix_sysvar
#[inline(never)]
pub fn process_claim_payout(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    payload: &[u8],
) -> ProgramResult {
    if payload.len() != 8 {
        return Err(ProgramError::InvalidInstructionData);
    }
    let iter = &mut accounts.iter();
    let bettor_info = next_account_info(iter)?;
    let guardian_info = next_account_info(iter)?;
    let market_info = next_account_info(iter)?;
    let position_info = next_account_info(iter)?;
    let mint_info = next_account_info(iter)?;
    let escrow_token_info = next_account_info(iter)?;
    let bettor_token_info = next_account_info(iter)?;
    let token_program_info = next_account_info(iter)?;
    let ix_sysvar = next_account_info(iter)?;

    if !bettor_info.is_signer {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !position_info.is_writable
        || !escrow_token_info.is_writable
        || !bettor_token_info.is_writable
    {
        return Err(ProgramError::InvalidAccountData);
    }
    if token_program_info.key != &SPL_TOKEN_PROGRAM_ID {
        return Err(ProgramError::IncorrectProgramId);
    }
    reject_durable_nonce(ix_sysvar)?;

    let valid_until_ts = read_i64(payload, 0);
    let _now_ts = verify_fresh_clock_and_deadline(valid_until_ts)?;

    {
        let g_data = guardian_info.try_borrow_data()?;
        let _auth = verify_initialized_guardian_ro(program_id, guardian_info, &g_data)?;
        // Intentionally bypasses `OFF_PAUSED` so winners/refunds are never trapped!
    }

    let market = verify_initialized_market(
        program_id,
        market_info,
        guardian_info.key,
        Some(mint_info.key),
        Some(escrow_token_info.key),
    )?;
    if validate_spl_mint(mint_info)? != market.decimals {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    if market.outcome == OUTCOME_UNRESOLVED {
        return Err(ProgramError::Custom(ERR_MARKET_NOT_RESOLVABLE));
    }

    let (expected_pos_pda, _) =
        derive_position_pda(program_id, market_info.key, bettor_info.key);
    if position_info.key != &expected_pos_pda {
        return Err(ProgramError::Custom(ERR_INVALID_PDA));
    }
    if position_info.owner != program_id {
        return Err(ProgramError::IncorrectProgramId);
    }

    let (yes_stake, no_stake) = {
        let p_data = position_info.try_borrow_data()?;
        if p_data.len() < POSITION_STATE_LEN {
            return Err(ProgramError::AccountDataTooSmall);
        }
        if &p_data[P_OFF_MAGIC..P_OFF_MAGIC + 4] != POSITION_MAGIC
            || p_data[P_OFF_VERSION] != STATE_VERSION
        {
            return Err(ProgramError::UninitializedAccount);
        }
        if p_data[P_OFF_MARKET..P_OFF_MARKET + 32] != market_info.key.to_bytes()
            || p_data[P_OFF_BETTOR..P_OFF_BETTOR + 32] != bettor_info.key.to_bytes()
        {
            return Err(ProgramError::InvalidAccountData);
        }
        if p_data[P_OFF_CLAIMED] != 0 {
            return Err(ProgramError::Custom(ERR_ALREADY_CLAIMED));
        }
        (
            read_u64(&p_data, P_OFF_YES_STAKE),
            read_u64(&p_data, P_OFF_NO_STAKE),
        )
    };

    if escrow_token_info.key == bettor_token_info.key {
        return Err(ProgramError::Custom(ERR_INVALID_TOKEN_ACCOUNT));
    }
    let escrow_bal =
        validate_spl_token_account(escrow_token_info, mint_info.key, Some(market_info.key), true)?;
    let _ = validate_spl_token_account(
        bettor_token_info,
        mint_info.key,
        Some(bettor_info.key),
        false,
    )?;

    let payout = compute_market_payout(
        market.outcome,
        market.yes_pool,
        market.no_pool,
        yes_stake,
        no_stake,
    )?;
    if payout == 0 {
        return Err(ProgramError::Custom(ERR_ZERO_AMOUNT));
    }
    if payout > escrow_bal {
        return Err(ProgramError::Custom(ERR_INSUFFICIENT_LIQUIDITY));
    }

    let new_claimed_raw = market
        .claimed_raw
        .checked_add(payout)
        .ok_or(ProgramError::ArithmeticOverflow)?;

    let id_bytes = market.market_id.to_le_bytes();
    let bump_seed = [market.bump];
    let signer_seeds: &[&[&[u8]]] = &[&[
        MARKET_SEED,
        market.guardian.as_ref(),
        &id_bytes,
        &bump_seed,
    ]];
    invoke_spl_transfer_checked(
        escrow_token_info,
        mint_info,
        bettor_token_info,
        market_info,
        token_program_info,
        payout,
        market.decimals,
        signer_seeds,
    )?;

    {
        let mut p_data = position_info.try_borrow_mut_data()?;
        p_data[P_OFF_CLAIMED] = 1;
        write_u64(&mut p_data, P_OFF_CLAIMED_AMOUNT, payout);
    }
    {
        let mut m_data = market_info.try_borrow_mut_data()?;
        let claim_count = read_u64(&m_data, M_OFF_CLAIM_COUNT)
            .checked_add(1)
            .ok_or(ProgramError::ArithmeticOverflow)?;
        write_u64(&mut m_data, M_OFF_CLAIMED_RAW, new_claimed_raw);
        write_u64(&mut m_data, M_OFF_CLAIM_COUNT, claim_count);
    }

    msg!(
        "BGM2 claim id={} outcome={} payout={}",
        market.market_id,
        market.outcome,
        payout
    );
    Ok(())
}
