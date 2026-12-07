//! 操作系统随机源适配与临时随机缓冲区清零。

use ::aes_gcm::aead::Generate;
use ::zeroize::Zeroize;

use crate::crypto::CryptoError;

/// 使用操作系统随机源直接填充定长缓冲区，失败映射为 [`CryptoError::RandomSource`]。
///
/// 接受 AES IV/nonce（12、16 字节）与 AES 密钥（16、24、32 字节）长度，避免敏感或随机材料经堆上
/// `Vec<u8>` 中转；上游 `Generate::try_generate` 失败时不会暴露部分写入缓冲区。
pub(super) fn fill_random(out: &mut [u8]) -> Result<(), CryptoError> {
    match out.len() {
        12 => fill_array::<12>(out),
        16 => fill_array::<16>(out),
        24 => fill_array::<24>(out),
        32 => fill_array::<32>(out),
        _ => unreachable!("only called with AesMode::iv_length() or AesKeyBits::byte_length()"),
    }
}

/// 生成定长随机数组并拷贝到目标切片，随后立即清零临时栈数组。
fn fill_array<const N: usize>(out: &mut [u8]) -> Result<(), CryptoError> {
    let mut array = <[u8; N]>::try_generate().map_err(|_| CryptoError::RandomSource)?;
    out.copy_from_slice(&array);
    array.zeroize();
    Ok(())
}
