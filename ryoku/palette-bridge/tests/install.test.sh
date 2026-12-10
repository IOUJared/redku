#!/usr/bin/env bash
set -euo pipefail

project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
test_root=$(mktemp -d /tmp/redku-palette-core-install.XXXXXX)
trap 'rm -rf "$test_root"' EXIT
fake_bin="$test_root/bin"
service_log="$test_root/service.log"
mkdir -p "$fake_bin" "$test_root/home/.config/systemd/user"

cat > "$fake_bin/go" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
output=
[[ -f go.mod ]] || { printf 'build started outside the Go module\n' >&2; exit 1; }
while (($#)); do
  if [[ $1 == -o ]]; then
    output=$2
    break
  fi
  shift
done
[[ -n $output ]]
printf '#!/usr/bin/env bash\nexit 0\n' > "$output"
chmod +x "$output"
EOF

cat > "$fake_bin/redku-host" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$FAKE_SERVICE_LOG"
if [[ $* == "svc --user is-enabled redku-spicetify-palette.service" ||
      $* == "svc --user is-enabled spiceflow.service" ]]; then
  exit 0
fi
EOF
printf '#!/usr/bin/env bash\nexit 0\n' > "$fake_bin/redku"
printf '#!/usr/bin/env bash\nexit 0\n' > "$fake_bin/ryogami"
chmod +x "$fake_bin/go" "$fake_bin/redku-host" "$fake_bin/redku" "$fake_bin/ryogami"

(cd "$test_root"
HOME="$test_root/home" \
XDG_CONFIG_HOME="$test_root/home/.config" \
FAKE_SERVICE_LOG="$service_log" \
PATH="$fake_bin:$PATH" \
  "$project_root/install.sh"
)

test -x "$test_root/home/.local/bin/redku-palette-bridge"
test -x "$test_root/home/.local/bin/redku-palette-bridge-doctor"
test -x "$test_root/home/.local/bin/redku-palette-bridge-remove-integrations"
cmp "$project_root/doctor.sh" "$test_root/home/.local/bin/redku-palette-bridge-doctor"
grep -Fxq "ExecStart=$test_root/home/.local/bin/redku-palette-bridge" \
  "$test_root/home/.config/systemd/user/redku-palette-bridge.service"
grep -Fxq -- 'svc --user daemon-reload' "$service_log"
grep -Fxq -- 'svc --user disable --now redku-spicetify-palette.service' "$service_log"
grep -Fxq -- 'svc --user disable --now spiceflow.service' "$service_log"
! grep -Fq -- 'svc --user enable --now redku-palette-bridge.service' "$service_log"

cmp "$project_root/vesktop/quickcss.sh" \
  "$test_root/home/.local/share/redku/palette-bridge/vesktop/quickcss.sh"
# Invoke the copied executable outside the checkout to exercise helper lookup.
mkdir -p "$test_root/home/.config/vesktop/settings"
printf '/* user css */\n/* redku-palette-bridge:begin */\n:root { --ryo-bridge-enabled: 1; }\n/* redku-palette-bridge:end */\n' \
  > "$test_root/home/.config/vesktop/settings/quickCss.css"
(cd "$test_root"
HOME="$test_root/home" XDG_CONFIG_HOME="$test_root/home/.config" \
XDG_STATE_HOME="$test_root/home/.local/state" PATH="$fake_bin:$PATH" \
  "$test_root/home/.local/bin/redku-palette-bridge-remove-integrations" --vesktop
)
grep -Fxq '/* user css */' "$test_root/home/.config/vesktop/settings/quickCss.css"
! grep -Fq -- '--ryo-bridge-enabled' "$test_root/home/.config/vesktop/settings/quickCss.css"

printf 'PASS: core installer migrates legacy services and leaves the canonical unit opt-in\n'
