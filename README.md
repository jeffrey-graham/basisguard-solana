# BasisGuard v2 — Solana-Native JitoSOL + Pacifica Perps Carry, Custodial SPL Vault & Funding-Regime Prediction Market

[![CI](https://github.com/jeffrey-graham/basisguard-solana/actions/workflows/ci.yml/badge.svg)](https://github.com/jeffrey-graham/basisguard-solana/actions/workflows/ci.yml)
[![Live Control Plane](https://img.shields.io/badge/Live%20Demo-GitHub%20Pages-0ea5e9)](https://jeffrey-graham.github.io/basisguard-solana/)
[![Solana Devnet v2 SBFv3](https://img.shields.io/badge/Solana%20Devnet%20v2-BV6FU9U5...NMQz-9945FF)](https://explorer.solana.com/address/BV6FU9U56yQ8EpUgiKKoF58FnVcJmampqyFSefBdNMQz?cluster=devnet)
[![Rust v2 SBFv3](https://img.shields.io/badge/v2%20SBFv3-129.8%20KiB%20%7C%2023%2F23%20Tests%20%7C%2020%2F20%20Devnet-22c55e)](./programs/basisguard-guardian/)
[![License: MIT](https://img.shields.io/badge/License-MIT-22c55e.svg)](./LICENSE)

**Built for:** [Solana Foundation Perps & Prediction Markets Sprint](https://hackathons.solana.com/hackathons/perps-and-prediction-markets) (`$50,000` USDC Main Track, `2026-12-01T13:30Z` → `2026-12-08T21:00Z`)  
**Capital Discipline:** **Stage-1 365-Day Walk-Forward PASSED** (`>= $2,000` floor, honest `$50,000` depth-adjusted scaling) · **Stage-2 24-Hour Live Mainnet Dual-WS Shadow Soak #3 PASSED (`7/7` checks, `0` errors)** · **Live Mainnet Capital Spend: `$0.00`** (`DRY_RUN_ONLY = true` strictly enforced until explicit Stage-3 operator approval).

---

## What's New in the Dec 1–8 Solana Sprint (v1 → v2)

For judges evaluating what was built during the sprint window on top of our pre-sprint v1 solvency oracle and `BGG1` prototype:

1. **BasisGuard v2 Hardened SBFv3 On-Chain Program (`129.8 KiB (132,880 B)` thin-LTO ELF, `23/23` locked Rust tests, `0` warnings):**
   - Upgraded from a single `BGG1` (`256B`) guardian to a **5-PDA, 21-instruction (`0x00..=0x23`), 34-error-code (`6000..=6033`)** zero-dependency `solana-program = "=2.3.0"` suite (`programs/basisguard-guardian/src/{lib.rs,guardian.rs,vault.rs,market.rs}`):
     * `GuardianState` (`BGG2`, `320B`): **Zero-copy raw-slice `Sysvar1nstructions` parser** (0 heap allocations, immune to 32 KiB bump-heap OOM), wired `RegimeCheckpoint` binding (staleness `6022`, prob floor `6023`, venue coverage `6024`, worst-of spread/basis), explicit `OPEN (0)` vs pause-safe `REDUCE_ONLY (1)` emergency unwind, **0s-timelock `0x07 RevokeOperator`**, and **2-step timelocked `TransferAdmin` (`0x08..=0x0A`)** preserving immutable `pda_seed_key[288..320]`.
     * `BasisGuardVault` (`BGV2`, `224B`) + `VaultReceipt` (`BGR2`, `80B`): Custodial SPL `TransferChecked` vault using an internal `managed_liquid_raw` ledger, ERC-4626 virtual offsets (`VIRTUAL_SHARES = 1_000`, `VIRTUAL_ASSETS = 1`), **anti-JIT linear yield vesting (`yield_vesting_secs`)**, shared `validate_open_gate` on `0x12 VaultAllocate`, and pause-safe admin **`0x15 VaultRealizeLoss`** bad-debt write-down.
     * `BasisMarket` (`BGM2`, `224B`) + `MarketPosition` (`BGP2`, `96B`): On-chain pari-mutuel SPL funding-regime prediction market (`0x20..=0x23`) with admin-only `0x22 ResolveMarket` enforcing `YES => realized_carry_bps >= target_carry_bps` and `NO => realized_carry_bps < target_carry_bps`, plus pause-safe `0x23 ClaimPayout` and double-claim protection (`6031`).
2. **Independent Adversarial Audit Pre-Launch (All `3 HIGH + 3 MEDIUM` Patched & Locked):**
   - **HIGH-1:** Direct SPL donation share inflation → moved vault share math to internal `managed_liquid_raw` ledger + `1,000:1` ERC-4626 virtual offsets.
   - **HIGH-2:** Vault bad-debt deadlock under emergency pause → added pause-safe admin `0x15 VaultRealizeLoss` (preserving vesting deadline while clamping locked yield; `6033` bound).
   - **HIGH-3:** Full-LP exit stranding `allocated_raw` or unvested `locked_yield` → rejected with `Custom(6026)`.
   - **MEDIUM-1:** Discrete `0x13 VaultReturn` JIT sandwich MEV → asymmetric linear yield vesting (`yield_vesting_secs`, configurable up to `604,800s` / 7d on mainnet; Devnet CI demo uses `3s` for deterministic unlock proof).
   - **MEDIUM-2:** `0x22 ResolveMarket` operator spoof / carry mismatch → restricted strictly to `admin` (`6006`) and enforced `realized_carry_bps` vs `target_carry_bps` on-chain (`InvalidArgument`).
   - **MEDIUM-3:** Custodial vs user ATA delegate/close-authority checks → `strict_custodial` (`6025`) enforces zero delegate/close-auth on vault/escrow accounts without rejecting user ATAs; plus zero-copy `Sysvar1nstructions` parser & `0x07` pending-admin cleanup.
3. **24-Hour Shadow Soak #3 → v2 Dec 1 Depth & Control-Plane Integration (`7/7` PASS, `$0.00` Spend):**
   - Integrated our 24-hour Mainnet Dual-WS Shadow Soak #3 (completed Nov 30 21:24Z, `7/7` PASS) into v2's Dec 1 depth-adjusted `$50k` model, on-chain checkpoint pipeline, and live browser control plane (`86,400s`, `169,175` compressed NDJSON records, `4,320` live Jupiter `$10k` quotes at `1.2521 bps` 1-way, `20,192` conservative passive maker orders where `bbo_queue_depleted = 0` across all `16,540` fills — `100%` required real price cross-through or full level clearance — proving **100% Solana-native Pacifica beats cross-chain Hyperliquid by `+1.012 bps` live maker edge** (`+0.6413 bps` vs `-0.3710 bps`) with `100.00%` WS uptime (`1` planned 23h cycle vs `8` HL reconnects) and `23.75 MiB` final `RssAnon` (`+1.25 MiB` 24h drift)).
4. **Honest `$50,000` Depth-Adjusted Scaling & Same-Tier Vacuum Stress:**
   - Added live Dec 1 Jupiter JitoSOL/USDC depth curve (`$1k: 0.71 bps` → `$35k: 1.66 bps` → `$50k: 2.11 bps` → `$100k: 2.64 bps` 1-way; `$10k` Maker uses `1.10 bps` for its `70%` / `$7k` JitoSOL leg) and 24h `$50k` L2 sweep impact into `src/eval_carry.mjs`, deleted all 6 fake `asymptoteDeltaPer10k` extrapolation bonuses in the dashboard, and fixed `vacuumProtected` to compare strictly **same-tier `taker` vs `taker`**.
5. **Zero-Dependency Execution Adapter & Interactive Browser RPC Control Plane:**
   - Added [`src/execution_adapter.mjs`](./src/execution_adapter.mjs) (`DRY_RUN_ONLY = true`, all 21 v2 wire encoders, 5 PDA decoders, cross-checked byte-for-byte against [`scripts/deploy_and_verify_devnet.py`](./scripts/deploy_and_verify_devnet.py) `--dry-run-abi-check`).
   - Upgraded [`index.html`](./index.html) (zero external CDNs, strictly zero `.innerHTML`) with a **Live 13-Account Mainnet Solvency Refresh (`8+5` CORS batch)**, **Live Devnet PDA Explorer** (`SysvarC1ock` + `BGG2` + `BGV2` + `BGM2`), and **Walletless 8-Button `simulateTransaction` Simulator** covering Guardian, Vault (`0x05+0x12`), and Market (`0x23`) PDAs.

---

## System Architecture

```text
                       ┌─────────────────────────────────────────────────────┐
                       │    Solana Mainnet (Read-Only, $0.00 Live Spend)     │
                       │  13 Accounts Atomic Batch (slot_skew = 0)           │
                       │  Kamino · Jito · Pacifica PoR · Jup · Drift · Vel   │
                       └───────────────────────┬─────────────────────────────┘
                                               │
            ┌──────────────────────────────────┴──────────────────────────────────┐
            ▼                                                                     ▼
┌───────────────────────────────────────┐                     ┌───────────────────────────────────────┐
│  Off-Chain Causal Carry & Shadow Core │                     │  Zero-Dep Browser Control Plane       │
│  • src/basisguard_onchain_oracle.mjs  │                     │  • index.html (0 CDNs, 0 .innerHTML)  │
│  • src/stage1_jitosol_carry.ts (365d) │                     │  • Live 13-Acct Mainnet RPC Refresh   │
│  • src/stage2_carry_shadow.mjs (24h)  │                     │  • Live Devnet PDA Explorer           │
│  • src/execution_adapter.mjs (DRY_RUN)│                     │  • Walletless 6-Btn SVM Simulator     │
└──────────────────┬────────────────────┘                     └───────────────────┬───────────────────┘
                   │ Exact 21-Ix Binary ABI (`0x00..=0x23`, Rust/Py/JS verified)  │
                   ▼                                                              ▼
┌─────────────────────────────────────────────────────────────────────────────────────────────────────┐
│  BasisGuard v2 Solana SBFv3 Program (`129.8 KiB (132,880 B)` thin-LTO, `23/23` Locked Rust Tests)   │
│  ┌──────────────────────────────┐ ┌──────────────────────────────┐ ┌─────────────────────────────┐  │
│  │ GuardianState (BGG2, 320B)   │ │ BasisGuardVault (BGV2, 224B) │ │ BasisMarket (BGM2, 224B)    │  │
│  │ • Zero-copy Sysvar1nstruct   │ │ • VaultReceipt (BGR2, 80B)   │ │ • MarketPosition (BGP2,96B) │  │
│  │ • Durable-Nonce Reject 6003  │ │ • managed_liquid_raw ledger  │ │ • Pari-mutuel YES/NO SPL    │  │
│  │ • RegimeCheckpoint + 6022/23 │ │ • VIRTUAL_SHARES = 1,000     │ │ • Admin-only 0x22 w/ target │  │
│  │ • OPEN vs REDUCE_ONLY (0x06) │ │ • Anti-JIT linear vesting    │ │ • Pause-safe 0x23 Claim     │  │
│  │ • 0s 0x07 RevokeOp + 2-Step  │ │ • Pause-safe 0x15 Loss Write │ │ • Double-claim guard 6031   │  │
│  └──────────────────────────────┘ └──────────────────────────────┘ └─────────────────────────────┘  │
└─────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

---

## 1. Atomic Single-Slot Solana Mainnet Solvency & Venue Trap Audit

Our zero-dependency binary Solana RPC oracle ([`src/basisguard_onchain_oracle.mjs`](./src/basisguard_onchain_oracle.mjs), single `getMultipleAccounts` batch at **Dec 2 Slot `476659997`**, **`slot_skew_slots = 0`**, `0` decode errors) decodes raw mainnet bytes directly:

| Venue / Protocol | Atomic On-Chain Binary Proof (`getMultipleAccounts`, `slot_skew = 0`, Dec 2 `17:55Z`) | Status | Operational Verdict |
| :--- | :--- | :---: | :--- |
| **Kamino Main Market** (`USDC` / `SOL` / `JitoSOL`) | `8,624B` Anchor Reserve decoder + offset `4865` (`timestamp` vs `legacy_slot` post-Alpenglow scaling): `USDC` **`4.20%`** supply / `5.81%` borrow (`1.91 bps` live reconcile diff), `JitoSOL` `73%` liq LTV | **GREEN** | Live idle-cash hurdle & safe parking venue during negative funding |
| **Jito Stake Pool** (`Jito4AP...`) | `611B` SPL Stake Pool (`10.07M SOL`) + live `getRecentPerformanceSamples` (`340.05 ep/yr` → **`4.72%` APY**; `4.73%` at `340.69 ep/yr`) | **GREEN** | Zero-LVR long staking leg (`+5.46%` 365d mean APY) |
| **Pacifica Squads PoR** (`72R843X...` / `FvGqoz...`) | Raw `165B` SPL Token + lamports decode = **`$22.00M`** (**`0.0097%`** vs DefiLlama; `97.71%` cold Squads multisig; `loan_pool` `0.26%` util `GREEN`; live SOL-PERP `+10.95%` APR) | **GREEN** (`>= $2k`) | **100% Solana-native hero perp venue (`$0` bridge)**; beats cross-chain HL+Relay at `$2k`, `$10k`, and depth-adjusted `$50k` |
| **Jupiter Perps Custody** (`G18jKKX...`) | `2,000B` Custody decode (`minRateDbps = 7000` @ offset `932` = **`-6.132%` APR** short borrow floor) + `6 bps` open fee | **RED (TRAP)** | Structurally `-EV` (`-0.831%` APR / `-4.631%` vs Kamino over 365d) — **hard-blocked on-chain (`6012`)** |
| **Legacy Drift** (`8UJgxaiQ...` / `5zpq7Dv...`) | `PerpMarket[0]` frozen since **`2026-04-01T18:31:47Z`** (`244.97` days) & `State.exchangeStatus = 0xfe` | **RED (DEAD)** | Permanently frozen post-exploit — **hard-blocked on-chain (`6012`)** |
| **Velocity Exchange** (`vELoC1...`) | Post-exploit restricted deposits & illiquid (`$6.4k` 24h SOL vol `< $5M/d` floor) | **RED (PAUSED)** | **Hard-blocked on-chain (`6012`)** |

---

## 2. Live 24-Hour Stage-2 Mainnet Dual-WebSocket Shadow Soak #3 (`$0.00` Spend)

Captured continuously over **24 hours (`86,400s`)** on live Solana Mainnet + Pacifica + Hyperliquid WebSockets ([`data/stage2_shadow_24h_v2_20261130.json`](./data/stage2_shadow_24h_v2_20261130.json), **`7/7` PASS**, `0` errors, `0` crashes, `169,175` NDJSON records, `76.08 MiB` peak / `41.06 MiB` final / `23.75 MiB` `RssAnon` (`+1.25 MiB` drift from `22.50 MiB` warmup)):

| Live 24h Metric (`86,400s`, `20,192` Simulated Maker Orders) | Pacifica (Solana-Native Hero) | Hyperliquid (Cross-Chain Benchmark) | Jupiter Live JitoSOL/USDC Depth |
| :--- | :---: | :---: | :---: |
| **WebSocket Uptime & Stream Volume** | **`100.00%`** (`251,376` L2, `3,455/3,455` pongs, `1` planned 23h cycle) | `99.98%` (`159,412` L2, `8` reconnects) | **`4,320`** `$10k` quotes (`1.2521 bps` 1-way / `2.5042 bps` RT) |
| **Passive Maker Fill Rate & Median Latency** | **`83.05%`** (`8,448/10,172`) in `3.79s` | `80.76%` (`8,092/10,020`) in `3.73s` | **Dec 1 Live Curve (`data/jupiter_jitosol_depth_20261201.json`):** |
| **5s Post-Fill Adverse Selection (AS)** | **`0.9524 bps`** mean (`0.7051 bps` med) | `1.4343 bps` mean (`1.3245 bps` med) | `$1k`: `0.7087 bps` · `$10k`: `1.2618 bps` |
| **Est. Maker Edge Saved vs `$10k` Sweep** | **`+0.6413 bps`** (**`+1.0123 bps`** beat vs HL) | **`-0.3710 bps`** (honest negative edge) | `$35k` (`70%` of `$50k`): **`1.6637 bps`** |
| **Live `$50k` L2 Sweep Impact (Buy / Sell)** | **`1.7067 / 1.6830 bps`** (`32` vacuum trips) | `0.3257 / 0.3258 bps` (`4` vacuum trips) | `$50k`: `2.1147 bps` · `$100k`: `2.6438 bps` |

---

## 3. Hardened 365-Day Walk-Forward Stage-1 Benchmark (`8,772h`, `$10k` & Depth-Adjusted `$50k`)

Evaluated on [`data/carry_365d_aligned.json.gz`](./data/carry_365d_aligned.json.gz) (`2025-11-26` → `2026-11-27`) with explicit HL `$1.00` + live Relay.link bridge fees (`2.37 bps` IN / `3.10 bps` OUT), Pacifica `$1.00` withdrawal fees, real `sol_h`/`sol_l` wick liquidations, and `0` lookahead mismatches across a `2,000h` prefix-truncation causality audit:

| Strategy (`70/30` Split-Margin, `Sweep@10% <= 1.10x`) | 365d APR | Next-Bar Fill | Excess vs Real Kamino (`3.80%`) | Excess vs `4.09%` | Max DD | H1 Bear Excess | H2 Recovery Excess |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **JitoSOL + Pacifica EMA-336 Maker (`$10k`, Solana-Native Hero)** | **`+5.961%`** | `+5.829%` | **`+2.161%`** | **`+1.871%`** | **`0.325%`** | **`+0.761%`** | **`+3.595%`** |
| **JitoSOL + Pacifica EMA-336 Maker (`$50k`, Live Depth-Adjusted)** | **`+5.871%`** | — | **`+2.071%`** | **`+1.781%`** | **`0.325%`** | **`+0.741%`** | **`+3.432%`** |
| **JitoSOL + Pacifica EMA-336 Taker (`$50k`, Live `$50k` Sweep)** | **`+5.505%`** | — | **`+1.705%`** | **`+1.415%`** | **`0.325%`** | **`+0.430%`** | **`+3.011%`** |
| **HL EMA-336 Maker (`$10k`, Cross-Chain HL+Relay Benchmark)** | **`+5.550%`** | `+5.471%` | **`+1.750%`** | **`+1.460%`** | **`0.109%`** | **`+1.201%`** | **`+2.307%`** |
| **HL EMA-336 Maker (`$50k`, Cross-Chain Depth-Adjusted)** | **`+5.605%`** | — | **`+1.805%`** | **`+1.515%`** | **`0.102%`** | **`+1.238%`** | **`+2.382%`** |
| **Multi-Venue Router (`PAC+HL+KAM`) Maker (`$10k`)** | **`+6.013%`** | `+5.828%` | **`+2.213%`** | **`+1.923%`** | **`0.323%`** | **`+1.069%`** | **`+3.383%`** |
| **Multi-Venue Router (`PAC+HL+KAM`) Taker (`$10k`)** | **`+5.430%`** | — | **`+1.630%`** | **`+1.340%`** | **`0.323%`** | **`+0.579%`** | **`+2.703%`** |
| **Multi-Venue Router (`PAC+HL+KAM`) Maker / Taker (`$50k`, Depth-Adjusted)** | **`+6.019%`** / `+5.321%` | — | `+2.219%` / `+1.521%` | `+1.929%` / `+1.231%` | `0.323%` | — | — |
| **Always-Kamino Real 365d Baseline** | `+3.800%` | — | `0.000%` | `-0.290%` | `0.000%` | `0.000%` | `0.000%` |
| **Jupiter Perps Short-Borrow Trap** | **`-0.831%`** | — | `-4.631%` | `-4.921%` | `0.832%` | `-3.749%` | `-5.514%` |

- **Honest `$50,000` Depth Adjustment (Zero Extrapolation Bonuses):** At `$50,000` (`$35,000` spot JitoSOL leg), using the real Dec 1 Jupiter `$35k` quote (`1.6637 bps` 1-way vs `1.10 bps` at `$10k`) and 24h Soak #3 `$50k` L2 sweep impact (`+0.8427 bps` incremental maker / `+1.6949 bps` full taker on Pacifica) honestly brings Pacifica from `+5.961%` (`$10k`) to **`+5.871%` Maker** / **`+5.505%` Taker**, still comfortably beating cross-chain Hyperliquid (`+5.605%` Maker / `+5.134%` Taker) and Kamino (`+3.800%`) across both halves.
- **Same-Tier Taker-vs-Taker Vacuum Audit:** Comparing `enableCircuitBreaker: true` vs `false` strictly on identical `executionTier: 'taker'` during the `2026-02-02` `1,034.41 bps` Pacifica ask-book vacuum saves **`$766.19` (`766.2 bps`)** and cuts MaxDD from `8.0604%` → `3.8412%`.
- **Monotonic 7-Day Probability Calibration (Perps × Prediction Markets):** `MULTI BSS = +0.3429` (`LL = 0.4593`), `PAC BSS = +0.2691`, `HL BSS = +0.2291` (`bins_monotonic = true` on all three venues over `N = 8,604` OOS hours).

---

## 4. On-Chain Solana SBFv3 Program (`programs/basisguard-guardian/`) & Live Devnet Proofs

- **BasisGuard v2 (LIVE & Verified on Solana Devnet — `20/20` On-Chain SVM Proofs Passing, `$0.00` Mainnet Spend):**
  - **Program ID:** [`BV6FU9U56yQ8EpUgiKKoF58FnVcJmampqyFSefBdNMQz`](https://explorer.solana.com/address/BV6FU9U56yQ8EpUgiKKoF58FnVcJmampqyFSefBdNMQz?cluster=devnet) (`129.8 KiB (132,880 B)` SBFv3 thin-LTO ELF, on-chain SHA-256 `e3768963...e7baed` exact byte-match, `23/23` locked Rust tests, `0` warnings, [Deploy TX `35LGrLEw...bVnus`](https://explorer.solana.com/tx/35LGrLEwQ8DMYbGNqDPfSxRf7fnhXW4npjT8cp2K1KBNTPGT4DpDFjFNLMt4Xyb77B5B4mQPLEy4hTbzmWRbVnus?cluster=devnet), Slot `528735031`)
  - **Guardian PDA (`BGG2`, 320B, bump `255`):** [`rHTxhweo5VWPz2NzrXKYfswfXz1zvVY7QN8oRiJ4bh1`](https://explorer.solana.com/address/rHTxhweo5VWPz2NzrXKYfswfXz1zvVY7QN8oRiJ4bh1?cluster=devnet) ([Init `0x00` TX](https://explorer.solana.com/tx/3hGdxSkVWMixbdJujt3nBzkYPL1dp5Kyqip5eypmMr42Ze2LGUMkSvsaXujPS9hHyztinAVMLsrPqovHrUPhTjaR?cluster=devnet) · [Checkpoint `0x05` TX](https://explorer.solana.com/tx/3BFeqrA6djWUcqR1QNRbG4HB8e6ZcH5zK8Yrzs3HNWnoAK3Mip35a4YNpYdYR5nezar9iFdMi1TGa6HMajrwf9kv?cluster=devnet) · [Validate `0x06` TX](https://explorer.solana.com/tx/t1YrsZ5W3c8TDoCXkjTwbWKTFYop5zgPKRJxX27D7q9j3kFcmwX53nXTpcUZGEBBK5c6EJnq3BtEUXqFAdktALD?cluster=devnet))
  - **Custodial SPL Vault PDA (`BGV2`, 224B, bump `255`):** [`75wwXYSCtparXQ2fXdm5UVhJCfEQgVbNxYjJn3vqckTZ`](https://explorer.solana.com/address/75wwXYSCtparXQ2fXdm5UVhJCfEQgVbNxYjJn3vqckTZ?cluster=devnet) (`BGR2` Receipt [`9qsENTyc...exvSd`](https://explorer.solana.com/address/9qsENTycc8gobRyqFC6iyw26sizHT3cuqkqSVWexvSd?cluster=devnet) · SPL Mint [`J7DEmUES...QRJi`](https://explorer.solana.com/address/J7DEmUESXKy11LQ8t4UvWdgVWoNSpYDV3WrEUj6AQRJi?cluster=devnet) — [Init+Deposit TX](https://explorer.solana.com/tx/5yYwjYfgewtRBk7GZ1xqUyM467x7WDx4wvuWPpUY62BG3MB4PSsFCaAMwpqHDxgtkF6qrwDV4ND75xrKdkpUCNjF?cluster=devnet) · [Allocate TX](https://explorer.solana.com/tx/3aBxuZg4Aye6gMR8qqNebiWj7N23sNWfA3uPWYCa8LNQe3FwPu2XEPMdCW23e6zU3c8Fp3CrSbvTWBTZn9vNrogg?cluster=devnet) · [Return(+Yield) TX](https://explorer.solana.com/tx/5k5kpgytjHU4NfxwpnQSyW2JfWbryUhMmDXtkY8skcVrwWDxdjnFMTLwxuizsJRU2uSKiDPC4LrjSsSwXmdnAwfT?cluster=devnet) · [Post-Vesting Withdraw TX](https://explorer.solana.com/tx/2rtyiv9g3XoZdbgj8vzMwrHfPKyGDdn6Ybe4yZLs4HiCaja1JswaVzLfLY2hn7ee7G8qcaJjUon2GWhuJBTfRF8a?cluster=devnet) · Devnet `yield_vesting_secs = 3` for deterministic CI unlock vs up to `7d` mainnet)
  - **Funding-Regime Binary Prediction Market PDA (`BGM2`, 224B, bump `255`):** [`8gVGgaBSXdMvj3SbbziWxyQ1pb12Qy5EMQY8J19Njy3w`](https://explorer.solana.com/address/8gVGgaBSXdMvj3SbbziWxyQ1pb12Qy5EMQY8J19Njy3w?cluster=devnet) (`BGP2` Position [`7sc6D99e...t1MV`](https://explorer.solana.com/address/7sc6D99esdwep3ML16qEQntvoaQCTMXNeBy2Rpvet1MV?cluster=devnet) — [Create+Bets TX](https://explorer.solana.com/tx/4mfjmw9io6icAZp9V9PUWihFqcABPTafDwxU4YR1NTD9hpBAsM9vtQmfRwmTZz9dNhDFMFV389nYJxfgCguQi9i4?cluster=devnet) · [Resolve+Claim TX](https://explorer.solana.com/tx/3R1Ld5dFP2emqksPZakGpeQyERxNydpK7LXrgnmvnQzz4MMtUgTXZTMyFtfy7syuDVYp4bw7nmbL8TYfn35ewb17?cluster=devnet) · Double-Claim `Custom 6031` verified!)
  - **Live Durable Nonce Account:** [`5suDy8doZzyvFfCmmicYEZ2adQwqtMBVhqx32A1WpNb`](https://explorer.solana.com/address/5suDy8doZzyvFfCmmicYEZ2adQwqtMBVhqx32A1WpNb?cluster=devnet) — all `20/20` live Devnet SVM proofs recorded in [`data/devnet_verification.json`](./data/devnet_verification.json). Any external judge with **zero local keypairs** can verify on-chain ELF SHA-256, live `BGG2`/`BGV2`/`BGM2` PDA state, and `12/12` walletless live Devnet SVM proofs at `$0` SOL (without mutating tracked files) via: `python3 scripts/deploy_and_verify_devnet.py --verify-readonly --program-id BV6FU9U56yQ8EpUgiKKoF58FnVcJmampqyFSefBdNMQz`.
  - **Honest Trust Model (`$0.00` Mainnet Spend):** Devnet uses a single admin/operator authority keypair for `0x05` checkpoints and `0x22` market resolution; Stage-3 production upgrades admin to a Squads v4 multisig + decentralized Pyth/Switchboard funding oracle feeds.
- **BasisGuard v1 (Pre-Sprint Baseline, Preserved Untouched on Devnet):** [`CWnx1ACuHfwA1QEtxpgdrMrWsXfCy3eF6Nx4HshCHvq`](https://explorer.solana.com/address/CWnx1ACuHfwA1QEtxpgdrMrWsXfCy3eF6Nx4HshCHvq?cluster=devnet) (`BGG1` PDA `7bmBBsN4uxfRkzZWQXJKgrMHwVuUxPtgPPpd4WGFrN3r`, `65.5 KiB` ELF).

---

## 5. Exact Reproduction Commands (`$0.00` Spend)

```bash
# 1. Run full zero-dependency Node 22 verification suite (oracle, carry, 24h shadow, v2 adapter, Python-JS ABI parity, dashboard, README)
npm test

# 2. Verify all 21 v2 instructions, 5 PDAs, 5 binary decoders & 20 proof specs offline ($0 SOL)
python3 scripts/deploy_and_verify_devnet.py --dry-run-abi-check

# 3. Run BasisGuard v2 locked native Rust security test suite (23/23 tests)
CARGO_BUILD_JOBS=1 cargo test --locked --manifest-path programs/basisguard-guardian/Cargo.toml

# 4. Replay 365-day 8,772h Stage-1 walk-forward benchmark (+ $50k depth-adjusted bucket)
npm run eval:carry

# 5. Rebuild self-contained BasisGuard v2 browser control plane & assert byte determinism
npm run build:dashboard && git diff --exit-code index.html

# 6. Capture fresh atomic single-slot Solana Mainnet binary solvency snapshot ($0 spend)
npm run oracle

# 7. Run zero-spend live dual-WebSocket Stage-2 shadow soak (Pacifica + Hyperliquid + Jupiter)
npm run record:shadow

# 8. Build v2 SBFv3 thin-LTO ELF & deploy + execute all 20 live Devnet SVM proofs (leaves v1 CWnx1... untouched)
cargo-build-sbf --manifest-path programs/basisguard-guardian/Cargo.toml --sbf-out-dir artifacts/deploy -- --locked
python3 scripts/deploy_and_verify_devnet.py --so-path artifacts/deploy/basisguard_guardian.so
```
