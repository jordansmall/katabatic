#!/usr/bin/env bash
# PROTOTYPE: serve the Dashboard variants on http://127.0.0.1:8097/?variant=A (B, C, D).
#   prototype-run.sh            a fake, live-fed State root (wiped and rewritten each run)
#   prototype-run.sh --real     your own State root, read-only (~/.local/state/katabatic)
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)
listen=${LISTEN:-127.0.0.1:8097}
cargo build --quiet --manifest-path "$repo/Cargo.toml" --bin katabatic-dashboard
if [[ ${1:-} == --real ]]; then
  root=${STATE_ROOT:-$HOME/.local/state/katabatic}
else
  root=${TMPDIR:-/tmp}/katabatic-dashboard-prototype-state
  "$here/prototype-fake-state.sh" "$root" &
  feeder=$!
  trap 'kill $feeder 2>/dev/null' EXIT
  sleep 1
fi
echo "open http://$listen/?variant=A   (← → or the bottom bar to switch)"
KATABATIC_DASHBOARD_PROTOTYPE=1 "$repo/target/debug/katabatic-dashboard" --state-root "$root" --listen "$listen"
