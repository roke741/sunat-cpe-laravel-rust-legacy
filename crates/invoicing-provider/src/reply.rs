//! Interprets SUNAT's SOAP 1.1 replies.
//!
//! Only a CDR about the expected document yields a final decision. Anything
//! unclear is a [`LookupError`], whose reason never quotes the reply.

use base64::{Engine, engine::general_purpose::STANDARD};
use invoicing_ubl::{CdrError, parse_cdr_zip};
use roxmltree::{Document, Node, ParsingOptions};

use crate::{LookupError, Outcome, ProviderMessage};

const SOAP: &str = "http://schemas.xmlsoap.org/soap/envelope/";
const SERVICE: &str = "http://service.sunat.gob.pe";
const UNQUALIFIED: &str = "";

/// Leaves room for the largest CDR zip (1 MiB) encoded as base64.
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_NODES: u32 = 256;
const MAX_TICKET_LEN: usize = 64;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum Operation {
    SendBill,
    SendSummary,
    GetStatus,
    GetStatusCdr,
}

/// `expected_reference` is the document id the CDR must be about. The HTTP
/// status can only invalidate a reply, never decide an outcome.
pub(crate) fn parse(
    operation: Operation,
    http_status: u16,
    body: &[u8],
    expected_reference: &str,
) -> Result<Outcome, LookupError> {
    if !matches!(http_status, 200 | 500) {
        return Err(failure(format!("unexpected HTTP status {http_status}")));
    }
    if body.len() > MAX_BODY_BYTES {
        return Err(failure("the reply exceeds the allowed size"));
    }
    let xml = std::str::from_utf8(body).map_err(|_| failure("the reply is not UTF-8"))?;
    let options = ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_NODES,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(xml, options)
        .map_err(|_| failure("the reply is not acceptable XML"))?;
    let payload = payload(document.root_element())?;

    if is(payload, SOAP, "Fault") {
        return fault(operation, payload);
    }
    if http_status != 200 {
        return Err(failure("HTTP 500 without a SOAP fault"));
    }
    let wrapper = match operation {
        Operation::SendBill => "sendBillResponse",
        Operation::SendSummary => "sendSummaryResponse",
        Operation::GetStatus => "getStatusResponse",
        Operation::GetStatusCdr => "getStatusCdrResponse",
    };
    if !is(payload, SERVICE, wrapper) {
        return Err(failure("the reply is for another operation"));
    }

    match operation {
        Operation::SendBill => decide(
            &required_text(payload, "applicationResponse")?,
            expected_reference,
        ),
        Operation::SendSummary => ticket(&required_text(payload, "ticket")?),
        Operation::GetStatus => {
            let status = required(payload, "status")?;
            match status_code(status)? {
                0 => decide(&required_text(status, "content")?, expected_reference),
                98 => Err(failure("the ticket is still being processed")),
                99 => match decide(&required_text(status, "content")?, expected_reference)? {
                    rejected @ Outcome::Rejected { .. } => Ok(rejected),
                    _ => Err(failure("status 99 contradicts its CDR")),
                },
                code => Err(failure(format!("unexpected ticket status {code}"))),
            }
        }
        Operation::GetStatusCdr => {
            let status = required(payload, "statusCdr")?;
            // The code describes the query; only the CDR decides the document.
            let code = status_code(status)?;
            match text(status, "content")? {
                Some(content) if !content.is_empty() => decide(&content, expected_reference),
                _ => Err(failure(format!("no CDR available, status {code:04}"))),
            }
        }
    }
}

/// The only element inside the SOAP body.
fn payload<'a, 'input>(envelope: Node<'a, 'input>) -> Result<Node<'a, 'input>, LookupError> {
    let malformed = || failure("the reply is not a valid SOAP envelope");
    if !is(envelope, SOAP, "Envelope") {
        return Err(malformed());
    }
    let body = match elements(envelope)?.as_slice() {
        [body] => *body,
        [header, body] if is(*header, SOAP, "Header") => *body,
        _ => return Err(malformed()),
    };
    if !is(body, SOAP, "Body") {
        return Err(malformed());
    }
    match elements(body)?.as_slice() {
        [payload] => Ok(*payload),
        _ => Err(malformed()),
    }
}

fn fault(operation: Operation, fault: Node) -> Result<Outcome, LookupError> {
    // Seen as `soap-env:Client.0111`, `ns0:0111` or a bare code in faultstring.
    let from_code = text(fault, "faultcode")?
        .and_then(|value| value.rsplit([':', '.']).next().and_then(four_digits));
    let from_string = text(fault, "faultstring")?.and_then(|value| four_digits(&value));
    let code = match (from_code, from_string) {
        (Some(a), Some(b)) if a != b => return Err(failure("contradictory SOAP fault codes")),
        (Some(code), _) | (None, Some(code)) => code,
        (None, None) => return Err(failure("SOAP fault without a known code")),
    };
    // In a lookup, 0111 is about the query and says nothing of the document.
    let is_submission = matches!(operation, Operation::SendBill | Operation::SendSummary);
    if code == "0111" && is_submission {
        return Ok(Outcome::NotProcessed {
            reason: "SOAP fault 0111: the user is not allowed to send documents".into(),
        });
    }
    Err(failure(format!("SOAP fault {code}")))
}

fn ticket(value: &str) -> Result<Outcome, LookupError> {
    let is_valid = (1..=MAX_TICKET_LEN).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    if !is_valid {
        return Err(failure("the ticket is not valid"));
    }
    Ok(Outcome::Pending {
        ticket: value.into(),
    })
}

fn decide(content: &str, expected_reference: &str) -> Result<Outcome, LookupError> {
    // Encoders may wrap lines.
    let encoded: String = content.split_ascii_whitespace().collect();
    let zip = STANDARD
        .decode(encoded)
        .map_err(|_| failure("the CDR is not valid base64"))?;
    let cdr = parse_cdr_zip(&zip, expected_reference).map_err(|error| {
        failure(match error {
            CdrError::ReferenceMismatch { .. } => "the CDR is about another document",
            _ => "the CDR is not valid",
        })
    })?;

    let code: u32 = cdr
        .response_code
        .parse()
        .map_err(|_| failure("the CDR response code is out of range"))?;
    let notes = cdr.notes.into_iter().map(note);
    let response = ProviderMessage {
        code: cdr.response_code,
        message: cdr.description,
    };
    match code {
        0 => Ok(Outcome::Accepted {
            observations: notes.collect(),
            cdr: zip,
        }),
        2000..=3999 => Ok(Outcome::Rejected {
            reasons: std::iter::once(response).chain(notes).collect(),
            cdr: zip,
        }),
        4000.. => Ok(Outcome::Accepted {
            observations: std::iter::once(response).chain(notes).collect(),
            cdr: zip,
        }),
        _ => Err(failure(format!("inconclusive CDR response code {code}"))),
    }
}

/// Notes usually read `4252 - text`. The text is kept whole; the code is empty
/// when there is none.
fn note(message: String) -> ProviderMessage {
    let code = message
        .split(|character: char| !character.is_ascii_alphanumeric())
        .next()
        .and_then(four_digits)
        .unwrap_or_default();
    ProviderMessage { code, message }
}

fn status_code(status: Node) -> Result<u16, LookupError> {
    let value = required_text(status, "statusCode")?;
    if !(1..=4).contains(&value.len()) || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(failure("the status code is not valid"));
    }
    value
        .parse()
        .map_err(|_| failure("the status code is not valid"))
}

fn four_digits(value: &str) -> Option<String> {
    (value.len() == 4 && value.bytes().all(|byte| byte.is_ascii_digit())).then(|| value.into())
}

fn is(node: Node, namespace: &str, name: &str) -> bool {
    let tag = node.tag_name();
    tag.name() == name && tag.namespace().unwrap_or(UNQUALIFIED) == namespace
}

/// Child elements of a node that must not hold text of its own.
fn elements<'a, 'input>(parent: Node<'a, 'input>) -> Result<Vec<Node<'a, 'input>>, LookupError> {
    let has_text = parent
        .children()
        .filter(Node::is_text)
        .any(|node| !node.text().unwrap_or_default().trim().is_empty());
    if has_text {
        return Err(failure("unexpected text in the reply"));
    }
    Ok(parent.children().filter(Node::is_element).collect())
}

/// The unqualified child called `name`, which must not be repeated.
fn child<'a, 'input>(
    parent: Node<'a, 'input>,
    name: &str,
) -> Result<Option<Node<'a, 'input>>, LookupError> {
    let mut found = elements(parent)?
        .into_iter()
        .filter(|node| is(*node, UNQUALIFIED, name));
    let first = found.next();
    if found.next().is_some() {
        return Err(failure(format!("the reply repeats {name}")));
    }
    Ok(first)
}

fn required<'a, 'input>(
    parent: Node<'a, 'input>,
    name: &str,
) -> Result<Node<'a, 'input>, LookupError> {
    child(parent, name)?.ok_or_else(|| failure(format!("the reply has no {name}")))
}

fn text(parent: Node, name: &str) -> Result<Option<String>, LookupError> {
    let Some(node) = child(parent, name)? else {
        return Ok(None);
    };
    let mut value = String::new();
    for part in node.children() {
        if !part.is_text() {
            return Err(failure(format!("{name} is not plain text")));
        }
        value.push_str(part.text().unwrap_or_default());
    }
    Ok(Some(value.trim().into()))
}

fn required_text(parent: Node, name: &str) -> Result<String, LookupError> {
    text(parent, name)?
        .filter(|value| !value.is_empty())
        .ok_or_else(|| failure(format!("the reply has no {name}")))
}

fn failure(reason: impl Into<String>) -> LookupError {
    LookupError {
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::Operation::*;
    use super::*;

    const REFERENCE: &str = "F001-1";
    const ALL: [Operation; 4] = [SendBill, SendSummary, GetStatus, GetStatusCdr];

    fn zip(xml: &str) -> Vec<u8> {
        use std::io::{Cursor, Write};
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        archive
            .start_file("R.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(xml.as_bytes()).unwrap();
        archive.finish().unwrap().into_inner()
    }

    fn cdr(reference: &str, code: &str, notes: &str) -> Vec<u8> {
        const UBL: &str = "urn:oasis:names:specification:ubl:schema:xsd";
        zip(&format!(
            r#"<ApplicationResponse xmlns="{UBL}:ApplicationResponse-2" xmlns:a="{UBL}:CommonAggregateComponents-2" xmlns:c="{UBL}:CommonBasicComponents-2">{notes}<a:DocumentResponse><a:Response><c:ReferenceID>{reference}</c:ReferenceID><c:ResponseCode>{code}</c:ResponseCode><c:Description>desc</c:Description></a:Response></a:DocumentResponse></ApplicationResponse>"#
        ))
    }

    fn encoded(code: &str) -> String {
        STANDARD.encode(cdr(REFERENCE, code, ""))
    }

    fn envelope(payload: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="{SOAP}" xmlns:b="{SERVICE}"><s:Header/><s:Body>{payload}</s:Body></s:Envelope>"#
        )
    }

    fn bill(content: &str) -> String {
        envelope(&format!(
            "<b:sendBillResponse><applicationResponse>{content}</applicationResponse></b:sendBillResponse>"
        ))
    }

    fn summary(ticket: &str) -> String {
        envelope(&format!(
            "<b:sendSummaryResponse><ticket>{ticket}</ticket></b:sendSummaryResponse>"
        ))
    }

    fn status(code: &str, content: &str) -> String {
        envelope(&format!(
            "<b:getStatusResponse><status><content>{content}</content><statusCode>{code}</statusCode></status></b:getStatusResponse>"
        ))
    }

    fn status_cdr(code: &str, content: &str) -> String {
        envelope(&format!(
            "<b:getStatusCdrResponse><statusCdr><content>{content}</content><statusCode>{code}</statusCode><statusMessage>m</statusMessage></statusCdr></b:getStatusCdrResponse>"
        ))
    }

    fn soap_fault(code: &str, string: &str) -> String {
        envelope(&format!(
            "<s:Fault><faultcode>{code}</faultcode><faultstring>{string}</faultstring></s:Fault>"
        ))
    }

    fn ok(operation: Operation, xml: &str) -> Result<Outcome, LookupError> {
        parse(operation, 200, xml.as_bytes(), REFERENCE)
    }

    fn message(code: &str, message: &str) -> ProviderMessage {
        ProviderMessage {
            code: code.into(),
            message: message.into(),
        }
    }

    #[test]
    fn accepts_with_notes_and_keeps_the_zip() {
        let zip = cdr(
            REFERENCE,
            "0",
            "<c:Note>4252 - Dato</c:Note><c:Note>libre</c:Note>",
        );
        let mut content = STANDARD.encode(&zip);
        content.insert_str(20, "\r\n  ");
        assert_eq!(
            ok(SendBill, &bill(&content)),
            Ok(Outcome::Accepted {
                observations: vec![message("4252", "4252 - Dato"), message("", "libre")],
                cdr: zip,
            })
        );
    }

    #[test]
    fn maps_cdr_code_ranges() {
        for code in ["2000", "3999"] {
            assert_eq!(
                ok(SendBill, &bill(&encoded(code))),
                Ok(Outcome::Rejected {
                    reasons: vec![message(code, "desc")],
                    cdr: cdr(REFERENCE, code, ""),
                })
            );
        }
        assert_eq!(
            ok(SendBill, &bill(&encoded("4000"))),
            Ok(Outcome::Accepted {
                observations: vec![message("4000", "desc")],
                cdr: cdr(REFERENCE, "4000", ""),
            })
        );
        for code in ["1", "98", "0111", "1033", "1999", "99999999999"] {
            assert!(ok(SendBill, &bill(&encoded(code))).is_err(), "{code}");
        }
    }

    #[test]
    fn requires_a_valid_cdr_about_the_expected_document() {
        let other = STANDARD.encode(cdr("F001-2", "0", ""));
        let not_zip = STANDARD.encode("not a zip");
        for content in ["", "%%%", &not_zip, &other] {
            for (operation, xml) in [
                (SendBill, bill(content)),
                (GetStatus, status("0", content)),
                (GetStatus, status("99", content)),
                (GetStatusCdr, status_cdr("0004", content)),
            ] {
                assert!(ok(operation, &xml).is_err(), "{operation:?} {content}");
            }
        }
    }

    #[test]
    fn reads_only_plausible_tickets() {
        assert_eq!(
            ok(SendSummary, &summary(" 202400000000001 ")),
            Ok(Outcome::Pending {
                ticket: "202400000000001".into()
            })
        );
        let long = "1".repeat(MAX_TICKET_LEN + 1);
        for ticket in ["", "1 2", "<x/>", "1<!-- -->2", &long] {
            assert!(ok(SendSummary, &summary(ticket)).is_err(), "{ticket}");
        }
    }

    #[test]
    fn ticket_status_needs_a_consistent_cdr() {
        let (accepted, rejected) = (encoded("0"), encoded("2335"));
        assert!(matches!(
            ok(GetStatus, &status("0", &accepted)),
            Ok(Outcome::Accepted { .. })
        ));
        for code in ["0", "99"] {
            assert!(matches!(
                ok(GetStatus, &status(code, &rejected)),
                Ok(Outcome::Rejected { .. })
            ));
        }
        for code in ["98", "0098", "99", "127", "", "x", "+0", "00000"] {
            assert!(ok(GetStatus, &status(code, &accepted)).is_err(), "{code}");
        }
    }

    #[test]
    fn cdr_status_never_decides_without_a_cdr() {
        assert!(matches!(
            ok(GetStatusCdr, &status_cdr("0004", &encoded("0"))),
            Ok(Outcome::Accepted { .. })
        ));
        for code in ["0001", "0002", "0004", "0011"] {
            assert!(ok(GetStatusCdr, &status_cdr(code, "")).is_err(), "{code}");
        }
    }

    #[test]
    fn only_fault_0111_on_submission_is_not_processed() {
        for xml in [
            soap_fault("s:Client.0111", "Sin perfil"),
            soap_fault("s:Server", "0111"),
            soap_fault("ns0:0111", "0111"),
        ] {
            for http_status in [200, 500] {
                for operation in ALL {
                    let result = parse(operation, http_status, xml.as_bytes(), REFERENCE);
                    if matches!(operation, SendBill | SendSummary) {
                        assert!(matches!(result, Ok(Outcome::NotProcessed { .. })), "{xml}");
                    } else {
                        assert!(result.is_err(), "{operation:?} {xml}");
                    }
                }
            }
        }
    }

    #[test]
    fn other_faults_are_inconclusive() {
        for (code, string) in [
            ("s:Client.1032", "x"),
            ("s:Client.1033", "x"),
            ("s:Client.2335", "x"),
            ("s:Client.0111", "1033"),
            ("s:Client.01110", "x"),
            ("s:Server", "Error 0111"),
            ("", ""),
        ] {
            let xml = soap_fault(code, string);
            for operation in ALL {
                assert!(
                    parse(operation, 500, xml.as_bytes(), REFERENCE).is_err(),
                    "{xml}"
                );
            }
        }
    }

    #[test]
    fn http_status_alone_never_decides() {
        let valid = bill(&encoded("0"));
        for http_status in [0, 202, 302, 401, 500, 503] {
            for body in [valid.as_str(), "", "<html/>"] {
                assert!(parse(SendBill, http_status, body.as_bytes(), REFERENCE).is_err());
            }
        }
        let fault = soap_fault("s:Client.0111", "x");
        assert!(parse(SendBill, 401, fault.as_bytes(), REFERENCE).is_err());
    }

    #[test]
    fn rejects_malformed_or_ambiguous_envelopes() {
        let valid = bill(&encoded("0"));
        assert!(ok(SendBill, &valid).is_ok());
        for operation in [SendSummary, GetStatus, GetStatusCdr] {
            assert!(ok(operation, &valid).is_err());
        }

        let field = "<applicationResponse>";
        let repeated = format!("<applicationResponse>AA==</applicationResponse>{field}");
        for xml in [
            String::new(),
            valid.replace("</s:Envelope>", ""),
            valid.replace(SOAP, "http://www.w3.org/2003/05/soap-envelope"),
            valid.replace(SERVICE, "urn:other"),
            valid.replace(field, &repeated),
            valid.replace("applicationResponse>", "b:applicationResponse>"),
            valid.replace("<s:Body>", "<s:Body>text"),
            valid.replace("<s:Body>", "<s:Body><s:Fault/>"),
            valid.replace("<s:Header/>", "<s:Body/>"),
            valid.replace("?><s:", "?><!DOCTYPE x><s:"),
            valid.replace(
                "<s:Header/>",
                &format!("<s:Header>{}</s:Header>", "<x/>".repeat(300)),
            ),
        ] {
            assert!(ok(SendBill, &xml).is_err(), "{xml}");
        }

        let mut oversized = valid.into_bytes();
        oversized.resize(MAX_BODY_BYTES + 1, b' ');
        assert!(parse(SendBill, 200, &oversized, REFERENCE).is_err());
        assert!(parse(SendBill, 200, b"\xff", REFERENCE).is_err());
    }

    #[test]
    fn errors_do_not_quote_the_reply() {
        const SECRET: &str = "SECRET";
        for (operation, xml) in [
            (SendBill, soap_fault(SECRET, SECRET)),
            (SendBill, bill(&STANDARD.encode(cdr(SECRET, "0", "")))),
            (SendSummary, summary("SECRET!")),
            (GetStatus, status(SECRET, "")),
            (SendBill, format!("<{SECRET}>")),
        ] {
            let error = ok(operation, &xml).unwrap_err();
            assert!(!error.to_string().contains(SECRET), "{error}");
        }
    }
}
