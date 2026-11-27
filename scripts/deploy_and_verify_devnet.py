#!/usr/bin/env python3
"""
Pure-Python Solana Devnet SBFv3 Deployer & Live SVM Security Verifier
=====================================================================
Deploys `BasisGuardGuardian` (`basisguard_guardian.so`) to Solana Devnet via
`BPFLoaderUpgradeab1e11111111111111111111111` (Upgradeable Loader v3) and
executes live on-chain transactions & SVM security proofs ($0.00 mainnet spend):

  1. Canonical PDA `Initialize` (`0x00`, `["basisguard-guardian-v1", admin]`)
  2. `PublishRegimeCheckpoint` (`0x05`) with live mainnet-derived oracle metrics
  3. `ValidateExecutionIntent` (`0x06`) PASS for a valid $10,000 Pacifica intent
  4. Live Devnet SVM Durable-Nonce Rejection proof using a REAL initialized
     Solana Devnet Nonce Account (`ix[0] = SystemInstruction::AdvanceNonceAccount`,
     `ix[1] = ValidateExecutionIntent`, `recent_blockhash = durable_nonce`)
     -> confirms `ix[0]` succeeds and `ix[1]` rejects with `Custom(6003)`
     (`ERR_DURABLE_NONCE_FORBIDDEN`).
  5. Live Devnet SVM `simulateTransaction` proofs rejecting:
     - 1,034 bps Pacifica ask-book vacuum spread -> `Custom(6014)`
     - Legacy Drift venue bitmask (`1 << 2`) -> `Custom(6012)`
     - Jupiter Perps short-borrow trap bitmask (`1 << 4`) -> `Custom(6012)`
     - Sub-$2,000 account sizing floor (`$500`) -> `Custom(6018)`

All keypairs are stored strictly outside the repository (`~/.config/solana/`, 0600).
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import secrets
import struct
import sys
import time
import urllib.error
import urllib.request
from typing import Any, Dict, List, Optional, Sequence, Tuple

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))

DEFAULT_DEVNET_RPC = "https://api.devnet.solana.com"
SYSTEM_PROGRAM_ID = "11111111111111111111111111111111"
BPF_LOADER_UPGRADEABLE_ID = "BPFLoaderUpgradeab1e11111111111111111111111"
COMPUTE_BUDGET_ID = "ComputeBudget111111111111111111111111111111"
SYSVAR_RENT_ID = "SysvarRent111111111111111111111111111111111"
SYSVAR_CLOCK_ID = "SysvarC1ock11111111111111111111111111111111"
SYSVAR_RECENT_BLOCKHASHES_ID = "SysvarRecentB1ockHashes11111111111111111111"
SYSVAR_INSTRUCTIONS_ID = "Sysvar1nstructions1111111111111111111111111"

GUARDIAN_SEED = b"basisguard-guardian-v1"
GUARDIAN_MAGIC = b"BGG1"
GUARDIAN_STATE_LEN = 256
NONCE_ACCOUNT_LEN = 80

BUFFER_METADATA_SIZE = 37
PROGRAM_ACCOUNT_SIZE = 36
PROGRAMDATA_METADATA_SIZE = 45
CHUNK_SIZE = 920

# BasisGuardGuardian instruction tags (must match programs/basisguard-guardian/src/lib.rs)
IX_INITIALIZE = 0x00
IX_PROPOSE_POLICY_CHANGE = 0x01
IX_EXECUTE_POLICY_CHANGE = 0x02
IX_CANCEL_POLICY_CHANGE = 0x03
IX_EMERGENCY_PAUSE = 0x04
IX_PUBLISH_REGIME_CHECKPOINT = 0x05
IX_VALIDATE_EXECUTION_INTENT = 0x06

# Venue bitmasks
VENUE_PACIFICA = 1 << 0
VENUE_HYPERLIQUID = 1 << 1
VENUE_LEGACY_DRIFT = 1 << 2
VENUE_VELOCITY = 1 << 3
VENUE_JUPITER_PERPS = 1 << 4

# Expected custom error codes
ERR_INVALID_INSTRUCTIONS_SYSVAR = 6002
ERR_DURABLE_NONCE_FORBIDDEN = 6003
ERR_DEADLINE_OUT_OF_BOUNDS = 6005
ERR_GUARDIAN_PAUSED = 6007
ERR_TIMELOCK_NOT_MATURED = 6011
ERR_VENUE_HARD_BLOCKED = 6012
ERR_SPREAD_EXCEEDS_CAP = 6014
ERR_ACCOUNT_BELOW_MIN_USD = 6018

_B58_ALPHABET = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
_B58_MAP = {ch: idx for idx, ch in enumerate(_B58_ALPHABET)}
_ED25519_P = (1 << 255) - 19
_ED25519_D = (-121665 * pow(121666, _ED25519_P - 2, _ED25519_P)) % _ED25519_P


def b58encode(data: bytes) -> str:
    n = int.from_bytes(data, "big")
    out = []
    while n > 0:
        n, rem = divmod(n, 58)
        out.append(_B58_ALPHABET[rem])
    for b in data:
        if b == 0:
            out.append("1")
        else:
            break
    return "".join(reversed(out)) or "1"


def b58decode(text: str) -> bytes:
    n = 0
    for ch in text:
        if ch not in _B58_MAP:
            raise ValueError(f"Invalid Base58 character: {ch!r}")
        n = n * 58 + _B58_MAP[ch]
    raw = n.to_bytes((n.bit_length() + 7) // 8, "big") if n > 0 else b""
    pad = 0
    for ch in text:
        if ch == "1":
            pad += 1
        else:
            break
    return b"\x00" * pad + raw


def encode_compact_u16(value: int) -> bytes:
    if value < 0 or value > 0xFFFF:
        raise ValueError(f"compact-u16 out of range: {value}")
    out = bytearray()
    rem = value
    while True:
        elem = rem & 0x7F
        rem >>= 7
        if rem == 0:
            out.append(elem)
            return bytes(out)
        out.append(elem | 0x80)


def encode_set_compute_unit_limit(units: int) -> bytes:
    return struct.pack("<BI", 2, units)


def encode_set_compute_unit_price(micro_lamports: int) -> bytes:
    return struct.pack("<BQ", 3, micro_lamports)


def _rpc_post(rpc_url: str, payload: Dict[str, Any], timeout: int = 20) -> Dict[str, Any]:
    req = urllib.request.Request(
        rpc_url,
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json", "User-Agent": "BasisGuardDevnetDeployer/1.0"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        body = json.loads(resp.read().decode("utf-8"))
    if "error" in body and body["error"] is not None:
        raise RuntimeError(f"RPC error on {payload.get('method')}: {body['error']}")
    return body


def _rpc(rpc_url: str, payload: Dict[str, Any], max_retries: int = 8) -> Dict[str, Any]:
    for attempt in range(max_retries):
        try:
            time.sleep(0.35)
            return _rpc_post(rpc_url, payload, timeout=25)
        except urllib.error.HTTPError as exc:
            if exc.code in (429, 502, 503, 504) and attempt + 1 < max_retries:
                time.sleep(min(15.0, 2.0 * (1.8 ** attempt)))
                continue
            raise
        except (urllib.error.URLError, TimeoutError):
            if attempt + 1 < max_retries:
                time.sleep(2.0 * (attempt + 1))
                continue
            raise
    raise RuntimeError(f"Exhausted retries calling {payload.get('method')} on {rpc_url}")


def _is_on_ed25519_curve(b32: bytes) -> bool:
    if len(b32) != 32:
        return False
    y = int.from_bytes(b32, "little") & ((1 << 255) - 1)
    sign = (b32[31] >> 7) & 1
    if y >= _ED25519_P:
        return False
    y2 = (y * y) % _ED25519_P
    u = (y2 - 1) % _ED25519_P
    v = (_ED25519_D * y2 + 1) % _ED25519_P
    v3 = pow(v, 3, _ED25519_P)
    v7 = (v3 * pow(v, 4, _ED25519_P)) % _ED25519_P
    x = (u * v3 * pow(u * v7, (_ED25519_P - 5) // 8, _ED25519_P)) % _ED25519_P
    vx2 = (v * x * x) % _ED25519_P
    if vx2 == u:
        pass
    elif vx2 == (-u) % _ED25519_P:
        x = (x * pow(2, (_ED25519_P - 1) // 4, _ED25519_P)) % _ED25519_P
    else:
        return False
    if x == 0 and sign == 1:
        return False
    return True


def find_program_address(seeds: Sequence[bytes], program_id_b58: str) -> Tuple[bytes, str, int]:
    prog = b58decode(program_id_b58)
    for bump in range(255, -1, -1):
        cand = hashlib.sha256(b"".join(seeds) + bytes([bump]) + prog + b"ProgramDerivedAddress").digest()
        if not _is_on_ed25519_curve(cand):
            return cand, b58encode(cand), bump
    raise RuntimeError("Unable to derive off-curve PDA")


def derive_guardian_pda(program_id_b58: str, admin_pubkey_b58: str) -> Tuple[bytes, str, int]:
    return find_program_address([GUARDIAN_SEED, b58decode(admin_pubkey_b58)], program_id_b58)


def _assert_outside_repo(path: str) -> str:
    abs_p = os.path.abspath(os.path.expanduser(path))
    real_p = os.path.realpath(abs_p)
    real_root = os.path.realpath(REPO_ROOT)
    for cand in (abs_p, real_p):
        try:
            if os.path.commonpath([cand, real_root]) == real_root:
                raise PermissionError("Refusing to read or write keypair inside repository")
        except ValueError:
            pass
    return abs_p


def _load_keypair_outside_repo(path: str) -> Tuple[bytes, bytes, str]:
    abs_p = _assert_outside_repo(path)
    with open(abs_p, "r", encoding="utf-8") as f:
        raw = bytes(json.load(f))
    if len(raw) != 64:
        raise ValueError(f"Expected 64-byte Solana keypair, got {len(raw)}")
    return raw[:32], raw[32:], b58encode(raw[32:])


def _generate_or_load_keypair_outside_repo(path: str, overwrite: bool = False) -> Tuple[bytes, bytes, str]:
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

    abs_p = _assert_outside_repo(path)
    if os.path.exists(abs_p) and not overwrite:
        return _load_keypair_outside_repo(abs_p)
    os.makedirs(os.path.dirname(abs_p), mode=0o700, exist_ok=True)
    seed = secrets.token_bytes(32)
    priv = Ed25519PrivateKey.from_private_bytes(seed)
    pub = priv.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
    with open(abs_p, "w", encoding="utf-8") as f:
        json.dump(list(seed + pub), f)
    os.chmod(abs_p, 0o600)
    return seed, pub, b58encode(pub)


def _sign_ed25519(seed32: bytes, message: bytes) -> bytes:
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

    return Ed25519PrivateKey.from_private_bytes(seed32).sign(message)


def _encode_ix(prog_idx: int, acct_indices: Sequence[int], data: bytes) -> bytes:
    return (
        bytes([prog_idx])
        + encode_compact_u16(len(acct_indices))
        + bytes(acct_indices)
        + encode_compact_u16(len(data))
        + data
    )


def _get_latest_blockhash(rpc_url: str) -> Tuple[str, int]:
    resp = _rpc(
        rpc_url,
        {"jsonrpc": "2.0", "id": 1, "method": "getLatestBlockhash", "params": [{"commitment": "confirmed"}]},
    )
    return str(resp["result"]["value"]["blockhash"]), int(resp["result"]["context"]["slot"])


def _get_chain_timestamp(rpc_url: str) -> int:
    try:
        slot = int(_rpc(rpc_url, {"jsonrpc": "2.0", "id": 1, "method": "getSlot", "params": [{"commitment": "confirmed"}]})["result"])
        bt = _rpc(rpc_url, {"jsonrpc": "2.0", "id": 1, "method": "getBlockTime", "params": [slot]})["result"]
        if bt is not None and int(bt) > 0:
            return int(bt)
    except Exception:
        pass
    return int(time.time())


def _get_rent_exempt(rpc_url: str, size: int) -> int:
    resp = _rpc(
        rpc_url,
        {"jsonrpc": "2.0", "id": 1, "method": "getMinimumBalanceForRentExemption", "params": [size]},
    )
    return int(resp["result"])


def _send_tx(rpc_url: str, tx_bytes: bytes, label: str) -> str:
    b64_tx = base64.b64encode(tx_bytes).decode("ascii")
    resp = _rpc(
        rpc_url,
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "sendTransaction",
            "params": [
                b64_tx,
                {"encoding": "base64", "skipPreflight": False, "preflightCommitment": "confirmed"},
            ],
        },
    )
    return str(resp["result"])


def _simulate_tx(
    rpc_url: str,
    tx_bytes: bytes,
    *,
    sig_verify: bool = True,
    replace_recent_blockhash: bool = False,
) -> Dict[str, Any]:
    b64_tx = base64.b64encode(tx_bytes).decode("ascii")
    resp = _rpc(
        rpc_url,
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "simulateTransaction",
            "params": [
                b64_tx,
                {
                    "encoding": "base64",
                    "sigVerify": sig_verify,
                    "replaceRecentBlockhash": replace_recent_blockhash,
                    "commitment": "confirmed",
                },
            ],
        },
    )
    return resp["result"]["value"]


def _confirm_batch(rpc_url: str, sigs_with_labels: Sequence[Tuple[str, str]], timeout_s: int = 90) -> None:
    pending = {sig: lbl for sig, lbl in sigs_with_labels}
    deadline = time.time() + timeout_s
    while pending and time.time() < deadline:
        time.sleep(2.2)
        sig_list = list(pending.keys())
        st = _rpc(
            rpc_url,
            {"jsonrpc": "2.0", "id": 1, "method": "getSignatureStatuses", "params": [sig_list]},
        )
        vals = (st.get("result") or {}).get("value") or []
        for sig, val in zip(sig_list, vals):
            if val is not None:
                if val.get("err") is not None:
                    raise RuntimeError(f"Transaction {pending[sig]} ({sig}) failed on-chain: {val['err']}")
                if val.get("confirmationStatus") in ("confirmed", "finalized"):
                    pending.pop(sig, None)
    if pending:
        raise TimeoutError(f"Timed out waiting for confirmation of: {pending}")


def _send_and_confirm(rpc_url: str, tx_bytes: bytes, label: str, timeout_s: int = 90) -> str:
    sig = _send_tx(rpc_url, tx_bytes, label)
    _confirm_batch(rpc_url, [(sig, label)], timeout_s=timeout_s)
    return sig


def _fetch_tx_meta(rpc_url: str, sig: str) -> Dict[str, Any]:
    for _ in range(8):
        try:
            resp = _rpc(
                rpc_url,
                {
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "getTransaction",
                    "params": [sig, {"encoding": "json", "commitment": "confirmed", "maxSupportedTransactionVersion": 0}],
                },
            )
            val = resp.get("result")
            if val:
                meta = val.get("meta") or {}
                return {
                    "slot": val.get("slot"),
                    "block_time": val.get("blockTime"),
                    "fee_lamports": meta.get("fee"),
                    "compute_units_consumed": meta.get("computeUnitsConsumed"),
                    "err": meta.get("err"),
                    "log_messages": meta.get("logMessages") or [],
                }
        except Exception:
            pass
        time.sleep(1.5)
    return {}


def decode_guardian_state(data: bytes) -> Dict[str, Any]:
    if len(data) < GUARDIAN_STATE_LEN:
        raise ValueError(f"Guardian account too small: {len(data)} < {GUARDIAN_STATE_LEN}")
    if data[0:4] != GUARDIAN_MAGIC:
        raise ValueError(f"Invalid Guardian magic: {data[0:4]!r}")
    return {
        "magic": data[0:4].decode("ascii"),
        "version": data[4],
        "bump": data[5],
        "paused": bool(data[6]),
        "has_pending_proposal": bool(data[7]),
        "admin": b58encode(data[8:40]),
        "operator": b58encode(data[40:72]),
        "max_spread_bps": struct.unpack_from("<H", data, 72)[0],
        "max_abs_basis_bps": struct.unpack_from("<H", data, 74)[0],
        "max_notional_drift_bps": struct.unpack_from("<H", data, 76)[0],
        "max_perp_leverage_bps": struct.unpack_from("<H", data, 78)[0],
        "min_account_usd": struct.unpack_from("<Q", data, 80)[0],
        "allowed_venue_mask": struct.unpack_from("<H", data, 88)[0],
        "timelock_secs": struct.unpack_from("<q", data, 92)[0],
        "policy_nonce": struct.unpack_from("<I", data, 100)[0],
        "checkpoint_ts": struct.unpack_from("<q", data, 176)[0],
        "checkpoint_prob_7d_bps": struct.unpack_from("<H", data, 184)[0],
        "checkpoint_spread_bps": struct.unpack_from("<H", data, 186)[0],
        "checkpoint_basis_bps": struct.unpack_from("<h", data, 188)[0],
        "checkpoint_venue_mask": struct.unpack_from("<H", data, 190)[0],
        "checkpoint_count": struct.unpack_from("<I", data, 192)[0],
        "last_intent_ts": struct.unpack_from("<q", data, 196)[0],
        "validated_intents": struct.unpack_from("<Q", data, 204)[0],
        "pause_count": struct.unpack_from("<I", data, 212)[0],
    }


def encode_publish_regime_checkpoint(
    valid_until_ts: int,
    prob_7d_bps: int,
    spread_bps: int,
    basis_bps: int,
    venue_mask: int,
) -> bytes:
    return struct.pack(
        "<BqHHhH",
        IX_PUBLISH_REGIME_CHECKPOINT,
        valid_until_ts,
        prob_7d_bps,
        spread_bps,
        basis_bps,
        venue_mask,
    )


def encode_validate_execution_intent(
    valid_until_ts: int,
    venue_bit: int,
    spread_bps: int,
    basis_bps: int,
    drift_bps: int,
    perp_lev_bps: int,
    account_usd: int,
) -> bytes:
    return struct.pack(
        "<BqHHhHHQ",
        IX_VALIDATE_EXECUTION_INTENT,
        valid_until_ts,
        venue_bit,
        spread_bps,
        basis_bps,
        drift_bps,
        perp_lev_bps,
        account_usd,
    )


def encode_propose_policy_change(
    valid_until_ts: int,
    new_operator_pub: bytes,
    *,
    max_spread_bps: int = 12,
    max_abs_basis_bps: int = 20,
    max_notional_drift_bps: int = 10_800,
    max_perp_leverage_bps: int = 30_000,
    min_account_usd: int = 2_500,
    allowed_venue_mask: int = VENUE_PACIFICA,
    unpause_on_execute: int = 0,
    new_timelock_secs: int = 86_400,
) -> bytes:
    if len(new_operator_pub) != 32:
        raise ValueError("new_operator_pub must be 32 bytes")
    return struct.pack(
        "<Bq32sHHHHQHBqH",
        IX_PROPOSE_POLICY_CHANGE,
        valid_until_ts,
        new_operator_pub,
        max_spread_bps,
        max_abs_basis_bps,
        max_notional_drift_bps,
        max_perp_leverage_bps,
        min_account_usd,
        allowed_venue_mask,
        unpause_on_execute,
        new_timelock_secs,
        0,
    )


def encode_ts_only_ix(tag: int, valid_until_ts: int) -> bytes:
    return struct.pack("<Bq", tag, valid_until_ts)


def verify_onchain_elf(
    rpc_url: str,
    program_id: str,
    so_path: Optional[str] = None,
) -> Dict[str, Any]:
    prog_info = _rpc(
        rpc_url,
        {"jsonrpc": "2.0", "id": 1, "method": "getAccountInfo", "params": [program_id, {"encoding": "base64", "commitment": "confirmed"}]},
    )["result"]["value"]
    if not prog_info or not prog_info.get("executable"):
        raise RuntimeError(f"Program {program_id} is not executable on {rpc_url}")
    if prog_info.get("owner") != BPF_LOADER_UPGRADEABLE_ID:
        raise RuntimeError(f"Unexpected program owner for {program_id}: {prog_info.get('owner')}")
    prog_raw = base64.b64decode(prog_info["data"][0])
    if len(prog_raw) < PROGRAM_ACCOUNT_SIZE or struct.unpack_from("<I", prog_raw, 0)[0] != 2:
        raise RuntimeError(f"Invalid Upgradeable Loader v3 Program account layout for {program_id}")
    programdata_pda = b58encode(prog_raw[4:36])

    pd_info = _rpc(
        rpc_url,
        {"jsonrpc": "2.0", "id": 1, "method": "getAccountInfo", "params": [programdata_pda, {"encoding": "base64", "commitment": "confirmed"}]},
    )["result"]["value"]
    if not pd_info or pd_info.get("owner") != BPF_LOADER_UPGRADEABLE_ID:
        raise RuntimeError(f"ProgramData {programdata_pda} missing on {rpc_url}")
    pd_raw = base64.b64decode(pd_info["data"][0])
    if len(pd_raw) <= PROGRAMDATA_METADATA_SIZE or struct.unpack_from("<I", pd_raw, 0)[0] != 3:
        raise RuntimeError(f"Invalid ProgramData metadata for {programdata_pda}")
    onchain_elf = pd_raw[PROGRAMDATA_METADATA_SIZE:]
    if onchain_elf[:4] != b"\x7fELF":
        raise RuntimeError(f"On-chain ProgramData {programdata_pda} does not start with ELF header")

    result: Dict[str, Any] = {
        "program_id": program_id,
        "programdata_pda": programdata_pda,
        "executable": True,
        "onchain_elf_bytes": len(onchain_elf),
        "onchain_elf_sha256": hashlib.sha256(onchain_elf).hexdigest(),
        "matches_local_artifact": None,
    }
    if so_path and os.path.exists(so_path):
        local_elf = open(so_path, "rb").read()
        prefix = onchain_elf[: len(local_elf)]
        tail_nonzero = any(b != 0 for b in onchain_elf[len(local_elf) :])
        matched = len(onchain_elf) >= len(local_elf) and prefix == local_elf and not tail_nonzero
        result["local_elf_bytes"] = len(local_elf)
        result["local_elf_sha256"] = hashlib.sha256(local_elf).hexdigest()
        result["matches_local_artifact"] = matched
        if not matched:
            raise RuntimeError(
                f"On-chain ELF mismatch for {program_id}: local={result['local_elf_sha256']} onchain={result['onchain_elf_sha256']}"
            )
    return result


def maybe_request_devnet_airdrop(rpc_url: str, pubkey: str, min_needed_lamports: int) -> int:
    bal = int(_rpc(rpc_url, {"jsonrpc": "2.0", "id": 1, "method": "getBalance", "params": [pubkey]})["result"]["value"])
    if bal >= min_needed_lamports:
        return bal
    if "devnet" not in rpc_url.lower():
        raise RuntimeError("Refusing to request airdrop on non-devnet RPC")
    deficit = min_needed_lamports - bal
    ask = max(500_000_000, min(2_000_000_000, deficit + 200_000_000))
    print(f"[i] Requesting free Devnet faucet airdrop of {ask / 1e9:.2f} SOL to {pubkey}...")
    try:
        sig = str(_rpc(rpc_url, {"jsonrpc": "2.0", "id": 1, "method": "requestAirdrop", "params": [pubkey, ask]})["result"])
        _confirm_batch(rpc_url, [(sig, "DevnetAirdrop")], timeout_s=60)
        bal = int(_rpc(rpc_url, {"jsonrpc": "2.0", "id": 1, "method": "getBalance", "params": [pubkey]})["result"]["value"])
        print(f"[+] Devnet airdrop confirmed ({sig}); new balance = {bal / 1e9:.6f} SOL")
    except Exception as exc:
        print(f"[!] Devnet RPC airdrop failed ({exc}); continuing with existing {bal / 1e9:.6f} SOL", file=sys.stderr)
    return bal


def deploy_sbf_binary(
    so_path: str,
    *,
    rpc_url: str = DEFAULT_DEVNET_RPC,
    deployer_keypair_path: str = "~/.config/solana/devnet-deployer.json",
    program_keypair_path: str = "~/.config/solana/basisguard-guardian-program.json",
    buffer_keypair_path: str = "~/.config/solana/basisguard-guardian-buffer.json",
) -> Dict[str, Any]:
    with open(so_path, "rb") as f:
        elf_bytes = f.read()
    if elf_bytes[:4] != b"\x7fELF":
        raise ValueError(f"{so_path} is not a valid ELF binary")

    sha256_hex = hashlib.sha256(elf_bytes).hexdigest()
    dep_seed, dep_pub, dep_addr = _generate_or_load_keypair_outside_repo(deployer_keypair_path, overwrite=False)
    prog_seed, prog_pub, prog_addr = _generate_or_load_keypair_outside_repo(program_keypair_path, overwrite=False)
    pda_bytes, pda_addr, _ = find_program_address([prog_pub], BPF_LOADER_UPGRADEABLE_ID)

    existing = _rpc(
        rpc_url,
        {"jsonrpc": "2.0", "id": 1, "method": "getAccountInfo", "params": [prog_addr, {"encoding": "base64"}]},
    )["result"]["value"]
    if existing and existing.get("executable"):
        elf_check = verify_onchain_elf(rpc_url, prog_addr, so_path=so_path)
        print(f"[i] BasisGuardGuardian {prog_addr} is already executable on Devnet (ELF SHA-256 verified)!")
        return {
            "program_id": prog_addr,
            "programdata_pda": pda_addr,
            "deployer": dep_addr,
            "elf_bytes": len(elf_bytes),
            "elf_sha256": sha256_hex,
            "onchain_elf_verified": bool(elf_check.get("matches_local_artifact")),
            "already_deployed": True,
        }

    buf_space = BUFFER_METADATA_SIZE + len(elf_bytes)
    prog_space = PROGRAM_ACCOUNT_SIZE
    progdata_space = PROGRAMDATA_METADATA_SIZE + len(elf_bytes)

    buf_rent = _get_rent_exempt(rpc_url, buf_space)
    prog_rent = _get_rent_exempt(rpc_url, prog_space)
    progdata_rent = _get_rent_exempt(rpc_url, progdata_space)

    loader_bytes = b58decode(BPF_LOADER_UPGRADEABLE_ID)
    sys_bytes = b58decode(SYSTEM_PROGRAM_ID)
    cb_bytes = b58decode(COMPUTE_BUDGET_ID)
    rent_bytes = b58decode(SYSVAR_RENT_ID)
    clock_bytes = b58decode(SYSVAR_CLOCK_ID)
    prio_ix = encode_set_compute_unit_price(10_000)

    # Check for existing resumable buffer
    buf_seed, buf_pub, buf_addr = _generate_or_load_keypair_outside_repo(buffer_keypair_path, overwrite=False)
    buf_info = _rpc(
        rpc_url,
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "getAccountInfo",
            "params": [buf_addr, {"encoding": "base64", "commitment": "confirmed"}],
        },
    )["result"]["value"]

    buf_sig = "resumed-existing-buffer"
    onchain_buf_payload = b""
    if buf_info and buf_info.get("owner") == BPF_LOADER_UPGRADEABLE_ID:
        raw_buf = base64.b64decode(buf_info["data"][0])
        if len(raw_buf) == buf_space and raw_buf[5:37] == dep_pub:
            onchain_buf_payload = raw_buf[BUFFER_METADATA_SIZE:]
            print(f"[+] Resuming existing on-chain Buffer {buf_addr} ({buf_space} bytes)")
        else:
            buf_info = None

    if not buf_info:
        needed = buf_rent + progdata_rent + prog_rent + 25_000_000
        bal = maybe_request_devnet_airdrop(rpc_url, dep_addr, needed)
        if bal < buf_rent + prog_rent + 15_000_000:
            raise RuntimeError(
                f"Insufficient Devnet SOL on deployer {dep_addr}: have {bal / 1e9:.6f} SOL, "
                f"need >= {needed / 1e9:.6f} SOL for {len(elf_bytes)}B ELF."
            )
        buf_seed, buf_pub, buf_addr = _generate_or_load_keypair_outside_repo(buffer_keypair_path, overwrite=True)
        bh_str, _ = _get_latest_blockhash(rpc_url)
        bh = b58decode(bh_str)
        create_buf_ix = struct.pack("<IQQ32s", 0, buf_rent, buf_space, loader_bytes)
        init_buf_ix = struct.pack("<I", 0)
        msg_buf = (
            bytes([2, 0, 3])
            + encode_compact_u16(5)
            + dep_pub
            + buf_pub
            + sys_bytes
            + loader_bytes
            + cb_bytes
            + bh
            + encode_compact_u16(3)
            + _encode_ix(4, [], prio_ix)
            + _encode_ix(2, [0, 1], create_buf_ix)
            + _encode_ix(3, [1, 0], init_buf_ix)
        )
        tx_buf = (
            encode_compact_u16(2)
            + _sign_ed25519(dep_seed, msg_buf)
            + _sign_ed25519(buf_seed, msg_buf)
            + msg_buf
        )
        buf_sig = _send_and_confirm(rpc_url, tx_buf, "CreateAndInitBuffer")
        print(f"[+] Initialized Buffer {buf_addr} ({buf_space} bytes): {buf_sig}")

    total_chunks = (len(elf_bytes) + CHUNK_SIZE - 1) // CHUNK_SIZE
    missing_chunks: List[Tuple[int, int, bytes]] = []
    for idx, offset in enumerate(range(0, len(elf_bytes), CHUNK_SIZE), start=1):
        chunk = elf_bytes[offset : offset + CHUNK_SIZE]
        if onchain_buf_payload and onchain_buf_payload[offset : offset + len(chunk)] == chunk:
            continue
        missing_chunks.append((idx, offset, chunk))

    print(
        f"[i] Buffer {buf_addr}: {total_chunks - len(missing_chunks)}/{total_chunks} chunks present; "
        f"writing {len(missing_chunks)} chunks..."
    )

    batch_size = 4
    for b_start in range(0, len(missing_chunks), batch_size):
        batch = missing_chunks[b_start : b_start + batch_size]
        bh_str, _ = _get_latest_blockhash(rpc_url)
        bh = b58decode(bh_str)
        sent_batch: List[Tuple[str, str]] = []
        for idx, offset, chunk in batch:
            write_ix = struct.pack("<IIQ", 1, offset, len(chunk)) + chunk
            msg_write = (
                bytes([1, 0, 2])
                + encode_compact_u16(4)
                + dep_pub
                + buf_pub
                + loader_bytes
                + cb_bytes
                + bh
                + encode_compact_u16(2)
                + _encode_ix(3, [], prio_ix)
                + _encode_ix(2, [1, 0], write_ix)
            )
            tx_write = encode_compact_u16(1) + _sign_ed25519(dep_seed, msg_write) + msg_write
            lbl = f"Write[{idx}/{total_chunks}]@{offset}"
            wsig = _send_tx(rpc_url, tx_write, lbl)
            sent_batch.append((wsig, lbl))
        _confirm_batch(rpc_url, sent_batch)
        last_sig, last_lbl = sent_batch[-1]
        print(f"    Confirmed batch through {last_lbl}: {last_sig}")

    # DeployWithMaxDataLen funds ProgramData from payer BEFORE refunding Buffer lamports back to payer
    needed_deploy = progdata_rent + prog_rent + 10_000_000
    maybe_request_devnet_airdrop(rpc_url, dep_addr, needed_deploy)

    bh_str, _ = _get_latest_blockhash(rpc_url)
    bh = b58decode(bh_str)
    cu_limit_ix = encode_set_compute_unit_limit(400_000)
    create_prog_ix = struct.pack("<IQQ32s", 0, prog_rent, prog_space, loader_bytes)
    deploy_ix = struct.pack("<IQ", 2, len(elf_bytes))
    msg_dep = (
        bytes([2, 0, 5])
        + encode_compact_u16(9)
        + dep_pub
        + prog_pub
        + pda_bytes
        + buf_pub
        + rent_bytes
        + clock_bytes
        + sys_bytes
        + loader_bytes
        + cb_bytes
        + bh
        + encode_compact_u16(4)
        + _encode_ix(8, [], cu_limit_ix)
        + _encode_ix(8, [], prio_ix)
        + _encode_ix(6, [0, 1], create_prog_ix)
        + _encode_ix(7, [0, 2, 1, 3, 4, 5, 6, 0], deploy_ix)
    )
    tx_dep = (
        encode_compact_u16(2)
        + _sign_ed25519(dep_seed, msg_dep)
        + _sign_ed25519(prog_seed, msg_dep)
        + msg_dep
    )
    dep_sig = _send_and_confirm(rpc_url, tx_dep, "DeployWithMaxDataLen")
    dep_meta = _fetch_tx_meta(rpc_url, dep_sig)
    print(f"[+] Deployed BasisGuardGuardian SBFv3 program {prog_addr} (ProgramData {pda_addr}): {dep_sig}")

    return {
        "program_id": prog_addr,
        "programdata_pda": pda_addr,
        "deployer": dep_addr,
        "buffer_account": buf_addr,
        "elf_bytes": len(elf_bytes),
        "elf_sha256": sha256_hex,
        "buffer_init_tx": buf_sig,
        "deploy_tx": dep_sig,
        "deploy_slot": dep_meta.get("slot"),
        "deploy_compute_units": dep_meta.get("compute_units_consumed"),
        "already_deployed": False,
    }


def _load_live_oracle_checkpoint_params() -> Dict[str, Any]:
    prob_7d_bps = 7_150
    spread_bps = 2
    basis_bps = -5

    bench_path = os.path.join(REPO_ROOT, "data", "stage1_jitosol_carry_v1.json")
    if os.path.exists(bench_path):
        bench = json.load(open(bench_path, "r", encoding="utf-8"))
        latest_p = (
            bench.get("core_matrix", {})
            .get("multi_70_ema336_maker", {})
            .get("probability_calibration", {})
            .get("latest_prob_7d_beat_kamino")
        )
        if isinstance(latest_p, (int, float)):
            prob_7d_bps = max(0, min(10_000, int(round(latest_p * 10_000))))

    shadow_path = os.path.join(REPO_ROOT, "data", "stage2_shadow_1h_20261127.json")
    if os.path.exists(shadow_path):
        sh = json.load(open(shadow_path, "r", encoding="utf-8"))
        pac_sp = sh.get("pacifica", {}).get("spread_bps", {}).get("mean")
        if isinstance(pac_sp, (int, float)):
            spread_bps = max(1, int(round(pac_sp)))
        pac_ctx = sh.get("pacifica", {}).get("last_price_ctx") or {}
        if pac_ctx.get("mid") and pac_ctx.get("oracle"):
            basis_bps = int(round(((pac_ctx["mid"] - pac_ctx["oracle"]) / pac_ctx["oracle"]) * 10_000))

    return {
        "prob_7d_bps": prob_7d_bps,
        "spread_bps": spread_bps,
        "basis_bps": basis_bps,
        "venue_mask": VENUE_PACIFICA | VENUE_HYPERLIQUID,
    }


def _ensure_devnet_nonce_account(
    rpc_url: str,
    dep_seed: bytes,
    dep_pub: bytes,
    nonce_keypair_path: str,
) -> Tuple[bytes, str, str, Optional[str]]:
    nonce_seed, nonce_pub, nonce_addr = _generate_or_load_keypair_outside_repo(nonce_keypair_path, overwrite=False)
    info = _rpc(
        rpc_url,
        {"jsonrpc": "2.0", "id": 1, "method": "getAccountInfo", "params": [nonce_addr, {"encoding": "base64", "commitment": "confirmed"}]},
    )["result"]["value"]

    create_sig: Optional[str] = None
    if info and info.get("owner") == SYSTEM_PROGRAM_ID:
        raw = base64.b64decode(info["data"][0])
        if len(raw) == NONCE_ACCOUNT_LEN and raw[8:40] == dep_pub:
            nonce_hash = b58encode(raw[40:72])
            print(f"[i] Reusing existing Devnet Nonce Account {nonce_addr} (blockhash={nonce_hash})")
            return nonce_pub, nonce_addr, nonce_hash, None

    nonce_seed, nonce_pub, nonce_addr = _generate_or_load_keypair_outside_repo(nonce_keypair_path, overwrite=True)
    nonce_rent = _get_rent_exempt(rpc_url, NONCE_ACCOUNT_LEN)
    sys_bytes = b58decode(SYSTEM_PROGRAM_ID)
    rbh_bytes = b58decode(SYSVAR_RECENT_BLOCKHASHES_ID)
    rent_bytes = b58decode(SYSVAR_RENT_ID)
    cb_bytes = b58decode(COMPUTE_BUDGET_ID)
    prio_ix = encode_set_compute_unit_price(10_000)

    bh_str, _ = _get_latest_blockhash(rpc_url)
    bh = b58decode(bh_str)
    create_ix = struct.pack("<IQQ32s", 0, nonce_rent, NONCE_ACCOUNT_LEN, sys_bytes)
    init_nonce_ix = struct.pack("<I32s", 6, dep_pub)  # SystemInstruction::InitializeNonceAccount(6)

    msg = (
        bytes([2, 0, 4])
        + encode_compact_u16(6)
        + dep_pub
        + nonce_pub
        + rbh_bytes
        + rent_bytes
        + sys_bytes
        + cb_bytes
        + bh
        + encode_compact_u16(3)
        + _encode_ix(5, [], prio_ix)
        + _encode_ix(4, [0, 1], create_ix)
        + _encode_ix(4, [1, 2, 3], init_nonce_ix)
    )
    tx = (
        encode_compact_u16(2)
        + _sign_ed25519(dep_seed, msg)
        + _sign_ed25519(nonce_seed, msg)
        + msg
    )
    create_sig = _send_and_confirm(rpc_url, tx, "CreateAndInitDurableNonceAccount")
    print(f"[+] Created real Devnet Durable Nonce Account {nonce_addr}: {create_sig}")

    # Wait briefly so the cluster blockhash advances past the nonce initialization blockhash
    time.sleep(2.5)
    info = _rpc(
        rpc_url,
        {"jsonrpc": "2.0", "id": 1, "method": "getAccountInfo", "params": [nonce_addr, {"encoding": "base64", "commitment": "confirmed"}]},
    )["result"]["value"]
    raw = base64.b64decode(info["data"][0])
    nonce_hash = b58encode(raw[40:72])
    return nonce_pub, nonce_addr, nonce_hash, create_sig


def execute_and_verify_onchain(
    program_id: str,
    *,
    rpc_url: str = DEFAULT_DEVNET_RPC,
    deployer_keypair_path: str = "~/.config/solana/devnet-deployer.json",
    nonce_keypair_path: str = "~/.config/solana/basisguard-guardian-nonce.json",
) -> Dict[str, Any]:
    dep_seed, dep_pub, dep_addr = _load_keypair_outside_repo(deployer_keypair_path)
    pda_bytes, pda_addr, bump = derive_guardian_pda(program_id, dep_addr)

    prog_bytes = b58decode(program_id)
    sys_bytes = b58decode(SYSTEM_PROGRAM_ID)
    cb_bytes = b58decode(COMPUTE_BUDGET_ID)
    ix_sv_bytes = b58decode(SYSVAR_INSTRUCTIONS_ID)
    rbh_bytes = b58decode(SYSVAR_RECENT_BLOCKHASHES_ID)
    prio_ix = encode_set_compute_unit_price(10_000)

    # 1. Canonical PDA Initialize (0x00)
    pda_info = _rpc(
        rpc_url,
        {"jsonrpc": "2.0", "id": 1, "method": "getAccountInfo", "params": [pda_addr, {"encoding": "base64", "commitment": "confirmed"}]},
    )["result"]["value"]

    init_tx_sig: Optional[str] = None
    init_meta: Dict[str, Any] = {}
    if pda_info and pda_info.get("owner") == program_id:
        print(f"[i] Guardian PDA {pda_addr} (bump={bump}) already initialized on Devnet")
    else:
        bh_str, _ = _get_latest_blockhash(rpc_url)
        bh = b58decode(bh_str)
        init_ix = bytes([IX_INITIALIZE])  # empty payload -> operator = admin
        # Accounts: [0]=admin(ws), [1]=guardian_pda(w), [2]=system_program(ro), [3]=program(ro), [4]=compute_budget(ro)
        msg_init = (
            bytes([1, 0, 3])
            + encode_compact_u16(5)
            + dep_pub
            + pda_bytes
            + sys_bytes
            + prog_bytes
            + cb_bytes
            + bh
            + encode_compact_u16(2)
            + _encode_ix(4, [], prio_ix)
            + _encode_ix(3, [0, 1, 2], init_ix)
        )
        tx_init = encode_compact_u16(1) + _sign_ed25519(dep_seed, msg_init) + msg_init
        init_tx_sig = _send_and_confirm(rpc_url, tx_init, "BasisGuardInitialize")
        init_meta = _fetch_tx_meta(rpc_url, init_tx_sig)
        print(
            f"[+] Initialize (0x00) CONFIRMED on PDA {pda_addr} (bump={bump}): {init_tx_sig} "
            f"(CU={init_meta.get('compute_units_consumed')})"
        )

    # 2. PublishRegimeCheckpoint (0x05) with live mainnet-derived oracle parameters
    cp_params = _load_live_oracle_checkpoint_params()
    chain_ts = _get_chain_timestamp(rpc_url)
    bh_str, _ = _get_latest_blockhash(rpc_url)
    bh = b58decode(bh_str)
    cp_ix = encode_publish_regime_checkpoint(
        valid_until_ts=chain_ts + 180,
        prob_7d_bps=cp_params["prob_7d_bps"],
        spread_bps=cp_params["spread_bps"],
        basis_bps=cp_params["basis_bps"],
        venue_mask=cp_params["venue_mask"],
    )
    msg_cp = (
        bytes([1, 0, 3])
        + encode_compact_u16(5)
        + dep_pub
        + pda_bytes
        + ix_sv_bytes
        + prog_bytes
        + cb_bytes
        + bh
        + encode_compact_u16(2)
        + _encode_ix(4, [], prio_ix)
        + _encode_ix(3, [0, 1, 2], cp_ix)
    )
    tx_cp = encode_compact_u16(1) + _sign_ed25519(dep_seed, msg_cp) + msg_cp
    cp_tx_sig = _send_and_confirm(rpc_url, tx_cp, "PublishRegimeCheckpoint")
    cp_meta = _fetch_tx_meta(rpc_url, cp_tx_sig)
    print(
        f"[+] PublishRegimeCheckpoint (0x05) CONFIRMED: {cp_tx_sig} "
        f"(prob={cp_params['prob_7d_bps']}bps, spread={cp_params['spread_bps']}bps, "
        f"basis={cp_params['basis_bps']}bps, CU={cp_meta.get('compute_units_consumed')})"
    )

    # 3. ValidateExecutionIntent (0x06) PASS — Valid $10,000 Pacifica carry intent
    chain_ts = _get_chain_timestamp(rpc_url)
    bh_str, _ = _get_latest_blockhash(rpc_url)
    bh = b58decode(bh_str)
    valid_intent_ix = encode_validate_execution_intent(
        valid_until_ts=chain_ts + 180,
        venue_bit=VENUE_PACIFICA,
        spread_bps=2,
        basis_bps=-5,
        drift_bps=10_200,
        perp_lev_bps=23_300,
        account_usd=10_000,
    )
    msg_val = (
        bytes([1, 0, 3])
        + encode_compact_u16(5)
        + dep_pub
        + pda_bytes
        + ix_sv_bytes
        + prog_bytes
        + cb_bytes
        + bh
        + encode_compact_u16(2)
        + _encode_ix(4, [], prio_ix)
        + _encode_ix(3, [0, 1, 2], valid_intent_ix)
    )
    tx_val = encode_compact_u16(1) + _sign_ed25519(dep_seed, msg_val) + msg_val
    val_tx_sig = _send_and_confirm(rpc_url, tx_val, "ValidateExecutionIntentPass")
    val_meta = _fetch_tx_meta(rpc_url, val_tx_sig)
    print(
        f"[+] ValidateExecutionIntent (0x06) $10,000 Pacifica PASS CONFIRMED: {val_tx_sig} "
        f"(CU={val_meta.get('compute_units_consumed')})"
    )

    # Decode live on-chain Guardian PDA state after all confirmed transactions
    pda_post = _rpc(
        rpc_url,
        {"jsonrpc": "2.0", "id": 1, "method": "getAccountInfo", "params": [pda_addr, {"encoding": "base64", "commitment": "confirmed"}]},
    )["result"]["value"]
    decoded_state = decode_guardian_state(base64.b64decode(pda_post["data"][0]))

    # 4 & 5. Live Devnet SVM Security Proofs (Durable Nonce, Dust-Griefing CPI, Timelock, Pause, Guardrails)
    adv_proofs = run_live_svm_security_proofs(
        program_id,
        rpc_url=rpc_url,
        dep_seed=dep_seed,
        dep_pub=dep_pub,
        pda_bytes=pda_bytes,
        nonce_keypair_path=nonce_keypair_path,
        allow_create_nonce=True,
    )

    return {
        "cluster": "devnet",
        "rpc_url": rpc_url,
        "authority": dep_addr,
        "guardian_pda": pda_addr,
        "guardian_bump": bump,
        "transactions": {
            "initialize": {
                "instruction_tag": "0x00",
                "signature": init_tx_sig,
                "explorer_url": f"https://explorer.solana.com/tx/{init_tx_sig}?cluster=devnet" if init_tx_sig else None,
                "slot": init_meta.get("slot"),
                "compute_units_consumed": init_meta.get("compute_units_consumed"),
                "fee_lamports": init_meta.get("fee_lamports"),
            },
            "publish_regime_checkpoint": {
                "instruction_tag": "0x05",
                "signature": cp_tx_sig,
                "explorer_url": f"https://explorer.solana.com/tx/{cp_tx_sig}?cluster=devnet",
                "slot": cp_meta.get("slot"),
                "compute_units_consumed": cp_meta.get("compute_units_consumed"),
                "fee_lamports": cp_meta.get("fee_lamports"),
                "params": cp_params,
            },
            "validate_execution_intent_pass": {
                "instruction_tag": "0x06",
                "signature": val_tx_sig,
                "explorer_url": f"https://explorer.solana.com/tx/{val_tx_sig}?cluster=devnet",
                "slot": val_meta.get("slot"),
                "compute_units_consumed": val_meta.get("compute_units_consumed"),
                "fee_lamports": val_meta.get("fee_lamports"),
                "intent": {
                    "venue": "PACIFICA",
                    "venue_bit": VENUE_PACIFICA,
                    "spread_bps": 2,
                    "basis_bps": -5,
                    "notional_drift_bps": 10_200,
                    "perp_leverage_bps": 23_300,
                    "account_usd": 10_000,
                },
            },
        },
        "decoded_guardian_pda_state": decoded_state,
        "live_svm_security_proofs": adv_proofs,
    }


def run_live_svm_security_proofs(
    program_id: str,
    *,
    rpc_url: str,
    dep_seed: bytes,
    dep_pub: bytes,
    pda_bytes: bytes,
    nonce_keypair_path: str,
    allow_create_nonce: bool = True,
) -> Dict[str, Any]:
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

    prog_bytes = b58decode(program_id)
    sys_bytes = b58decode(SYSTEM_PROGRAM_ID)
    ix_sv_bytes = b58decode(SYSVAR_INSTRUCTIONS_ID)
    rbh_bytes = b58decode(SYSVAR_RECENT_BLOCKHASHES_ID)

    # 1. Real Durable-Nonce Attack Proof (ix[0]=AdvanceNonceAccount + ix[1]=ValidateExecutionIntent)
    if allow_create_nonce:
        nonce_pub, nonce_addr, nonce_blockhash, nonce_create_tx = _ensure_devnet_nonce_account(
            rpc_url, dep_seed, dep_pub, nonce_keypair_path
        )
    else:
        _, nonce_pub, nonce_addr = _load_keypair_outside_repo(nonce_keypair_path)
        ninfo = _rpc(
            rpc_url,
            {"jsonrpc": "2.0", "id": 1, "method": "getAccountInfo", "params": [nonce_addr, {"encoding": "base64", "commitment": "confirmed"}]},
        )["result"]["value"]
        if not ninfo or ninfo.get("owner") != SYSTEM_PROGRAM_ID:
            raise RuntimeError(f"Durable nonce account {nonce_addr} not found on Devnet for readonly verification")
        nraw = base64.b64decode(ninfo["data"][0])
        if len(nraw) != NONCE_ACCOUNT_LEN or nraw[8:40] != dep_pub:
            raise RuntimeError(f"Durable nonce account {nonce_addr} layout/authority mismatch")
        nonce_blockhash = b58encode(nraw[40:72])
        nonce_create_tx = None

    chain_ts = _get_chain_timestamp(rpc_url)
    durable_intent_ix = encode_validate_execution_intent(
        valid_until_ts=chain_ts + 180,
        venue_bit=VENUE_PACIFICA,
        spread_bps=2,
        basis_bps=-5,
        drift_bps=10_200,
        perp_lev_bps=23_300,
        account_usd=10_000,
    )
    adv_nonce_ix = struct.pack("<I", 4)  # SystemInstruction::AdvanceNonceAccount = 4u32 LE
    msg_nonce_attack = (
        bytes([1, 0, 4])
        + encode_compact_u16(7)
        + dep_pub
        + nonce_pub
        + pda_bytes
        + rbh_bytes
        + ix_sv_bytes
        + sys_bytes
        + prog_bytes
        + b58decode(nonce_blockhash)
        + encode_compact_u16(2)
        + _encode_ix(5, [1, 3, 0], adv_nonce_ix)
        + _encode_ix(6, [0, 2, 4], durable_intent_ix)
    )
    tx_nonce_attack = encode_compact_u16(1) + _sign_ed25519(dep_seed, msg_nonce_attack) + msg_nonce_attack
    nonce_sim = _simulate_tx(rpc_url, tx_nonce_attack, sig_verify=True, replace_recent_blockhash=False)
    expected_nonce_err = {"InstructionError": [1, {"Custom": ERR_DURABLE_NONCE_FORBIDDEN}]}
    if nonce_sim.get("err") != expected_nonce_err:
        raise RuntimeError(f"Expected Devnet SVM durable-nonce rejection {expected_nonce_err}, got {nonce_sim}")
    print(
        f"[+] LIVE DEVNET SVM PROOF PASSED: Real AdvanceNonceAccount TX rejected with "
        f"Custom({ERR_DURABLE_NONCE_FORBIDDEN}) (CU={nonce_sim.get('unitsConsumed')})"
    )

    def _sim_single(label: str, ix_bytes: bytes, expected_code: int, *, sv_override: Optional[bytes] = None) -> Dict[str, Any]:
        bh_s, _ = _get_latest_blockhash(rpc_url)
        sv = sv_override if sv_override is not None else ix_sv_bytes
        msg_s = (
            bytes([1, 0, 2])
            + encode_compact_u16(4)
            + dep_pub
            + pda_bytes
            + sv
            + prog_bytes
            + b58decode(bh_s)
            + encode_compact_u16(1)
            + _encode_ix(3, [0, 1, 2], ix_bytes)
        )
        tx_s = encode_compact_u16(1) + _sign_ed25519(dep_seed, msg_s) + msg_s
        sim = _simulate_tx(rpc_url, tx_s, sig_verify=True, replace_recent_blockhash=False)
        exp = {"InstructionError": [0, {"Custom": expected_code}]}
        if sim.get("err") != exp:
            raise RuntimeError(f"Expected {label} rejection {exp}, got {sim}")
        print(f"[+] LIVE DEVNET SVM PROOF PASSED: {label} rejected with Custom({expected_code}) (CU={sim.get('unitsConsumed')})")
        return {
            "label": label,
            "expected_error_code": expected_code,
            "svm_err": sim.get("err"),
            "units_consumed": sim.get("unitsConsumed"),
            "logs": sim.get("logs") or [],
            "rejected_as_expected": True,
        }

    def _sim_pair(label: str, ix0: bytes, ix1: bytes, expected_err: Any) -> Dict[str, Any]:
        bh_s, _ = _get_latest_blockhash(rpc_url)
        msg_s = (
            bytes([1, 0, 2])
            + encode_compact_u16(4)
            + dep_pub
            + pda_bytes
            + ix_sv_bytes
            + prog_bytes
            + b58decode(bh_s)
            + encode_compact_u16(2)
            + _encode_ix(3, [0, 1, 2], ix0)
            + _encode_ix(3, [0, 1, 2], ix1)
        )
        tx_s = encode_compact_u16(1) + _sign_ed25519(dep_seed, msg_s) + msg_s
        sim = _simulate_tx(rpc_url, tx_s, sig_verify=True, replace_recent_blockhash=False)
        if sim.get("err") != expected_err:
            raise RuntimeError(f"Expected {label} result {expected_err}, got {sim}")
        print(f"[+] LIVE DEVNET SVM PROOF PASSED: {label} -> {sim.get('err')} (CU={sim.get('unitsConsumed')})")
        exp_code = None
        if isinstance(expected_err, dict) and "InstructionError" in expected_err:
            inner = expected_err["InstructionError"][1]
            if isinstance(inner, dict):
                exp_code = inner.get("Custom")
        return {
            "label": label,
            "expected_error_code": exp_code,
            "expected_outcome": "PASS" if expected_err is None else f"Custom({exp_code})",
            "svm_err": sim.get("err"),
            "units_consumed": sim.get("unitsConsumed"),
            "logs": sim.get("logs") or [],
            "rejected_as_expected": True,
        }

    # 2. Dust-Griefing Pre-Funded PDA Init Proof (1 lamport -> CPI Transfer + Allocate + Assign -> Initialize)
    fresh_seed = secrets.token_bytes(32)
    fresh_pub = Ed25519PrivateKey.from_private_bytes(fresh_seed).public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
    fresh_addr = b58encode(fresh_pub)
    fresh_pda_bytes, fresh_pda_addr, _ = derive_guardian_pda(program_id, fresh_addr)
    bh_d, _ = _get_latest_blockhash(rpc_url)
    msg_dust = (
        bytes([2, 0, 2])
        + encode_compact_u16(5)
        + dep_pub
        + fresh_pub
        + fresh_pda_bytes
        + sys_bytes
        + prog_bytes
        + b58decode(bh_d)
        + encode_compact_u16(3)
        + _encode_ix(3, [0, 1], struct.pack("<IQ", 2, 5_000_000))
        + _encode_ix(3, [0, 2], struct.pack("<IQ", 2, 1))
        + _encode_ix(4, [1, 2, 3], bytes([IX_INITIALIZE]))
    )
    tx_dust = (
        encode_compact_u16(2)
        + _sign_ed25519(dep_seed, msg_dust)
        + _sign_ed25519(fresh_seed, msg_dust)
        + msg_dust
    )
    dust_sim = _simulate_tx(rpc_url, tx_dust, sig_verify=True, replace_recent_blockhash=False)
    if dust_sim.get("err") is not None:
        raise RuntimeError(f"Expected dust-griefing pre-funded PDA init to PASS on Devnet SVM, got {dust_sim}")
    print(
        f"[+] LIVE DEVNET SVM PROOF PASSED: Dust-Griefed (1 lamport) PDA CPI Init succeeded "
        f"(ephemeral PDA={fresh_pda_addr}, CU={dust_sim.get('unitsConsumed')})"
    )

    chain_ts = _get_chain_timestamp(rpc_url)
    prop_ix = encode_propose_policy_change(chain_ts + 180, dep_pub)
    exec_ix = encode_ts_only_ix(IX_EXECUTE_POLICY_CHANGE, chain_ts + 180)
    cancel_ix = encode_ts_only_ix(IX_CANCEL_POLICY_CHANGE, chain_ts + 180)
    pause_ix = encode_ts_only_ix(IX_EMERGENCY_PAUSE, chain_ts + 180)
    ok_intent_ix = encode_validate_execution_intent(chain_ts + 180, VENUE_PACIFICA, 2, -5, 10_200, 23_300, 10_000)

    return {
        "durable_nonce_advance_nonce_rejection": {
            "label": "Real Durable-Nonce TX (ix[0]=AdvanceNonceAccount + ix[1]=ValidateExecutionIntent)",
            "nonce_account": nonce_addr,
            "nonce_create_tx": nonce_create_tx,
            "durable_nonce_blockhash": nonce_blockhash,
            "expected_error_code": ERR_DURABLE_NONCE_FORBIDDEN,
            "expected_error_name": "ERR_DURABLE_NONCE_FORBIDDEN",
            "svm_err": nonce_sim.get("err"),
            "units_consumed": nonce_sim.get("unitsConsumed"),
            "logs": nonce_sim.get("logs") or [],
            "rejected_as_expected": True,
        },
        "pacifica_1034bps_vacuum_spread_rejection": _sim_single(
            "2026-02-02 Pacifica 1,034 bps Ask-Book Vacuum Spread",
            encode_validate_execution_intent(chain_ts + 180, VENUE_PACIFICA, 1034, 0, 10_000, 23_300, 10_000),
            ERR_SPREAD_EXCEEDS_CAP,
        ),
        "legacy_drift_venue_hard_block": _sim_single(
            "Legacy Drift Protocol Venue Bitmask (1 << 2)",
            encode_validate_execution_intent(chain_ts + 180, VENUE_LEGACY_DRIFT, 2, 0, 10_000, 23_300, 10_000),
            ERR_VENUE_HARD_BLOCKED,
        ),
        "jupiter_perps_short_trap_hard_block": _sim_single(
            "Jupiter Perps Short-Borrow Trap Bitmask (1 << 4)",
            encode_validate_execution_intent(chain_ts + 180, VENUE_JUPITER_PERPS, 2, 0, 10_000, 23_300, 10_000),
            ERR_VENUE_HARD_BLOCKED,
        ),
        "sub_2000_sizing_floor_rejection": _sim_single(
            "Sub-$2,000 Sizing Floor ($500 Account)",
            encode_validate_execution_intent(chain_ts + 180, VENUE_PACIFICA, 2, 0, 10_000, 23_300, 500),
            ERR_ACCOUNT_BELOW_MIN_USD,
        ),
        "spoofed_instructions_sysvar_rejection": _sim_single(
            "Spoofed Instructions Sysvar Account",
            ok_intent_ix,
            ERR_INVALID_INSTRUCTIONS_SYSVAR,
            sv_override=sys_bytes,
        ),
        "distant_deadline_replay_window_rejection": _sim_single(
            "Overly Distant Deadline (valid_until_ts = now + 600s > 300s)",
            encode_validate_execution_intent(chain_ts + 600, VENUE_PACIFICA, 2, -5, 10_200, 23_300, 10_000),
            ERR_DEADLINE_OUT_OF_BOUNDS,
        ),
        "timelocked_propose_premature_execute_rejection": _sim_pair(
            "0x01 ProposePolicyChange + 0x02 Premature Execute (48h Timelock)",
            prop_ix,
            exec_ix,
            {"InstructionError": [1, {"Custom": ERR_TIMELOCK_NOT_MATURED}]},
        ),
        "emergency_pause_blocks_execution_intent": _sim_pair(
            "0x04 Freeze-Only EmergencyPause -> Blocks 0x06 ValidateExecutionIntent",
            pause_ix,
            ok_intent_ix,
            {"InstructionError": [1, {"Custom": ERR_GUARDIAN_PAUSED}]},
        ),
        "timelocked_propose_and_cancel_pass": _sim_pair(
            "0x01 ProposePolicyChange -> 0x03 CancelPolicyChange (End-to-End Pass)",
            prop_ix,
            cancel_ix,
            None,
        ),
        "dust_griefing_prefunded_pda_init_pass": {
            "label": "Dust-Griefing Defense (1-Lamport Pre-Funded PDA -> CPI Transfer+Allocate+Assign)",
            "expected_error_code": None,
            "expected_outcome": "PASS",
            "svm_err": None,
            "units_consumed": dust_sim.get("unitsConsumed"),
            "logs": dust_sim.get("logs") or [],
            "rejected_as_expected": True,
        },
    }


def merge_prior_devnet_metadata(
    existing_report: Optional[Dict[str, Any]],
    program_id: str,
    deployment: Dict[str, Any],
    verification: Dict[str, Any],
) -> Tuple[Dict[str, Any], Dict[str, Any]]:
    if not existing_report or existing_report.get("program_id") != program_id:
        return deployment, verification

    prior_dep = existing_report.get("deployment") or {}
    merged_dep = dict(deployment)
    for k in ("buffer_account", "buffer_init_tx", "deploy_tx", "deploy_slot", "deploy_compute_units"):
        if merged_dep.get(k) is None and prior_dep.get(k) is not None:
            merged_dep[k] = prior_dep[k]

    prior_ver = existing_report.get("verification") or {}
    prior_txs = prior_ver.get("transactions") or {}
    merged_ver = dict(verification)
    cur_txs = dict(merged_ver.get("transactions") or {})
    for tx_key in ("initialize", "publish_regime_checkpoint", "validate_execution_intent_pass"):
        cur = cur_txs.get(tx_key) or {}
        if not cur.get("signature") and (prior_txs.get(tx_key) or {}).get("signature"):
            cur_txs[tx_key] = prior_txs[tx_key]
    merged_ver["transactions"] = cur_txs

    prior_dn = (prior_ver.get("live_svm_security_proofs") or {}).get("durable_nonce_advance_nonce_rejection") or {}
    cur_proofs = dict(merged_ver.get("live_svm_security_proofs") or {})
    cur_dn = dict(cur_proofs.get("durable_nonce_advance_nonce_rejection") or {})
    if cur_dn and cur_dn.get("nonce_create_tx") is None and prior_dn.get("nonce_create_tx"):
        cur_dn["nonce_create_tx"] = prior_dn["nonce_create_tx"]
        cur_proofs["durable_nonce_advance_nonce_rejection"] = cur_dn
    merged_ver["live_svm_security_proofs"] = cur_proofs
    return merged_dep, merged_ver


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Deploy & verify BasisGuardGuardian SBFv3 program on Solana Devnet.")
    parser.add_argument(
        "--so-path",
        type=str,
        default=os.path.join(REPO_ROOT, "artifacts", "basisguard_guardian.so"),
        help="Path to compiled basisguard_guardian.so SBFv3 ELF binary.",
    )
    parser.add_argument(
        "--payer-keypair",
        type=str,
        default="~/.config/solana/devnet-deployer.json",
        help="Path to Devnet payer keypair (strictly outside repository).",
    )
    parser.add_argument(
        "--program-keypair",
        type=str,
        default="~/.config/solana/basisguard-guardian-program.json",
        help="Path to BasisGuardGuardian program keypair (strictly outside repository).",
    )
    parser.add_argument(
        "--buffer-keypair",
        type=str,
        default="~/.config/solana/basisguard-guardian-buffer.json",
        help="Path to resumable loader buffer keypair (strictly outside repository).",
    )
    parser.add_argument(
        "--nonce-keypair",
        type=str,
        default="~/.config/solana/basisguard-guardian-nonce.json",
        help="Path to Devnet durable-nonce test account keypair (strictly outside repository).",
    )
    parser.add_argument("--program-id", type=str, default=None, help="Explicit Devnet Program ID (for --verify-readonly).")
    parser.add_argument("--rpc-url", type=str, default=DEFAULT_DEVNET_RPC)
    parser.add_argument(
        "--out",
        type=str,
        default=os.path.join(REPO_ROOT, "data", "devnet_verification.json"),
        help="Output path for Devnet verification report JSON.",
    )
    parser.add_argument("--skip-deploy", action="store_true", help="Skip binary upload and run write+sim verification against deployed program.")
    parser.add_argument(
        "--verify-readonly",
        action="store_true",
        help="Zero-SOL read-only Devnet verification (ELF SHA-256, PDA state, and simulateTransaction security proofs without mutating on-chain state).",
    )
    args = parser.parse_args(argv)

    existing_report: Optional[Dict[str, Any]] = None
    if os.path.exists(args.out):
        try:
            existing_report = json.load(open(args.out, "r", encoding="utf-8"))
        except Exception:
            existing_report = None

    deployment: Dict[str, Any]
    if args.verify_readonly:
        prog_addr = args.program_id
        if not prog_addr:
            if existing_report and existing_report.get("program_id"):
                prog_addr = str(existing_report["program_id"])
            else:
                _, _, prog_addr = _load_keypair_outside_repo(args.program_keypair)
        elf_check = verify_onchain_elf(args.rpc_url, prog_addr, so_path=args.so_path if os.path.exists(args.so_path) else None)
        print(
            f"[+] On-chain ProgramData {elf_check['programdata_pda']} verified: "
            f"{elf_check['onchain_elf_bytes']}B ELF, SHA-256={elf_check['onchain_elf_sha256']}"
        )

        payer_abs = os.path.abspath(os.path.expanduser(args.payer_keypair))
        has_payer = os.path.exists(payer_abs)
        if has_payer:
            dep_seed, dep_pub, dep_addr = _load_keypair_outside_repo(args.payer_keypair)
        elif existing_report and (existing_report.get("verification") or {}).get("authority"):
            dep_seed, dep_pub = b"", b""
            dep_addr = str(existing_report["verification"]["authority"])
        else:
            print(json.dumps({"readonly_public_check": elf_check, "all_checks_passed": True}, indent=2))
            return 0

        pda_bytes, pda_addr, bump = derive_guardian_pda(prog_addr, dep_addr)
        pda_info = _rpc(
            args.rpc_url,
            {"jsonrpc": "2.0", "id": 1, "method": "getAccountInfo", "params": [pda_addr, {"encoding": "base64", "commitment": "confirmed"}]},
        )["result"]["value"]
        if not pda_info or pda_info.get("owner") != prog_addr:
            raise RuntimeError(f"Guardian PDA {pda_addr} is not initialized under {prog_addr}")
        decoded_state = decode_guardian_state(base64.b64decode(pda_info["data"][0]))
        print(f"[+] Guardian PDA {pda_addr} (bump={bump}) live state decoded: intents={decoded_state['validated_intents']}, paused={decoded_state['paused']}")

        deployment = {
            "program_id": prog_addr,
            "programdata_pda": elf_check["programdata_pda"],
            "deployer": dep_addr,
            "elf_bytes": elf_check["onchain_elf_bytes"],
            "elf_sha256": elf_check["onchain_elf_sha256"],
            "onchain_elf_verified": True,
            "matches_local_artifact": elf_check.get("matches_local_artifact"),
            "already_deployed": True,
        }

        if has_payer:
            adv_proofs = run_live_svm_security_proofs(
                prog_addr,
                rpc_url=args.rpc_url,
                dep_seed=dep_seed,
                dep_pub=dep_pub,
                pda_bytes=pda_bytes,
                nonce_keypair_path=args.nonce_keypair,
                allow_create_nonce=False,
            )
            verification = {
                "cluster": "devnet",
                "rpc_url": args.rpc_url,
                "authority": dep_addr,
                "guardian_pda": pda_addr,
                "guardian_bump": bump,
                "transactions": {},
                "decoded_guardian_pda_state": decoded_state,
                "live_svm_security_proofs": adv_proofs,
            }
        else:
            print("[i] No local authority keypair present; completed public read-only ELF + PDA verification (0 SOL).")
            print(json.dumps({"readonly_public_check": elf_check, "guardian_pda": pda_addr, "decoded_state": decoded_state, "all_checks_passed": True}, indent=2))
            return 0
    elif args.skip_deploy:
        _, _, prog_addr = _load_keypair_outside_repo(args.program_keypair)
        _, _, dep_addr = _generate_or_load_keypair_outside_repo(args.payer_keypair, overwrite=False)
        elf_check = verify_onchain_elf(args.rpc_url, prog_addr, so_path=args.so_path if os.path.exists(args.so_path) else None)
        deployment = {
            "program_id": prog_addr,
            "programdata_pda": elf_check["programdata_pda"],
            "deployer": dep_addr,
            "elf_bytes": elf_check["onchain_elf_bytes"],
            "elf_sha256": elf_check["onchain_elf_sha256"],
            "onchain_elf_verified": True,
            "matches_local_artifact": elf_check.get("matches_local_artifact"),
            "already_deployed": True,
        }
        verification = execute_and_verify_onchain(
            deployment["program_id"],
            rpc_url=args.rpc_url,
            deployer_keypair_path=args.payer_keypair,
            nonce_keypair_path=args.nonce_keypair,
        )
    else:
        deployment = deploy_sbf_binary(
            args.so_path,
            rpc_url=args.rpc_url,
            deployer_keypair_path=args.payer_keypair,
            program_keypair_path=args.program_keypair,
            buffer_keypair_path=args.buffer_keypair,
        )
        elf_check = verify_onchain_elf(args.rpc_url, deployment["program_id"], so_path=args.so_path)
        deployment["onchain_elf_verified"] = True
        deployment["matches_local_artifact"] = elf_check.get("matches_local_artifact")
        verification = execute_and_verify_onchain(
            deployment["program_id"],
            rpc_url=args.rpc_url,
            deployer_keypair_path=args.payer_keypair,
            nonce_keypair_path=args.nonce_keypair,
        )

    prog_id = deployment["program_id"]
    deployment, verification = merge_prior_devnet_metadata(existing_report, prog_id, deployment, verification)

    report = {
        "schema": "basisguard-solana/devnet-verification/v1",
        "verified_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "mainnet_spend_usd": 0,
        "cluster": "solana-devnet",
        "program_id": prog_id,
        "program_explorer_url": f"https://explorer.solana.com/address/{prog_id}?cluster=devnet",
        "programdata_pda": deployment["programdata_pda"],
        "guardian_pda": verification["guardian_pda"],
        "guardian_pda_explorer_url": f"https://explorer.solana.com/address/{verification['guardian_pda']}?cluster=devnet",
        "deployment": deployment,
        "verification": verification,
        "all_checks_passed": True,
    }

    text = json.dumps(report, indent=2) + "\n"
    if "/home/" in text:
        raise RuntimeError("Privacy guard failed: /home/ path leak detected in devnet_verification.json")
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    tmp_path = f"{args.out}.{os.getpid()}.tmp"
    with open(tmp_path, "w", encoding="utf-8") as f:
        f.write(text)
    os.replace(tmp_path, args.out)
    print(f"[+] Wrote verified Devnet report to {os.path.relpath(args.out, REPO_ROOT)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
