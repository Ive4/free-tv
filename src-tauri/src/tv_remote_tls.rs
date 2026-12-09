use crate::tv_pairing::{load_json, save_json};
use axum::{
    body::Bytes,
    http::{header, Method, Request, StatusCode},
    Extension, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use ring::{digest, rand::SystemRandom, signature};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{ring::default_provider, verify_tls13_signature},
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::ParsedCertificate,
    ClientConfig, DigitallySignedStruct, Error, ServerConfig, SignatureScheme,
};
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, path::Path, sync::Arc, time::Duration};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const SERVER_NAME: &str = "hghub-remote.local";
const LABEL: &[u8] = b"EXPORTER-HGhub-Remote-v1";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(4);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(9);

pub fn digest_key(bytes: &[u8]) -> [u8; 32] {
    let mut key = [0u8; 32];
    key.copy_from_slice(digest::digest(&digest::SHA256, bytes).as_ref());
    key
}

pub fn id_for(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(digest_key(bytes))
}

pub fn validate_id(value: &str) -> bool {
    value.len() == 43
        && URL_SAFE_NO_PAD
            .decode(value)
            .is_ok_and(|value| value.len() == 32)
}

#[derive(Clone, Copy)]
pub struct TlsBinding([u8; 32]);

impl TlsBinding {
    pub fn comparison(&self) -> String {
        let value = u32::from_be_bytes([self.0[0], self.0[1], self.0[2], self.0[3]]);
        format!("{:08}", value % 100_000_000)
    }

    pub fn proof_bytes(&self, operation: &str, credential: &str, context: &str) -> Vec<u8> {
        let mut payload = b"HGhub Remote v1\0".to_vec();
        payload.extend_from_slice(&self.0);
        payload.extend_from_slice(operation.as_bytes());
        payload.push(0);
        payload.extend_from_slice(credential.as_bytes());
        payload.push(0);
        payload.extend_from_slice(context.as_bytes());
        payload
    }
}

#[derive(Serialize, Deserialize)]
pub struct Proof {
    pub public_key: String,
    pub signature: String,
    pub credential: String,
}

pub fn verify_proof(
    proof: &Proof,
    binding: TlsBinding,
    operation: &str,
    context: &str,
) -> Option<(String, [u8; 32])> {
    if !validate_id(&proof.credential)
        || proof.public_key.len() != 87
        || proof.signature.len() > 100
    {
        return None;
    }
    let key = URL_SAFE_NO_PAD.decode(&proof.public_key).ok()?;
    let signed = URL_SAFE_NO_PAD.decode(&proof.signature).ok()?;
    let payload = binding.proof_bytes(operation, &proof.credential, context);
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, &key)
        .verify(&payload, &signed)
        .ok()?;
    let credential = URL_SAFE_NO_PAD.decode(&proof.credential).ok()?;
    Some((id_for(&key), digest_key(&credential)))
}

pub fn new_credential() -> Result<String, String> {
    use ring::rand::SecureRandom;
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "无法生成配对凭据。")?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

#[derive(Deserialize, Serialize)]
struct TvIdentity {
    cert: Vec<u8>,
    pkcs8: Vec<u8>,
}

pub fn identity(path: &Path) -> Result<(String, Arc<ServerConfig>), String> {
    let identity = match load_json(path)? {
        Some(identity) => identity,
        None => {
            let rcgen::CertifiedKey { cert, signing_key } =
                rcgen::generate_simple_self_signed(vec![SERVER_NAME.into()])
                    .map_err(|err| err.to_string())?;
            let identity = TvIdentity {
                cert: cert.der().to_vec(),
                pkcs8: signing_key.serialize_der(),
            };
            save_json(path, &identity)?;
            identity
        }
    };
    let cert = CertificateDer::from(identity.cert);
    let id = cert_id(&cert).map_err(|err| err.to_string())?;
    let mut config = ServerConfig::builder_with_provider(default_provider().into())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|err| err.to_string())?
        .with_no_client_auth()
        .with_single_cert(vec![cert], PrivatePkcs8KeyDer::from(identity.pkcs8).into())
        .map_err(|err| err.to_string())?;
    config.send_tls13_tickets = 0;
    Ok((id, Arc::new(config)))
}

fn cert_id(cert: &CertificateDer<'_>) -> Result<String, Error> {
    let parsed = ParsedCertificate::try_from(cert)?;
    Ok(id_for(parsed.subject_public_key_info().as_ref()))
}

#[derive(Debug)]
struct PinnedTv(String);

impl ServerCertVerifier for PinnedTv {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if cert_id(cert)? == self.0 {
            return Ok(ServerCertVerified::assertion());
        }
        Err(Error::General("电视身份与配对记录不匹配。".into()))
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("手机遥控只支持 TLS 1.3。".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(
            message,
            cert,
            signature,
            &default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub async fn serve(
    listener: TcpListener,
    config: Arc<ServerConfig>,
    router: Router,
) -> std::io::Result<()> {
    let acceptor = TlsAcceptor::from(config);
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (tcp, _) = accepted?;
                if connections.len() >= 32 { continue; }
                let acceptor = acceptor.clone();
                let router = router.clone();
                connections.spawn(async move {
                    let Ok(Ok(tls)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await else { return };
                    let Ok(binding) = tls.get_ref().1.export_keying_material([0; 32], LABEL, None) else { return };
                    let service = TowerToHyperService::new(router.layer(Extension(TlsBinding(binding))));
                    let http = hyper::server::conn::http1::Builder::new()
                        .keep_alive(false).serve_connection(TokioIo::new(tls), service);
                    let _ = tokio::time::timeout(REQUEST_TIMEOUT, http).await;
                });
            }
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}

pub struct Reply {
    pub status: StatusCode,
    pub body: Bytes,
    pub comparison: String,
}

#[derive(Debug)]
pub struct RequestError {
    pub submitted: bool,
    pub message: String,
}

pub async fn request(
    address: SocketAddr,
    tv_id: &str,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: impl FnOnce(TlsBinding) -> Result<Bytes, String>,
) -> Result<Reply, RequestError> {
    let mut submitted = false;
    let network = async {
        if !validate_id(tv_id) {
            return Err("电视身份无效。".into());
        }
        let config = ClientConfig::builder_with_provider(default_provider().into())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|err| err.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedTv(tv_id.into())))
            .with_no_client_auth();
        let tcp = TcpStream::connect(address)
            .await
            .map_err(|err| err.to_string())?;
        let name = ServerName::try_from(SERVER_NAME).map_err(|err| err.to_string())?;
        let tls = TlsConnector::from(Arc::new(config))
            .connect(name, tcp)
            .await
            .map_err(|err| err.to_string())?;
        let binding = TlsBinding(
            tls.get_ref()
                .1
                .export_keying_material([0; 32], LABEL, None)
                .map_err(|err| err.to_string())?,
        );
        let data = body(binding)?;
        let (mut send, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .map_err(|err| err.to_string())?;
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, address.to_string());
        if !data.is_empty() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let request = request
            .body(Full::new(data))
            .map_err(|err| err.to_string())?;
        submitted = true;
        let exchange = async move {
            let response = send
                .send_request(request)
                .await
                .map_err(|err| err.to_string())?;
            let (parts, body) = response.into_parts();
            let body = Limited::new(body, 256 * 1024)
                .collect()
                .await
                .map_err(|err| err.to_string())?
                .to_bytes();
            Ok(Reply {
                status: parts.status,
                body,
                comparison: binding.comparison(),
            })
        };
        tokio::pin!(exchange, connection);
        tokio::select! {
            result = &mut exchange => result,
            result = &mut connection => {
                result.map_err(|err| err.to_string())?;
                exchange.await
            }
        }
    };
    tokio::time::timeout(REQUEST_TIMEOUT, network)
        .await
        .unwrap_or_else(|_| Err("连接电视超时。".to_string()))
        .map_err(|message| RequestError { submitted, message })
}
