//! 本地回环测试专用的自签 TLS 证书 fixture 与 `rustls` 服务端配置。

use std::sync::Arc;

use rustls::{
    ServerConfig,
    crypto::ring,
    pki_types::{CertificateDer, PrivateKeyDer, PrivateSec1KeyDer, pem::PemObject},
};

/// 回环自签根 CA 证书（PEM 字节），供测试客户端显式信任。
pub const FIXTURE_CA_PEM: &[u8] = include_bytes!("../../../tests/fixtures/http_tls/ca.crt");

/// 回环服务端证书（PEM 字节，主题 SAN 为 `localhost`）。
pub const FIXTURE_CERT_PEM: &[u8] = include_bytes!("../../../tests/fixtures/http_tls/server.crt");

/// 回环服务端私钥（PEM 字节，仅用于本地离线测试）。
pub const FIXTURE_KEY_PEM: &[u8] = include_bytes!("../../../tests/fixtures/http_tls/server.key");

/// 构造使用 `ring` provider 的回环 TLS 服务端配置。
///
/// 该配置仅用于 `127.0.0.1` / `localhost` 离线测试夹具，刻意固定使用 `ring`
/// provider 以避免测试引入额外构建依赖。
pub fn loopback_server_config() -> Arc<ServerConfig> {
    let certificate = CertificateDer::from_pem_slice(FIXTURE_CERT_PEM)
        .expect("有效的本地回环 TLS fixture 证书")
        .into_owned();
    let key = PrivateSec1KeyDer::from_pem_slice(FIXTURE_KEY_PEM)
        .expect("有效的本地回环 TLS fixture 私钥");
    #[allow(deprecated)]
    let provider = Arc::new(ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("默认安全 TLS 协议版本")
        .with_no_client_auth()
        .with_single_cert(vec![certificate], PrivateKeyDer::Sec1(key))
        .expect("匹配的 TLS fixture 证书与私钥");
    Arc::new(config)
}
