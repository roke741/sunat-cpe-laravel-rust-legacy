//! Offline test harness shared by the example and integration tests.
use std::{
    error::Error,
    io::{Cursor, Read, Write},
    path::Path,
    process::{Command, Stdio},
};

use bergshamra::{DsigContext, KeysManager};
use invoicing_signing::Certificate;
use invoicing_ubl::InvoicePackage;

pub const REQUEST: &str = include_str!("../../../../examples/invoice.json");
pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub struct TestIdentity(invoicing_signing::SimulationIdentity);

impl TestIdentity {
    pub fn generate() -> Result<Self> {
        Ok(Self(
            invoicing_signing::SimulationIdentity::generate().map_err(|e| e.to_string())?,
        ))
    }

    pub fn certificate(&self) -> Result<Certificate> {
        Ok(self.0.certificate()?)
    }

    pub fn verify(&self, xml: &str) -> Result<()> {
        let mut keys = KeysManager::new();
        keys.add_key(bergshamra::keys::loader::load_x509_cert_pem(
            self.0.certificate_pem(),
        )?);
        let context = DsigContext::new(keys).with_trusted_keys_only(true);
        let outcome = bergshamra::verify(&context, xml)?;
        if !outcome.is_valid() {
            return Err("independent signature verification failed".into());
        }
        Ok(())
    }

    pub fn check_package(&self, package: &InvoicePackage) -> Result<()> {
        let mut zip = zip::ZipArchive::new(Cursor::new(&package.zip))?;
        if zip.len() != 1 {
            return Err("expected exactly one ZIP entry".into());
        }
        let mut xml = String::new();
        zip.by_name(&format!("{}.xml", package.stem))?
            .read_to_string(&mut xml)?;
        if xml != package.signed.xml {
            return Err("signed bytes changed during packaging".into());
        }
        validate_xsd(&xml)?;
        self.verify(&xml)
    }
}

pub fn validate_xsd(xml: &str) -> Result<()> {
    let schema = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../resources/xsd/maindoc/UBL-Invoice-2.1.xsd");
    let mut child = Command::new("xmllint")
        .args(["--nonet", "--noout", "--schema"])
        .arg(schema)
        .arg("-")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("missing xmllint stdin")?
        .write_all(xml.as_bytes())?;
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(())
}
