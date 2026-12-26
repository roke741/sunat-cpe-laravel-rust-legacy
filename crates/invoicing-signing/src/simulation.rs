//! Disposable identities for the offline example and loopback SOAP simulator.
use super::{Certificate, SigningError};
use std::{fs, process::Command};

pub struct SimulationIdentity {
    pfx: Vec<u8>,
    pem: Vec<u8>,
}

impl SimulationIdentity {
    /// OpenSSL generates a fresh key in a private directory removed before returning.
    pub fn generate() -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let dir = tempfile::tempdir()?;
        for args in [
            &[
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                "test.key",
                "-out",
                "test.crt",
                "-days",
                "1",
                "-subj",
                "/O=Offline Demo/CN=TEST ONLY - NOT VALID FOR SUNAT",
            ][..],
            &[
                "pkcs12",
                "-export",
                "-inkey",
                "test.key",
                "-in",
                "test.crt",
                "-out",
                "test.pfx",
                "-passout",
                "pass:test",
            ],
        ] {
            let output = Command::new("openssl")
                .current_dir(dir.path())
                .args(args)
                .output()?;
            if !output.status.success() {
                return Err(format!(
                    "OpenSSL failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                )
                .into());
            }
        }
        Ok(Self {
            pfx: fs::read(dir.path().join("test.pfx"))?,
            pem: fs::read(dir.path().join("test.crt"))?,
        })
    }

    pub fn certificate(&self) -> Result<Certificate, SigningError> {
        let (bytes, password) = self.test_pkcs12();
        Certificate::from_pkcs12(bytes, password)
    }

    /// Disposable key material for exercising the file-based test configuration.
    pub fn test_pkcs12(&self) -> (&[u8], &'static str) {
        (&self.pfx, "test")
    }

    pub fn certificate_pem(&self) -> &[u8] {
        &self.pem
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_password_is_rejected() {
        let identity = SimulationIdentity::generate().unwrap();
        assert!(matches!(
            Certificate::from_pkcs12(&identity.pfx, "wrong"),
            Err(SigningError::InvalidPassword)
        ));
    }
}
