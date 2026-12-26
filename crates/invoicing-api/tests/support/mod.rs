use base64::{Engine, engine::general_purpose::STANDARD};
use bergshamra::{DsigContext, KeysManager};
use std::path::Path;
// This checks signature integrity on the actual HTTP download. The embedded
// synthetic certificate says nothing about the trustworthiness of the issuer.
pub fn check_download(xml: &[u8]) {
    let xml = std::str::from_utf8(xml).unwrap();
    let doc = roxmltree::Document::parse(xml).unwrap();
    let ns = "http://www.w3.org/2000/09/xmldsig#";
    let cert = doc
        .descendants()
        .find(|n| n.has_tag_name((ns, "X509Certificate")))
        .unwrap();
    let der = STANDARD.decode(cert.text().unwrap()).unwrap();
    let mut keys = KeysManager::new();
    keys.add_key(bergshamra::keys::loader::load_x509_cert_der(&der).unwrap());
    let ctx = DsigContext::new(keys).with_trusted_keys_only(true);
    assert!(bergshamra::verify(&ctx, xml).unwrap().is_valid());
    let altered = xml.replace(">236.00<", ">237.00<");
    assert_ne!(xml, altered);
    assert!(!bergshamra::verify(&ctx, &altered).is_ok_and(|r| r.is_valid()));
}

pub fn check_schema(root: &Path, kind: &str, content: &[u8]) {
    let schema = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../resources/xsd/maindoc/UBL-{kind}-2.1.xsd"));
    let file = root.join(format!("{kind}.xml"));
    std::fs::write(&file, content).unwrap();
    let output = std::process::Command::new("xmllint")
        .args(["--nonet", "--noout", "--schema"])
        .arg(schema)
        .arg(file)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
