# BasisGuard — Solana Perps Solvency Oracle, Regime-Gated JitoSOL Carry & On-Chain SBFv3 Guardian

[![CI](https://github.com/jeffrey-graham/basisguard-solana/actions/workflows/ci.yml/badge.svg)](https://github.com/jeffrey-graham/basisguard-solana/actions/workflows/ci.yml)
[![Live Control Plane](https://img.shields.io/badge/Live%20Demo-GitHub%20Pages-0ea5e9)](https://jeffrey-graham.github.io/basisguard-solana/)
[![Solana Devnet SBFv3](https://img.shields.io/badge/Solana%20Devnet-CWnx1ACu...hCHvq-9945FF)](https://explorer.solana.com/address/CWnx1ACuHfwA1QEtxpgdrMrWsXfCy3eF6Nx4HshCHvq?cluster=devnet)
[![License: MIT](https://img.shields.io/badge/License-MIT-22c55e.svg)](./LICENSE)

**Built for:** [Solana Foundation `$100,000` Perps & Prediction Markets Sprint](https://hackathons.solana.com/hackathons/perps-and-prediction-markets) (`2026-12-01T13:30Z` → `2026-12-08T21:00Z`)  
**Capital Discipline:** **Stage-1 365-Day Walk-Forward PASSED** (`>= $2,000` minimum viable account size) · **Stage-2 1-Hour Live Mainnet Dual-WS Shadow Soak PASSED** (`0` errors, `73.83 MiB` peak RSS) · **Live Mainnet Funds Risked Today: `$0.00`** (strictly gated pending 24-hour unattended shadow soak + explicit Stage-3 operator sign-off).

---

## 1. Atomic Single-Slot Solana Mainnet Solvency & Venue Trap Audit

Most Solana "delta-neutral yield" demos assume unified JitoSOL margin on frozen or structurally negative-EV venues while ignoring flat withdrawal/bridge fees, Kamino borrow-rate liquidations, and ask-book liquidity vacuums. Our zero-dependency binary Solana RPC oracle ([`src/basisguard_onchain_oracle.mjs`](./src/basisguard_onchain_oracle.mjs), single `getMultipleAccounts` batch with **`slot_skew_slots = 0`**, `0` decode errors) decodes raw mainnet bytes directly:

| Venue / Protocol | Atomic On-Chain Binary Proof (`getMultipleAccounts`, `slot_skew = 0`) | Status | Operational Verdict |
| :--- | :--- | :---: | :--- |
| **Kamino Main Market** (`USDC` / `SOL` / `JitoSOL`) | `8,624B` Anchor Reserve decoder + offset `4865` (`timestamp` vs `legacy_slot` post-Alpenglow scaling) reconciled to **`0.00–0.02 bps`** (`USDC` `4.07%` supply / `5.73%` borrow, `JitoSOL` `73%` liq LTV) | **GREEN** | Live idle-cash hurdle & safe parking venue during negative funding |
| **Jito Stake Pool** (`Jito4AP...`) | `611B` SPL Stake Pool (`10.08M SOL`) + live `getRecentPerformanceSamples` (`340.69 ep/yr` → **`4.75%` APY**) | **GREEN** | Zero-LVR long staking leg (`+5.46%` 365d mean APY) |
| **Pacifica Squads PoR** (`72R843X...` / `FvGqoz...`) | Raw `165B` SPL Token + lamports decode = **`$22.56M`** (`0.0253%` vs DefiLlama; `95.3%` cold Squads multisig; fail-closed `loan_pool` check) | **GREEN** (`>= $2k`) | Only liquid Solana CLOB perp DEX today; **`$1.00` flat USDC withdraw fee** makes `< $2,000` accounts fail; **beats cross-chain HL+Relay at `$2k` and `$10k`** |
| **Jupiter Perps Custody** (`G18jKKX...`) | `2,000B` Custody decode (`minRateDbps = 7000` @ offset `932` = **`-6.132%` APR** short borrow floor) + `6 bps` open fee | **RED (TRAP)** | Structurally `-EV` (`-0.831%` APR / `-4.630%` vs Kamino over 365d) — **hard-blocked on-chain** |
| **Legacy Drift** (`8UJgxaiQ...` / `5zpq7Dv...`) | `PerpMarket[0]` frozen since **`2026-04-01T18:31:47Z`** (`239.8` days) & `State.exchangeStatus = 0xfe` | **RED (DEAD)** | Permanently frozen post-exploit — **hard-blocked on-chain** |
| **Velocity Exchange** (`vELoC1...`) | Post-exploit restricted deposits & illiquid (`< $5M/d`) / fail-closed when stats API offline | **RED (PAUSED)** | Hard-blocked on-chain |

---

## 2. Live 1-Hour Stage-2 Mainnet Dual-WebSocket Shadow Verification (`$0.00` Spend)

Captured on live Solana Mainnet + Pacifica + Hyperliquid streams ([`data/stage2_shadow_1h_20261127.json`](./data/stage2_shadow_1h_20261127.json), `soak_pass: true`):

| Live Metric (`3,600s`, `0` Errors, `0` Reconnects, `73.83 MiB` Peak RSS) | Pacifica (`wss://ws.pacifica.fi/ws`) | Hyperliquid (`wss://api.hyperliquid.xyz/ws`) | Jupiter `$10k` `USDC <-> JitoSOL` |
| :--- | :---: | :---: | :---: |
| **Stream Liveness & Heartbeats** | `13,741` L2 updates, `1,200` price frames, `143/143` pongs | `293` L2 books, `3,491` ctx frames, `143/143` pongs | `180` live quotes (every `20s`) |
| **Passive Maker Fill Rate & Median Latency** | **`95.99%`** (`599/624`) in **`2.00s`** median | **`69.23%`** (`81/117`) in `12.43s` median | — |
| **5s Adverse Selection / Execution Cost** | **`+1.27 bps`** 5s AS (`+0.22 bps` saved vs `$10k` sweep) | `+7.32 bps` 5s AS | **`2.2556 bps`** mean RT (`1.13 bps` 1-way) |
| **Live Funding Rate (Annualized)** | **`+10.95%` APR** | **`-4.39%` APR** | **Live `15.34%` PAC−HL divergence!** |
| **Live Vacuum Circuit-Breaker Trips (`> 25 bps` `|basis|`)** | **`1` LIVE TRIP (`25.90 bps` peak `|basis|`)** | `0` trips (`15.10 bps` max) | — |

---

## 3. Hardened 365-Day Walk-Forward Stage-1 Benchmark (`8,772h`, `100%` OHLCV Wicks)

Evaluated on [`data/carry_365d_aligned.json.gz`](./data/carry_365d_aligned.json.gz) (`2025-11-26` → `2026-11-27`) with explicit HL `$1.00` + live Relay.link bridge fees (`2.37 bps` IN / `3.10 bps` OUT), Pacifica `$1.00` withdrawal fees, real `sol_h`/`sol_l` wick liquidations, and `0` lookahead mismatches across a `2,000h` prefix-truncation causality audit:

| Strategy (`$10,000`, `70/30` Split-Margin, `Sweep@10%`) | 365d APR | Next-Bar Fill | Excess vs Real Kamino (`3.80%`) | Excess vs `4.09%` | Max DD | H1 Bear Excess | H2 Recovery Excess |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **Always-Kamino Real 365d Baseline** | `+3.800%` | — | `0.000%` | `-0.290%` | `0.000%` | `0.000%` | `0.000%` |
| **Jupiter Perps Short-Borrow Trap** | **`-0.831%`** | — | `-4.630%` | `-4.921%` | `0.832%` | `-3.749%` | `-5.514%` |
| **HL `70/30` `Econ-EMA-336h` Maker (Explicit Relay/$1)** | **`+5.616%`** | `+5.511%` | **`+1.816%`** | **`+1.526%`** | **`0.106%`** | **`+1.305%`** | **`+2.335%`** |
| **Pacifica `70/30` `Econ-EMA-336h` Maker (Solana-Native)** | **`+5.872%`** | `+5.846%` | **`+2.072%`** | **`+1.782%`** | **`0.321%`** | **`+0.690%`** | **`+3.488%`** |
| **Multi-Venue Router (`PAC + HL + KAM`) Maker** | **`+5.899%`** | `+5.778%` | **`+2.099%`** | **`+1.809%`** | **`0.324%`** | **`+0.944%`** | **`+3.281%`** |
| **Multi-Venue Router (`PAC + HL + KAM`) Taker** | **`+5.316%`** | — | **`+1.516%`** | **`+1.226%`** | **`0.324%`** | **`+0.455%`** | **`+2.599%`** |

- **Honest Minimum Viable Account Size (`>= $2,000`):** Below `$2,000` (`$200`, `$500`, `$1,900`), flat `$1.00` withdrawal and Relay bridge drags cause both venues to underperform idle Kamino USDC, so BasisGuard automatically gates sub-`$2,000` capital `100%` to Kamino (`+3.800%`, `0.00%` DD).
- **Monotonic 7-Day Probability Calibration (Perps × Prediction Markets):** `MULTI BSS = +0.3483` (`LL = 0.4569`), `PAC BSS = +0.2703`, `HL BSS = +0.2351` (`bins_monotonic = true` on all three venues over `N = 8,604` OOS hours).

---

## 4. Hardened On-Chain Solana SBFv3 Policy Guardian (`programs/basisguard-guardian/`)

Zero-heap fixed-layout (`256B` `BGG1` account) Solana SBF program with **9/9 native Rust security unit tests passing**, enforcing:
1. **Canonical PDA Initialization (`0x00`):** CPI creation of `["basisguard-guardian-v1", admin]` with pre-funded dust-griefing defense (`Transfer + Allocate + Assign`), eliminating first-writer-wins hijacking.
2. **Unbypassable Durable-Nonce Rejection (`ERR_DURABLE_NONCE_FORBIDDEN = 6003`):** Countermeasure against the April 2026 Drift Security Council durable-nonce exploit — validates `sysvar::instructions::ID` & `sysvar::ID` owner, scans every transaction instruction `0..num_ix`, and rejects any `SystemInstruction::AdvanceNonceAccount` (`4u32 LE`) alongside strict fail-closed `Clock::get()?` (`now <= valid_until_ts <= now + 300`).
3. **2-Step Timelocked Governance (`0x01`/`0x02`/`0x03`) & Freeze-Only `EmergencyPause` (`0x04`):** `>= 24h` (`48h` default) timelock bounded by immutable constitutional caps (`min_account_usd >= $2,000`, `max_spread_bps <= 50`, toxic venues permanently immutable); `EmergencyPause` strictly freezes and disarms any stale pending unpause flag.
4. **Regime Checkpoints (`0x05`) & Mandate Execution Gate (`0x06`):** Enforces `$2,000` sizing floor, `<= 15 bps` spread, `<= 25 bps` `|basis|`, `<= 1.10x` drift, `<= 3.50x` perp leverage, and toxic-venue hard-blocking (Legacy Drift, Velocity, Jupiter Perps).

### Live Verified Solana Devnet Deployment & SVM Security Proofs ([`data/devnet_verification.json`](./data/devnet_verification.json), `$0.00` Mainnet Spend)

- **Program ID (Upgradeable Loader v3):** [`CWnx1ACuHfwA1QEtxpgdrMrWsXfCy3eF6Nx4HshCHvq`](https://explorer.solana.com/address/CWnx1ACuHfwA1QEtxpgdrMrWsXfCy3eF6Nx4HshCHvq?cluster=devnet) (`67,104 B` ELF, SHA-256 `fa9c3ab7517435415b620e73a679f69e9470ea2969a3a2ded32fb7c63933ab79`, slot `526929711`)
- **ProgramData PDA:** [`5Xn2sieLCEYmvYHAn2ednq3qx6ipay3NdruVb2dYoTVs`](https://explorer.solana.com/address/5Xn2sieLCEYmvYHAn2ednq3qx6ipay3NdruVb2dYoTVs?cluster=devnet)
- **Canonical Guardian PDA (`BGG1`, bump `254`):** [`7bmBBsN4uxfRkzZWQXJKgrMHwVuUxPtgPPpd4WGFrN3r`](https://explorer.solana.com/address/7bmBBsN4uxfRkzZWQXJKgrMHwVuUxPtgPPpd4WGFrN3r?cluster=devnet)
- **Live Devnet Durable Nonce Account:** [`5suDy8doZzyvFfCmmicYEZ2adQwqtMBVhqx32A1WpNb`](https://explorer.solana.com/address/5suDy8doZzyvFfCmmicYEZ2adQwqtMBVhqx32A1WpNb?cluster=devnet)

| On-Chain Devnet Verification | Instruction / Attack Vector | Result / Explorer Proof | Compute Units |
| :--- | :--- | :--- | :---: |
| **Deploy SBFv3 Binary** | `DeployWithMaxDataLen` (`67,104 B`) | [Confirmed TX `2Qg8pBMK...hTUsY`](https://explorer.solana.com/tx/2Qg8pBMKTxHC5VTSFfphpz8mUAsXSsNt9cVpAJ8A5NfshyCn6es1P8MrJd6SEGoMMzY1RT2K5BFcnUx3CADhTUsY?cluster=devnet) | `2,970 CU` |
| **Canonical PDA Init** | `0x00 Initialize` (CPI `CreateAccount`) | [Confirmed TX `4PthmDxx...wikgb`](https://explorer.solana.com/tx/4PthmDxx6wioqzyoQqpXKo8bkmpV9L5SxKm5qoAFtsFvdh3AZCiFPFaxxqePWM58gfy6ZDZZ5bYbwCU7s13wikgb?cluster=devnet) | `9,071 CU` |
| **Regime Checkpoint** | `0x05 PublishRegimeCheckpoint` (`90.79%`, `2 bps`, `-5 bps`) | [Confirmed TX `3RpfWDwT...6k6e3`](https://explorer.solana.com/tx/3RpfWDwTc2MsNtLRJCVTnmf2RWhFT6XvCUkpD1ZdrUwDDbntmRwNSpBA9o1YpSpTvD78LUzwcbPDGF2Y4MG6k6e3?cluster=devnet) | `7,356 CU` |
| **Valid Execution Intent** | `0x06 ValidateExecutionIntent` (`$10,000` Pacifica) | [Confirmed TX `4AwjrGb4...xnFRd`](https://explorer.solana.com/tx/4AwjrGb4wy7EG3Y77NXenEJMfWG3TY3fR9DnYwhHdcR52ZksmpgHycqNJbEN2TmBQkDKHwB31x98HXGKVRhxnFRd?cluster=devnet) | `7,582 CU` |
| **Live Durable-Nonce Attack** | `ix[0]=AdvanceNonceAccount` (OK) + `ix[1]=ValidateIntent` | **REJECTED `Custom(6003)` (`0x1773`)** (`ERR_DURABLE_NONCE_FORBIDDEN`) | `2,833 CU` |
| **1,034 bps Vacuum Spread** | `spread_bps = 1034 > 15` | **REJECTED `Custom(6014)` (`0x177e`)** (`ERR_SPREAD_EXCEEDS_CAP`) | `4,979 CU` |
| **Legacy Drift Bitmask** | `venue_bit = 1 << 2` | **REJECTED `Custom(6012)` (`0x177c`)** (`ERR_VENUE_HARD_BLOCKED`) | `4,959 CU` |
| **Jupiter Perps Trap** | `venue_bit = 1 << 4` | **REJECTED `Custom(6012)` (`0x177c`)** (`ERR_VENUE_HARD_BLOCKED`) | `4,959 CU` |
| **Sub-`$2,000` Sizing Floor** | `account_usd = 500 < 2000` | **REJECTED `Custom(6018)` (`0x1782`)** (`ERR_ACCOUNT_BELOW_MIN_USD`) | `4,975 CU` |

---

## 5. Exact Reproduction Commands (`$0.00` Spend)

```bash
# 1. Run full automated Node 22 verification suite (oracle decoders, causality, shadow, dashboard)
npm test

# 2. Run BasisGuardGuardian native Rust security unit tests (9 tests)
CARGO_BUILD_JOBS=1 cargo test --manifest-path programs/basisguard-guardian/Cargo.toml

# 3. Replay 365-day 8,772h Stage-1 walk-forward benchmark from frozen dataset
npm run eval:carry

# 4. Capture fresh atomic single-slot Solana Mainnet binary solvency snapshot ($0 spend)
npm run oracle

# 5. Run zero-spend live dual-WebSocket Stage-2 shadow soak (Pacifica + Hyperliquid + Jupiter)
npm run record:shadow

# 6. Rebuild self-contained BasisGuard browser control plane (index.html, zero .innerHTML)
npm run build:dashboard

# 7. Deploy CI-compiled SBFv3 binary to Solana Devnet & run live SVM security proofs ($0 mainnet spend)
python3 scripts/deploy_and_verify_devnet.py --so-path artifacts/basisguard_guardian.so
```
