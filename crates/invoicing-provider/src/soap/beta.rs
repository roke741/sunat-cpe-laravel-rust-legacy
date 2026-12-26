//! SUNAT beta invoice preparation. HTTPS delivery is compiled only on explicit opt-in.
#[cfg(feature = "sunat-beta")]
mod transport;
#[cfg(feature = "sunat-beta")]
pub use transport::{BetaResponse, check_service};

#[cfg(feature = "sunat-beta")]
/// Public test account suffix documented in the SUNAT programmer manual.
pub const DEMO_SUFFIX: &str = "MODDATOS";

#[cfg(feature = "sunat-beta")]
pub fn demo_password(value: &str) -> bool {
    value == DEMO_SUFFIX || value == DEMO_SUFFIX.to_ascii_lowercase()
}

use std::fmt;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{Body, Request, Url};

use super::{Operation, file_fields, is_digits, is_plain_text, soap_request, split_invoice_id};
use crate::PackagedDocument;

const ENDPOINT: &str = "https://e-beta.sunat.gob.pe/ol-ti-itcpfegem-beta/billService";

/// An opaque, single-use request for the fixed beta URL.
pub struct PreparedBill {
    /// Holds credentials and the document, so it must stay private.
    request: Request,
    #[cfg(feature = "sunat-beta")]
    document_id: String,
    #[cfg(feature = "sunat-beta")]
    demo: bool,
}

// Manual so that credentials and the body can never reach a log.
impl fmt::Debug for PreparedBill {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedBill")
            .field("endpoint", &self.endpoint())
            .field("body_len", &self.body_len())
            .finish_non_exhaustive()
    }
}

impl PreparedBill {
    pub fn endpoint(&self) -> &str {
        self.request.url().as_str()
    }

    /// Length in bytes of the SOAP envelope.
    pub fn body_len(&self) -> usize {
        self.request
            .body()
            .and_then(Body::as_bytes)
            .map_or(0, <[u8]>::len)
    }
}

/// Builds the request for an invoice without any network access.
///
/// `username` is the RUC followed by the SOL user. Expects `document_id` such
/// as `F001-1` and `file_name` equal to `{ruc}-01-{document_id}.zip`.
pub fn prepare(
    ruc: &str,
    username: &str,
    password: &str,
    document: &PackagedDocument,
) -> Result<PreparedBill, &'static str> {
    if ruc.len() != 11 || !is_digits(ruc) {
        return Err("RUC must have 11 digits");
    }
    if !is_plain_text(username) || !is_plain_text(password) {
        return Err("credentials must be non-empty and free of control characters");
    }
    if username.strip_prefix(ruc).is_none_or(str::is_empty) {
        return Err("username must be the RUC followed by the SOL user");
    }
    let id = &document.document_id;
    if split_invoice_id(id).is_none() || document.file_name != format!("{ruc}-01-{id}.zip") {
        return Err("invoice identifier or file name is invalid");
    }
    if document.bytes.is_empty() {
        return Err("package must not be empty");
    }

    let content = STANDARD.encode(&document.bytes);
    let fields = file_fields(document, &content);
    let url = Url::parse(ENDPOINT).map_err(|_| "endpoint is invalid")?;
    let request = soap_request(url, username, password, Operation::SendBill, &fields);
    Ok(PreparedBill {
        request,
        #[cfg(feature = "sunat-beta")]
        document_id: id.clone(),
        #[cfg(feature = "sunat-beta")]
        demo: username.strip_prefix(ruc) == Some(DEMO_SUFFIX) && demo_password(password),
    })
}

#[cfg(test)]
mod tests {
    use super::super::{PASSWORD_TEXT, SERVICE_NS, SOAP_NS, WSSE_NS};
    use super::*;

    const RUC: &str = "20123456786";
    const USERNAME: &str = "20123456786USER&1";
    const PASSWORD: &str = "p<&>\"'w";

    fn invoice() -> PackagedDocument {
        PackagedDocument {
            document_id: "F001-1".into(),
            file_name: format!("{RUC}-01-F001-1.zip"),
            bytes: (0..=255).collect(),
        }
    }

    fn prepared() -> PreparedBill {
        prepare(RUC, USERNAME, PASSWORD, &invoice()).unwrap()
    }

    fn body(bill: &PreparedBill) -> &str {
        let bytes = bill.request.body().unwrap().as_bytes().unwrap();
        std::str::from_utf8(bytes).unwrap()
    }

    #[cfg(feature = "sunat-beta")]
    #[test]
    fn only_public_beta_examples_are_eligible_for_delivery() {
        let user = format!("{RUC}{DEMO_SUFFIX}");
        assert!(!prepared().demo);
        assert!(!prepare(RUC, &user, PASSWORD, &invoice()).unwrap().demo);
        assert!(
            !prepare(RUC, USERNAME, DEMO_SUFFIX, &invoice())
                .unwrap()
                .demo
        );
        for public in [DEMO_SUFFIX.to_string(), DEMO_SUFFIX.to_ascii_lowercase()] {
            assert!(prepare(RUC, &user, &public, &invoice()).unwrap().demo);
        }
    }

    #[test]
    fn request_targets_the_fixed_beta_endpoint() {
        let bill = prepared();
        assert_eq!(
            bill.endpoint(),
            "https://e-beta.sunat.gob.pe/ol-ti-itcpfegem-beta/billService"
        );
        assert_eq!(bill.request.method(), reqwest::Method::POST);
        let headers = bill.request.headers();
        assert_eq!(headers.len(), 2);
        assert_eq!(headers["content-type"], "text/xml; charset=utf-8");
        assert_eq!(headers["soapaction"], "\"urn:sendBill\"");
    }

    #[test]
    fn body_is_a_send_bill_call_with_the_exact_package_bytes() {
        let bill = prepared();
        let xml = body(&bill);
        assert_eq!(bill.body_len(), xml.len());

        let document = roxmltree::Document::parse(xml).unwrap();
        let root = document.root_element();
        assert!(root.has_tag_name((SOAP_NS, "Envelope")));
        let soap_body = root.last_element_child().unwrap();
        assert!(soap_body.has_tag_name((SOAP_NS, "Body")));
        assert_eq!(soap_body.children().count(), 1);
        let call = soap_body.first_element_child().unwrap();
        assert!(call.has_tag_name((SERVICE_NS, "sendBill")));

        let fields: Vec<_> = call
            .children()
            .map(|node| {
                assert_eq!(node.tag_name().namespace(), None);
                (node.tag_name().name(), node.text().unwrap())
            })
            .collect();
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0], ("fileName", "20123456786-01-F001-1.zip"));
        assert_eq!(fields[1].0, "contentFile");
        assert_eq!(STANDARD.decode(fields[1].1).unwrap(), invoice().bytes);
    }

    #[test]
    fn header_carries_a_wsse_username_token() {
        let bill = prepared();
        let document = roxmltree::Document::parse(body(&bill)).unwrap();
        let header = document.root_element().first_element_child().unwrap();
        assert!(header.has_tag_name((SOAP_NS, "Header")));
        let security = header.first_element_child().unwrap();
        assert!(security.has_tag_name((WSSE_NS, "Security")));
        let token = security.first_element_child().unwrap();
        assert!(token.has_tag_name((WSSE_NS, "UsernameToken")));

        let username = token.first_element_child().unwrap();
        assert!(username.has_tag_name((WSSE_NS, "Username")));
        assert_eq!(username.text(), Some(USERNAME));
        let password = token.last_element_child().unwrap();
        assert!(password.has_tag_name((WSSE_NS, "Password")));
        assert_eq!(password.text(), Some(PASSWORD));
        assert_eq!(password.attribute("Type"), Some(PASSWORD_TEXT));
    }

    #[test]
    fn debug_shows_only_the_endpoint_and_body_length() {
        let bill = prepared();
        assert_eq!(
            format!("{bill:?}"),
            format!(
                "PreparedBill {{ endpoint: {ENDPOINT:?}, body_len: {}, .. }}",
                bill.body_len()
            )
        );
    }

    #[test]
    fn invalid_ruc_and_credentials_are_refused() {
        for (ruc, username, password) in [
            ("", USERNAME, PASSWORD),
            ("2012345678", USERNAME, PASSWORD),
            ("2012345678X", "2012345678XUSER", PASSWORD),
            (RUC, "", PASSWORD),
            (RUC, RUC, PASSWORD),
            (RUC, "USER", PASSWORD),
            (RUC, "20999999999USER", PASSWORD),
            (RUC, "20123456786USER\n", PASSWORD),
            (RUC, USERNAME, ""),
            (RUC, USERNAME, "a\0b"),
        ] {
            assert!(prepare(ruc, username, password, &invoice()).is_err());
        }
    }

    #[test]
    fn invalid_documents_are_refused() {
        let refused = |document_id: &str, file_name: &str, bytes: &[u8]| {
            let document = PackagedDocument {
                document_id: document_id.into(),
                file_name: file_name.into(),
                bytes: bytes.into(),
            };
            prepare(RUC, USERNAME, PASSWORD, &document).unwrap_err()
        };
        let name = "20123456786-01-F001-1.zip";
        let invalid_name = "invoice identifier or file name is invalid";
        for (document_id, file_name) in [
            ("F001-01", "20123456786-01-F001-01.zip"),
            ("B001-1", "20123456786-01-B001-1.zip"),
            ("RC-20260131-1", "20123456786-RC-20260131-1.zip"),
            ("F001-2", name),
            ("F001-1", "20999999999-01-F001-1.zip"),
            ("F001-1", "20123456786-01-F001-1.xml"),
            ("F001-1", ""),
        ] {
            assert_eq!(refused(document_id, file_name, &[1]), invalid_name);
        }
        assert_eq!(refused("F001-1", name, &[]), "package must not be empty");
    }
}
