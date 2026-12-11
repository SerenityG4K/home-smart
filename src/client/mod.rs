//! Client du serveur HomeSmart : connexion TLS authentifiée (`conn`), profil gardé sur ce PC
//! (`profile`), et `Remote`, le serveur vu avec l'API du hub (`remote`).

pub mod conn;
pub mod profile;
pub mod remote;

pub use profile::Profile;
pub use remote::{LinkState, Remote};

/// Empreinte SHA-256 d'un certificat, en « AB:CD:… » (comme le serveur l'affiche).
pub fn fingerprint(der: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(der).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// Empreinte du certificat d'un fichier PEM (celui qu'un serveur de cette machine a créé).
pub fn fingerprint_of_pem_file(path: &std::path::Path) -> Option<String> {
    use rustls::pki_types::pem::PemObject;
    let der = rustls::pki_types::CertificateDer::from_pem_file(path).ok()?;
    Some(fingerprint(der.as_ref()))
}
