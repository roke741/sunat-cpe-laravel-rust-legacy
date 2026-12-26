//! One synthetic SUNAT beta structure test. Preparation is offline by default.
//! The API binary never invokes this example or exposes submission over HTTP.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bergshamra::{DsigContext, KeysManager};
use invoicing_core::{Invoice, InvoiceRequest};
use invoicing_provider::{Outcome, PackagedDocument, beta};
use invoicing_signing::SimulationIdentity;
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const FIXTURE: &str = include_str!("../../../examples/invoice.json");
const ROOT: &str = env!("CARGO_MANIFEST_DIR");
use invoicing_provider::beta::DEMO_SUFFIX;

fn today() -> Result<Date> {
    Ok(TimeZone::get("America/Lima")?
        .to_datetime(Timestamp::now())
        .date())
}

fn invoice(date: Date) -> Result<Invoice> {
    let mut value: Value = serde_json::from_str(FIXTURE)?;
    value["issue_date"] = json!(date.to_string());
    value["series"] = json!("FB01");
    value["number"] = json!(date.to_string().replace('-', "").parse::<u32>()?);
    let invoice = serde_json::from_value::<InvoiceRequest>(value)?.validate()?;
    if invoice.issuer_ruc() != "20123456786" || invoice.total() != "236.00" {
        return Err("unexpected test fixture".into());
    }
    Ok(invoice)
}

fn write_once(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn read_small(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if !path.symlink_metadata()?.is_file() {
        return Err("expected a regular artifact file".into());
    }
    File::open(path)?.take(65537).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() > 65536 {
        return Err("invalid test artifact size".into());
    }
    Ok(bytes)
}

fn verify_xml(invoice: &Invoice, xml: &str) -> Result<()> {
    // Require this exact fixture outside its XMLDSig slot. A valid signature alone
    // would not prevent a different signed invoice being substituted.
    let unsigned = invoicing_ubl::render_unsigned(invoice)?;
    let (prefix, suffix) = unsigned
        .split_once("<ext:ExtensionContent/>")
        .ok_or("signature slot missing")?;
    let sig = xml
        .strip_prefix(prefix)
        .and_then(|s| s.strip_suffix(suffix))
        .and_then(|s| s.strip_prefix("<ext:ExtensionContent>"))
        .and_then(|s| s.strip_suffix("</ext:ExtensionContent>"))
        .ok_or("signed invoice does not match today's beta fixture")?;
    let node = roxmltree::Document::parse(sig)?;
    let ns = "http://www.w3.org/2000/09/xmldsig#";
    if !node.root_element().has_tag_name((ns, "Signature"))
        || node.root_element().attribute("Id") != Some("SignatureSP")
    {
        return Err("unexpected signature".into());
    }
    let der = node
        .descendants()
        .find(|n| n.has_tag_name((ns, "X509Certificate")))
        .and_then(|n| n.text())
        .ok_or("missing embedded certificate")?;
    let mut keys = KeysManager::new();
    keys.add_key(bergshamra::keys::loader::load_x509_cert_der(
        &STANDARD.decode(der)?,
    )?);
    let ctx = DsigContext::new(keys).with_trusted_keys_only(true);
    if !bergshamra::verify(&ctx, xml)?.is_valid() {
        return Err("XML signature verification failed".into());
    }
    let schema = Path::new(ROOT).join("../../resources/xsd/maindoc/UBL-Invoice-2.1.xsd");
    let mut child = Command::new("xmllint")
        .args(["--nonet", "--noout", "--schema"])
        .arg(schema)
        .arg("-")
        .stdin(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("xmllint input unavailable")?
        .write_all(xml.as_bytes())?;
    if !child.wait()?.success() {
        return Err("UBL 2.1 schema check failed".into());
    }
    Ok(())
}

fn generate(root: &Path, dir: &Path, invoice: &Invoice) -> Result<()> {
    let identity =
        SimulationIdentity::generate().map_err(|_| "cannot generate disposable certificate")?;
    let package = invoicing_ubl::build(invoice, &identity.certificate()?)?;
    let tmp = tempfile::tempdir_in(root)?;
    for (extension, bytes) in [
        ("xml", package.signed.xml.as_bytes()),
        ("zip", package.zip.as_slice()),
    ] {
        write_once(
            &tmp.path().join(format!("{}.{extension}", package.stem)),
            bytes,
        )?;
    }
    // Publish the pair together. A concurrent preparation cannot replace a nonempty directory.
    fs::rename(tmp.path(), dir)?;
    Ok(())
}

struct Trial {
    dir: PathBuf,
    document: PackagedDocument,
    hash: String,
    request: beta::PreparedBill,
}

fn trial(root: &Path, date: Date, approval: Option<&str>, password: &str) -> Result<Trial> {
    let invoice = invoice(date)?;
    let dir = root.join(invoice.document_id());
    let stem = invoice.file_stem();
    if approval.is_none() && !dir.try_exists()? {
        fs::create_dir_all(root)?;
        generate(root, &dir, &invoice)?;
    }
    if !dir.symlink_metadata()?.is_dir() {
        return Err("invalid trial directory".into());
    }
    let file_name = format!("{stem}.zip");
    let bytes = read_small(&dir.join(&file_name))?;
    let mut hash = String::with_capacity(64);
    for byte in Sha256::digest(&bytes) {
        use std::fmt::Write;
        write!(hash, "{byte:02x}")?;
    }
    if approval.is_some_and(|approved| approved != hash) {
        return Err("ZIP digest mismatch. No submission.".into());
    }
    let xml = read_small(&dir.join(format!("{stem}.xml")))?;
    if invoicing_ubl::package(&stem, &xml)? != bytes {
        return Err("ZIP does not match the signed XML".into());
    }
    verify_xml(&invoice, std::str::from_utf8(&xml)?)?;
    let document = PackagedDocument {
        document_id: invoice.document_id(),
        file_name,
        bytes,
    };
    let ruc = invoice.issuer_ruc();
    let request = beta::prepare(ruc, &format!("{ruc}{DEMO_SUFFIX}"), password, &document)?;
    Ok(Trial {
        dir,
        document,
        hash,
        request,
    })
}

// A single durable claim for the entire checkout, independent of the day or
// certificate. A crash or inconclusive response never reopens delivery.
fn claim(root: &Path, trial: &Trial) -> Result<()> {
    let attempt = json!({"mode":"sunat_beta","document_id":trial.document.document_id,
        "sha256":trial.hash, "started":Timestamp::now().to_string(),"endpoint":trial.request.endpoint()});
    write_once(&root.join("attempt.json"),&serde_json::to_vec_pretty(&attempt)?)
        .map_err(|_|"could not reserve the single beta attempt. Check storage/sunat-beta/attempt.json before any further action")?;
    #[cfg(unix)]
    File::open(root)?.sync_all()?;
    Ok(())
}

fn record(dir: &Path, document: &PackagedDocument, response: beta::BetaResponse) -> Result<Value> {
    let mut report = json!({"mode":"sunat_beta", "document_id":document.document_id,
        "cdr_signature_verified": false, "finished":Timestamp::now().to_string()});
    if let Some((status, bytes)) = response.http {
        write_once(&dir.join("response.bin"), &bytes)?;
        report["http_status"] = json!(status);
    }
    match response.outcome {
        Outcome::Accepted { cdr, .. } | Outcome::Rejected { cdr, .. } => {
            let file = format!("R-{}", document.file_name);
            let expected = file.strip_suffix(".zip").ok_or("bad file name")?.to_owned() + ".xml";
            let matches = zip::ZipArchive::new(std::io::Cursor::new(&cdr))
                .is_ok_and(|mut archive| archive.by_name(&expected).is_ok());
            if !matches {
                write_once(&dir.join("unmatched-cdr.zip"), &cdr)?;
                report["status"] = json!("unknown");
                report["reason"] = json!("CDR file name mismatch");
            } else {
                write_once(&dir.join(&file), &cdr)?;
                let receipt = invoicing_ubl::parse_cdr_zip(&cdr, &document.document_id)?;
                report["status"] = json!("cdr_received");
                report["response_code"] = json!(receipt.response_code);
                report["cdr"] = json!(file);
                report["notes"] = json!(receipt.notes.len());
            }
        }
        Outcome::NotProcessed { reason } => {
            report["status"] = json!("not_processed");
            report["reason"] = json!(reason);
        }
        Outcome::UnknownDelivery { reason } => {
            report["status"] = json!("unknown");
            report["reason"] = json!(reason);
        }
        Outcome::Pending { .. } => report["status"] = json!("unknown"),
    }
    write_once(
        &dir.join("result.json"),
        &serde_json::to_vec_pretty(&report)?,
    )?;
    Ok(report)
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let approval = match args.as_slice() {
        [] => None,
        [flag] if flag == "--check-service" => {
            beta::check_service().await?;
            println!("SUNAT beta WSDL and sendBill binding verified over HTTPS. No invoice sent.");
            return Ok(());
        }
        [flag, hash]
            if flag == "--send-beta"
                && hash.len() == 64
                && hash.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            Some(hash.as_str())
        }
        _ => {
            return Err(
                "usage: sunat_beta [--check-service | --send-beta <reviewed-zip-sha256>]".into(),
            );
        }
    };
    let root = Path::new(ROOT).join("../../storage/sunat-beta");
    let date = today()?;
    let password = if approval.is_some() {
        let value = env::var("SUNAT_BETA_PASSWORD")
            .map_err(|_| "set the public beta password from the SUNAT manual")?;
        if !beta::demo_password(&value) {
            return Err("only the public beta demonstration password is permitted".into());
        }
        value
    } else {
        "offline-only".to_string()
    };
    let checked = trial(&root, date, approval, &password)?;
    if approval.is_none() {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "status":"prepared","sent":false,"mode":"sunat_beta","issue_date":date.to_string(),
                "document_id":checked.document.document_id,"total":"236.00","currency":"PEN",
                "zip":checked.dir.join(&checked.document.file_name).canonicalize()?,
                "sha256":checked.hash, "endpoint":checked.request.endpoint(),
                "attempt_reserved":root.join("attempt.json").try_exists()?,
            }))?
        );
        return Ok(());
    }
    if today()? != date {
        return Err("Lima date changed. Prepare a fresh fixture.".into());
    }
    claim(&root, &checked)?;
    let outcome = checked.request.submit_once().await;
    let report = record(&checked.dir, &checked.document, outcome)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    if report["response_code"] != "0" {
        return Err("no positive beta response. Review result.json. Do not resubmit.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_reviewed_zip_can_be_claimed_and_only_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let date = "2026-12-25".parse()?;
        let checked = trial(root, date, None, "offline")?;
        let hash = checked.hash.as_str();
        assert_eq!(checked.document.document_id, "FB01-20261225");
        assert!(trial(root, date, Some(&"0".repeat(64)), "offline").is_err());
        assert!(trial(root, "2026-12-26".parse()?, Some(hash), "offline").is_err());
        assert!(!root.join("attempt.json").exists());
        let same = trial(root, date, Some(hash), "offline")?;
        assert_eq!(same.document, checked.document);
        claim(root, &checked)?;
        assert!(claim(root, &same).is_err());
        let attempt: Value = serde_json::from_slice(&fs::read(root.join("attempt.json"))?)?;
        assert_eq!(attempt["sha256"], hash);
        assert!(!attempt.to_string().contains("offline"));
        fs::write(checked.dir.join(&checked.document.file_name), b"different")?;
        assert!(trial(root, date, None, "offline").is_err());
        assert!(trial(root, date, Some(hash), "offline").is_err());
        Ok(())
    }

    #[test]
    fn a_different_signed_fixture_is_refused() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let item = trial(dir.path(), "2026-12-25".parse()?, None, "offline")?;
        let xml = fs::read_to_string(
            item.dir
                .join(item.document.file_name.replace(".zip", ".xml")),
        )?;
        assert!(verify_xml(&invoice("2026-12-26".parse()?)?, &xml).is_err());
        let corrupt = xml.replace("<ds:SignatureValue>", "<ds:SignatureValue>AAAA");
        assert_ne!(xml, corrupt);
        assert!(verify_xml(&invoice("2026-12-25".parse()?)?, &corrupt).is_err());
        Ok(())
    }

    #[test]
    fn unrecognized_response_is_preserved_without_enabling_a_retry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let item = trial(dir.path(), "2026-12-25".parse()?, None, "offline")?;
        claim(dir.path(), &item)?;
        let report = record(
            &item.dir,
            &item.document,
            beta::BetaResponse {
                http: Some((502, b"unrecognized reply".to_vec())),
                outcome: Outcome::UnknownDelivery {
                    reason: "unexpected HTTP status 502".into(),
                },
            },
        )?;
        assert_eq!(report["status"], "unknown");
        assert_eq!(report["http_status"], 502);
        assert!(!report.to_string().contains("unrecognized reply"));
        assert_eq!(
            fs::read(item.dir.join("response.bin"))?,
            b"unrecognized reply"
        );
        assert!(claim(dir.path(), &item).is_err());
        Ok(())
    }

    #[test]
    fn a_matching_series_alone_cannot_identify_the_receipt() -> Result<()> {
        let doc = PackagedDocument {
            document_id: "FB01-20261225".into(),
            file_name: "20123456786-01-FB01-20261225.zip".into(),
            bytes: vec![],
        };
        let xml = br#"<ApplicationResponse xmlns="urn:oasis:names:specification:ubl:schema:xsd:ApplicationResponse-2" xmlns:a="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2" xmlns:b="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2"><a:DocumentResponse><a:Response><b:ReferenceID>FB01-20261225</b:ReferenceID><b:ResponseCode>0</b:ResponseCode></a:Response></a:DocumentResponse></ApplicationResponse>"#;
        for (stem, status) in [
            ("R-20123456786-01-FB01-20261225", "cdr_received"),
            ("R-20987654326-01-FB01-20261225", "unknown"),
            ("R-20123456786-07-FB01-20261225", "unknown"),
        ] {
            let dir = tempfile::tempdir()?;
            let cdr = invoicing_ubl::package(stem, xml)?;
            let report = record(
                dir.path(),
                &doc,
                beta::BetaResponse {
                    http: None,
                    outcome: Outcome::Accepted {
                        cdr,
                        observations: vec![],
                    },
                },
            )?;
            assert_eq!(report["status"], status);
            assert_eq!(report["cdr_signature_verified"], false);
            assert_eq!(
                report.get("response_code").is_some(),
                status == "cdr_received"
            );
        }
        Ok(())
    }
}
