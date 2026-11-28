package com.aria.player

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.nio.charset.StandardCharsets
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Hardware-backed Android Keystore AES-256-GCM cipher for encrypting sensitive
 * user-entered credentials (such as AI API keys) stored in Aria's SQLite database.
 */
object AriaSecretCipher {
  private const val ANDROID_KEYSTORE = "AndroidKeyStore"
  private const val KEY_ALIAS = "aria_ai_secret_v1"
  private const val TRANSFORMATION = "AES/GCM/NoPadding"
  private const val ENVELOPE_PREFIX = "akstore:v1:"
  private const val GCM_TAG_BITS = 128
  private const val GCM_IV_LEN = 12
  private val AAD = "aria:ai_notes_api_key:v1".toByteArray(StandardCharsets.UTF_8)

  private fun getOrCreateSecretKey(): SecretKey {
    val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE)
    keyStore.load(null)
    val existing = keyStore.getKey(KEY_ALIAS, null) as? SecretKey
    if (existing != null) {
      return existing
    }

    val keyGenerator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
    val spec = KeyGenParameterSpec.Builder(
      KEY_ALIAS,
      KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
    )
      .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
      .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
      .setKeySize(256)
      .setRandomizedEncryptionRequired(true)
      .build()
    keyGenerator.init(spec)
    return keyGenerator.generateKey()
  }

  @JvmStatic
  fun encrypt(plaintext: String): String {
    val key = getOrCreateSecretKey()
    val cipher = Cipher.getInstance(TRANSFORMATION)
    cipher.init(Cipher.ENCRYPT_MODE, key)
    cipher.updateAAD(AAD)
    val iv = cipher.iv
    val cipherBytes = cipher.doFinal(plaintext.toByteArray(StandardCharsets.UTF_8))

    val combined = ByteArray(iv.size + cipherBytes.size)
    System.arraycopy(iv, 0, combined, 0, iv.size)
    System.arraycopy(cipherBytes, 0, combined, iv.size, cipherBytes.size)
    return ENVELOPE_PREFIX + Base64.encodeToString(combined, Base64.NO_WRAP)
  }

  @JvmStatic
  fun decrypt(envelope: String): String {
    if (!envelope.startsWith(ENVELOPE_PREFIX)) {
      throw IllegalArgumentException("Invalid Android Keystore envelope prefix")
    }
    val encoded = envelope.substring(ENVELOPE_PREFIX.length).trim()
    val combined = Base64.decode(encoded, Base64.DEFAULT)
    if (combined.size <= GCM_IV_LEN) {
      throw IllegalArgumentException("Encrypted Android Keystore payload is truncated")
    }

    val iv = combined.copyOfRange(0, GCM_IV_LEN)
    val cipherBytes = combined.copyOfRange(GCM_IV_LEN, combined.size)

    val key = getOrCreateSecretKey()
    val cipher = Cipher.getInstance(TRANSFORMATION)
    cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(GCM_TAG_BITS, iv))
    cipher.updateAAD(AAD)
    val plainBytes = cipher.doFinal(cipherBytes)
    return String(plainBytes, StandardCharsets.UTF_8)
  }
}
