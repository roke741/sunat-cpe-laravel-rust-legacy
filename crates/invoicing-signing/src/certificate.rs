use jiff::Timestamp;
use p12_keystore::{KeyStore, Pkcs12ImportPolicy};
use rsa::pkcs1v15::{Signature, SigningKey};
use rsa::pkcs8::{DecodePrivateKey, DecodePublicKey};
use rsa::signature::{Keypair, SignatureEncoding, Signer, Verifier};
use rsa::{PrivateKey, PublicKey};
use sha2::Sha256;
use x509_cert::der::{Decode, Encode};

use super::SigningError;

/// The issuer's signing certificate: an RSA private key and its X.509 certificate.
pub struct Certificate {
    signing_key: SigningKey<Sha256>,
    der: Vec<u8>,
    not_before: Timestamp,
    not_after: Timestamp,
}

impl std::fmt::Debug for Certificate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Certificate")
            .field("not_before", &self.not_before)
            .field("not_after", &self.not_after)
            .finish_non_exhaustive()
    }
}

impl Certificate {
    /// Reads a PKCS#12 file (`.pfx`/`.p12`), the format SUNAT certificates are
    /// delivered in. Both modern (AES/PBKDF2) and legacy (RC2/3DES) encryption work.
    pub fn from_pkcs12(der: &[u8], password: &str) -> Result<Self, SigningError> {
        let keystore =
            KeyStore::from_pkcs12(der, password, Pkcs12ImportPolicy::Strict).map_err(|error| {
                match error {
                    // A wrong password fails the MAC check, or decrypts to garbage when there is no MAC.
                    p12_keystore::error::Error::MacError(_)
                    | p12_keystore::error::Error::UnpadError => SigningError::InvalidPassword,
                    error => invalid(error),
                }
            })?;
        let (_, chain) = keystore
            .private_key_chain()
            .ok_or(SigningError::MissingKey)?;
        let certificate = chain.certs().first().ok_or(SigningError::MissingKey)?;

        let private_key = PrivateKey::from_pkcs8_der(chain.key().as_der())
            .map_err(|_| SigningError::MissingKey)?;
        let certificate =
            x509_cert::Certificate::from_der(certificate.as_der()).map_err(invalid)?;

        let public_key_der = certificate
            .tbs_certificate()
            .subject_public_key_info()
            .to_der()
            .map_err(invalid)?;
        let public_key = PublicKey::from_public_key_der(&public_key_der).map_err(invalid)?;
        if public_key != private_key.to_public_key() {
            return Err(invalid(
                "the certificate does not belong to the private key",
            ));
        }

        let validity = certificate.tbs_certificate().validity();
        let not_before = validity.not_before.to_unix_duration();
        let not_after = validity.not_after.to_unix_duration();
        Ok(Self {
            signing_key: SigningKey::new(private_key),
            der: certificate.to_der().map_err(invalid)?,
            not_before: Timestamp::from_second(not_before.as_secs() as i64).map_err(invalid)?,
            not_after: Timestamp::from_second(not_after.as_secs() as i64).map_err(invalid)?,
        })
    }

    pub fn not_before(&self) -> Timestamp {
        self.not_before
    }

    pub fn not_after(&self) -> Timestamp {
        self.not_after
    }

    /// Refuses a certificate whose validity period does not include `now`.
    pub fn check_validity(&self, now: Timestamp) -> Result<(), SigningError> {
        check_period(self.not_before, self.not_after, now)
    }

    /// The X.509 certificate in DER, as embedded in `ds:X509Certificate`.
    pub(crate) fn der(&self) -> &[u8] {
        &self.der
    }

    /// RSA PKCS#1 v1.5 signature with SHA-256.
    pub(crate) fn sign(&self, data: &[u8]) -> Result<Vec<u8>, SigningError> {
        Ok(self.signing_key.try_sign(data).map_err(invalid)?.to_vec())
    }

    /// Whether `signature` is this certificate's signature of `data`.
    pub(crate) fn verifies(&self, data: &[u8], signature: &[u8]) -> bool {
        Signature::try_from(signature).is_ok_and(|signature| {
            self.signing_key
                .verifying_key()
                .verify(data, &signature)
                .is_ok()
        })
    }
}

/// Both ends of the period are valid instants.
fn check_period(
    not_before: Timestamp,
    not_after: Timestamp,
    now: Timestamp,
) -> Result<(), SigningError> {
    if now < not_before {
        return Err(SigningError::NotYetValid(not_before.to_string()));
    }
    if not_after < now {
        return Err(SigningError::Expired(not_after.to_string()));
    }
    Ok(())
}

fn invalid(error: impl std::fmt::Display) -> SigningError {
    SigningError::InvalidCertificate(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(now: i64) -> Result<(), SigningError> {
        let at = |second| Timestamp::from_second(second).unwrap();
        check_period(at(100), at(200), at(now))
    }

    #[test]
    fn validity_period_includes_both_ends() {
        for now in [100, 150, 200] {
            assert!(check(now).is_ok(), "{now}");
        }
    }

    #[test]
    fn certificate_not_yet_valid_is_reported() {
        let error = check(99).unwrap_err();

        assert!(matches!(error, SigningError::NotYetValid(_)), "{error:?}");
        assert_eq!(
            error.to_string(),
            "The certificate is not valid until 1970-01-01T00:01:40Z."
        );
    }

    #[test]
    fn expired_certificate_is_reported() {
        let error = check(201).unwrap_err();

        assert!(matches!(error, SigningError::Expired(_)), "{error:?}");
        assert_eq!(
            error.to_string(),
            "The certificate expired on 1970-01-01T00:03:20Z."
        );
    }
}
