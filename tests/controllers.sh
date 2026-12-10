#!/usr/bin/env bash
# fixture test for controller and Bluetooth-adapter support: asserts the shipped
# policy, not its opposite. no hardware is touched and no root is needed; every
# check reads the repo's own package sets and modprobe drop-ins.
#
# each assertion here stands for a failure that is silent on the build host and
# only shows up as "my controller does not work" on a user's machine:
#
#   - ERTM back on             -> Xbox pads never finish pairing over Bluetooth
#   - autosuspend back on      -> Bluetooth headsets drop seconds after they
#                                 connect, reconnect, and drop again
#   - a driver left in the AUR -> `redku update` is pacman and can never install
#                                 it, so a box that missed the one-shot build
#                                 stays broken with no route to a fix
#   - xone shipped by default  -> blacklists xpad AND mt76x2u, taking wired Xbox
#                                 pads, every XInput off-brand, and MediaTek USB
#                                 WiFi down with it
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$here/.."

base="$repo/system/packages/base.packages"
aur="$repo/system/packages/aur.packages"
ertm="$repo/system/hardware/input/99-redku-controller.conf"
autosuspend="$repo/system/hardware/bluetooth/99-redku-bt-autosuspend.conf"

fails=0
fail() { printf 'FAIL: %s\n' "$1" >&2; fails=$((fails + 1)); }

# a package set lists a name only as its own bare line, never as a substring of
# another entry or inside a comment.
listed() { grep -qxF "$1" "$2"; }

# ---- Xbox pads pair over Bluetooth ------------------------------------------

[[ -f $ertm ]] || fail "the ERTM drop-in is missing: $ertm"

if [[ -f $ertm ]]; then
  grep -qE '^options bluetooth disable_ertm=1$' "$ertm" ||
    fail 'the drop-in no longer sets disable_ertm=1, so Xbox pads will not pair'
fi

# ---- Bluetooth audio links survive the controller's autosuspend -------------

[[ -f $autosuspend ]] || fail "the btusb autosuspend drop-in is missing: $autosuspend"

if [[ -f $autosuspend ]]; then
  grep -qE '^options btusb enable_autosuspend=0$' "$autosuspend" ||
    fail 'the drop-in no longer sets btusb enable_autosuspend=0, so headsets drop seconds after connecting'
fi

# ---- the drivers a machine must have ----------------------------------------

for p in xpadneo-dkms game-devices-udev broadcom-bt-firmware; do
  listed "$p" "$base" || fail "$p is not in base.packages"
done

# ---- nothing controller-shaped may sit in the AUR set -----------------------

for p in xpadneo-dkms game-devices-udev broadcom-bt-firmware dualsensectl; do
  listed "$p" "$aur" &&
    fail "$p is in aur.packages, where \`redku update\` can never reach it"
done

# The package lists are read at runtime, so they must keep real entries.
[[ $(grep -cvE '^\s*(#|$)' "$aur") -gt 0 ]] ||
  fail 'aur.packages is empty; nothing names the AUR packages to install'

# ---- opt-in packages stay opt-in --------------------------------------------

# dualsensectl is a control tool for a device most machines do not have.
listed dualsensectl "$base" &&
  fail 'dualsensectl is in base.packages; it is a control tool, not a driver'

# xone is the dongle driver. it ships `blacklist xpad` and `blacklist mt76x2u`,
# and upstream's own README says installing it disables xpad, so it must never
# arrive by default. its firmware is Microsoft-licensed and cannot be
# redistributed in a signed repo either.
for p in xone-dkms xone-dongle-firmware; do
  listed "$p" "$base" && fail "$p is in base.packages; it blacklists xpad and mt76x2u"
done

if ((fails)); then
  printf '\n%d check(s) failed\n' "$fails" >&2
  exit 1
fi

printf 'PASS: controllers and Bluetooth adapters ship as intended\n'
