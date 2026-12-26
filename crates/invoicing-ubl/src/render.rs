//! Renders the unsigned UBL invoice from an embedded MiniJinja template.

use minijinja::value::ValueKind;
use minijinja::{Environment, Error, ErrorKind, UndefinedBehavior};
use serde::Serialize;

const TEMPLATE_NAME: &str = "invoice.xml.j2";
const TEMPLATE: &str = include_str!("../templates/invoice.xml.j2");

/// Renders `invoice` as unsigned XML with one empty `ext:ExtensionContent`
/// reserved for the signature.
pub fn render(invoice: &invoicing_core::Invoice) -> Result<String, Error> {
    render_context(invoice)
}

fn render_context(context: impl Serialize) -> Result<String, Error> {
    let mut env = environment();
    env.add_template(TEMPLATE_NAME, TEMPLATE)?;
    env.get_template(TEMPLATE_NAME)?.render(context)
}

fn environment() -> Environment<'static> {
    let mut env = Environment::new();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_trim_blocks(true);
    env.set_lstrip_blocks(true);
    env.set_keep_trailing_newline(true);
    // Iterating over null yields nothing, so the template calls this explicitly.
    env.add_function("reject_missing_lines", || -> Result<String, Error> {
        Err(invalid("an invoice needs at least one line"))
    });
    // Every value is escaped, including those marked safe.
    env.set_formatter(|out, _state, value| {
        if !matches!(value.kind(), ValueKind::String | ValueKind::Number) {
            return Err(invalid(format!(
                "cannot write a value of type {} to XML",
                value.kind()
            )));
        }
        out.write_str(&escape_xml(&value.to_string())?)?;
        Ok(())
    });
    env
}

/// Escapes text for element content and attribute values, rejecting characters
/// that XML 1.0 cannot represent even as references.
fn escape_xml(text: &str) -> Result<String, Error> {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            // References survive the parser's whitespace normalization.
            '\t' => escaped.push_str("&#9;"),
            '\n' => escaped.push_str("&#10;"),
            '\r' => escaped.push_str("&#13;"),
            '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}' => {
                escaped.push(c);
            }
            _ => {
                return Err(invalid(format!(
                    "character U+{:04X} is not allowed in XML 1.0",
                    u32::from(c)
                )));
            }
        }
    }
    Ok(escaped)
}

fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidOperation, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn context() -> Value {
        json!({
            "series": "F001",
            "rate_percent": 18,
            "number": 1,
            "issue_date": "2026-12-25",
            "issuer": {"ruc": "TEST-SELLER", "name": "Test Seller", "establishment": "0000"},
            "buyer": {"ruc": "TEST-BUYER", "name": "Test Buyer"},
            "subtotal": "300.00",
            "tax": "54.00",
            "total": "354.00",
            "lines": [
                {
                    "description": "Artículo de prueba",
                    "quantity": "2",
                    "unit_value": "100.00",
                    "unit_code": "NIU",
                    "subtotal": "200.00",
                    "tax": "36.00",
                    "unit_price": "118.00"
                },
                {
                    "description": "Second",
                    "quantity": "1",
                    "unit_value": "100.00",
                    "unit_code": "ZZ",
                    "subtotal": "100.00",
                    "tax": "18.00",
                    "unit_price": "118.00"
                }
            ]
        })
    }

    fn render_value(value: Value) -> Result<String, Error> {
        environment().render_str("{{ value }}", json!({ "value": value }))
    }

    #[test]
    fn renders_values_in_document_order() {
        let xml = render_context(context()).unwrap();
        let mut rest = xml.as_str();
        for expected in [
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Invoice ",
            "<ext:UBLExtensions>",
            "<ext:ExtensionContent/>",
            "<cbc:UBLVersionID>2.1<",
            "<cbc:ID>F001-1</cbc:ID>",
            "<cbc:IssueDate>2026-12-25<",
            "<cac:Signature>",
            "<cbc:ID>TEST-SELLER</cbc:ID>",
            "<cbc:Name>Test Seller</cbc:Name>",
            "<cbc:URI>#SignatureSP</cbc:URI>",
            "<cac:AccountingSupplierParty>",
            "<cbc:AddressTypeCode>0000<",
            "<cac:AccountingCustomerParty>",
            "<cbc:ID schemeID=\"6\">TEST-BUYER<",
            "<cac:PaymentTerms>",
            "<cbc:TaxAmount currencyID=\"PEN\">54.00<",
            "<cbc:TaxableAmount currencyID=\"PEN\">300.00<",
            "<cbc:PayableAmount currencyID=\"PEN\">354.00<",
            "<cac:InvoiceLine>\n    <cbc:ID>1</cbc:ID>",
            "<cbc:InvoicedQuantity unitCode=\"NIU\">2<",
            "<cbc:LineExtensionAmount currencyID=\"PEN\">200.00<",
            "<cbc:PriceAmount currencyID=\"PEN\">118.00<",
            "<cbc:TaxAmount currencyID=\"PEN\">36.00<",
            "<cbc:Description>Artículo de prueba<",
            "<cbc:PriceAmount currencyID=\"PEN\">100.00<",
            "<cac:InvoiceLine>\n    <cbc:ID>2</cbc:ID>",
            "</Invoice>\n",
        ] {
            let start = rest
                .find(expected)
                .unwrap_or_else(|| panic!("{expected:?} is missing or out of order"));
            rest = &rest[start + expected.len()..];
        }
        assert!(rest.is_empty());
        assert_eq!(xml.matches("ext:ExtensionContent").count(), 1);
    }

    #[test]
    fn rejects_every_missing_or_null_field() {
        for (parent, key) in [
            ("", "series"),
            ("", "rate_percent"),
            ("", "number"),
            ("", "issue_date"),
            ("", "issuer"),
            ("/issuer", "ruc"),
            ("/issuer", "name"),
            ("/issuer", "establishment"),
            ("", "buyer"),
            ("/buyer", "ruc"),
            ("/buyer", "name"),
            ("", "subtotal"),
            ("", "tax"),
            ("", "total"),
            ("", "lines"),
            ("/lines/1", "description"),
            ("/lines/1", "quantity"),
            ("/lines/1", "unit_value"),
            ("/lines/1", "unit_code"),
            ("/lines/1", "subtotal"),
            ("/lines/1", "tax"),
            ("/lines/1", "unit_price"),
        ] {
            let mut null = context();
            null.pointer_mut(parent).unwrap()[key] = Value::Null;
            assert!(render_context(null).is_err(), "null {parent}/{key}");

            let mut missing = context();
            let object = missing.pointer_mut(parent).unwrap();
            object.as_object_mut().unwrap().remove(key).unwrap();
            assert!(render_context(missing).is_err(), "missing {parent}/{key}");
        }
    }

    #[test]
    fn rejects_empty_lines() {
        let mut empty = context();
        empty["lines"] = json!([]);
        assert!(render_context(empty).is_err());
    }

    #[test]
    fn rejects_undefined_null_and_non_scalar_values() {
        let error = environment()
            .render_str("{{ value }}", json!({}))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UndefinedError);
        for value in [json!(null), json!(true), json!(["a"]), json!({"a": 1})] {
            assert!(render_value(value.clone()).is_err(), "{value}");
        }
    }

    #[test]
    fn escapes_markup_and_whitespace_controls() {
        assert_eq!(
            render_value(json!("<a b=\"c\">&amp;'\t\r\n")).unwrap(),
            "&lt;a b=&quot;c&quot;&gt;&amp;amp;&apos;&#9;&#13;&#10;"
        );
        assert_eq!(
            environment()
                .render_str("{{ value|safe }}", json!({"value": "<a>"}))
                .unwrap(),
            "&lt;a&gt;"
        );
    }

    #[test]
    fn escapes_element_and_attribute_values_in_the_invoice() {
        let mut context = context();
        context["issuer"]["name"] = json!("A & B <SAC>");
        context["lines"][0]["unit_code"] = json!("\"><x/>");
        let xml = render_context(context).unwrap();
        assert_eq!(xml.matches("A &amp; B &lt;SAC&gt;").count(), 2);
        assert!(xml.contains("unitCode=\"&quot;&gt;&lt;x/&gt;\""));
    }

    #[test]
    fn enforces_xml_character_ranges() {
        for bad in ['\0', '\u{8}', '\u{B}', '\u{1F}', '\u{FFFE}', '\u{FFFF}'] {
            assert!(render_value(json!(bad.to_string())).is_err(), "{bad:?}");
        }
        let valid = " \u{7F}ñ\u{D7FF}\u{E000}\u{FFFD}\u{10000}\u{10FFFF}";
        assert_eq!(render_value(json!(valid)).unwrap(), valid);
    }
}
