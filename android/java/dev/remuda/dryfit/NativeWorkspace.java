package dev.remuda.dryfit;

final class NativeWorkspace {
    static { System.loadLibrary("remuda_android_proof"); }
    static native byte[] createKey();
    static native String inspectInvitation(String link);
    static native String pair(String invite, String fingerprint, byte[] key);
    static native String restore(String profile, byte[] key);
    static native String request(String command);

    private NativeWorkspace() {}
}
