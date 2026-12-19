#!/bin/sh
# Exercise component installation against checksummed fake releases.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
mkdir -p "$tmp/shim" "$tmp/assets"
cat >"$tmp/shim/curl" <<'SHIM'
#!/bin/sh
for arg in "$@"; do url=$arg; done
printf '%s\n' "$url" >>"$REMUDA_TEST_FETCH_LOG"
case "$url" in
*/releases/download/"${REMUDA_TEST_MISSING_TAG:-no-such-tag}"/*) exit 1 ;;
*/releases/download/node-v*/*) [ "${REMUDA_TEST_LEGACY_STABLE:-}" != 1 ] || exit 1 ;;
esac
cat "$REMUDA_TEST_ASSETS/${url##*/}"
SHIM
cat >"$tmp/shim/uname" <<'SHIM'
#!/bin/sh
case "$1" in
-s) echo Linux ;;
-m) echo x86_64 ;;
-o) echo GNU/Linux ;;
*) exit 1 ;;
esac
SHIM
chmod +x "$tmp/shim/curl" "$tmp/shim/uname"
export REMUDA_TEST_ASSETS="$tmp/assets" REMUDA_INSTALL_DIR="$tmp/bin"
export REMUDA_TEST_FETCH_LOG="$tmp/downloads"
export HOME="$tmp/home" XDG_DATA_HOME="$tmp/data" PATH="$tmp/shim:$PATH"
unset REMUDA_INSTALL_BUTLER PREFIX
cli_channel="$XDG_DATA_HOME/remuda/channel"
daemon_channel="$XDG_DATA_HOME/remuda/daemon-channel"

release() {
	mkdir -p "$tmp/pkg"
	printf '#!/bin/sh\necho remuda %s+build\n' "$1" >"$tmp/pkg/remuda"
	printf '#!/bin/sh\n[ "$1" = --version ] && echo remuda %s+build\n' "$1" >"$tmp/pkg/remuda-daemon"
	printf '#!/bin/sh\n[ "$1" = version ] && echo %s+%s\n' "$1" "${2:-build}" >"$tmp/pkg/remuda-session-host"
	chmod +x "$tmp/pkg/remuda" "$tmp/pkg/remuda-daemon" "$tmp/pkg/remuda-session-host"
	asset="remuda-$1-x86_64-unknown-linux-gnu.tar.gz"
	tar -czf "$REMUDA_TEST_ASSETS/$asset" -C "$tmp/pkg" remuda remuda-daemon remuda-session-host
	(
		cd "$REMUDA_TEST_ASSETS"
		if command -v sha256sum >/dev/null 2>&1; then sha256sum "$asset"; else shasum -a 256 "$asset"; fi
	) >>"$REMUDA_TEST_ASSETS/SHA256SUMS"
}

install() {
	REMUDA_INSTALL_COMPONENT=$1 REMUDA_CHANNEL=${2:-} sh "$root/docs/install.sh"
}

stable=9.9.9
nightly=9.9.10-nightly.20261204000000.abcdef1
next=9.9.10-nightly.20261205000000.abcdef2
release "$stable"
release "$nightly"
release "$next"
printf '{"stable":"%s","nightly":"%s"}\n' "$stable" "$nightly" >"$REMUDA_TEST_ASSETS/latest.json"

install cli stable
grep -q "/releases/download/node-v$stable/SHA256SUMS$" "$REMUDA_TEST_FETCH_LOG"
REMUDA_TEST_LEGACY_STABLE=1 install cli stable
grep -q "/releases/download/v$stable/remuda-$stable-x86_64-unknown-linux-gnu.tar.gz$" "$REMUDA_TEST_FETCH_LOG"
test -f "$REMUDA_INSTALL_DIR/.remuda-cli-only"
test ! -e "$REMUDA_INSTALL_DIR/remuda-daemon"
test ! -e "$REMUDA_INSTALL_DIR/remuda-session-host"
test ! -e "$daemon_channel"
cp "$REMUDA_INSTALL_DIR/remuda" "$tmp/cli"

install daemon nightly
test "$(cat "$cli_channel")" = stable
test "$(cat "$daemon_channel")" = nightly
cmp "$tmp/cli" "$REMUDA_INSTALL_DIR/remuda"
test "$("$REMUDA_INSTALL_DIR/remuda-daemon" --version)" = "remuda $nightly+build"
test "$("$REMUDA_INSTALL_DIR/remuda-session-host" version)" = "$nightly+build"
cp "$REMUDA_INSTALL_DIR/remuda-daemon" "$tmp/daemon"
cp "$REMUDA_INSTALL_DIR/remuda-session-host" "$tmp/host"

install cli
cmp "$tmp/daemon" "$REMUDA_INSTALL_DIR/remuda-daemon"
cmp "$tmp/host" "$REMUDA_INSTALL_DIR/remuda-session-host"
test ! -e "$REMUDA_INSTALL_DIR/remuda-daemon.prev"
test ! -e "$REMUDA_INSTALL_DIR/remuda-session-host.prev"

printf '{"stable":"%s","nightly":"%s"}\n' "$stable" "$next" >"$REMUDA_TEST_ASSETS/latest.json"
install daemon
test "$("$REMUDA_INSTALL_DIR/remuda-daemon" --version)" = "remuda $next+build"
cmp "$tmp/daemon" "$REMUDA_INSTALL_DIR/remuda-daemon.prev"
cmp "$tmp/host" "$REMUDA_INSTALL_DIR/remuda-session-host.prev"
cmp "$tmp/host" "$REMUDA_INSTALL_DIR/remuda-session-host-$nightly+build"
cmp "$tmp/cli" "$REMUDA_INSTALL_DIR/remuda"
test -f "$REMUDA_INSTALL_DIR/.remuda-cli-only"

install ''
test ! -e "$REMUDA_INSTALL_DIR/.remuda-cli-only"
test "$(cat "$daemon_channel")" = stable
test "$("$REMUDA_INSTALL_DIR/remuda-daemon" --version)" = "remuda $stable+build"

# Prepare an explicit release while the channel points at a different version.
# No installed binary or channel file is changed.
mkdir "$tmp/prepared"
: >"$REMUDA_TEST_FETCH_LOG"
prepare() (
	export REMUDA_STAGE_DAEMON=1 REMUDA_INSTALL_DIR="$1" REMUDA_INSTALL_VERSION="$nightly"
	install daemon nightly
)
prepare "$tmp/prepared"
test "$("$tmp/prepared/remuda-daemon" --version)" = "remuda $nightly+build"
test "$("$tmp/prepared/remuda-session-host" version)" = "$nightly+build"
test -s "$tmp/prepared/SHA256"
test "$(cat "$daemon_channel")" = stable
test "$("$REMUDA_INSTALL_DIR/remuda-daemon" --version)" = "remuda $stable+build"
if grep -Eq 'latest.json|/download/nightly/' "$REMUDA_TEST_FETCH_LOG"; then
	echo 'exact staging used a moving release' >&2
	exit 1
fi

# An exact request may not fall back to the moving alias when the tag fails.
mkdir "$tmp/missing"
: >"$REMUDA_TEST_FETCH_LOG"
if REMUDA_TEST_MISSING_TAG="$nightly" prepare "$tmp/missing"; then
	echo 'an exact request fell back to a moving release' >&2
	exit 1
fi
if grep -q '/download/nightly/' "$REMUDA_TEST_FETCH_LOG"; then
	echo 'missing exact release looked up the moving alias' >&2
	exit 1
fi
test -z "$(ls -A "$tmp/missing")"

# Activation must consume the prepared archive, with no fresh network lookup.
: >"$REMUDA_TEST_FETCH_LOG"
apply() (
	export REMUDA_APPLY_NODE_ARCHIVE="$tmp/prepared/node.tar.gz"
	export REMUDA_INSTALL_VERSION="$nightly" REMUDA_EXPECTED_NODE_SHA256="$1"
	install daemon nightly
)
if apply "$(printf '%064d' 0)"; then
	echo 'activation accepted the wrong archive hash' >&2
	exit 1
fi
test "$("$REMUDA_INSTALL_DIR/remuda-daemon" --version)" = "remuda $stable+build"
apply "$(cat "$tmp/prepared/SHA256")"
test ! -s "$REMUDA_TEST_FETCH_LOG"
test "$("$REMUDA_INSTALL_DIR/remuda-daemon" --version)" = "remuda $nightly+build"
install daemon stable

release 9.9.11 wrong
printf '{"stable":"9.9.11"}\n' >"$REMUDA_TEST_ASSETS/latest.json"
if install daemon stable >"$tmp/mismatch" 2>&1; then
	echo 'daemon installation accepted a different session host build' >&2
	exit 1
fi
grep -q 'daemon does not match session host build' "$tmp/mismatch"
test "$("$REMUDA_INSTALL_DIR/remuda-daemon" --version)" = "remuda $stable+build"
test "$("$REMUDA_INSTALL_DIR/remuda-session-host" version)" = "$stable+build"

if REMUDA_INSTALL_BUTLER=1 install cli stable; then
	echo 'CLI-only installation accepted a Butler opt-in' >&2
	exit 1
fi
echo 'check-install-components: ok'
