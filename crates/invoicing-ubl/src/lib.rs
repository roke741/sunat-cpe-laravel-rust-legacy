//! Local UBL invoice generation. Submission and provider credentials are out of scope.
mod cdr;
mod packaging;
mod render;

use invoicing_core::Invoice;
use invoicing_signing::{Certificate, SignedXml, SigningError};

pub use cdr::{Cdr, CdrError, parse_cdr_zip};
pub use packaging::{PackagingError, package};
pub use render::render as render_unsigned;

#[derive(Debug, thiserror::Error)]
pub enum InvoiceError {
    #[error("invoice template failed: {0}")]
    Template(#[from] minijinja::Error),
    #[error(transparent)]
    Signing(#[from] SigningError),
    #[error(transparent)]
    Packaging(#[from] PackagingError),
}

/// The signed bytes and their envelope are built together, without reserializing the XML.
pub struct InvoicePackage {
    pub stem: String,
    pub signed: SignedXml,
    pub zip: Vec<u8>,
}

pub fn build(invoice: &Invoice, certificate: &Certificate) -> Result<InvoicePackage, InvoiceError> {
    let xml = render::render(invoice)?;
    let signed = invoicing_signing::sign(&xml, certificate)?;
    invoicing_signing::verify(&signed.xml, certificate)?;
    let stem = invoice.file_stem();
    let zip = packaging::package(&stem, signed.xml.as_bytes())?;
    Ok(InvoicePackage { stem, signed, zip })
}
