#!/usr/bin/env bash
# Build the server from a git ref on the host and install the binary.
# Run from the repo on your own machine:
#
#   deploy/build-server.sh lib@192.168.0.111 [ref]      (ref defaults to HEAD)
#
# Builds on the host itself (Rust via rustup for the login user), so the
# binary matches its OS. Restarts the service if it's running.
set -euo pipefail
HOST="$1"; REF="${2:-HEAD}"
SSH=(ssh -i "$HOME/.ssh/sharesticky_server" -o IdentitiesOnly=yes -o BatchMode=yes "$HOST")

echo "== sending server/ at $(git rev-parse --short "$REF")"
git archive "$REF" server | "${SSH[@]}" 'rm -rf ~/sharesticky-src && mkdir -p ~/sharesticky-src && tar -x -C ~/sharesticky-src'

"${SSH[@]}" bash -s <<'EOF'
set -euo pipefail
if [ ! -x ~/.cargo/bin/cargo ]; then
  echo "== installing Rust"
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --no-modify-path
fi
echo "== building"
~/.cargo/bin/cargo build --release --locked --manifest-path ~/sharesticky-src/server/Cargo.toml 2>&1 | tail -3
sudo install -m 755 ~/sharesticky-src/server/target/release/sharesticky-server /usr/local/bin/sharesticky-server
sudo systemctl try-restart sharesticky-server
echo "installed; server: $(systemctl is-active sharesticky-server || true)"
EOF
