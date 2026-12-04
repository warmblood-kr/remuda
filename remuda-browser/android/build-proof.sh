#!/bin/sh
set -eu

if [ "$#" -ne 3 ]; then
    echo "Usage: $0 ANDROID_SDK JDK OUTPUT_DIR" >&2
    exit 2
fi

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
sdk=$1
jdk=$2
mkdir -p "$3"
out=$(CDPATH= cd -- "$3" && pwd)
build_tools="$sdk/build-tools/36.0.0"
android_jar="$sdk/platforms/android-36/android.jar"
ndk="$sdk/ndk/28.2.13676358/toolchains/llvm/prebuilt"
set -- "$ndk"/*/bin
ndk_bin=$1
target=aarch64-linux-android
target_dir=${CARGO_TARGET_DIR:-"$out/cargo"}
case "$target_dir" in
    /*) ;;
    *) target_dir="$(pwd)/$target_dir" ;;
esac
stage=$(mktemp -d "$out/stage.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/classes" "$stage/payload/lib/arm64-v8a"

export CC_aarch64_linux_android="$ndk_bin/aarch64-linux-android24-clang"
export AR_aarch64_linux_android="$ndk_bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
CARGO_TARGET_DIR="$target_dir" cargo build --locked --manifest-path "$here/Cargo.toml" --target "$target"

"$jdk/bin/javac" -encoding UTF-8 --release 8 -cp "$android_jar" \
    -d "$stage/classes" "$here"/java/dev/remuda/dryfit/*.java
"$jdk/bin/jar" --create --file "$stage/classes.jar" -C "$stage/classes" .
JAVA_HOME="$jdk" "$build_tools/d8" --min-api 24 --lib "$android_jar" \
    --output "$stage/payload" "$stage/classes.jar"
"$build_tools/aapt2" link -I "$android_jar" --manifest "$here/AndroidManifest.xml" \
    --min-sdk-version 24 --target-sdk-version 36 -o "$stage/unsigned.apk"

lib=libremuda_android_proof.so
"$ndk_bin/llvm-strip" --strip-debug \
    -o "$stage/payload/lib/arm64-v8a/$lib" "$target_dir/$target/debug/$lib"
(cd "$stage/payload" && zip -q -0 "$stage/unsigned.apk" classes.dex "lib/arm64-v8a/$lib")
"$build_tools/zipalign" -P 16 -f 4 "$stage/unsigned.apk" "$stage/aligned.apk"

# This test-only certificate can stay in an isolated output directory for adb updates.
keystore=${REMUDA_ANDROID_PROOF_KEYSTORE:-"$stage/proof.p12"}
if [ ! -f "$keystore" ]; then
    (umask 077 && "$jdk/bin/keytool" -genkeypair -keystore "$keystore" -alias proof \
        -storepass android -keypass android -dname 'CN=Remuda Android Dry Fit' \
        -keyalg RSA -keysize 2048 -validity 30)
fi
apk="$out/remuda-android-proof.apk"
JAVA_HOME="$jdk" "$build_tools/apksigner" sign --ks "$keystore" \
    --ks-pass pass:android --v4-signing-enabled false --out "$apk" "$stage/aligned.apk"
JAVA_HOME="$jdk" "$build_tools/apksigner" verify --verbose "$apk"
"$build_tools/zipalign" -c -P 16 4 "$apk"
"$build_tools/aapt2" dump badging "$apk"
printf '\n%s\n' "$apk"
