//! AES 模块内部操作系统随机源适配与临时栈缓冲区清零。

use aes_gcm::aead::Generate;
use axutils_core::secret::Zeroizing;

use crate::error::CryptoError;

/// 使用操作系统随机源直接填充定长缓冲区，失败映射为 [`CryptoError::RandomSource`]。
///
/// 仅接受 AES IV/nonce（12、16 字节）与 AES 密钥（16、24、32 字节）长度，避免敏感或随机材料
/// 经堆上 `Vec<u8>` 中转；临时栈数组由 `Zeroizing` 在离开作用域时自动清零。
pub(super) fn fill_random(out: &mut [u8]) -> Result<(), CryptoError> {
    match out.len() {
        12 => fill_array::<12>(out),
        16 => fill_array::<16>(out),
        24 => fill_array::<24>(out),
        32 => fill_array::<32>(out),
        _ => unreachable!("only called with AesMode::iv_length() or AesKeyBits::byte_length()"),
    }
}

/// 生成定长随机数组并拷贝到目标切片，离开作用域时由 `Zeroizing` 自动清零临时栈数组。
fn fill_array<const N: usize>(out: &mut [u8]) -> Result<(), CryptoError> {
    let array = Zeroizing::new(<[u8; N]>::try_generate().map_err(|_| CryptoError::RandomSource)?);
    out.copy_from_slice(array.as_slice());
    Ok(())
}
