//! 通用 AES-256-GCM AEAD 辅助函数（供内部共享加密与原生客户端凭据容器编码复用）。

use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use anyhow::anyhow;

/// 使用 32 字节密钥与 12 字节随机 Nonce 执行无附加数据（AAD 为空）的 AES-256-GCM 加密，
/// 返回 `ciphertext || tag(16B)`。
pub fn aes256_gcm_seal_no_aad(
    key: &[u8; 32],
    nonce: &[u8; 12],
    plaintext: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|_| anyhow!("初始化 AES-256-GCM 加密上下文失败"))?;
    let gcm_nonce = Nonce::from_slice(nonce);
    cipher
        .encrypt(gcm_nonce, plaintext)
        .map_err(|_| anyhow!("AES-256-GCM 加密失败"))
}

/// 使用 32 字节密钥与 12 字节 Nonce 解密无附加数据（AAD 为空）的 `ciphertext || tag(16B)`。
pub fn aes256_gcm_open_no_aad(
    key: &[u8; 32],
    nonce: &[u8; 12],
    ciphertext_with_tag: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|_| anyhow!("初始化 AES-256-GCM 解密上下文失败"))?;
    let gcm_nonce = Nonce::from_slice(nonce);
    cipher
        .decrypt(gcm_nonce, ciphertext_with_tag)
        .map_err(|_| anyhow!("AES-256-GCM 解密校验失败"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes256_gcm_roundtrip_and_tamper_rejection() {
        let key = [0x42u8; 32];
        let nonce = [0x11u8; 12];
        let pt = b"gemini-argo-stored-credential-payload";
        let mut ct = aes256_gcm_seal_no_aad(&key, &nonce, pt).unwrap();
        assert_eq!(ct.len(), pt.len() + 16);
        let dec = aes256_gcm_open_no_aad(&key, &nonce, &ct).unwrap();
        assert_eq!(dec, pt);

        ct[0] ^= 0xff;
        assert!(aes256_gcm_open_no_aad(&key, &nonce, &ct).is_err());
    }
}
