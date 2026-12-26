//! Reads SUNAT's CDR (Constancia de Recepción), a UBL ApplicationResponse.
//! The CDR's signature is not verified here.

use std::io::{Cursor, Read};

use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use quick_xml::reader::NsReader;
use zip::ZipArchive;

const APPLICATION_RESPONSE: &str =
    "urn:oasis:names:specification:ubl:schema:xsd:ApplicationResponse-2";
const CAC: &str = "urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2";
const CBC: &str = "urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2";

const MAX_ZIP_BYTES: usize = 1024 * 1024;
const MAX_XML_BYTES: usize = 1024 * 1024;
const MAX_ENTRIES: usize = 16;

#[derive(Debug, Clone)]
pub struct Cdr {
    /// `0` accepted; anything else is a SUNAT code.
    pub response_code: String,
    /// Empty when the response carries none.
    pub description: String,
    /// Observations: non-empty top-level `cbc:Note` elements.
    pub notes: Vec<String>,
    /// The `{series}-{number}` the response is about.
    pub reference_id: String,
    pub xml: String,
}

#[derive(Debug, thiserror::Error)]
pub enum CdrError {
    #[error("The CDR exceeds the allowed size.")]
    TooLarge,
    #[error("The CDR zip is not valid: {0}")]
    InvalidZip(String),
    #[error("The CDR zip holds no XML file.")]
    NoXml,
    #[error("The CDR zip holds more than one XML file.")]
    MultipleXml,
    #[error("The CDR XML is not valid: {0}")]
    InvalidXml(String),
    #[error("The CDR is not an ApplicationResponse.")]
    NotApplicationResponse,
    #[error("The CDR is ambiguous: repeated {0}.")]
    Ambiguous(&'static str),
    #[error("The CDR has no response code.")]
    MissingResponseCode,
    #[error("The CDR does not reference a document.")]
    MissingReference,
    #[error("The CDR references {found:?} instead of {expected:?}.")]
    ReferenceMismatch { expected: String, found: String },
}

/// Elements the parser cares about, by namespace rather than prefix.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Name {
    Root,
    DocumentResponse,
    Response,
    DocumentReference,
    Note,
    ResponseCode,
    Description,
    ReferenceId,
    Id,
    Other,
}

fn name(namespace: &ResolveResult, local: &str) -> Name {
    let ResolveResult::Bound(namespace) = namespace else {
        return Name::Other;
    };
    match (namespace.as_ref(), local) {
        (APPLICATION_RESPONSE, "ApplicationResponse") => Name::Root,
        (CAC, "DocumentResponse") => Name::DocumentResponse,
        (CAC, "Response") => Name::Response,
        (CAC, "DocumentReference") => Name::DocumentReference,
        (CBC, "Note") => Name::Note,
        (CBC, "ResponseCode") => Name::ResponseCode,
        (CBC, "Description") => Name::Description,
        (CBC, "ReferenceID") => Name::ReferenceId,
        (CBC, "ID") => Name::Id,
        _ => Name::Other,
    }
}

/// Parses the single XML in the zip SUNAT returns (which usually also carries
/// an empty `dummy/` folder). Every document reference in the response must
/// equal `expected_reference` (`{series}-{number}`), and at least one must exist.
pub fn parse_cdr_zip(bytes: &[u8], expected_reference: &str) -> Result<Cdr, CdrError> {
    if bytes.len() > MAX_ZIP_BYTES {
        return Err(CdrError::TooLarge);
    }
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(invalid_zip)?;
    if archive.len() > MAX_ENTRIES {
        return Err(CdrError::TooLarge);
    }
    // The archive index is keyed by name, so repeated names could go unnoticed.
    if declared_entries(bytes) != Some(archive.len()) {
        return Err(invalid_zip("repeated or inconsistent entries"));
    }

    let mut content: Option<Vec<u8>> = None;
    for index in 0..archive.len() {
        let file = archive.by_index(index).map_err(invalid_zip)?;
        let is_xml = file
            .name()
            .map_err(|_| invalid_zip("unreadable entry name"))?
            .to_ascii_lowercase()
            .ends_with(".xml");
        if !is_xml {
            continue;
        }
        if content.is_some() {
            return Err(CdrError::MultipleXml);
        }
        // Bounds the bytes actually inflated; the declared size is untrusted.
        let mut xml = Vec::new();
        file.take(MAX_XML_BYTES as u64 + 1)
            .read_to_end(&mut xml)
            .map_err(invalid_zip)?;
        if xml.len() > MAX_XML_BYTES {
            return Err(CdrError::TooLarge);
        }
        content = Some(xml);
    }

    let xml = String::from_utf8(content.ok_or(CdrError::NoXml)?).map_err(invalid)?;
    parse_cdr_xml(xml, expected_reference)
}

/// Entry count stated by the zip's end of central directory record.
fn declared_entries(bytes: &[u8]) -> Option<usize> {
    let record = bytes
        .windows(4)
        .rposition(|window| window == b"PK\x05\x06")?;
    let count = bytes.get(record + 10..record + 12)?;
    Some(usize::from(u16::from_le_bytes([count[0], count[1]])))
}

fn parse_cdr_xml(xml: String, expected_reference: &str) -> Result<Cdr, CdrError> {
    use Name::*;

    let mut reader = NsReader::from_str(xml.strip_prefix('\u{feff}').unwrap_or(&xml));
    // `<a/>` is reported as `<a></a>`, so both forms are treated alike.
    reader.config_mut().expand_empty_elements = true;

    let mut path: Vec<Name> = Vec::new();
    let mut text = String::new();
    let (mut response_code, mut description) = (None, None);
    let (mut has_root, mut has_document_response, mut has_response) = (false, false, false);
    let (mut response_ref, mut document_ref) = (false, false);
    let mut notes = Vec::new();

    loop {
        let (namespace, event) = reader.read_resolved_event().map_err(invalid)?;
        match event {
            Event::Start(element) => {
                if matches!(namespace, ResolveResult::Unknown(_)) {
                    return Err(invalid("undeclared namespace prefix"));
                }
                let current = name(&namespace, element.local_name().as_ref());
                match path.last() {
                    None if has_root || !text.trim().is_empty() => {
                        return Err(invalid("content outside the root element"));
                    }
                    None if current != Root => return Err(CdrError::NotApplicationResponse),
                    None => has_root = true,
                    Some(Note | ResponseCode | Description | ReferenceId | Id) => {
                        return Err(invalid("unexpected element inside a text value"));
                    }
                    Some(_) => {}
                }
                path.push(current);
                text.clear();
                match path.as_slice() {
                    [Root, DocumentResponse] => {
                        mark_once(&mut has_document_response, "DocumentResponse")?
                    }
                    [Root, DocumentResponse, Response] => mark_once(&mut has_response, "Response")?,
                    _ => {}
                }
            }
            Event::Text(content) => text.push_str(&content.xml10_content()),
            Event::CData(content) => text.push_str(&content.xml10_content()),
            Event::GeneralRef(reference) => match reference.resolve_char_ref().map_err(invalid)? {
                Some(character) => text.push(character),
                None => text.push_str(
                    resolve_predefined_entity(&reference)
                        .ok_or_else(|| invalid(format!("unknown entity &{};", &*reference)))?,
                ),
            },
            Event::End(_) => {
                let value = text.trim().to_string();
                match path.as_slice() {
                    [Root, Note] if !value.is_empty() => notes.push(value),
                    [Root, DocumentResponse, Response, ResponseCode] => {
                        set_once(&mut response_code, value, "ResponseCode")?
                    }
                    [Root, DocumentResponse, Response, Description] => {
                        set_once(&mut description, value, "Description")?
                    }
                    [Root, DocumentResponse, Response, ReferenceId]
                    | [Root, DocumentResponse, DocumentReference, Id] => {
                        if value.is_empty() || value != expected_reference {
                            return Err(CdrError::ReferenceMismatch {
                                expected: expected_reference.to_string(),
                                found: value,
                            });
                        }
                        if path.last() == Some(&ReferenceId) {
                            mark_once(&mut response_ref, "ReferenceID")?;
                        } else {
                            mark_once(&mut document_ref, "DocumentReference/ID")?;
                        }
                    }
                    _ => {}
                }
                path.pop();
                text.clear();
            }
            Event::DocType(_) => return Err(invalid("a DOCTYPE is not allowed")),
            Event::Eof if !path.is_empty() => return Err(invalid("unexpected end of document")),
            Event::Eof if !text.trim().is_empty() => {
                return Err(invalid("content outside the root element"));
            }
            Event::Eof if !has_root => return Err(CdrError::NotApplicationResponse),
            Event::Eof => break,
            _ => {}
        }
    }

    let response_code = response_code
        .filter(|code: &String| !code.is_empty())
        .ok_or(CdrError::MissingResponseCode)?;
    if !response_code.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid("expected a numeric response code"));
    }
    if !response_ref && !document_ref {
        return Err(CdrError::MissingReference);
    }

    Ok(Cdr {
        response_code,
        description: description.unwrap_or_default(),
        notes,
        reference_id: expected_reference.to_string(),
        xml,
    })
}

fn mark_once(seen: &mut bool, element: &'static str) -> Result<(), CdrError> {
    if std::mem::replace(seen, true) {
        return Err(CdrError::Ambiguous(element));
    }
    Ok(())
}

fn set_once(
    slot: &mut Option<String>,
    value: String,
    element: &'static str,
) -> Result<(), CdrError> {
    if slot.replace(value).is_some() {
        return Err(CdrError::Ambiguous(element));
    }
    Ok(())
}

fn invalid(error: impl ToString) -> CdrError {
    CdrError::InvalidXml(error.to_string())
}

fn invalid_zip(error: impl ToString) -> CdrError {
    CdrError::InvalidZip(error.to_string())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

    const REFERENCE: &str = "F001-1";
    const CODE: &str = "<c:ResponseCode>0</c:ResponseCode>";
    const REFERENCE_ID: &str = "<c:ReferenceID>F001-1</c:ReferenceID>";

    fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in entries {
            writer
                .start_file(name.to_string(), SimpleFileOptions::default())
                .unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    /// Uses prefixes other than the customary `cac`/`cbc` on purpose.
    fn root(body: &str) -> String {
        format!(
            r#"<ApplicationResponse xmlns="{APPLICATION_RESPONSE}" xmlns:a="{CAC}" xmlns:c="{CBC}">{body}</ApplicationResponse>"#
        )
    }

    fn response(fields: &str, document_reference: &str) -> String {
        root(&format!(
            "<a:DocumentResponse><a:Response>{fields}</a:Response>{document_reference}</a:DocumentResponse>"
        ))
    }

    fn document_reference(id: &str) -> String {
        format!("<a:DocumentReference><c:ID>{id}</c:ID></a:DocumentReference>")
    }

    fn parse(xml: &str) -> Result<Cdr, CdrError> {
        parse_cdr_zip(
            &zip(&[("dummy/", b""), ("R-test.xml", xml.as_bytes())]),
            REFERENCE,
        )
    }

    #[test]
    fn reads_an_accepted_response() {
        let xml = root(&format!(
            "<c:ID>123</c:ID><c:Note>4252 - Uno &amp; dos</c:Note><c:Note/><c:Note><![CDATA[Año]]></c:Note>\
             <a:DocumentResponse><a:Response>{REFERENCE_ID}{CODE}<c:Description>Aceptada &#241;</c:Description>\
             </a:Response>{}</a:DocumentResponse>",
            document_reference(REFERENCE)
        ));
        let cdr = parse(&xml).unwrap();
        assert_eq!(cdr.response_code, "0");
        assert_eq!(cdr.description, "Aceptada ñ");
        assert_eq!(cdr.notes, ["4252 - Uno & dos", "Año"]);
        assert_eq!(cdr.reference_id, REFERENCE);
        assert_eq!(cdr.xml, xml);
    }

    #[test]
    fn accepts_either_reference_alone() {
        assert!(parse(&response(&format!("{REFERENCE_ID}{CODE}"), "")).is_ok());
        assert!(parse(&response(CODE, &document_reference(REFERENCE))).is_ok());
    }

    #[test]
    fn keeps_rejection_codes() {
        let xml = response(
            &format!("{REFERENCE_ID}<c:ResponseCode>2335</c:ResponseCode>"),
            "",
        );
        assert_eq!(parse(&xml).unwrap().response_code, "2335");
    }

    #[test]
    fn rejects_any_mismatched_reference() {
        let with_id = format!("{REFERENCE_ID}{CODE}");
        for xml in [
            response(&with_id, &document_reference("F001-2")),
            response(&with_id, &document_reference("")),
            response(
                &format!("<c:ReferenceID/>{CODE}"),
                &document_reference(REFERENCE),
            ),
            response(&format!("<c:ReferenceID>F001-11</c:ReferenceID>{CODE}"), ""),
        ] {
            assert!(
                matches!(parse(&xml), Err(CdrError::ReferenceMismatch { .. })),
                "{xml}"
            );
        }
    }

    #[test]
    fn requires_code_and_reference() {
        assert!(matches!(
            parse(&response(CODE, "")),
            Err(CdrError::MissingReference)
        ));
        for fields in [
            REFERENCE_ID.to_string(),
            format!("{REFERENCE_ID}<c:ResponseCode/>"),
        ] {
            assert!(matches!(
                parse(&response(&fields, "")),
                Err(CdrError::MissingResponseCode)
            ));
        }
    }

    #[test]
    fn rejects_ambiguous_responses() {
        let single = format!("<a:Response>{REFERENCE_ID}{CODE}</a:Response>");
        for xml in [
            response(&format!("{REFERENCE_ID}{CODE}{CODE}"), ""),
            response(&format!("{REFERENCE_ID}{REFERENCE_ID}{CODE}"), ""),
            response(
                &format!(
                    "{REFERENCE_ID}{CODE}<c:Description>a</c:Description><c:Description>b</c:Description>"
                ),
                "",
            ),
            root(&format!(
                "<a:DocumentResponse>{single}{single}</a:DocumentResponse>"
            )),
            root(&format!("<a:DocumentResponse>{single}</a:DocumentResponse>").repeat(2)),
        ] {
            assert!(matches!(parse(&xml), Err(CdrError::Ambiguous(_))), "{xml}");
        }
    }

    #[test]
    fn matches_namespaces_not_prefixes() {
        let valid = response(&format!("{REFERENCE_ID}{CODE}"), "");
        assert!(matches!(
            parse(&valid.replace(APPLICATION_RESPONSE, "urn:other")),
            Err(CdrError::NotApplicationResponse)
        ));
        assert!(matches!(
            parse(&valid.replace(CBC, "urn:other")),
            Err(CdrError::MissingResponseCode)
        ));
        assert!(matches!(
            parse(&valid.replace("xmlns:c=", "xmlns:d=")),
            Err(CdrError::InvalidXml(_))
        ));
    }

    #[test]
    fn rejects_malformed_xml() {
        let valid = response(&format!("{REFERENCE_ID}{CODE}"), "");
        for xml in [
            valid.replace("</ApplicationResponse>", ""),
            valid.replace("</a:Response>", "</a:Other>"),
            valid.replace(">0<", ">&unknown;<"),
            valid.replace(">0<", ">ACCEPTED<"),
            valid.replace(">0<", ">1<c:X/>0<"),
            format!("<!DOCTYPE x>{valid}"),
            format!("{valid}{valid}"),
            format!("{valid}trailing"),
        ] {
            assert!(matches!(parse(&xml), Err(CdrError::InvalidXml(_))), "{xml}");
        }
        assert!(matches!(
            parse_cdr_zip(&zip(&[("a.xml", b"<a>\xff</a>")]), REFERENCE),
            Err(CdrError::InvalidXml(_))
        ));
        assert!(matches!(parse(""), Err(CdrError::NotApplicationResponse)));
    }

    #[test]
    fn rejects_bad_archives() {
        let xml = response(&format!("{REFERENCE_ID}{CODE}"), "");
        let xml = xml.as_bytes();
        assert!(matches!(
            parse_cdr_zip(b"not a zip", REFERENCE),
            Err(CdrError::InvalidZip(_))
        ));
        assert!(matches!(
            parse_cdr_zip(&zip(&[("a.txt", xml)]), REFERENCE),
            Err(CdrError::NoXml)
        ));

        let mut two = zip(&[("a.xml", xml), ("b.XML", xml)]);
        assert!(matches!(
            parse_cdr_zip(&two, REFERENCE),
            Err(CdrError::MultipleXml)
        ));

        // Same name twice, which the writer itself refuses to produce.
        while let Some(at) = two.windows(5).position(|window| window == b"b.XML") {
            two[at..at + 5].copy_from_slice(b"a.xml");
        }
        assert!(matches!(
            parse_cdr_zip(&two, REFERENCE),
            Err(CdrError::InvalidZip(_) | CdrError::MultipleXml)
        ));
    }

    #[test]
    fn bounds_sizes() {
        let bomb = zip(&[("a.xml", &vec![b' '; MAX_XML_BYTES + 1])]);
        assert!(bomb.len() < MAX_ZIP_BYTES);
        assert!(matches!(
            parse_cdr_zip(&bomb, REFERENCE),
            Err(CdrError::TooLarge)
        ));
        assert!(matches!(
            parse_cdr_zip(&vec![0; MAX_ZIP_BYTES + 1], REFERENCE),
            Err(CdrError::TooLarge)
        ));

        let names: Vec<String> = (0..=MAX_ENTRIES)
            .map(|index| format!("{index}.txt"))
            .collect();
        let entries: Vec<(&str, &[u8])> =
            names.iter().map(|name| (name.as_str(), &b""[..])).collect();
        assert!(matches!(
            parse_cdr_zip(&zip(&entries), REFERENCE),
            Err(CdrError::TooLarge)
        ));
    }
}
