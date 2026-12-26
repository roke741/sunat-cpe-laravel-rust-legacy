mod support;

use invoicing_core::InvoiceRequest;
use invoicing_ubl::build;
use serde_json::{Value, json};
use std::sync::OnceLock;
use support::{REQUEST, Result, TestIdentity, validate_xsd};

fn identity() -> &'static TestIdentity {
    static IDENTITY: OnceLock<TestIdentity> = OnceLock::new();
    IDENTITY.get_or_init(|| TestIdentity::generate().expect("generate disposable signing key"))
}

#[test]
fn signed_invoice_survives_zip_and_independent_verification() -> Result<()> {
    let invoice = serde_json::from_str::<InvoiceRequest>(REQUEST)?.validate()?;
    let key = identity().certificate()?;
    let package = build(&invoice, &key)?;
    assert_eq!(package.stem, "20123456786-01-F001-1");
    identity().check_package(&package)?;
    let xml = &package.signed.xml;
    assert_eq!(xml.matches("<ds:Signature ").count(), 1);
    assert!(xml.contains("Id=\"SignatureSP\""));
    assert!(xml.contains("<cbc:URI>#SignatureSP</cbc:URI>"));
    assert!(xml.contains(&format!(
        "<ds:DigestValue>{}</ds:DigestValue>",
        package.signed.digest_value
    )));
    assert!(xml.contains("Emisor de Prueba &amp; Compañía S.A.C."));
    assert!(xml.contains("<cbc:PriceAmount currencyID=\"PEN\">118.00<"));
    assert!(xml.contains("<cbc:PayableAmount currencyID=\"PEN\">236.00<"));
    assert_eq!(build(&invoice, &key)?.zip, package.zip);
    Ok(())
}

#[test]
fn schema_and_signature_detect_different_changes() -> Result<()> {
    let invoice = serde_json::from_str::<InvoiceRequest>(REQUEST)?.validate()?;
    let package = build(&invoice, &identity().certificate()?)?;
    let xml = &package.signed.xml;
    identity().verify(xml)?;
    let changed = xml.replace(">236.00<", ">900.00<");
    assert_ne!(*xml, changed);
    validate_xsd(&changed)?;
    assert!(identity().verify(&changed).is_err());
    let missing_currency = xml.replacen(" currencyID=\"PEN\"", "", 1);
    assert!(validate_xsd(&missing_currency).is_err());
    let signature_start = xml.find("<ds:SignatureValue>").unwrap() + "<ds:SignatureValue>".len();
    let mut broken = xml.clone();
    let replacement = if xml.as_bytes()[signature_start] == b'A' {
        "B"
    } else {
        "A"
    };
    broken.replace_range(signature_start..signature_start + 1, replacement);
    assert!(identity().verify(&broken).is_err());
    assert!(TestIdentity::generate()?.verify(xml).is_err());
    Ok(())
}

#[test]
fn multiple_lines_round_price_and_escape_xml() -> Result<()> {
    let mut input: Value = serde_json::from_str(REQUEST)?;
    let mut item = input["lines"][0].clone();
    item["quantity"] = json!("3");
    item["unit_value"] = json!("33.333");
    item["description"] = json!("Café & té <2> \"sí\" 'ñ'");
    input["lines"].as_array_mut().unwrap().push(item);
    let invoice = serde_json::from_value::<InvoiceRequest>(input)?.validate()?;
    let package = build(&invoice, &identity().certificate()?)?;
    identity().check_package(&package)?;
    let xml = &package.signed.xml;
    assert_eq!(invoice.total(), "354.00");
    assert_eq!(xml.matches("<cac:InvoiceLine>").count(), 2);
    assert!(xml.contains("Café &amp; té &lt;2&gt; &quot;sí&quot; &apos;ñ&apos;"));
    assert!(xml.contains("<cbc:PriceAmount currencyID=\"PEN\">39.3333333333<"));
    assert!(xml.contains("<cbc:TaxInclusiveAmount currencyID=\"PEN\">354.00<"));
    Ok(())
}
