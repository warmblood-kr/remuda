package dev.remuda.dryfit;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.util.Arrays;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

final class PairingStore {
    private static final String ALIAS = "remuda-dry-fit-profile-v1";
    private final SharedPreferences settings;

    PairingStore(Context context) {
        settings = context.getSharedPreferences("paired-cluster", Context.MODE_PRIVATE);
    }

    boolean hasProfile() { return settings.contains("profile"); }

    void save(String profile, byte[] key) throws Exception {
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.ENCRYPT_MODE, storageKey(true));
        cipher.updateAAD(profile.getBytes(StandardCharsets.UTF_8));
        boolean committed = settings.edit()
                .putString("profile", profile)
                .putString("iv", encode(cipher.getIV()))
                .putString("key", encode(cipher.doFinal(key)))
                .commit();
        if (!committed) throw new IOException("Pairing could not be saved");
    }

    void restore() throws Exception {
        String profile = settings.getString("profile", "");
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.DECRYPT_MODE, storageKey(false),
                new GCMParameterSpec(128, decode("iv")));
        cipher.updateAAD(profile.getBytes(StandardCharsets.UTF_8));
        byte[] key = cipher.doFinal(decode("key"));
        try {
            MainActivity.value(NativeWorkspace.restore(profile, key));
        } finally {
            Arrays.fill(key, (byte) 0);
        }
    }

    private static SecretKey storageKey(boolean create) throws Exception {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        if (store.containsAlias(ALIAS)) return (SecretKey) store.getKey(ALIAS, null);
        if (!create) throw new IOException("Saved pairing key is unavailable");
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec.Builder(ALIAS,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        return generator.generateKey();
    }

    private static String encode(byte[] bytes) {
        return Base64.encodeToString(bytes, Base64.NO_WRAP);
    }

    private byte[] decode(String key) {
        return Base64.decode(settings.getString(key, ""), Base64.NO_WRAP);
    }
}
