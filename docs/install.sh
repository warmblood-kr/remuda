#!/bin/sh
# remuda installer — also the upgrader. `remuda upgrade` re-runs this exact
# script, so there is one download-and-verify path rather than two.
# remuda-install-components-v1
#
#   curl -fsSL https://warmblood-kr.github.io/remuda/install.sh | REMUDA_CHANNEL=nightly REMUDA_INSTALL_BUTLER=1 sh
#
#   REMUDA_CHANNEL=stable|nightly   default: the channel already installed, else stable
#   REMUDA_INSTALL_COMPONENT=cli|daemon|all   default: all
#   REMUDA_INSTALL_DIR=<dir>        default: ~/.local/bin (Termux: $PREFIX/bin)
#   REMUDA_INSTALL_BUTLER=1         also install warmblood-kr/remuda-butler with all
#
# Windows has its own installer, docs/install.ps1, because a `uname` case arm
# cannot run there. The two hold disjoint halves of one platform list and
# `scripts/check-install.py` fails the build if either half drifts from the
# release matrix. See docs/steps/010.

set -eu

REPO=warmblood-kr/remuda
INDEX=https://warmblood-kr.github.io/remuda/latest.json

die() {
	echo "install.sh: $*" >&2
	exit 1
}

component="${REMUDA_INSTALL_COMPONENT:-all}"
case "$component" in
cli | daemon | all) ;;
*) die "unknown install component '$component' — cli, daemon or all" ;;
esac
if [ "$component" != all ] && [ "${REMUDA_INSTALL_BUTLER:-}" = 1 ]; then
	die "REMUDA_INSTALL_BUTLER requires the all component"
fi

report_progress() {
	if [ "${REMUDA_UPDATE_PROGRESS:-}" = 1 ]; then
		printf 'remuda-update-v1 %s\n' "$1" >&2
	fi
}

if [ -n "${REMUDA_APPLY_NODE_ARCHIVE:-}" ]; then
	:
elif command -v curl >/dev/null 2>&1; then
	fetch() {
		if [ "${REMUDA_STAGE_DAEMON:-}" = 1 ]; then
			curl -q -fsSL --connect-timeout 15 --max-time 120 --proto '=https' --proto-redir '=https' "$1"
		else
			curl -fsSL "$1"
		fi
	}
elif command -v wget >/dev/null 2>&1 && [ "${REMUDA_STAGE_DAEMON:-}" != 1 ]; then
	fetch() { wget -qO- "$1"; }
else
	[ "${REMUDA_STAGE_DAEMON:-}" != 1 ] || die "candidate preparation needs curl"
	die "need curl or wget"
fi

# `sha256sum` on Linux, `shasum` on macOS. No fallback: a checksum step that
# quietly skips verification is worse than one that stops.
if command -v sha256sum >/dev/null 2>&1; then
	sha256() { sha256sum "$@"; }
elif command -v shasum >/dev/null 2>&1; then
	sha256() { shasum -a 256 "$@"; }
else
	die "need sha256sum or shasum to verify the download"
fi

data_dir="${XDG_DATA_HOME:-$HOME/.local/share}/remuda"
channel_file="$data_dir/channel"
[ "$component" != daemon ] || channel_file="$data_dir/daemon-channel"

channel="${REMUDA_CHANNEL:-}"
if [ -z "$channel" ]; then
	for file in "$channel_file" "$data_dir/channel"; do
		[ ! -r "$file" ] || channel=$(cat "$file")
		[ -z "$channel" ] || break
	done
fi
channel="${channel:-stable}"
case "$channel" in
stable | nightly) ;;
*) die "unknown channel '$channel' — stable or nightly" ;;
esac

# The triples here must match the release workflow's build matrix exactly, or a
# platform this script offers has no asset to download. `scripts/check-install.py`
# fails the build when they drift.
os=$(uname -s)
arch=$(uname -m)
# Termux runs on Android but normally reports Linux from `uname -s`. Its
# package prefix or `uname -o` identifies the Android environment explicitly.
termux=no
case "${PREFIX:-}" in
*com.termux*) termux=yes ;;
esac
if [ "$termux" != yes ]; then
	os_type=$(uname -o 2>/dev/null || true)
	[ "$os_type" = Android ] && termux=yes
fi
if [ "$termux" = yes ]; then
	os=Android
fi
case "$os/$arch" in
Linux/x86_64) target=x86_64-unknown-linux-gnu ;;
Android/aarch64|Android/arm64) target=aarch64-linux-android ;;
Darwin/arm64) target=aarch64-apple-darwin ;;
*)
	if [ "$channel" = nightly ]; then
		case "$os/$arch" in
		Linux/aarch64|Linux/arm64)
			die "no nightly build for aarch64-linux (ARM Linux) — build from source: cargo install --git https://github.com/$REPO"
			;;
		Darwin/x86_64|Darwin/i386)
			die "no nightly build for x86_64-apple-darwin (Intel macOS) — build from source: cargo install --git https://github.com/$REPO"
			;;
		esac
	fi
	die "no prebuilt binary for $os/$arch — build from source: cargo install --git https://github.com/$REPO"
	;;
esac

pinned=${REMUDA_INSTALL_VERSION:-}
stage=${REMUDA_STAGE_DAEMON:-}
prepared_archive=${REMUDA_APPLY_NODE_ARCHIVE:-}
if [ -n "$stage$pinned$prepared_archive" ]; then
	[ "$component" = daemon ] && [ -n "$pinned" ] ||
		die "an exact release requires daemon preparation or activation"
	case "$stage:$prepared_archive" in
	1:) ;;
	:/*) ;;
	*) die "choose preparation or an absolute prepared archive path" ;;
	esac
	case "$channel/$pinned" in
	nightly/*-nightly.*) ;;
	stable/*-nightly.* | nightly/*) die "specified release does not belong to $channel" ;;
	esac
fi
version=$pinned
if [ -z "$version" ]; then
	version=$(fetch "$INDEX" | tr -d ' \n\r\t' | sed -n "s/.*\"$channel\":\"\([^\"]*\)\".*/\1/p")
fi
# "0.0.0" is a placeholder, not a version: the field being present ("0.0.0"
# passes -n) is not the same question as whether it names a real release.
if [ -z "$version" ] || [ "$version" = 0.0.0 ]; then
	if [ "$channel" = stable ]; then
		die "no stable version published at $INDEX — install nightly instead: curl -fsSL https://warmblood-kr.github.io/remuda/install.sh | REMUDA_CHANNEL=nightly sh"
	fi
	die "no '$channel' version published at $INDEX"
fi

# latest.json is public input. Validate before using the value as a tag or URL
# path component; the release workflow and prune job accept this same shape.
if ! printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-nightly\.[0-9]{14}\.[0-9a-f]{7})?$'; then
	die "invalid '$channel' version in $INDEX: '$version'"
fi

case "$channel" in
stable) tag="node-v$version" ;;
nightly) tag=$version ;;
esac

base="https://github.com/$REPO/releases/download/$tag"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM

if [ -n "$prepared_archive" ]; then
	checksum=${REMUDA_EXPECTED_NODE_SHA256:-}
	printf '%s\n' "$checksum" | grep -Eq '^[0-9a-fA-F]{64}$' ||
		die "invalid prepared archive checksum"
	[ -f "$prepared_archive" ] && [ ! -L "$prepared_archive" ] ||
		die "prepared archive is missing or is a symbolic link"
	asset="remuda-$version-$target.tar.gz"
	printf '%s  %s\n' "$checksum" "$asset" >"$tmp/SHA256SUMS"
	cp "$prepared_archive" "$tmp/$asset"
elif fetch "$base/SHA256SUMS" >"$tmp/SHA256SUMS" 2>/dev/null; then
	asset="remuda-$version-$target.tar.gz"
elif [ -n "$pinned" ]; then
	die "cannot fetch checksums for the exact release $pinned"
elif [ "$channel" = nightly ]; then
	# Migration bridge for an index published before nightly releases became
	# immutable version tags. New indexes resolve above; old ones still install
	# from the compatibility alias until the first versioned index is published.
	tag=nightly
	base="https://github.com/$REPO/releases/download/$tag"
	fetch "$base/SHA256SUMS" >"$tmp/SHA256SUMS" || die "cannot download $base/SHA256SUMS"
	asset=$(awk -v t="$target" '{ n = $2; sub(/^\.\//, "", n); if (n ~ ("^remuda-.*-" t "\\.tar\\.gz$")) print n }' "$tmp/SHA256SUMS" | head -n1)
	[ -n "$asset" ] || die "no nightly build published for $target"
	version=${asset#remuda-}
	version=${version%-$target.tar.gz}
else
	# Retain access to stable releases published under the original tags.
	base="https://github.com/$REPO/releases/download/v$version"
	fetch "$base/SHA256SUMS" >"$tmp/SHA256SUMS" || die "cannot download node-v$version or v$version checksums"
	asset="remuda-$version-$target.tar.gz"
fi

if [ -z "$prepared_archive" ]; then
	report_progress "download 0 ?"
	echo "install.sh: fetching remuda $version ($channel, $target)" >&2
	fetch "$base/$asset" >"$tmp/$asset" || die "cannot download $base/$asset"
fi

report_progress verifying
cd "$tmp" || die "cannot enter $tmp"
# Exact string equality on the filename, not a regex match: the asset name is
# full of dots, and `sha256sum ./*` writes a `./` prefix that a naive pattern
# misses entirely — which is how this line was found, by installing for real.
awk -v want="$asset" '{ sub(/^\.\//, "", $2); if ($2 == want) print $1 "  " $2 }' \
	SHA256SUMS >expected
[ -s expected ] || die "$asset is not listed in SHA256SUMS"
sha256 -c expected >/dev/null || die "checksum mismatch on $asset — refusing to install"
report_progress installing
tar -xzf "$asset"
[ "$component" = daemon ] || [ -f remuda ] || die "$asset does not contain ./remuda"

host=remuda-session-host
[ -f "$host" ] || host=
daemon=
if [ -e remuda-daemon ] || [ -L remuda-daemon ]; then
	[ -f remuda-daemon ] && [ ! -L remuda-daemon ] && [ -x remuda-daemon ] &&
		[ -n "$host" ] && [ ! -L "$host" ] && [ -x "$host" ] ||
		die "$asset does not contain a valid daemon and session host pair"
	daemon=remuda-daemon
	if [ "$component" != cli ]; then
		build=$(./remuda-session-host version) || die "cannot read session host build"
		case "$build" in "$version"+?*) ;; *) die "session host build does not match release version" ;; esac
		case "$build" in *[!A-Za-z0-9._+-]*) die "invalid session host build identifier" ;; esac
		[ "${#build}" -le 200 ] || die "invalid session host build identifier"
		got=$(./remuda-daemon --version) || die "cannot read daemon build"
		[ "$got" = "remuda $build" ] || die "daemon does not match session host build"
	fi
elif [ "$component" != all ]; then
	die "$asset predates separate CLI and daemon installation"
fi

if [ "$stage" = 1 ]; then
	destination=${REMUDA_INSTALL_DIR:-}
	case "$destination" in /*) ;; *) die "candidate directory must be absolute" ;; esac
	[ -d "$destination" ] && [ ! -L "$destination" ] &&
		[ -z "$(ls -A "$destination")" ] || die "candidate directory must be empty"
	[ -f remuda ] && [ ! -L remuda ] && [ -x remuda ] ||
		die "candidate is missing its companion CLI"
	[ "$(./remuda --version)" = "remuda $build" ] || die "candidate CLI does not match daemon build"
	cp -p remuda "$daemon" "$host" "$destination/"
	cp "$asset" "$destination/node.tar.gz"
	awk '{ print $1 }' expected >"$destination/SHA256"
	exit 0
fi

install_dir_default="$HOME/.local/bin"
if [ "$termux" = yes ] && [ -n "${PREFIX:-}" ]; then
	install_dir_default="$PREFIX/bin"
fi
install_dir="${REMUDA_INSTALL_DIR:-$install_dir_default}"
if [ "$component" = all ] && [ -z "$daemon" ] &&
	{ [ -e "$install_dir/remuda-daemon" ] || [ -L "$install_dir/remuda-daemon" ]; }; then
	die "this release predates the installed dedicated daemon; select a release with a daemon and session host pair"
fi
mkdir -p "$install_dir" "$data_dir"
marker="$install_dir/.remuda-cli-only"
if [ "$component" != daemon ] && { [ -e "$marker" ] || [ -L "$marker" ]; }; then
	[ -f "$marker" ] && [ ! -L "$marker" ] || die "invalid CLI-only marker: $marker"
fi

# A new macOS GUI archive must opt into a bounded build-ID probe. Old archives
# have none of these members and keep the original installation path.
gui_deferred=no
stage_gui() {
	[ "$target" = aarch64-apple-darwin ] || return 0
	present=no
	for f in remuda-gui remuda-gui.contract remuda-gui.build remuda-installer-probe; do
		if [ -e "$f" ] || [ -L "$f" ]; then present=yes; fi
	done
	[ "$present" = yes ] || return 0
	for f in remuda remuda-session-host remuda-gui remuda-installer-probe; do
		[ -f "$f" ] && [ ! -L "$f" ] && [ -x "$f" ] || die "GUI archive has invalid $f"
	done
	for f in remuda-gui.contract remuda-gui.build; do
		[ -f "$f" ] && [ ! -L "$f" ] || die "GUI archive has invalid $f"
	done
	printf '%s\n' remuda-gui-archive-v1 >"$tmp/gui-contract-expected"
	cmp -s remuda-gui.contract "$tmp/gui-contract-expected" || die "unsupported GUI archive contract"
	[ "$(wc -c < remuda-gui.build)" -le 201 ] || die "invalid GUI build identifier"
	gui_build=$(cat remuda-gui.build)
	printf '%s\n' "$gui_build" >"$tmp/gui-build-expected"
	cmp -s remuda-gui.build "$tmp/gui-build-expected" || die "invalid GUI build identifier"
	printf '%s\n' "$gui_build" | LC_ALL=C grep -Eq '^[A-Za-z0-9._+-]+$' || die "invalid GUI build identifier"
	case "$gui_build" in "$version"+?*) ;; *) die "GUI build does not match release version" ;; esac
	for spec in "--verify-cli:remuda" "--verify-host:remuda-session-host" "--verify:remuda-gui"; do
		mode=${spec%%:*}
		file=${spec#*:}
		REMUDA_RUNTIME_DIR="$tmp/probe-runtime" XDG_CONFIG_HOME="$tmp/probe-config" \
			XDG_DATA_HOME="$tmp/probe-data" XDG_STATE_HOME="$tmp/probe-state" \
			XDG_CACHE_HOME="$tmp/probe-cache" REMUDA_NO_UPDATE_CHECK=1 \
			"$tmp/remuda-installer-probe" "$mode" --verified-archive-v1 "$tmp/$file" "$gui_build" || die "GUI archive build verification failed ($file)"
	done
	# A retained host named for this build must not silently hide different bits.
	kept_host="$install_dir/remuda-session-host-$gui_build"
	if [ -e "$kept_host" ] || [ -L "$kept_host" ]; then
		[ -f "$kept_host" ] && [ ! -L "$kept_host" ] && cmp -s remuda-session-host "$kept_host" || die "retained host build collision: $kept_host"
	fi
	# Identical current CLI or host bytes establish one side of the installed pair.
	if [ -f "$install_dir/remuda" ] && [ ! -L "$install_dir/remuda" ] && cmp -s remuda "$install_dir/remuda" && { [ -e "$install_dir/remuda-session-host" ] || [ -L "$install_dir/remuda-session-host" ]; }; then
		[ -f "$install_dir/remuda-session-host" ] && [ ! -L "$install_dir/remuda-session-host" ] && cmp -s remuda-session-host "$install_dir/remuda-session-host" || die "installed host conflicts with this CLI build"
	fi
	if [ -f "$install_dir/remuda-session-host" ] && [ ! -L "$install_dir/remuda-session-host" ] && cmp -s remuda-session-host "$install_dir/remuda-session-host" && { [ -e "$install_dir/remuda" ] || [ -L "$install_dir/remuda" ]; }; then
		[ -f "$install_dir/remuda" ] && [ ! -L "$install_dir/remuda" ] && cmp -s remuda "$install_dir/remuda" || die "installed CLI conflicts with this host build"
	fi
	gui_hash_file() {
		sha256 <"$1" >"$tmp/gui-hash" || return 1
		gui_hash=$(awk 'NR == 1 { print $1 }' "$tmp/gui-hash")
		[ "${#gui_hash}" -eq 64 ] && printf '%s\n' "$gui_hash" | LC_ALL=C grep -Eq '^[0-9a-f]{64}$' || return 1
		printf '%s\n' "$gui_hash"
	}
	provenance="$tmp/gui-provenance"
	printf 'remuda-gui-provenance-v1\nbuild %s\n' "$gui_build" >"$provenance"
	for file in remuda remuda-session-host remuda-gui; do
		gui_hash=$(gui_hash_file "$file") || die "cannot hash $file"
		printf '%s %s\n' "$file" "$gui_hash" >>"$provenance"
	done

	# Do not follow managed-directory symlinks or overwrite any published entry.
	store="$install_dir/.remuda-gui"
	builds="$store/builds"
	slot="$builds/build-$gui_build"
	for dir in "$store" "$builds" "$slot"; do
		[ ! -L "$dir" ] || die "managed GUI path is a symlink: $dir"
		[ ! -e "$dir" ] || [ -d "$dir" ] || die "managed GUI path is not a directory: $dir"
	done
	old_present=no
	old_known=no
	for file in remuda remuda-session-host; do
		if [ -e "$install_dir/$file" ] || [ -L "$install_dir/$file" ]; then
			old_present=yes
			if [ -f "$install_dir/$file" ] && [ ! -L "$install_dir/$file" ] && cmp -s "$file" "$install_dir/$file"; then old_known=yes; fi
		fi
	done
	# Previous managed manifests identify matching old pairs without executing them.
	if [ "$old_present" = yes ] && [ "$old_known" = no ] && [ -d "$builds" ] && [ ! -L "$store" ] && [ ! -L "$builds" ] && [ -f "$install_dir/remuda" ] && [ ! -L "$install_dir/remuda" ] && [ -f "$install_dir/remuda-session-host" ] && [ ! -L "$install_dir/remuda-session-host" ]; then
		old_cli_hash=$(gui_hash_file "$install_dir/remuda") || old_cli_hash=
		old_host_hash=$(gui_hash_file "$install_dir/remuda-session-host") || old_host_hash=
		checked=0
		for prior in "$builds"/build-*; do
			[ -n "$old_cli_hash" ] && [ -n "$old_host_hash" ] || break
			[ -e "$prior" ] || [ -L "$prior" ] || continue
			checked=$((checked + 1))
			[ "$checked" -le 256 ] || break
			[ -d "$prior" ] && [ ! -L "$prior" ] && [ -f "$prior/provenance" ] && [ ! -L "$prior/provenance" ] && [ -f "$prior/remuda-gui" ] && [ ! -L "$prior/remuda-gui" ] && [ -x "$prior/remuda-gui" ] || continue
			[ "$(wc -c < "$prior/provenance")" -le 512 ] || continue
			prior_build=${prior##*/build-}
			[ "${#prior_build}" -le 200 ] && printf '%s\n' "$prior_build" | LC_ALL=C grep -Eq '^[A-Za-z0-9._+-]+$' || continue
			printf 'remuda-gui-provenance-v1\nbuild %s\nremuda %s\nremuda-session-host %s\n' "$prior_build" "$old_cli_hash" "$old_host_hash" >"$tmp/old-gui-header"
			head -n 4 "$prior/provenance" >"$tmp/prior-header" || continue
			cmp -s "$tmp/old-gui-header" "$tmp/prior-header" || continue
			old_gui_hash=$(gui_hash_file "$prior/remuda-gui") || continue
			cat "$tmp/old-gui-header" >"$tmp/old-gui-provenance"
			printf 'remuda-gui %s\n' "$old_gui_hash" >>"$tmp/old-gui-provenance"
			if cmp -s "$tmp/old-gui-provenance" "$prior/provenance"; then old_known=yes; break; fi
		done
	fi
	if [ "$old_present" = yes ] && [ "$old_known" = no ]; then
		[ ! -e "$slot" ] && [ ! -L "$slot" ] || die "cannot safely select existing GUI slot for an unverified installed pair: $slot"
		gui_deferred=yes
		echo "install.sh: installed CLI/host provenance is unknown; will stage GUI after installing the verified pair" >&2
		return 0
	fi
	slot_new=no
	for dir in "$store" "$builds" "$slot"; do
		[ ! -L "$dir" ] || die "managed GUI path is a symlink: $dir"
		if [ -e "$dir" ]; then
			[ -d "$dir" ] || die "managed GUI path is not a directory: $dir"
		else
			mkdir "$dir" || die "cannot create managed GUI directory: $dir"
			[ "$dir" != "$slot" ] || slot_new=yes
		fi
	done
	installed="$slot/remuda-gui"
	manifest="$slot/provenance"
	if [ "$slot_new" = no ] || [ -e "$installed" ] || [ -L "$installed" ]; then
		[ -f "$manifest" ] && [ ! -L "$manifest" ] && cmp -s "$provenance" "$manifest" && [ -f "$installed" ] && [ ! -L "$installed" ] && [ -x "$installed" ] && cmp -s remuda-gui "$installed" || die "managed GUI collision or incomplete slot; inspect before retry: $slot"
		return 0
	fi
	manifest_stage=$(mktemp "$slot/.manifest.XXXXXXXX") || die "cannot stage GUI provenance: $slot"
	if ! cp "$provenance" "$manifest_stage" || ! chmod 644 "$manifest_stage" || ! ln "$manifest_stage" "$manifest" 2>/dev/null; then
		rm -f "$manifest_stage"
		die "cannot publish GUI provenance; inspect before retry: $slot"
	fi
	rm -f "$manifest_stage"
	stage=$(mktemp "$slot/.incoming.XXXXXXXX") || die "cannot stage managed GUI: $slot"
	if ! cp remuda-gui "$stage" || ! chmod 755 "$stage"; then
		rm -f "$stage"
		die "cannot prepare managed GUI: $slot"
	fi
	if ! ln "$stage" "$installed" 2>/dev/null; then
		rm -f "$stage"
		# Another cooperating installer may have published the same bytes.
		[ -f "$manifest" ] && [ ! -L "$manifest" ] && cmp -s "$provenance" "$manifest" && [ -f "$installed" ] && [ ! -L "$installed" ] && [ -x "$installed" ] && cmp -s remuda-gui "$installed" || die "managed GUI collision or incomplete slot; inspect before retry: $slot"
		return 0
	fi
	rm -f "$stage"
}

# A legacy GUI archive belongs to the combined installation.
case "$component" in
cli) bins=remuda; previous=remuda ;;
daemon) bins="$host $daemon"; previous="$bins" ;;
all)
	stage_gui
	bins="$host $daemon remuda"
	previous="remuda remuda-session-host $daemon"
	;;
esac

# Preserve a previously bundled Browser when the split archive replaces its CLI.
if [ "$target" = aarch64-apple-darwin ] && [ "$component" != daemon ] &&
	[ -n "$daemon" ] && [ -x "$install_dir/remuda" ] && [ -d "$install_dir/.remuda-gui/builds" ]; then
	./remuda _retain-browser "$install_dir/remuda" || die "cannot retain the installed Browser"
fi

# Keep the prior binaries in the selected component for rollback.
for bin in $previous; do
	if [ -f "$install_dir/$bin" ]; then
		cp -p "$install_dir/$bin" "$install_dir/.$bin.prev.incoming"
		mv -f "$install_dir/.$bin.prev.incoming" "$install_dir/$bin.prev"
	elif [ "$component" = all ] && [ -f "$install_dir/remuda" ]; then
		rm -f "$install_dir/$bin.prev"
	fi
done

# A running daemon keeps starting session hosts after this install, and it
# must start its own build's host, never the new one. So each host is also
# kept as remuda-session-host-<build>, the name the daemon looks for first,
# and the installed host gets that name before the new one replaces it. A
# host older than this rule cannot say its build and gets no such name.
# The three most recently installed are kept; a daemon whose copy is gone refuses new
# hosted sessions with a clear message rather than start a foreign host.
keep_versioned() {
	build=$("$1" version 2>/dev/null) || return 0
	case $build in '' | *[!A-Za-z0-9._+-]*) return 0 ;; esac
	[ "${#build}" -le 200 ] || return 0
	kept="$install_dir/remuda-session-host-$build"
	if [ ! -e "$kept" ]; then
		ln "$1" "$install_dir/.versioned-host.incoming" 2>/dev/null ||
			cp -p "$1" "$install_dir/.versioned-host.incoming"
		mv -f "$install_dir/.versioned-host.incoming" "$kept"
	fi
	# Newest first when pruning, so the previous and current builds survive.
	touch "$kept"
}
if [ "$component" != cli ] && [ -f "$install_dir/remuda-session-host" ]; then
	keep_versioned "$install_dir/remuda-session-host"
fi

# Land each by rename, never by writing in place: `remuda upgrade` runs this
# while that very binary is executing, and truncating it would be ETXTBSY (or
# worse, a half-written binary). A rename swaps the directory entry and leaves
# the running process on its old inode. The host lands first, so a new daemon
# never starts beside an old host.
for bin in $bins; do
	cp "$bin" "$install_dir/.$bin.incoming"
	chmod 755 "$install_dir/.$bin.incoming"
done
if [ "$component" = cli ]; then
	marker_stage=$(mktemp "$install_dir/.remuda-cli-only.incoming.XXXXXX")
	printf '%s\n' cli >"$marker_stage"
	mv -f "$marker_stage" "$marker"
fi
for bin in $bins; do
	mv -f "$install_dir/.$bin.incoming" "$install_dir/$bin"
done
if [ "$component" = all ]; then
	rm -f "$marker"
	[ -n "$host" ] || rm -f "$install_dir/remuda-session-host"
	[ -z "$daemon" ] || printf '%s\n' "$channel" >"$data_dir/daemon-channel"
fi
if [ "$component" != cli ] && [ -n "$host" ]; then
	keep_versioned "$install_dir/remuda-session-host"
fi
if [ "$gui_deferred" = yes ]; then
	# Check actual installed bytes after landing both members. Keep the same
	# collision and provenance checks as a normal GUI install.
	if ! cmp -s remuda "$install_dir/remuda" || ! cmp -s remuda-session-host "$install_dir/remuda-session-host"; then
		die "GUI staging stopped because the installed CLI or host changed"
	fi
	stage_gui
fi
if [ "$component" != cli ]; then
	# shellcheck disable=SC2012 # build names are checked above: no odd characters
	ls -t "$install_dir"/remuda-session-host-* 2>/dev/null | tail -n +4 | while IFS= read -r old; do
		rm -f "$old"
	done
fi

echo "$channel" >"$channel_file"

if [ "$component" = daemon ]; then
	echo "install.sh: remuda daemon $version -> $install_dir/remuda-daemon ($channel channel)" >&2
	exit 0
fi
echo "install.sh: remuda $version -> $install_dir/remuda ($channel channel)" >&2
case ":$PATH:" in
*":$install_dir:"*) ;;
*)
	echo "install.sh: $install_dir is not on your PATH — add it to your shell profile" >&2
	# The dir is the person's own input and the line is made to be pasted:
	# single quotes keep `$(...)`, backticks and `"` in it inert. A newline
	# cannot be one line at all, so that dir gets no command.
	case "$install_dir" in
	*"
"*) ;;
	*)
		printf "Next: export PATH='%s':\"\$PATH\"\n" "$(printf '%s' "$install_dir" | sed "s/'/'\\\\''/g")" >&2
		echo "Add that line to your shell profile to keep it." >&2
		;;
	esac
	;;
esac

if [ "${REMUDA_INSTALL_BUTLER:-}" = 1 ]; then
	"$install_dir/remuda" mod install warmblood-kr/remuda-butler --force || die "could not install the Butler mod (Next: remuda mod install warmblood-kr/remuda-butler --force)"
	printf '%s\n' 'Next: remuda butler doctor'
fi
