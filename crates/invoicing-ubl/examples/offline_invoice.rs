//! Run from the workspace root with cargo run -p invoicing-ubl --example offline_invoice.
#[path = "../tests/support/mod.rs"]
mod support;

use invoicing_core::InvoiceRequest;
use std::fs;
use support::{REQUEST, Result, TestIdentity};

fn main() -> Result<()> {
    let invoice = serde_json::from_str::<InvoiceRequest>(REQUEST)?.validate()?;
    let identity = TestIdentity::generate()?;
    let package = invoicing_ubl::build(&invoice, &identity.certificate()?)?;
    identity.check_package(&package)?;

    // Fresh directory per run. Never replace artifacts from an earlier test.
    fs::create_dir_all("storage")?;
    let dir = tempfile::Builder::new()
        .prefix("offline-")
        .tempdir_in("storage")?;
    for (extension, bytes) in [
        ("xml", package.signed.xml.as_bytes()),
        ("zip", package.zip.as_slice()),
    ] {
        fs::write(
            dir.path().join(format!("{}.{extension}", package.stem)),
            bytes,
        )?;
    }
    println!(
        "Offline test only. No submission. Total PEN {}",
        invoice.total()
    );
    println!(
        "Verified UBL 2.1, XMLDSig and ZIP contents for {}",
        package.stem
    );
    println!("Files saved in {}", dir.keep().display());
    Ok(())
}
