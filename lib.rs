use anchor_lang::prelude::*;

declare_id!("7TMfKWSr4RFSPLvFzcWvsqBeEUXM8yu76dxaj2qY1EXy"); // Devnet Program ID

#[program]
pub mod solbombs {
    use super::*;

    // Creates a PDA game account and transfers the user's wager into the treasury PDA.
    pub fn start_solo(ctx: Context<StartSolo>, game_nonce: u8, wager_lamports: u64, bombs: u8) -> Result<()> {
        require!(wager_lamports >= MIN_WAGER_LAMPORTS, SolbombsError::WagerTooSmall);
        require!(bombs >= 1 && bombs <= 24, SolbombsError::InvalidBombCount);

        // Transfer wager from user to TREASURY PDA (no escrow on game account)
        let ix = anchor_lang::solana_program::system_instruction::transfer(
            &ctx.accounts.payer.key(),
            &ctx.accounts.treasury.key(),
            wager_lamports,
        );
        anchor_lang::solana_program::program::invoke(
            &ix,
            &[
                ctx.accounts.payer.to_account_info(),
                ctx.accounts.treasury.to_account_info(),
                ctx.accounts.system_program.to_account_info(),
            ],
        )?;

        // Initialize state
        let game = &mut ctx.accounts.game;
        game.bump = ctx.bumps.game;
        game.authority = ctx.accounts.payer.key();
        game.game_nonce = game_nonce;
        game.wager_lamports = wager_lamports;
        game.bombs = bombs;
        game.safe_revealed = 0;
        game.resolved = false;
        Ok(())
    }

    // Increments safe_revealed counter when player reveals a safe tile
    pub fn reveal_safe(ctx: Context<RevealSafe>) -> Result<()> {
        require!(!ctx.accounts.game.resolved, SolbombsError::AlreadyResolved);
        require_keys_eq!(ctx.accounts.game.authority, ctx.accounts.payer.key(), SolbombsError::BadAuthority);

        let game = &mut ctx.accounts.game;
        let max_safe = 25 - game.bombs;
        require!(game.safe_revealed < max_safe, SolbombsError::TooManySafeRevealed);
        
        game.safe_revealed = game.safe_revealed.checked_add(1).ok_or(SolbombsError::MathOverflow)?;
        Ok(())
    }

    // Cash out with validated multiplier and treasury payout
    pub fn cash_out(ctx: Context<CashOut>) -> Result<()> {
        require!(!ctx.accounts.game.resolved, SolbombsError::AlreadyResolved);
        require_keys_eq!(ctx.accounts.game.authority, ctx.accounts.payer.key(), SolbombsError::BadAuthority);
        require!(ctx.accounts.game.safe_revealed > 0, SolbombsError::NoSafeRevealed);

        let multiplier_bps = calculate_multiplier_bps(ctx.accounts.game.safe_revealed, ctx.accounts.game.bombs)?;

        let payout: u64;
        if multiplier_bps == 10_000 {
            payout = ctx.accounts.game.wager_lamports;
        } else {
            payout = (ctx.accounts.game.wager_lamports as u128)
                .checked_mul(multiplier_bps as u128).ok_or(SolbombsError::MathOverflow)?
                .checked_div(10_000).ok_or(SolbombsError::MathOverflow)? as u64;
        }

        // Ensure treasury has enough balance
        require!(ctx.accounts.treasury.lamports() >= payout, SolbombsError::InsufficientTreasury);

        // Transfer payout from treasury -> payer (treasury is PDA signer)
        let treasury_bump = ctx.bumps.treasury;
        let signer_seeds: &[&[u8]] = &[b"treasury", &[treasury_bump]];
        let ix = anchor_lang::solana_program::system_instruction::transfer(
            &ctx.accounts.treasury.key(),
            &ctx.accounts.payer.key(),
            payout,
        );
        anchor_lang::solana_program::program::invoke_signed(
            &ix,
            &[
                ctx.accounts.treasury.to_account_info(),
                ctx.accounts.payer.to_account_info(),
                ctx.accounts.system_program.to_account_info(),
            ],
            &[signer_seeds],
        )?;

        // Mark resolved; close = payer returns only rent (no wager held on game)
        let game = &mut ctx.accounts.game;
        game.resolved = true;
        Ok(())
    }

    // Resolve loss - wager already in treasury; just resolve and close
    pub fn resolve_loss(ctx: Context<ResolveLoss>) -> Result<()> {
        require!(!ctx.accounts.game.resolved, SolbombsError::AlreadyResolved);
        require_keys_eq!(ctx.accounts.game.authority, ctx.accounts.payer.key(), SolbombsError::BadAuthority);

        // Mark resolved; close = treasury (house keeps rent)
        let game = &mut ctx.accounts.game;
        game.resolved = true;
        Ok(())
    }
}

// Calculate multiplier in basis points (10000 = 1.0x) based on safe tiles revealed and bomb count
fn calculate_multiplier_bps(safe_revealed: u8, bombs: u8) -> Result<u16> {
    if safe_revealed == 0 {
        return Ok(10_000); // 1.0x
    }

    let total_tiles = 25u32;
    let house_edge_bps = 9900u32; // 0.99 = 99%
    
    // Calculate probability using fixed-point arithmetic (scale by 1_000_000)
    let scale = 1_000_000u64;
    let mut chance = scale; // Start with 1.0

    for i in 0..safe_revealed {
        let remaining_tiles = total_tiles - (i as u32);
        let remaining_safe = (total_tiles - bombs as u32) - (i as u32);
        
        if remaining_tiles == 0 || remaining_safe == 0 {
            return Ok(10_000); // 1.0x fallback
        }

        chance = chance
            .checked_mul(remaining_safe as u64).ok_or(SolbombsError::MathOverflow)?
            / remaining_tiles as u64;
    }

    if chance == 0 {
        return Ok(65535); // Max multiplier
    }

    // Expected payout (bps) = (house_edge_bps) / (chance_fp / scale)
    // => multiplier_bps = floor(house_edge_bps * scale / chance_fp)
    let numerator: u128 = (house_edge_bps as u128)
        .checked_mul(scale as u128).ok_or(SolbombsError::MathOverflow)?;
    let divisor: u128 = chance as u128;
    if divisor == 0 {
        return Ok(65_535);
    }
    let calc: u128 = numerator / divisor;
    let mut multiplier_bps: u32 = u32::try_from(calc).unwrap_or(u32::MAX);
    if multiplier_bps > 65_535 { multiplier_bps = 65_535; }
    if multiplier_bps < 10_000 { multiplier_bps = 10_000; }
    Ok(multiplier_bps as u16)
}

#[derive(Accounts)]
#[instruction(game_nonce: u8)]
pub struct StartSolo<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,

    #[account(
        init,
        payer = payer,
        space = 8 + GameState::SIZE,
        seeds = [b"solo", payer.key().as_ref(), &[game_nonce]],
        bump
    )]
    pub game: Account<'info, GameState>,

    #[account(
        mut,
        seeds = [b"treasury"],
        bump
    )]
    /// CHECK: Treasury PDA for storing house funds
    pub treasury: AccountInfo<'info>,

    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct RevealSafe<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,

    #[account(
        mut,
        seeds = [b"solo", payer.key().as_ref(), &[game.game_nonce]],
        bump = game.bump,
    )]
    pub game: Account<'info, GameState>,
}

#[derive(Accounts)]
pub struct CashOut<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,

    #[account(
        mut,
        seeds = [b"solo", payer.key().as_ref(), &[game.game_nonce]],
        bump = game.bump,
        close = payer
    )]
    pub game: Account<'info, GameState>,

    #[account(
        mut,
        seeds = [b"treasury"],
        bump
    )]
    /// CHECK: Treasury PDA for storing house funds
    pub treasury: AccountInfo<'info>,

    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct ResolveLoss<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,

    #[account(
        mut,
        seeds = [b"solo", payer.key().as_ref(), &[game.game_nonce]],
        bump = game.bump,
        close = treasury
    )]
    pub game: Account<'info, GameState>,

    #[account(
        mut,
        seeds = [b"treasury"],
        bump
    )]
    /// CHECK: Treasury PDA for storing house funds
    pub treasury: AccountInfo<'info>,

    pub system_program: Program<'info, System>,
}

#[account]
pub struct GameState {
    pub bump: u8,
    pub authority: Pubkey,
    pub game_nonce: u8,
    pub wager_lamports: u64,
    pub bombs: u8,
    pub safe_revealed: u8,
    pub resolved: bool,
}

impl GameState {
    pub const SIZE: usize = 1 + 32 + 1 + 8 + 1 + 1 + 1; // 45 bytes
}

#[error_code]
pub enum SolbombsError {
    #[msg("Wager below minimum.")]
    WagerTooSmall,
    #[msg("Game already resolved.")]
    AlreadyResolved,
    #[msg("Bad authority.")]
    BadAuthority,
    #[msg("Math overflow.")]
    MathOverflow,
    #[msg("Invalid bomb count (must be 1-24).")]
    InvalidBombCount,
    #[msg("Too many safe tiles revealed.")]
    TooManySafeRevealed,
    #[msg("No safe tiles revealed yet.")]
    NoSafeRevealed,
    #[msg("Multiplier too high for revealed tiles.")]
    MultiplierTooHigh,
    #[msg("Treasury has insufficient funds for payout.")]
    InsufficientTreasury,
}

const MIN_WAGER_LAMPORTS: u64 = 10_000; // 0.00001 SOL
