use crate::server::Shared;
use panespan_core::identity::{leaf_point, spki_der, Fingerprint, Identity};
use panespan_core::trust::PeerStatus;
use panespan_core::wire::{PAIRING_ALPN, SESSION_ALPN};
use rustls::client::danger::HandshakeSignatureValid;
use rustls::crypto::{
    ring, verify_tls13_signature_with_raw_key, CryptoProvider, WebPkiSupportedAlgorithms,
};
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, SubjectPublicKeyInfoDer, UnixTime,
};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::NoServerSessionStorage;
use rustls::{
    DigitallySignedStruct, DistinguishedName, Error, PeerIncompatible, ServerConfig,
    SignatureScheme,
};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admit {
    Session,

    Pairing,

    Paired,
}

#[derive(Debug)]
struct PinVerifier {
    shared: Arc<Shared>,
    admit: Admit,
    algorithms: WebPkiSupportedAlgorithms,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shared")
    }
}

pub fn peer_fingerprint(cert: &[u8]) -> Option<Fingerprint> {
    leaf_point(cert).map(|p| panespan_core::identity::fingerprint(&p))
}

impl ClientCertVerifier for PinVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        let fp = peer_fingerprint(end_entity).ok_or(Error::PeerIncompatible(
            PeerIncompatible::NoSignatureSchemesInCommon,
        ))?;

        let status = self
            .shared
            .peer_status(&fp)
            .ok_or(Error::General("trust store unreadable".into()))?;
        let allowed = match (self.admit, status) {
            (_, PeerStatus::Revoked) => false,
            (Admit::Session, status) => self.shared.require_pairing.takes(Some(status)),
            (_, PeerStatus::Paired) => true,
            (Admit::Pairing, PeerStatus::Unknown) => true,
            (Admit::Paired, PeerStatus::Unknown) => false,
        };
        if allowed {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(Error::General("key not trusted".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::PeerIncompatible(
            PeerIncompatible::Tls13RequiredForQuic,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        if dss.scheme != SignatureScheme::ECDSA_NISTP256_SHA256 {
            return Err(Error::PeerIncompatible(
                PeerIncompatible::NoSignatureSchemesInCommon,
            ));
        }
        let point = leaf_point(cert).ok_or(Error::PeerIncompatible(
            PeerIncompatible::NoSignatureSchemesInCommon,
        ))?;
        let spki = spki_der(&point);
        verify_tls13_signature_with_raw_key(
            message,
            &SubjectPublicKeyInfoDer::from(spki.as_slice()),
            dss,
            &self.algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

pub struct TlsConfigs {
    pub session: Arc<ServerConfig>,
    pub pairing: Arc<ServerConfig>,
    pub paired: Arc<ServerConfig>,
}

fn build(
    id: &Identity,
    cert: &[u8],
    shared: &Arc<Shared>,
    admit: Admit,
) -> Result<Arc<ServerConfig>, String> {
    let provider: CryptoProvider = ring::default_provider();
    let algorithms = provider.signature_verification_algorithms;
    let verifier = Arc::new(PinVerifier {
        shared: shared.clone(),
        admit,
        algorithms,
    });
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(id.pkcs8().to_vec()));
    let mut config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![CertificateDer::from(cert.to_vec())], key)
        .map_err(|e| e.to_string())?;
    config.alpn_protocols = vec![SESSION_ALPN.to_vec(), PAIRING_ALPN.to_vec()];
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.max_early_data_size = 0;
    Ok(Arc::new(config))
}

pub fn configs(id: &Identity, shared: &Arc<Shared>) -> Result<TlsConfigs, String> {
    let cert = id.certificate().map_err(|e| e.0.to_string())?;
    Ok(TlsConfigs {
        session: build(id, &cert, shared, Admit::Session)?,
        pairing: build(id, &cert, shared, Admit::Pairing)?,
        paired: build(id, &cert, shared, Admit::Paired)?,
    })
}
