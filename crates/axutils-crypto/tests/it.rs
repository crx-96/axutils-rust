//! `axutils-crypto` 集成测试：覆盖所有正交 feature 组合、3.x 二进制密文兼容性、
//! 6 变体预展开 AES、MD5、CSPRNG、全局槽卸载与作用域隔离，以及全链路脱敏契约。

use std::error::Error;

use axutils_codec::CodecError;
use axutils_core::error::{ErrorCategory, ErrorMeta};
use axutils_crypto::CryptoError;

#[test]
fn base_error_meta_and_redaction_contract() {
    let overflow = CryptoError::OutputTooLarge {
        operation: "test_op",
    };
    assert_eq!(overflow.category(), ErrorCategory::InvalidInput);
    assert_eq!(overflow.error_code(), "crypto_output_too_large");
    assert!(!overflow.is_retryable());
    assert!(!overflow.is_timeout());
    assert!(overflow.source().is_none());
    assert!(overflow.to_string().contains("test_op"));
    assert!(!format!("{overflow:?}").contains("SENTINEL_SECRET"));

    let from_overflow: CryptoError = CodecError::OutputTooLarge {
        operation: "codec_op",
    }
    .into();
    assert_eq!(
        from_overflow,
        CryptoError::OutputTooLarge {
            operation: "codec_op"
        }
    );

    let from_codec: CryptoError = CodecError::OddHexLength { length: 3 }.into();
    assert_eq!(from_codec.category(), ErrorCategory::Codec);
    assert_eq!(from_codec.error_code(), "codec_odd_hex_length");
    assert!(!from_codec.is_retryable());
    assert!(from_codec.source().is_none());
    assert_eq!(from_codec.to_string(), "hex string has odd length 3");
}

#[cfg(feature = "aes")]
mod aes_tests {
    use std::error::Error;

    use axutils_codec::hex;
    use axutils_core::error::{ErrorCategory, ErrorMeta};
    use axutils_crypto::{AesCipher, AesKey, AesKeyBits, AesMode, CryptoError};

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn key_bits_and_mode_metadata() {
        assert_send_sync::<AesCipher>();
        assert_send_sync::<AesKey>();

        assert_eq!(AesKeyBits::Aes128.bit_length(), 128);
        assert_eq!(AesKeyBits::Aes128.byte_length(), 16);
        assert_eq!(AesKeyBits::Aes192.bit_length(), 192);
        assert_eq!(AesKeyBits::Aes192.byte_length(), 24);
        assert_eq!(AesKeyBits::Aes256.bit_length(), 256);
        assert_eq!(AesKeyBits::Aes256.byte_length(), 32);

        assert_eq!(AesMode::Gcm.iv_length(), 12);
        assert!(AesMode::Gcm.is_authenticated());
        assert_eq!(AesMode::Gcm.as_str(), "AES-GCM");
        assert_eq!(AesMode::CbcPkcs7.iv_length(), 16);
        assert!(!AesMode::CbcPkcs7.is_authenticated());
        assert_eq!(AesMode::CbcPkcs7.as_str(), "AES-CBC-PKCS7");
    }

    #[test]
    fn all_six_aes_variants_roundtrip_container_explicit_iv_and_hex() {
        let payloads: [&[u8]; 5] = [
            b"",
            b"a",
            b"0123456789abcdef",
            b"hello world",
            &[0x5a; 4097],
        ];

        for (bits, key_byte) in [
            (AesKeyBits::Aes128, 0x11u8),
            (AesKeyBits::Aes192, 0x22u8),
            (AesKeyBits::Aes256, 0x33u8),
        ] {
            for mode in [AesMode::Gcm, AesMode::CbcPkcs7] {
                let cipher =
                    AesCipher::from_key_bytes(vec![key_byte; bits.byte_length()], mode).unwrap();
                assert_eq!(cipher.key_bits(), bits);
                assert_eq!(cipher.mode(), mode);

                let iv = vec![0x44u8; mode.iv_length()];
                for &payload in &payloads {
                    let container = cipher.encrypt(payload).unwrap();
                    assert_eq!(cipher.decrypt(&container).unwrap(), payload);

                    let explicit = cipher.encrypt_with_iv(payload, &iv).unwrap();
                    assert_eq!(cipher.decrypt_with_iv(&explicit, &iv).unwrap(), payload);

                    let encoded_hex = cipher.encrypt_hex(payload).unwrap();
                    assert_eq!(cipher.decrypt_hex(&encoded_hex).unwrap(), payload);

                    // 验证 hex 编码与二进制容器布局一致。
                    let decoded_container = hex::decode(&encoded_hex).unwrap();
                    assert_eq!(cipher.decrypt(&decoded_container).unwrap(), payload);
                }
            }
        }
    }

    #[test]
    fn generate_key_and_construct_cipher_for_all_key_sizes() {
        for bits in [AesKeyBits::Aes128, AesKeyBits::Aes192, AesKeyBits::Aes256] {
            let key = AesKey::generate(bits).unwrap();
            assert_eq!(key.bits(), bits);
            let cipher = AesCipher::new(key, AesMode::Gcm);
            assert_eq!(cipher.key_bits(), bits);
            let ct = cipher.encrypt(b"generated key payload").unwrap();
            assert_eq!(cipher.decrypt(&ct).unwrap(), b"generated key payload");
        }
    }

    #[test]
    fn v3_binary_compatibility_gcm_fixed_vector_and_container() {
        // 3.x 固定兼容向量：
        //   key   = "0123456789abcdef0123456789abcdef" (32B)
        //   nonce = "0123456789ab" (12B)
        //   plain = "hello world" (11B)
        //   body  = ciphertext(11B) || tag(16B)
        //   container = nonce(12B) || ciphertext(11B) || tag(16B)
        const KEY: &str = "0123456789abcdef0123456789abcdef";
        const NONCE: &[u8] = b"0123456789ab";
        const PLAINTEXT: &[u8] = b"hello world";
        const EXPECTED_BODY_HEX: &str = "f1cc8b562ceaef748769476639cb6b606e7e03cb967b5934b82f61";

        let cipher = AesCipher::from_key_bytes(KEY, AesMode::Gcm).unwrap();
        let body = cipher.encrypt_with_iv(PLAINTEXT, NONCE).unwrap();
        assert_eq!(hex::encode_lower(&body).unwrap(), EXPECTED_BODY_HEX);

        // 拼接 3.x 二进制容器 `nonce || ciphertext || tag` 验证直接解密与 hex 解密完全兼容。
        let mut v3_container = Vec::with_capacity(NONCE.len() + body.len());
        v3_container.extend_from_slice(NONCE);
        v3_container.extend_from_slice(&hex::decode(EXPECTED_BODY_HEX).unwrap());
        assert_eq!(cipher.decrypt(&v3_container).unwrap(), PLAINTEXT);

        let v3_container_hex = hex::encode_lower(&v3_container).unwrap();
        assert_eq!(cipher.decrypt_hex(&v3_container_hex).unwrap(), PLAINTEXT);
    }

    #[test]
    fn v3_nist_sp800_38a_cbc_pkcs7_vectors_and_container() {
        let plaintext = hex::decode(
            "6bc1bee22e409f96e93d7e117393172a\
             ae2d8a571e03ac9c9eb76fac45af8e51\
             30c81c46a35ce411e5fbc1191a0a52ef\
             f69f2445df4f9b17ad2b417be66c3710",
        )
        .unwrap();
        let iv = hex::decode("000102030405060708090a0b0c0d0e0f").unwrap();
        let cases = [
            (
                "2b7e151628aed2a6abf7158809cf4f3c",
                "7649abac8119b246cee98e9b12e9197d\
                 5086cb9b507219ee95db113a917678b2\
                 73bed6b8e3c1743b7116e69e22229516\
                 3ff1caa1681fac09120eca307586e1a7\
                 8cb82807230e1321d3fae00d18cc2012",
            ),
            (
                "8e73b0f7da0e6452c810f32b809079e562f8ead2522c6b7b",
                "4f021db243bc633d7178183a9fa071e8\
                 b4d9ada9ad7dedf4e5e738763f69145a\
                 571b242012fb7ae07fa9baac3df102e0\
                 08b0e27988598881d920a9e64f5615cd\
                 612ccd79224b350935d45dd6a98f8176",
            ),
            (
                "603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4",
                "f58c4c04d6e5f1ba779eabfb5f7bfbd6\
                 9cfc4e967edb808d679f777bc6702c7d\
                 39f23369a9d9bacfa530e26304231461\
                 b2eb05e2c39be9fcda6c19078c6a9d1b\
                 3f461796d6b0d6b2e0c2a72b4d80e644",
            ),
        ];

        for (key_hex, expected_hex) in cases {
            let cipher =
                AesCipher::from_key_bytes(hex::decode(key_hex).unwrap(), AesMode::CbcPkcs7)
                    .unwrap();
            let expected = hex::decode(expected_hex).unwrap();
            let ciphertext = cipher.encrypt_with_iv(&plaintext, &iv).unwrap();
            assert_eq!(ciphertext, expected, "key = {key_hex}");
            assert_eq!(cipher.decrypt_with_iv(&ciphertext, &iv).unwrap(), plaintext);

            // 验证 3.x 容器 `iv || ct` 兼容解密。
            let mut v3_container = Vec::with_capacity(iv.len() + expected.len());
            v3_container.extend_from_slice(&iv);
            v3_container.extend_from_slice(&expected);
            assert_eq!(cipher.decrypt(&v3_container).unwrap(), plaintext);
        }
    }

    #[test]
    fn v3_nist_gcm_vectors_cover_all_key_sizes() {
        let iv = hex::decode("cafebabefacedbaddecaf888").unwrap();
        let cases = [
            (
                "feffe9928665731c6d6a8f9467308308",
                "3247184b3c4f69a44dbcd22887bbb418",
            ),
            (
                "feffe9928665731c6d6a8f9467308308feffe9928665731c",
                "c835aa88aebbc94f5a02e179fdcfc3e4",
            ),
            (
                "feffe9928665731c6d6a8f9467308308feffe9928665731c6d6a8f9467308308",
                "fd2caa16a5832e76aa132c1453eeda7e",
            ),
        ];

        for (key_hex, expected_hex) in cases {
            let cipher =
                AesCipher::from_key_bytes(hex::decode(key_hex).unwrap(), AesMode::Gcm).unwrap();
            let expected = hex::decode(expected_hex).unwrap();
            let ciphertext = cipher.encrypt_with_iv([], &iv).unwrap();
            assert_eq!(ciphertext, expected, "key = {key_hex}");
            assert_eq!(
                cipher.decrypt_with_iv(&ciphertext, &iv).unwrap(),
                Vec::<u8>::new()
            );
        }
    }

    #[test]
    fn tampering_and_invalid_inputs_are_rejected_with_redacted_errors() {
        for length in [0usize, 15, 17, 33] {
            let err = AesCipher::from_key_bytes(vec![0u8; length], AesMode::Gcm).unwrap_err();
            assert_eq!(err, CryptoError::InvalidKeyLength { length });
            assert_eq!(err.category(), ErrorCategory::InvalidInput);
            assert_eq!(err.error_code(), "crypto_invalid_key_length");
            assert!(err.source().is_none());
        }

        // GCM 全密钥长度篡改检测（nonce / ciphertext / tag）。
        for key_len in [16usize, 24, 32] {
            let cipher = AesCipher::from_key_bytes(vec![0x99u8; key_len], AesMode::Gcm).unwrap();
            let ct = cipher.encrypt(b"SENTINEL_PLAINTEXT_MARKER").unwrap();
            for tamper_pos in [0usize, 11, 12, ct.len() / 2, ct.len() - 1] {
                let mut tampered = ct.clone();
                tampered[tamper_pos] ^= 0x01;
                let err = cipher.decrypt(&tampered).unwrap_err();
                assert_eq!(err, CryptoError::Decrypt);
                assert_eq!(err.category(), ErrorCategory::Auth);
                assert_eq!(err.error_code(), "crypto_decrypt_failed");
                assert!(!err.is_retryable());
                assert!(err.source().is_none());
                assert!(!err.to_string().contains("SENTINEL"));
                assert!(!format!("{err:?}").contains("SENTINEL"));
            }
        }

        let gcm = AesCipher::from_key_bytes([0x99u8; 16], AesMode::Gcm).unwrap();
        assert!(!format!("{gcm:?}").contains("153"));
        let key = AesKey::from_bytes([0xABu8; 32]).unwrap();
        assert!(!format!("{key:?}").contains("171"));
        assert!(format!("{key:?}").contains("Aes256"));

        let bad_iv = gcm.encrypt_with_iv(b"x", &[0u8; 11]).unwrap_err();
        assert_eq!(
            bad_iv,
            CryptoError::InvalidIvLength {
                expected: 12,
                length: 11
            }
        );
        assert_eq!(bad_iv.error_code(), "crypto_invalid_iv_length");
        assert!(bad_iv.to_string().contains("12"));

        let short_container = gcm.decrypt([0u8; 27]).unwrap_err();
        assert_eq!(
            short_container,
            CryptoError::CiphertextTooShort {
                minimum: 28,
                length: 27
            }
        );
        assert_eq!(short_container.error_code(), "crypto_ciphertext_too_short");

        let short_explicit = gcm.decrypt_with_iv([0u8; 15], &[0u8; 12]).unwrap_err();
        assert_eq!(
            short_explicit,
            CryptoError::CiphertextTooShort {
                minimum: 16,
                length: 15
            }
        );

        // CBC 块长错误与坏填充错误均统一返回 Decrypt。
        let cbc = AesCipher::from_key_bytes([0x11u8; 16], AesMode::CbcPkcs7).unwrap();
        assert_eq!(
            cbc.decrypt([0u8; 31]).unwrap_err(),
            CryptoError::CiphertextTooShort {
                minimum: 32,
                length: 31
            }
        );
        assert_eq!(
            cbc.decrypt_with_iv([0u8; 17], &[0u8; 16]).unwrap_err(),
            CryptoError::Decrypt
        );
        let mut cbc_ct = cbc.encrypt_with_iv(b"hello cbc", &[0x55u8; 16]).unwrap();
        let last = cbc_ct.len() - 1;
        cbc_ct[last] ^= 0xFF;
        assert_eq!(
            cbc.decrypt_with_iv(&cbc_ct, &[0x55u8; 16]).unwrap_err(),
            CryptoError::Decrypt
        );

        // 坏 Hex 映射为 CodecError。
        let bad_hex = cbc.decrypt_hex("abc").unwrap_err();
        assert_eq!(bad_hex.category(), ErrorCategory::Codec);
        assert_eq!(bad_hex.error_code(), "codec_odd_hex_length");

        // Encrypt 与 RandomSource 元数据与脱敏契约覆盖。
        let enc_err = CryptoError::Encrypt;
        assert_eq!(enc_err.category(), ErrorCategory::Internal);
        assert_eq!(enc_err.error_code(), "crypto_encrypt_failed");
        assert!(!enc_err.is_retryable());
        assert!(enc_err.source().is_none());
        assert_eq!(enc_err.to_string(), "encryption failed");

        let rng_err = CryptoError::RandomSource;
        assert_eq!(rng_err.category(), ErrorCategory::Internal);
        assert_eq!(rng_err.error_code(), "crypto_random_source_unavailable");
        assert!(!rng_err.is_retryable());
        assert!(rng_err.source().is_none());
        assert_eq!(
            rng_err.to_string(),
            "operating system random source unavailable"
        );
    }
}

#[cfg(all(feature = "aes", feature = "base64"))]
mod aes_base64_tests {
    use axutils_codec::base64 as base64_codec;
    use axutils_core::error::ErrorCategory;
    use axutils_core::error::ErrorMeta;
    use axutils_crypto::{AesCipher, AesMode, Base64Alphabet, Base64Options};

    #[test]
    fn base64_all_four_variants_roundtrip_and_match_container_layout() {
        for mode in [AesMode::Gcm, AesMode::CbcPkcs7] {
            let cipher = AesCipher::from_key_bytes([0x44u8; 32], mode).unwrap();
            for options in [
                Base64Options::STANDARD,
                Base64Options::STANDARD_NO_PAD,
                Base64Options::URL_SAFE,
                Base64Options::URL_SAFE_NO_PAD,
            ] {
                let encoded = cipher
                    .encrypt_base64("base64 cross payload", options)
                    .unwrap();
                assert_eq!(
                    cipher.decrypt_base64(&encoded, options).unwrap(),
                    b"base64 cross payload"
                );
                let container = base64_codec::decode(&encoded, options).unwrap();
                assert_eq!(cipher.decrypt(&container).unwrap(), b"base64 cross payload");
            }
        }

        // 3.x 固定向量 Base64 兼容性验证。
        const KEY: &str = "0123456789abcdef0123456789abcdef";
        const NONCE: &[u8] = b"0123456789ab";
        const EXPECTED_BODY_B64: &str = "8cyLVizq73SHaUdmOctrYG5+A8uWe1k0uC9h";

        let cipher = AesCipher::from_key_bytes(KEY, AesMode::Gcm).unwrap();
        let body = cipher.encrypt_with_iv("hello world", NONCE).unwrap();
        assert_eq!(
            base64_codec::encode(&body, Base64Options::STANDARD).unwrap(),
            EXPECTED_BODY_B64
        );

        let mut container = NONCE.to_vec();
        container.extend_from_slice(&body);
        let container_b64 =
            base64_codec::encode(&container, Base64Options::URL_SAFE_NO_PAD).unwrap();
        assert_eq!(
            cipher
                .decrypt_base64(&container_b64, Base64Options::URL_SAFE_NO_PAD)
                .unwrap(),
            b"hello world"
        );
        assert_eq!(
            Base64Options::URL_SAFE_NO_PAD.alphabet(),
            Base64Alphabet::UrlSafe
        );

        // 非法 Base64 拒绝。
        let err = cipher
            .decrypt_base64("not@valid!base64", Base64Options::STANDARD)
            .unwrap_err();
        assert_eq!(err.category(), ErrorCategory::Codec);
        assert_eq!(err.error_code(), "codec_base64_decode");
    }
}

#[cfg(feature = "md5")]
mod md5_tests {
    use axutils_codec::hex;
    use axutils_crypto::{TextEncoding, md5_bytes, md5_hex, md5_hex_text, md5_text};

    #[test]
    fn rfc1321_official_vectors_for_bytes_hex_and_text() {
        let cases: [(&str, &str); 7] = [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("a", "0cc175b9c0f1b6a831c399e269772661"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            ("message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
            (
                "abcdefghijklmnopqrstuvwxyz",
                "c3fcd3d76192e4007dfb496cca67e13b",
            ),
            (
                "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
                "d174ab98d277d9f5a5611c2c9f419d9f",
            ),
            (
                "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
                "57edf4a22be3c955ac49da2e2107b67a",
            ),
        ];

        for (input, expected_hex) in cases {
            let digest = md5_bytes(input);
            assert_eq!(hex::encode_lower_fixed(&digest), expected_hex);
            assert_eq!(md5_hex(input), expected_hex);
            assert_eq!(md5_text(input, TextEncoding::Utf8).unwrap(), digest);
            assert_eq!(
                md5_hex_text(input, TextEncoding::Utf8).unwrap(),
                expected_hex
            );
        }
    }
}

#[cfg(feature = "secure-random")]
mod random_tests {
    use axutils_codec::hex;
    use axutils_core::error::{ErrorCategory, ErrorMeta};
    use axutils_crypto::{
        CryptoError, secure_random_bytes, secure_random_digits, secure_random_hex,
    };

    #[test]
    fn secure_random_outputs_match_requested_lengths_and_alphabets() {
        for length in [0usize, 1, 16, 64, 65, 257] {
            let bytes = secure_random_bytes(length).unwrap();
            assert_eq!(bytes.len(), length);

            let digits = secure_random_digits(length).unwrap();
            assert_eq!(digits.len(), length);
            assert!(digits.bytes().all(|b| b.is_ascii_digit()));

            let hex_str = secure_random_hex(length).unwrap();
            assert_eq!(hex_str.len(), length * 2);
            assert!(
                hex_str
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
            assert_eq!(hex::decode(&hex_str).unwrap().len(), length);
        }
    }

    #[test]
    fn secure_random_capacity_overflow_errors() {
        let err_bytes = secure_random_bytes(usize::MAX).unwrap_err();
        assert_eq!(
            err_bytes,
            CryptoError::OutputTooLarge {
                operation: "secure_random_bytes"
            }
        );
        assert_eq!(err_bytes.category(), ErrorCategory::InvalidInput);

        let err_digits = secure_random_digits(usize::MAX).unwrap_err();
        assert_eq!(
            err_digits,
            CryptoError::OutputTooLarge {
                operation: "secure_random_digits"
            }
        );

        let err_hex = secure_random_hex(usize::MAX / 2 + 1).unwrap_err();
        assert_eq!(
            err_hex,
            CryptoError::OutputTooLarge {
                operation: "secure_random_hex"
            }
        );
    }
}

#[cfg(all(feature = "aes", feature = "global"))]
mod global_tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Arc;

    use axutils_core::cell::GlobalError;
    use axutils_crypto::{AesCipher, AesKeyBits, AesMode, global_aes};

    #[test]
    fn global_aes_init_replace_take_and_with_scoped_isolation() {
        // 清理可能遗留的状态，确保测试幂等。
        let _ = global_aes().take();

        assert!(!global_aes().is_initialized());
        assert_eq!(global_aes().get().unwrap_err(), GlobalError::NotInitialized);

        // 局部作用域覆盖不污染全局槽。
        let scoped_cipher = AesCipher::from_key_bytes([0xAAu8; 16], AesMode::Gcm).unwrap();
        let scoped_ct = global_aes().with_scoped(scoped_cipher, || {
            assert!(global_aes().is_initialized());
            let active = global_aes().get().unwrap();
            assert_eq!(active.key_bits(), AesKeyBits::Aes128);
            assert_eq!(active.mode(), AesMode::Gcm);
            active.encrypt(b"scoped-only").unwrap()
        });
        assert!(!global_aes().is_initialized());
        assert_eq!(global_aes().get().unwrap_err(), GlobalError::NotInitialized);

        // 即使局部作用域内发生 panic，RAII 守卫也必须正确恢复状态。
        let panic_cipher = AesCipher::from_key_bytes([0xBBu8; 24], AesMode::CbcPkcs7).unwrap();
        let caught = catch_unwind(AssertUnwindSafe(|| {
            global_aes().with_scoped(panic_cipher, || {
                assert_eq!(global_aes().get().unwrap().key_bits(), AesKeyBits::Aes192);
                panic!("expected test unwind");
            });
        }));
        assert!(caught.is_err());
        assert!(!global_aes().is_initialized());

        // 正常初始化与重复初始化拒绝。
        let primary = AesCipher::from_key_bytes([0x11u8; 32], AesMode::Gcm).unwrap();
        let installed = global_aes().init(primary).unwrap();
        assert_eq!(installed.key_bits(), AesKeyBits::Aes256);
        assert!(global_aes().is_initialized());

        let duplicate = AesCipher::from_key_bytes([0x22u8; 16], AesMode::CbcPkcs7).unwrap();
        assert_eq!(
            global_aes().init(duplicate).unwrap_err(),
            GlobalError::AlreadyInitialized
        );

        // 在已初始化状态下，with_scoped 仍可隔离覆盖，退出后恢复原全局实例。
        let override_cipher = AesCipher::from_key_bytes([0xAAu8; 16], AesMode::Gcm).unwrap();
        global_aes().with_scoped(override_cipher, || {
            let active = global_aes().get().unwrap();
            assert_eq!(active.key_bits(), AesKeyBits::Aes128);
            assert_eq!(active.decrypt(&scoped_ct).unwrap(), b"scoped-only");
        });
        assert_eq!(global_aes().get().unwrap().key_bits(), AesKeyBits::Aes256);

        // 热替换与卸载清零：take() 后引用计数归零并释放旧实例，全局槽恢复未初始化。
        let replacement = AesCipher::from_key_bytes([0x33u8; 24], AesMode::CbcPkcs7).unwrap();
        let previous = global_aes().replace(replacement).unwrap();
        assert!(Arc::ptr_eq(&previous, &installed));
        drop(installed);
        assert_eq!(Arc::strong_count(&previous), 1);
        drop(previous);

        let taken = global_aes().take().unwrap();
        assert_eq!(taken.key_bits(), AesKeyBits::Aes192);
        assert_eq!(taken.mode(), AesMode::CbcPkcs7);
        assert_eq!(Arc::strong_count(&taken), 1);
        drop(taken);

        assert!(!global_aes().is_initialized());
        assert_eq!(global_aes().get().unwrap_err(), GlobalError::NotInitialized);
    }
}

#[cfg(all(feature = "aes", feature = "tracing"))]
mod tracing_tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use std::thread::{self, ThreadId};

    use axutils_crypto::{AesCipher, AesMode};
    use tracing::{
        Event, Level, Metadata, Subscriber,
        field::{Field, Visit},
        span, subscriber,
    };

    #[derive(Clone, Debug)]
    struct CapturedEvent {
        target: String,
        level: Level,
        fields: BTreeMap<String, String>,
    }

    struct FieldVisitor<'a> {
        fields: &'a mut BTreeMap<String, String>,
    }

    impl Visit for FieldVisitor<'_> {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.fields
                .insert(field.name().to_owned(), value.to_owned());
        }

        fn record_u64(&mut self, field: &Field, value: u64) {
            self.fields
                .insert(field.name().to_owned(), value.to_string());
        }

        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.fields
                .insert(field.name().to_owned(), format!("{value:?}"));
        }
    }

    struct ThreadFilteredSubscriber {
        owner: ThreadId,
        events: Arc<Mutex<Vec<CapturedEvent>>>,
    }

    impl Subscriber for ThreadFilteredSubscriber {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.level() <= &Level::DEBUG
        }

        fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }

        fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}

        fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}

        fn event(&self, event: &Event<'_>) {
            if thread::current().id() != self.owner {
                return;
            }
            let mut fields = BTreeMap::new();
            event.record(&mut FieldVisitor {
                fields: &mut fields,
            });
            self.events.lock().unwrap().push(CapturedEvent {
                target: event.metadata().target().to_owned(),
                level: *event.metadata().level(),
                fields,
            });
        }

        fn enter(&self, _span: &span::Id) {}

        fn exit(&self, _span: &span::Id) {}
    }

    #[test]
    fn tracing_emits_redacted_events_for_success_and_error() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let subscriber = ThreadFilteredSubscriber {
            owner: thread::current().id(),
            events: Arc::clone(&events),
        };
        subscriber::set_global_default(subscriber)
            .expect("test binary installs global subscriber once");

        let cipher = AesCipher::from_key_bytes([0x77u8; 16], AesMode::Gcm).unwrap();
        let ct = cipher.encrypt(b"TOP_SECRET_PLAINTEXT_VALUE").unwrap();
        let mut tampered = ct.clone();
        tampered[0] ^= 1;
        let _ = cipher.decrypt(&tampered);

        let captured = events.lock().unwrap();
        assert_eq!(captured.len(), 3, "captured = {captured:?}");

        assert_eq!(captured[0].target, "axutils::crypto");
        assert_eq!(captured[0].level, Level::DEBUG);
        assert_eq!(
            captured[0].fields.get("operation").map(String::as_str),
            Some("aes_init")
        );
        assert_eq!(
            captured[0].fields.get("outcome").map(String::as_str),
            Some("success")
        );

        assert_eq!(captured[1].level, Level::DEBUG);
        assert_eq!(
            captured[1].fields.get("operation").map(String::as_str),
            Some("aes_encrypt")
        );
        assert_eq!(
            captured[1].fields.get("outcome").map(String::as_str),
            Some("success")
        );

        assert_eq!(captured[2].level, Level::WARN);
        assert_eq!(
            captured[2].fields.get("operation").map(String::as_str),
            Some("aes_decrypt")
        );
        assert_eq!(
            captured[2].fields.get("outcome").map(String::as_str),
            Some("error")
        );
        assert_eq!(
            captured[2].fields.get("error_category").map(String::as_str),
            Some("auth")
        );
        assert_eq!(
            captured[2].fields.get("error_code").map(String::as_str),
            Some("crypto_decrypt_failed")
        );

        let rendered = format!("{captured:?}");
        assert!(!rendered.contains("TOP_SECRET_PLAINTEXT_VALUE"));
    }
}

#[cfg(feature = "sha256")]
mod sha256_tests {
    use axutils_codec::hex;
    use axutils_crypto::{Sha256Hasher, sha256_bytes, sha256_hex};

    #[test]
    fn fips_180_4_vectors_and_streaming_match() {
        let cases: [(&[u8], &str); 3] = [
            (
                b"",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
        ];

        for (input, expected_hex) in cases {
            let digest = sha256_bytes(input);
            assert_eq!(hex::encode_lower_fixed(&digest), expected_hex);
            assert_eq!(sha256_hex(input), expected_hex);

            let mut hasher = Sha256Hasher::new();
            for chunk in input.chunks(5) {
                hasher.update(chunk);
            }
            assert_eq!(hasher.clone().finalize(), digest);
            assert_eq!(hasher.finalize_hex(), expected_hex);
        }

        let hasher = Sha256Hasher::default();
        assert_eq!(format!("{hasher:?}"), "Sha256Hasher(..)");
    }
}

#[cfg(feature = "hmac")]
mod hmac_tests {
    use axutils_codec::hex;
    use axutils_core::{
        error::{ErrorCategory, ErrorMeta},
        secret::ZeroizeOnDrop,
    };
    use axutils_crypto::{CryptoError, HmacSha256, HmacSha256Key, hmac_sha256, verify_hmac_sha256};

    fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}

    #[test]
    fn rfc4231_vectors_len_prefix_verify_and_key_redaction() {
        assert_zeroize_on_drop::<HmacSha256Key>();

        // RFC 4231 Test Case 1
        let key1 = HmacSha256Key::from_bytes([0x0b_u8; 20]).unwrap();
        let tag1 = hmac_sha256(&key1, b"Hi There");
        assert_eq!(
            hex::encode_lower_fixed(&tag1),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert!(verify_hmac_sha256(&key1, b"Hi There", &tag1));

        // RFC 4231 Test Case 2
        let key2 = HmacSha256Key::from_bytes(b"Jefe").unwrap();
        let tag2 = hmac_sha256(&key2, b"what do ya want for nothing?");
        assert_eq!(
            hex::encode_lower_fixed(&tag2),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );

        // 篡改 1 bit 或长度不匹配均返回 false
        let mut flipped = tag1;
        flipped[0] ^= 0x01;
        assert!(!verify_hmac_sha256(&key1, b"Hi There", &flipped));
        assert!(!verify_hmac_sha256(&key1, b"Hi There", &tag1[..31]));
        assert!(!verify_hmac_sha256(&key1, b"Hi There", &[0u8; 33]));

        // update_len_prefixed 消除变长字段拼接歧义
        let mut mac_a = HmacSha256::new(&key2);
        mac_a.update_len_prefixed(b"ab");
        mac_a.update_len_prefixed(b"c");
        let tag_a = mac_a.finalize();

        let mut mac_b = HmacSha256::new(&key2);
        mac_b.update_len_prefixed(b"a");
        mac_b.update_len_prefixed(b"bc");
        assert!(!mac_b.verify_slice(&tag_a));

        let mut mac_a_check = HmacSha256::new(&key2);
        mac_a_check.update_len_prefixed(b"ab");
        mac_a_check.update_len_prefixed(b"c");
        assert!(mac_a_check.verify_slice(&tag_a));

        // 空密钥拒绝与全链路脱敏
        let err = HmacSha256Key::from_bytes(b"").unwrap_err();
        assert_eq!(err, CryptoError::EmptyHmacKey);
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert_eq!(err.error_code(), "crypto_empty_hmac_key");
        assert!(!err.is_retryable());

        let secret_key = HmacSha256Key::from_bytes(b"TOP_SECRET_HMAC_KEY").unwrap();
        let debug_key = format!("{secret_key:?}");
        assert_eq!(debug_key, "HmacSha256Key([REDACTED])");
        assert!(!debug_key.contains("TOP_SECRET_HMAC_KEY"));
        let mac_dbg = format!("{:?}", HmacSha256::new(&secret_key));
        assert_eq!(mac_dbg, "HmacSha256([REDACTED])");
    }
}

#[cfg(feature = "constant-time")]
mod constant_time_tests {
    use axutils_crypto::constant_time_eq;

    #[test]
    fn compares_equal_unequal_empty_and_different_lengths() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdee"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"", b"a"));
    }
}

#[cfg(feature = "aes")]
mod aes_aad_tests {
    use axutils_core::error::{ErrorCategory, ErrorMeta};
    use axutils_crypto::{AesCipher, AesMode, CryptoError};

    #[test]
    fn gcm_aad_roundtrip_and_mismatch_rejection() {
        for key_len in [16usize, 24, 32] {
            let key = vec![0x42u8; key_len];
            let cipher = AesCipher::from_key_bytes(&key, AesMode::Gcm).unwrap();
            let ct = cipher
                .encrypt_with_aad(b"secret-payload", b"tenant:42")
                .unwrap();
            assert_eq!(
                cipher.decrypt_with_aad(&ct, b"tenant:42").unwrap(),
                b"secret-payload"
            );
            // AAD 不匹配必须拒绝解密且不泄露明文。
            assert_eq!(
                cipher.decrypt_with_aad(&ct, b"tenant:43").unwrap_err(),
                CryptoError::Decrypt
            );
            assert_eq!(cipher.decrypt(&ct).unwrap_err(), CryptoError::Decrypt);
        }
    }

    #[test]
    fn cbc_mode_explicitly_rejects_aad() {
        let cipher = AesCipher::from_key_bytes([0x11u8; 16], AesMode::CbcPkcs7).unwrap();
        let err = cipher.encrypt_with_aad(b"data", b"aad").unwrap_err();
        assert_eq!(err, CryptoError::UnsupportedAad);
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert_eq!(err.error_code(), "crypto_unsupported_aad");
        assert!(!err.is_retryable());
        assert_eq!(
            cipher.decrypt_with_aad([0u8; 32], b"").unwrap_err(),
            CryptoError::UnsupportedAad
        );
    }
}

#[cfg(feature = "hmac")]
mod hmac_hex_tests {
    use axutils_crypto::{HmacSha256Key, hmac_sha256_hex, verify_hmac_sha256_hex};

    #[test]
    fn hmac_hex_roundtrip_case_insensitive_and_invalid_hex() {
        let key = HmacSha256Key::from_bytes(b"webhook-secret").unwrap();
        let hex_sig = hmac_sha256_hex(&key, b"event-body");
        assert_eq!(hex_sig.len(), 64);
        assert!(verify_hmac_sha256_hex(&key, b"event-body", &hex_sig).unwrap());
        assert!(verify_hmac_sha256_hex(&key, b"event-body", &hex_sig.to_uppercase()).unwrap());
        assert!(!verify_hmac_sha256_hex(&key, b"tampered", &hex_sig).unwrap());
        assert!(verify_hmac_sha256_hex(&key, b"event-body", "deadbeef").is_err());
        assert!(verify_hmac_sha256_hex(&key, b"event-body", &"z".repeat(64)).is_err());
    }
}

#[cfg(feature = "secure-random")]
mod random_ext_tests {
    use axutils_crypto::{
        CryptoError, secure_random_alphanumeric, secure_random_bytes_into,
        secure_random_secret_bytes,
    };

    #[test]
    fn bytes_into_secret_bytes_and_alphanumeric_work() {
        let mut empty = [];
        secure_random_bytes_into(&mut empty).unwrap();

        let mut buf = [0u8; 32];
        secure_random_bytes_into(&mut buf).unwrap();
        assert_eq!(buf.len(), 32);

        let secret = secure_random_secret_bytes(24).unwrap();
        assert_eq!(secret.len(), 24);
        assert_eq!(format!("{secret:?}"), "[REDACTED]");

        for len in [0usize, 1, 16, 65, 200] {
            let token = secure_random_alphanumeric(len).unwrap();
            assert_eq!(token.len(), len);
            assert!(token.bytes().all(|b| b.is_ascii_alphanumeric()));
        }

        assert_eq!(
            secure_random_alphanumeric(usize::MAX).unwrap_err(),
            CryptoError::OutputTooLarge {
                operation: "secure_random_alphanumeric"
            }
        );
    }
}
