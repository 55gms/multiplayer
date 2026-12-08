#!/usr/bin/env bash
# The only command the GitHub Actions deploy key may run (forced command in
# /root/.ssh/authorized_keys). Installed by hand at /root/deploy-mp/entry.sh;
# copy it there again when this file changes. See README.md.
set -Eeuo pipefail

APP_DIR="${APP_DIR:-/root/multiplayer}"
STATE_DIR="${STATE_DIR:-/root/deploy-mp}"
SERVICE="gms-multiplayer"
LOG="$STATE_DIR/releases.log"
UNIT="/etc/systemd/system/$SERVICE.service"
# The Rust server: one binary per release in $BIN_DIR, and $CURRENT_BIN, the
# symlink the systemd unit runs, pointing at the checked-out release's.
BIN_DIR="$STATE_DIR/bin"
CURRENT_BIN="$STATE_DIR/multiplayer"
KEEP_BINS=5
export CARGO_TARGET_DIR="$STATE_DIR/target"
export PATH="$HOME/.cargo/bin:$PATH"

if ! command -v node >/dev/null && [ -s "$HOME/.nvm/nvm.sh" ]; then
  # shellcheck disable=SC1091
  . "$HOME/.nvm/nvm.sh"
fi

die() {
  echo "deploy: $*" >&2
  exit 1
}

healthy() {
  for _ in $(seq 1 20); do
    curl -sf "http://127.0.0.1:8093/api/mp/health" >/dev/null && return 0
    sleep 0.5
  done
  return 1
}

# Builds the Rust server for the checked-out release, once per sha, and points
# $CURRENT_BIN at it. Rolling back to a release built before is instant.
build() {
  local sha="$1" bin="$BIN_DIR/multiplayer-$1" channel
  if [ ! -x "$bin" ]; then
    if ! command -v rustup >/dev/null; then
      curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none >/dev/null
    fi
    channel="$(sed -n 's/^channel = "\(.*\)"$/\1/p' "$APP_DIR/rust-toolchain.toml")"
    rustup toolchain install "$channel" --profile minimal >/dev/null
    # Niced: the build shares the box with 55GMS and the running server.
    (cd "$APP_DIR" && nice -n 10 cargo build -q --release --locked --manifest-path rust/app/Cargo.toml)
    install -D -m 755 "$CARGO_TARGET_DIR/release/app" "$bin"
  fi
  ln -sfn "$bin" "$CURRENT_BIN.new"
  mv -T "$CURRENT_BIN.new" "$CURRENT_BIN"
  # Keep the newest few, always including the one now in use.
  ls -1t "$BIN_DIR"/multiplayer-* | tail -n +$((KEEP_BINS + 1)) | grep -vxF "$bin" | xargs -r rm -f || true
}

release() {
  local sha="$1"
  git -C "$APP_DIR" fetch -q origin
  git -C "$APP_DIR" checkout -q --detach "$sha"
  (cd "$APP_DIR" && npm ci --omit=dev --no-audit --no-fund >/dev/null)
  # Releases whose unit runs the Rust server need its binary. npm ci above
  # still matters for them: a unit set to `original` runs on Node.
  if grep -q "$CURRENT_BIN" "$APP_DIR/deploy/$SERVICE.service"; then
    build "$sha"
  fi
  # The unit follows the release, so rolling back to a Node release restores
  # the Node unit too.
  if ! cmp -s "$APP_DIR/deploy/$SERVICE.service" "$UNIT"; then
    install -m 644 "$APP_DIR/deploy/$SERVICE.service" "$UNIT"
    systemctl daemon-reload
  fi
  systemctl restart "$SERVICE"
}

read -r action sha _ <<<"${SSH_ORIGINAL_COMMAND:-status}"

case "$action" in
  status)
    echo "current: $(git -C "$APP_DIR" rev-parse HEAD)"
    echo "binary: $(readlink "$CURRENT_BIN" 2>/dev/null || echo none)"
    systemctl is-active "$SERVICE" || true
    tail -n 5 "$LOG" 2>/dev/null || true
    ;;
  deploy)
    [[ "${sha:-}" =~ ^[0-9a-f]{40}$ ]] || die "expected: deploy <40-character sha>"
    mkdir -p "$STATE_DIR"
    previous="$(git -C "$APP_DIR" rev-parse HEAD)"
    [ -z "$(git -C "$APP_DIR" status --porcelain)" ] || die "local changes in $APP_DIR"
    # Any failure from here on (a failed npm ci leaves no node_modules, a
    # failed cargo build no binary) puts the previous release back before
    # exiting.
    restore() {
      trap - ERR
      # A failure inside a ( subshell ) runs this there too: leave the
      # restore to the deploy itself, which sees the subshell fail.
      [ "$BASH_SUBSHELL" -eq 0 ] || exit 1
      echo "$(date -u +%FT%TZ) $sha failed" >>"$LOG"
      release "$previous" || true
      die "deploy of $sha failed; restored $previous"
    }
    trap restore ERR
    release "$sha"
    trap - ERR
    if healthy; then
      echo "$(date -u +%FT%TZ) $sha ok" >>"$LOG"
      echo "deployed $sha"
    else
      echo "$(date -u +%FT%TZ) $sha failed" >>"$LOG"
      release "$previous"
      healthy || die "health check failed, and the previous release did not come back either"
      die "health check failed; restored $previous"
    fi
    ;;
  *)
    die "unknown action: $action"
    ;;
esac
