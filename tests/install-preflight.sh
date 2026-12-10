#!/usr/bin/env bash
# fixture test for the Secure Boot preflight gate (installation/backend/lib/
# preflight.sh): Limine ships unsigned, so a box enforcing Secure Boot installs
# a system that then dies at a firmware security violation on first boot. the
# gate reads the SecureBoot efivar (last byte 1 = on) and aborts unless
# REDKU_ALLOW_SECUREBOOT=1. the efivar path is overridden with REDKU_SB_VAR, so
# we assert the byte parse and the override wiring against temp files without
# touching firmware.
# the mocks are single-quoted on purpose: they are shell snippets eval'd in a
# subshell and must not expand here.
# shellcheck disable=SC2016
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$here/.."
fail() { echo "FAIL: $1" >&2; exit 1; }
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# a SecureBoot efivar payload: 4-byte attribute prefix + a 1-byte state.
sb_var() { printf '\x06\x00\x00\x00%b' "$1" >"$tmp/sb"; printf '%s' "$tmp/sb"; }

# sb_enabled <REDKU_SB_VAR>: run redku_secureboot_enabled against that path,
# leaving the exit code in $rc (0 = Secure Boot on).
sb_enabled() {
  rc=0
  REDKU_SB_VAR="$1" ROOT="$root" bash -c '
    source "$ROOT/installation/backend/lib/preflight.sh"
    redku_secureboot_enabled
  ' || rc=$?
}

# --- last byte 1 -> enabled ----------------------------------------------------
sb_enabled "$(sb_var '\x01')"
[[ $rc -eq 0 ]] || fail "SecureBoot var ending in 0x01 must read as enabled (rc=$rc)"

# --- last byte 0 -> not enabled ------------------------------------------------
sb_enabled "$(sb_var '\x00')"
[[ $rc -ne 0 ]] || fail "SecureBoot var ending in 0x00 must read as not enabled"

# --- var absent -> not enabled (the common no-UEFI-var case) -------------------
sb_enabled "$tmp/does-not-exist"
[[ $rc -ne 0 ]] || fail "an absent SecureBoot var must read as not enabled"

# --- gate wiring: the exact preflight branch, driven with a real enabled var ---
# redku_preflight's own root/UEFI checks precede this branch and cannot be
# faked in a unit test (EUID is readonly), so we exercise the gate condition as
# written in preflight.sh against the REAL redku_secureboot_enabled: the
# REDKU_ALLOW_SECUREBOOT override decides whether an enabled box is blocked.
gate() {
  local allow=$1 var=$2
  REDKU_ALLOW_SECUREBOOT="$allow" REDKU_SB_VAR="$var" ROOT="$root" bash -c '
    source "$ROOT/installation/backend/lib/common.sh"
    source "$ROOT/installation/backend/lib/preflight.sh"
    if [[ ${REDKU_ALLOW_SECUREBOOT:-} != 1 ]] && redku_secureboot_enabled; then
      die "Secure Boot is enabled and Limine is unsigned"
    fi
    echo "preflight would proceed"
  ' 2>&1
}

on="$(sb_var '\x01')"
rc=0; out="$(gate '' "$on")" || rc=$?
[[ $rc -ne 0 ]] || fail "an enabled Secure Boot box must abort preflight when REDKU_ALLOW_SECUREBOOT is unset"
grep -qF 'Secure Boot is enabled' <<<"$out" || fail "the abort did not explain the Secure Boot failure"

rc=0; out="$(gate 1 "$on")" || rc=$?
[[ $rc -eq 0 ]] || fail "REDKU_ALLOW_SECUREBOOT=1 must let an enabled box through (rc=$rc): $out"
grep -qF 'preflight would proceed' <<<"$out" || fail "the override did not let preflight proceed"

# a box with Secure Boot OFF proceeds regardless of the override.
off="$(sb_var '\x00')"
rc=0; out="$(gate '' "$off")" || rc=$?
[[ $rc -eq 0 ]] || fail "a Secure Boot-off box must pass the gate without the override (rc=$rc): $out"


esp_mode() {
  REDKU_ESP_MODE=$1 AVAIL=$2 ROOT=$root bash -c '
    source "$ROOT/installation/backend/lib/common.sh"
    source "$ROOT/installation/backend/lib/preflight.sh"
    redku_resolve_esp_mode "$AVAIL"
  '
}

[[ $(esp_mode auto 6144) == dedicated ]] || fail "auto mode must avoid a 6 MiB shared ESP"
[[ $(esp_mode auto 8192) == shared ]] || fail "auto mode must share an ESP with 8 MiB free"
[[ $(esp_mode dedicated 0) == dedicated ]] || fail "explicit dedicated mode must not require shared ESP space"
rc=0; out=$(esp_mode shared 6144 2>&1) || rc=$?
[[ $rc -ne 0 ]] || fail "explicit shared mode must refuse a 6 MiB ESP"
grep -q 'needs >= 8 MiB' <<<"$out" || fail "shared-mode refusal lacks the 8 MiB explanation"
echo "install-preflight: all checks passed"
