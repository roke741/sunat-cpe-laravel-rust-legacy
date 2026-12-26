//! The ZIP SUNAT receives: exactly one XML, named after the document.

use std::io::{Cursor, Write};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

const MAX_NAME_LEN: usize = 100;

#[derive(Debug, thiserror::Error)]
pub enum PackagingError {
    #[error("The XML to package is empty.")]
    EmptyXml,
    #[error(
        "The package name may only contain ASCII letters, digits, '-' and '_' (1 to 100 characters)."
    )]
    UnsafeName,
    #[error("The ZIP could not be written: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("The ZIP could not be written: {0}")]
    Io(#[from] std::io::Error),
}

/// Zips `xml` byte for byte as `{name}.xml`. `name` carries no extension.
/// A fixed entry timestamp makes the same input yield the same ZIP bytes.
pub fn package(name: &str, xml: &[u8]) -> Result<Vec<u8>, PackagingError> {
    if xml.is_empty() {
        return Err(PackagingError::EmptyXml);
    }
    let is_safe = (1..=MAX_NAME_LEN).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    if !is_safe {
        return Err(PackagingError::UnsafeName);
    }

    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(DateTime::default());
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer.start_file(format!("{name}.xml"), options)?;
    writer.write_all(xml)?;
    Ok(writer.finish()?.into_inner())
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use zip::ZipArchive;

    use super::*;

    const NAME: &str = "20123456786-01-F001-1";

    #[test]
    fn holds_only_the_unchanged_xml() {
        let xml = "<Invoice>\r\n  <Note>ñ</Note>\n</Invoice>".as_bytes();
        let zip = package(NAME, xml).unwrap();
        let mut archive = ZipArchive::new(Cursor::new(zip)).unwrap();
        assert_eq!(archive.len(), 1);

        let mut file = archive.by_index(0).unwrap();
        assert_eq!(file.name().unwrap(), "20123456786-01-F001-1.xml");
        let mut content = Vec::new();
        file.read_to_end(&mut content).unwrap();
        assert_eq!(content, xml);
    }

    #[test]
    fn is_deterministic() {
        assert_eq!(
            package(NAME, b"<a/>").unwrap(),
            package(NAME, b"<a/>").unwrap()
        );
    }

    #[test]
    fn rejects_empty_xml() {
        assert!(matches!(package(NAME, b""), Err(PackagingError::EmptyXml)));
    }

    #[test]
    fn rejects_unsafe_names() {
        let too_long = "a".repeat(MAX_NAME_LEN + 1);
        for name in [
            "", ".", "..", "../a", "/a", "a/b", "a\\b", "C:a", "a.xml", "a b", "a\0", "ñ",
            &too_long,
        ] {
            assert!(
                matches!(package(name, b"<a/>"), Err(PackagingError::UnsafeName)),
                "{name:?}"
            );
        }
    }
}
