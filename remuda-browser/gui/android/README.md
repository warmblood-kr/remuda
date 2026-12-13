# Remuda Browser for Android

The Android app runs the GPUI Browser workspace used by macOS, Windows, and
iOS. The paired workspace supplies the session tree, conversation, terminal
and Drive. Android provides the activity, GPUI renderer, IME, clipboard, saved
credentials, the WebView surface, and the system file save dialog. Existing Android pairings are imported
from the previous encrypted store on first launch.

Open a `remuda-browser://pair` invitation with Camera or paste an invitation
into the common pairing screen. Incoming links are delivered both when the
app is starting and when it is already open.

## Build

Use JDK 21, Android SDK platform 36, Build Tools 36.0.0, NDK 28.2.13676358,
and Rust with the `aarch64-linux-android` target. Run from the repository root.

```sh
remuda-browser/gui/android/build-proof.sh /path/to/android-sdk /path/to/jdk /tmp/remuda-android
```

This builds a locally signed ARM64 APK for API 26 or newer and verifies the
APK signature and 16 KiB ZIP alignment. Set `REMUDA_ANDROID_PROOF_KEYSTORE`
to reuse a developer certificate for `adb install -r`.

The script fetches GPUI Mobile at revision
`7548ebc4b24f00494af9976af8852c7163ded9ce` and applies a small compatibility
patch to use GPUI 0.3.14, the same GPUI types as the other Remuda Browser
builds. Upstream hosts the platform implementation and its Java IME, clipboard,
and picker helpers. An existing checkout containing that revision can be
passed as `REMUDA_GPUI_MOBILE_SOURCE` for an offline build with cached crates.
