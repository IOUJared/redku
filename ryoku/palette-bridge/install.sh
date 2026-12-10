#!/usr/bin/env bash
set -euo pipefail

project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

command -v redku-host >/dev/null || {
  printf 'redku-host is required to manage the palette bridge service\n' >&2
  exit 1
}

migrate_legacy_services() {
  local legacy_unit
  redku-host svc --user daemon-reload
  for legacy_unit in redku-spicetify-palette.service spiceflow.service; do
    if redku-host svc --user is-enabled "$legacy_unit" >/dev/null 2>&1; then
      redku-host svc --user disable --now "$legacy_unit"
      printf 'Disabled legacy %s (its unit file was preserved)\n' "$legacy_unit"
    fi
  done
}

if [[ "$project_root" == /usr/share/redku/palette-bridge &&
      -x /usr/bin/redku-palette-bridge ]]; then
  migrate_legacy_services
  printf 'The packaged redku-palette-bridge.service is ready to enable.\n'
  exit 0
fi

command -v go >/dev/null || {
  printf 'Go is required only for a checkout install; install the redku-palette-bridge package on a release system.\n' >&2
  exit 1
}

bin_dir="$HOME/.local/bin"
unit_dir="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
install -d "$bin_dir" "$unit_dir"
(cd "$project_root" && go build -trimpath -ldflags='-s -w' -o "$bin_dir/redku-palette-bridge" .)
install -m 0755 "$project_root/doctor.sh" "$bin_dir/redku-palette-bridge-doctor"
install -m 0755 "$project_root/remove-integrations.sh" "$bin_dir/redku-palette-bridge-remove-integrations"
install -Dm0644 "$project_root/vesktop/quickcss.sh" \
  "$bin_dir/../share/redku/palette-bridge/vesktop/quickcss.sh"
sed "s|^ExecStart=.*|ExecStart=$bin_dir/redku-palette-bridge|" \
  "$project_root/packaging/systemd/redku-palette-bridge.service" > "$unit_dir/redku-palette-bridge.service"
migrate_legacy_services
printf 'Installed redku-palette-bridge.service (enable it when ready).\n'
