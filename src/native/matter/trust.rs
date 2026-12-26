//! Fabricants reconnus. Un appareil Matter prouve qu'il est authentique avec un certificat dont la
//! racine est dans le registre public du standard (Distributed Compliance Ledger). HomeSmart y prend
//! la liste à la première activation, puis de temps en temps ; elle ne dit rien de la maison.

use anyhow::{bail, Context, Result};
use base64::Engine;
use matter_controller::AttestationTrust;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

const REGISTRY: &str = "https://on.dcl.csa-iot.org/dcl/pki/all-certificates?pagination.limit=5000";
/// Au-delà, la liste est redemandée, sans gêner personne si le registre ne répond pas.
pub const OLD: u64 = 14 * 86_400;

#[derive(Serialize, Deserialize, Clone, Default, PartialEq)]
#[serde(default)]
pub struct Makers {
    /// Date de lecture (secondes Unix).
    pub at: u64,
    /// Racines des fabricants, puis signataires des certifications ; en base64.
    pub roots: Vec<String>,
    pub signers: Vec<String>,
}

#[derive(Deserialize)]
struct Page {
    certificates: Vec<Group>,
}

#[derive(Deserialize)]
struct Group {
    #[serde(default)]
    certs: Vec<Cert>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
struct Cert {
    pem_cert: String,
    is_root: bool,
    subject_as_text: String,
    certificate_type: String,
}

fn der(pem: &str) -> Option<String> {
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).map(str::trim).collect();
    base64::engine::general_purpose::STANDARD.decode(&body).ok().filter(|b| b.first() == Some(&0x30)).map(|_| body)
}

fn read(page: &[u8], at: u64) -> Result<Makers> {
    let page: Page = serde_json::from_slice(page).context("réponse illisible du registre Matter")?;
    let mut out = Makers { at, ..Default::default() };
    for c in page.certificates.into_iter().flat_map(|g| g.certs) {
        // Les certificats des réseaux d'autres logiciels ne concernent pas les appareils.
        if !matches!(c.certificate_type.as_str(), "" | "DeviceAttestationPKI") {
            continue;
        }
        let Some(d) = der(&c.pem_cert) else { continue };
        if c.is_root {
            out.roots.push(d);
        } else if c.subject_as_text.contains("Certification Declaration Signing Key") && c.subject_as_text.contains("O=CSA") {
            out.signers.push(d);
        }
    }
    if out.roots.len() < 5 || out.signers.is_empty() {
        bail!("le registre Matter a rendu une liste incomplète");
    }
    Ok(out)
}

pub async fn download(at: u64) -> Result<Makers> {
    let page = tokio::task::spawn_blocking(|| -> Result<Vec<u8>> {
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(30))).https_only(true).build().into();
        Ok(agent.get(REGISTRY).call()?.body_mut().with_config().limit(16 << 20).read_to_vec()?)
    })
    .await?
    .context("la liste des fabricants Matter reconnus n'a pas pu être téléchargée ; vérifie la connexion à Internet")?;
    read(&page, at)
}

/// La liste, comme l'attend la bibliothèque : elle ne la lit que dans des dossiers. Ils sont neufs,
/// lisibles de nous seuls, et effacés aussitôt.
pub fn trust(m: &Makers) -> Result<AttestationTrust> {
    let dir = std::env::temp_dir().join(format!("homesmart-matter-{:016x}", rand::random::<u64>()));
    let fill = |name: &str, all: &[String]| -> Result<std::path::PathBuf> {
        let sub = dir.join(name);
        private_dir(&sub)?;
        for (i, c) in all.iter().enumerate() {
            std::fs::write(sub.join(format!("{i}.der")), base64::engine::general_purpose::STANDARD.decode(c)?)?;
        }
        Ok(sub)
    };
    let build = || {
        private_dir(&dir)?;
        let (roots, signers) = (fill("roots", &m.roots)?, fill("signers", &m.signers)?);
        readable(&roots);
        Ok(AttestationTrust::from_dirs(&roots, &signers)?)
    };
    let out = build();
    let _ = std::fs::remove_dir_all(&dir);
    out
}

/// Un certificat que la bibliothèque ne sait pas lire ne doit pas faire refuser tous les autres.
fn readable(dir: &Path) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let ok = std::fs::read(f.path()).is_ok_and(|b| matter_commissioning::Paa::from_der(&b).is_ok());
        if !ok {
            tracing::debug!("matter : certificat de fabricant ignoré");
            let _ = std::fs::remove_file(f.path());
        }
    }
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(dir);
    #[cfg(not(unix))]
    std::fs::DirBuilder::new().create(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_is_sorted_and_checked() {
        let cert = |root: bool, subject: &str, kind: &str| serde_json::json!({ "pemCert": "-----BEGIN CERTIFICATE-----\nMAA=\n-----END CERTIFICATE-----\n", "isRoot": root, "subjectAsText": subject, "certificateType": kind });
        let page = |roots: usize| {
            let mut certs: Vec<_> = (0..roots).map(|_| cert(true, "CN=Un fabricant", "DeviceAttestationPKI")).collect();
            certs.push(cert(false, "CN=Certification Declaration Signing Key 001,O=CSA,vid=0xC5A0", "DeviceAttestationPKI"));
            certs.push(cert(false, "CN=Un intermédiaire", "DeviceAttestationPKI"));
            certs.push(cert(true, "CN=Un autre logiciel", "OperationalPKI"));
            serde_json::to_vec(&serde_json::json!({ "certificates": [{ "certs": certs }] })).unwrap()
        };
        let m = read(&page(6), 9).unwrap();
        assert_eq!((m.at, m.roots.len(), m.signers.len()), (9, 6, 1));
        assert!(read(&page(2), 9).is_err() && read(b"<html>", 9).is_err());
    }

    /// Le vrai registre : `cargo test -- --ignored the_real_registry`.
    #[tokio::test]
    #[ignore = "demande Internet"]
    async fn the_real_registry_is_readable() {
        let m = download(1).await.unwrap();
        println!("{} fabricants, {} signataires", m.roots.len(), m.signers.len());
        trust(&m).unwrap();
        assert!(m.roots.len() > 40 && m.signers.len() >= 5);
    }
}
