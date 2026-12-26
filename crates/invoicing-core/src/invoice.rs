//! Fixed offline profile. Input cannot supply totals, prices with tax or the tax rate.
use super::{
    Decimal, MAX_DESCRIPTION_CHARS, MAX_LINES, RoundingStrategy, ValidationError, add,
    calculate_line, money,
};
use jiff::civil::Date;
use serde::{Deserialize, Serialize};

const STANDARD_RATE: u32 = 18;
const AMOUNT_LIMIT: u64 = 1_000_000_000_000;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InvoiceRequest {
    type_code: String,
    series: String,
    number: u32,
    issue_date: String,
    currency: String,
    operation: String,
    payment: String,
    issuer: Issuer,
    buyer: Buyer,
    lines: Vec<Item>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Issuer {
    ruc: String,
    name: String,
    establishment: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Buyer {
    ruc: String,
    name: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Item {
    description: String,
    quantity: String,
    unit_code: String,
    unit_value: String,
    tax_category: String,
}

/// Only constructed through validation. All renderable monetary values are computed here.
#[derive(Debug, Serialize)]
pub struct Invoice {
    series: String,
    number: u32,
    issue_date: String,
    issuer: Issuer,
    buyer: Buyer,
    rate_percent: u32,
    subtotal: String,
    tax: String,
    total: String,
    lines: Vec<InvoiceLine>,
}

#[derive(Debug, Serialize)]
struct InvoiceLine {
    description: String,
    quantity: String,
    unit_code: String,
    unit_value: String,
    unit_price: String,
    subtotal: String,
    tax: String,
}

impl Invoice {
    pub fn issue_date(&self) -> Date {
        self.issue_date.parse().expect("validated invoice date")
    }

    pub fn issuer_ruc(&self) -> &str {
        &self.issuer.ruc
    }

    pub fn document_id(&self) -> String {
        format!("{}-{}", self.series, self.number)
    }

    pub fn file_stem(&self) -> String {
        format!("{}-01-{}", self.issuer.ruc, self.document_id())
    }

    pub fn total(&self) -> &str {
        &self.total
    }
}

fn digits(s: &str, length: usize) -> bool {
    s.len() == length && s.bytes().all(|b| b.is_ascii_digit())
}

/// Validates format and check digit only. Does not query a taxpayer registry.
pub fn valid_ruc(s: &str) -> bool {
    if !digits(s, 11) || s.starts_with('0') {
        return false;
    }
    let sum: u32 = s
        .bytes()
        .zip([5, 4, 3, 2, 7, 6, 5, 4, 3, 2])
        .map(|(d, weight)| u32::from(d - b'0') * weight)
        .sum();
    (11 - sum % 11) % 10 == u32::from(s.as_bytes()[10] - b'0')
}

fn text(value: &str, path: &str, min: usize, max: usize) -> Result<(), ValidationError> {
    if value.trim().chars().count() < min
        || value.chars().count() > max
        || value
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}'))
    {
        return Err(ValidationError::new(
            path,
            "invalid length or unsupported XML text",
        ));
    }
    Ok(())
}

impl InvoiceRequest {
    fn validate_key(&self) -> Result<(), ValidationError> {
        if self.series.len() != 4
            || !self.series.starts_with('F')
            || !self
                .series
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            return Err(ValidationError::new(
                "series",
                "expected F and three uppercase letters or digits",
            ));
        }
        if !(1..=99_999_999).contains(&self.number) {
            return Err(ValidationError::new("number", "expected 1 to 99999999"));
        }
        Ok(())
    }

    fn validate_header(&self) -> Result<(), ValidationError> {
        for (field, value, supported) in [
            ("type_code", &self.type_code, "01"),
            ("currency", &self.currency, "PEN"),
            ("operation", &self.operation, "0101"),
            ("payment", &self.payment, "Contado"),
        ] {
            if value != supported {
                return Err(ValidationError::new(
                    field,
                    format!("only {supported} is supported"),
                ));
            }
        }
        self.validate_key()?;
        if self.issue_date.len() != 10
            || !self
                .issue_date
                .parse::<Date>()
                .is_ok_and(|date| date.year() > 0 && date.to_string() == self.issue_date)
        {
            return Err(ValidationError::new(
                "issue_date",
                "expected a calendar date YYYY-MM-DD",
            ));
        }
        for (path, ruc) in [
            ("issuer.ruc", &self.issuer.ruc),
            ("buyer.ruc", &self.buyer.ruc),
        ] {
            if !valid_ruc(ruc) {
                return Err(ValidationError::new(
                    path,
                    "expected 11 digits with a valid RUC check digit",
                ));
            }
        }
        if !digits(&self.issuer.establishment, 4) {
            return Err(ValidationError::new(
                "issuer.establishment",
                "expected four digits",
            ));
        }
        text(&self.issuer.name, "issuer.name", 3, 1500)?;
        text(&self.buyer.name, "buyer.name", 3, 1500)?;
        Ok(())
    }

    /// Checks only the immutable client-supplied key for idempotency lookups.
    pub fn document_id(&self) -> Result<String, ValidationError> {
        self.validate_key()?;
        Ok(format!("{}-{}", self.series, self.number))
    }

    pub fn validate(self) -> Result<Invoice, ValidationError> {
        self.validate_header()?;
        if !(1..=MAX_LINES).contains(&self.lines.len()) {
            return Err(ValidationError::new("lines", "expected 1 to 100 lines"));
        }
        let mut lines = Vec::with_capacity(self.lines.len());
        let mut subtotal = Decimal::ZERO;
        let mut tax = Decimal::ZERO;
        let rate = Decimal::new(i64::from(STANDARD_RATE), 2);
        for (index, item) in self.lines.into_iter().enumerate() {
            let path = format!("lines[{index}]");
            if item.unit_code != "NIU" {
                return Err(ValidationError::new(
                    format!("{path}.unit_code"),
                    "only NIU is supported",
                ));
            }
            if item.tax_category != "10" {
                return Err(ValidationError::new(
                    format!("{path}.tax_category"),
                    "only category 10 is supported",
                ));
            }
            text(
                &item.description,
                &format!("{path}.description"),
                1,
                MAX_DESCRIPTION_CHARS,
            )?;
            let amounts = calculate_line(&item.quantity, &item.unit_value, rate, &path)?;
            if amounts.subtotal.is_zero() {
                return Err(ValidationError::new(&path, "taxable base rounds to zero"));
            }
            subtotal = add(subtotal, amounts.subtotal, "lines")?;
            tax = add(tax, amounts.tax, "lines")?;
            let price = amounts
                .total
                .checked_div(amounts.quantity)
                .map(|v| v.round_dp_with_strategy(10, RoundingStrategy::MidpointAwayFromZero))
                .filter(|p| *p > Decimal::ZERO && *p < Decimal::from(AMOUNT_LIMIT))
                .ok_or_else(|| ValidationError::new(&path, "unit price out of range"))?;
            lines.push(InvoiceLine {
                description: item.description,
                quantity: item.quantity,
                unit_code: item.unit_code,
                unit_value: item.unit_value,
                unit_price: if price.normalize().scale() <= 2 {
                    money(price)
                } else {
                    price.normalize().to_string()
                },
                subtotal: money(amounts.subtotal),
                tax: money(amounts.tax),
            });
        }
        let total = add(subtotal, tax, "lines")?;
        if total >= Decimal::from(AMOUNT_LIMIT) {
            return Err(ValidationError::new(
                "lines",
                "total exceeds 12 integer digits",
            ));
        }
        Ok(Invoice {
            series: self.series,
            number: self.number,
            issue_date: self.issue_date,
            issuer: self.issuer,
            buyer: self.buyer,
            rate_percent: STANDARD_RATE,
            subtotal: money(subtotal),
            tax: money(tax),
            total: money(total),
            lines,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn sample() -> Value {
        serde_json::from_str(include_str!("../../../examples/invoice.json")).unwrap()
    }

    fn validate(input: Value) -> Result<Invoice, ValidationError> {
        serde_json::from_value::<InvoiceRequest>(input)
            .unwrap()
            .validate()
    }

    #[test]
    fn computes_cash_amounts_and_file_name() {
        let invoice = validate(sample()).unwrap();
        assert_eq!(invoice.file_stem(), "20123456786-01-F001-1");
        assert_eq!(invoice.subtotal, "200.00");
        assert_eq!(invoice.tax, "36.00");
        assert_eq!(invoice.total(), "236.00");
        assert_eq!(invoice.lines[0].unit_price, "118.00");
    }

    #[test]
    fn unit_price_uses_the_rounded_line_total() {
        let mut input = sample();
        input["lines"][0]["quantity"] = json!("3");
        input["lines"][0]["unit_value"] = json!("33.333");
        let invoice = validate(input).unwrap();
        assert_eq!(invoice.subtotal, "100.00");
        assert_eq!(invoice.tax, "18.00");
        assert_eq!(invoice.total(), "118.00");
        assert_eq!(invoice.lines[0].unit_price, "39.3333333333");
    }

    #[test]
    fn rejects_unsupported_or_malformed_fields() {
        for (pointer, value, path) in [
            ("/number", json!(0), "number"),
            ("/number", json!(100_000_000), "number"),
            ("/series", json!("F../"), "series"),
            ("/series", json!("B001"), "series"),
            ("/type_code", json!("03"), "type_code"),
            ("/currency", json!("USD"), "currency"),
            ("/payment", json!("Credito"), "payment"),
            ("/operation", json!("0200"), "operation"),
            ("/issuer/ruc", json!("20123456787"), "issuer.ruc"),
            (
                "/issuer/establishment",
                json!("00AB"),
                "issuer.establishment",
            ),
            ("/buyer/ruc", json!("INVALID"), "buyer.ruc"),
            ("/buyer/name", json!("aa\u{ffff}"), "buyer.name"),
            ("/issue_date", json!("2026-02-29"), "issue_date"),
            ("/issue_date", json!("2026-12-25T00:00:00"), "issue_date"),
            ("/lines", json!([]), "lines"),
            ("/lines/0/unit_code", json!("ZZ"), "lines[0].unit_code"),
            (
                "/lines/0/tax_category",
                json!("20"),
                "lines[0].tax_category",
            ),
            ("/lines/0/unit_value", json!("0.0001"), "lines[0]"),
            ("/lines/0/quantity", json!("999999999999"), "lines"),
            ("/lines/0/unit_value", json!("999999999999"), "lines[0]"),
        ] {
            let mut input = sample();
            *input.pointer_mut(pointer).unwrap() = value;
            assert_eq!(validate(input).unwrap_err().path, path, "{pointer}");
        }
    }

    #[test]
    fn never_accepts_external_totals_or_rates() {
        for key in ["total", "tax", "rate_percent"] {
            let mut input = sample();
            input[key] = json!(1);
            assert!(serde_json::from_value::<InvoiceRequest>(input).is_err());
        }
    }

    #[test]
    fn aggregates_rounded_lines_even_if_global_rounding_would_differ() {
        let mut input = sample();
        input["lines"][0]["quantity"] = json!("1");
        input["lines"][0]["unit_value"] = json!("0.025");
        input["lines"] = json!([input["lines"][0], input["lines"][0]]);
        let invoice = validate(input).unwrap();
        assert_eq!(invoice.subtotal, "0.06");
        assert_eq!(invoice.tax, "0.02");
        assert_eq!(invoice.total(), "0.08");
    }
}
