# Remuda Browser for Android

This ARM64 candidate pairs as a daemonless Remuda client. Android Views and
Android Keystore own the screen and saved credential. The JNI library calls
Remuda's shared `PairedInvitation` and `PairedConnection` for enrollment and the
authenticated catalog and node health. The Sessions drawer switches between
exact instances. Conversation uses the shared Inbox model to read, send,
and reply. Butler's deployed peer protocol determines which reply directions
are available. Drafts and the current thread stay with their session while
the app is running. A retry after an uncertain send reuses its original
request ID and body. Terminal captures the same selected instance.

Conversation opens explicit Remuda Drive links to Markdown, plain text, and
HTML using the paired reader. The HTML preview displays the shared text
projection.

## Build

Use JDK 21, Android SDK platform 36, Build Tools 36.0.0, NDK 28.2.13676358,
and Rust with the `aarch64-linux-android` target. Run this from the repository root.

```sh
remuda-browser/android/build-proof.sh /path/to/android-sdk /path/to/jdk /tmp/remuda-android-proof
```

This builds a locally signed proof for API 24 or newer. The script checks
the APK signature, 16 KiB ZIP alignment, and launcher metadata. Credentials
for testing are independently issued for an isolated cluster. Inbox needs an
operator invitation and a matching Inbox grant. Pairing also needs an issuer
fingerprint obtained separately from its Remuda node.

Set `REMUDA_ANDROID_PROOF_KEYSTORE` to a path in an isolated directory to
reuse the test certificate for subsequent `adb install -r` updates.
