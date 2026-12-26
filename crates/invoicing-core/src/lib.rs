//! Offline taxed-sale previews and a constrained cash invoice profile.
//!
//! The arithmetic is provisional and makes no claim of regulatory compliance.

mod invoice;
pub use invoice::{Invoice, InvoiceRequest, valid_ruc};

use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

const MAX_LINES: usize = 100;
const MAX_DESCRIPTION_CHARS: usize = 200;
/// With at most 12 integer digits, 100 lines and a 100% rate, every rounded
/// amount and aggregate fits exactly in a `Decimal` at two decimal places.
const MAX_INTEGER_DIGITS: usize = 12;
const MAX_FRACTION_DIGITS: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sale {
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub description: String,
    pub quantity: String,
    pub unit_value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Totals {
    pub subtotal: String,
    pub tax: String,
    pub total: String,
    pub lines: Vec<LineTotals>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LineTotals {
    pub description: String,
    pub subtotal: String,
    pub tax: String,
    pub total: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("{path}: {message}")]
pub struct ValidationError {
    pub path: String,
    pub message: String,
}

impl ValidationError {
    fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

/// Keep amounts as decimals until the draft or invoice is ready for rendering.
struct Amounts {
    quantity: Decimal,
    subtotal: Decimal,
    tax: Decimal,
    total: Decimal,
}

fn calculate_line(
    quantity: &str,
    unit_value: &str,
    rate: Decimal,
    path: &str,
) -> Result<Amounts, ValidationError> {
    let quantity = parse_positive(quantity, &format!("{path}.quantity"))?;
    let unit_value = parse_positive(unit_value, &format!("{path}.unit_value"))?;
    let subtotal = round(multiply_exact(quantity, unit_value, path)?);
    let tax = round(multiply_exact(subtotal, rate, path)?);
    Ok(Amounts {
        quantity,
        subtotal,
        tax,
        total: add(subtotal, tax, path)?,
    })
}

impl Sale {
    /// Rounds each line's base, then its tax, to two decimals (midpoint away
    /// from zero) and sums the rounded amounts.
    pub fn calculate(&self, rate_percent: u32) -> Result<Totals, ValidationError> {
        if !(1..=100).contains(&rate_percent) {
            return Err(ValidationError::new(
                "rate_percent",
                "must be between 1 and 100",
            ));
        }
        if !(1..=MAX_LINES).contains(&self.lines.len()) {
            return Err(ValidationError::new(
                "lines",
                format!("must contain between 1 and {MAX_LINES} lines"),
            ));
        }

        let rate = Decimal::new(i64::from(rate_percent), 2);
        let mut subtotal = Decimal::ZERO;
        let mut tax = Decimal::ZERO;
        let mut lines = Vec::with_capacity(self.lines.len());

        for (index, line) in self.lines.iter().enumerate() {
            let path = format!("lines[{index}]");
            validate_description(&line.description, &format!("{path}.description"))?;
            let amounts = calculate_line(&line.quantity, &line.unit_value, rate, &path)?;
            subtotal = add(subtotal, amounts.subtotal, "lines")?;
            tax = add(tax, amounts.tax, "lines")?;
            lines.push(LineTotals {
                description: line.description.clone(),
                subtotal: money(amounts.subtotal),
                tax: money(amounts.tax),
                total: money(amounts.total),
            });
        }

        Ok(Totals {
            subtotal: money(subtotal),
            tax: money(tax),
            total: money(add(subtotal, tax, "lines")?),
            lines,
        })
    }
}

fn validate_description(value: &str, path: &str) -> Result<(), ValidationError> {
    if value.trim().is_empty() {
        return Err(ValidationError::new(path, "must not be blank"));
    }
    if value.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(ValidationError::new(
            path,
            format!("must have at most {MAX_DESCRIPTION_CHARS} characters"),
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(ValidationError::new(
            path,
            "must not contain control characters",
        ));
    }
    Ok(())
}

/// Checks syntax and digit counts before handing the text to the parser.
fn parse_positive(value: &str, path: &str) -> Result<Decimal, ValidationError> {
    let invalid = || ValidationError::new(path, "must be a plain positive decimal such as 12.50");
    let is_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());

    let (integer, fraction) = match value.split_once('.') {
        Some((integer, fraction)) => (integer, Some(fraction)),
        None => (value, None),
    };
    if !is_digits(integer) || !fraction.is_none_or(is_digits) {
        return Err(invalid());
    }
    if integer.len() > 1 && integer.starts_with('0') {
        return Err(ValidationError::new(
            path,
            "must not have redundant leading zeros",
        ));
    }
    if integer.len() > MAX_INTEGER_DIGITS {
        return Err(ValidationError::new(
            path,
            format!("must have at most {MAX_INTEGER_DIGITS} integer digits"),
        ));
    }
    if fraction.is_some_and(|digits| digits.len() > MAX_FRACTION_DIGITS) {
        return Err(ValidationError::new(
            path,
            format!("must have at most {MAX_FRACTION_DIGITS} fractional digits"),
        ));
    }

    let parsed = Decimal::from_str_exact(value).map_err(|_| invalid())?;
    if parsed.is_zero() {
        return Err(ValidationError::new(path, "must be greater than zero"));
    }
    // Trailing zeros carry no value and would only consume product precision.
    Ok(parsed.normalize())
}

/// `checked_mul` can round to fit its 96-bit mantissa, which lowers the scale
/// of the product. Treat that as an error instead of losing digits silently.
fn multiply_exact(a: Decimal, b: Decimal, path: &str) -> Result<Decimal, ValidationError> {
    if a.is_zero() || b.is_zero() {
        return Ok(Decimal::ZERO);
    }
    a.checked_mul(b)
        .filter(|product| product.scale() == a.scale() + b.scale())
        .ok_or_else(|| {
            ValidationError::new(path, "amounts have too many digits to multiply exactly")
        })
}

fn add(a: Decimal, b: Decimal, path: &str) -> Result<Decimal, ValidationError> {
    a.checked_add(b)
        .ok_or_else(|| ValidationError::new(path, "amount is too large"))
}

fn round(value: Decimal) -> Decimal {
    value.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
}

fn money(value: Decimal) -> String {
    format!("{value:.2}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line(quantity: &str, unit_value: &str) -> Line {
        Line {
            description: "Item".into(),
            quantity: quantity.into(),
            unit_value: unit_value.into(),
        }
    }

    fn sale(quantity: &str, unit_value: &str) -> Sale {
        Sale {
            lines: vec![line(quantity, unit_value)],
        }
    }

    fn error_path(sale: &Sale, rate: u32) -> String {
        sale.calculate(rate).unwrap_err().path
    }

    #[test]
    fn calculates_and_serializes_totals() {
        let totals = sale("2", "100").calculate(18).unwrap();
        assert_eq!(
            serde_json::to_value(totals).unwrap(),
            json!({
                "subtotal": "200.00",
                "tax": "36.00",
                "total": "236.00",
                "lines": [{
                    "description": "Item",
                    "subtotal": "200.00",
                    "tax": "36.00",
                    "total": "236.00"
                }]
            })
        );
    }

    #[test]
    fn rounds_midpoints_away_from_zero() {
        // Base 0.125 -> 0.13; bankers rounding would give 0.12.
        assert_eq!(sale("0.5", "0.25").calculate(18).unwrap().subtotal, "0.13");
        // Tax 0.045 -> 0.05; bankers rounding would give 0.04.
        assert_eq!(sale("1", "0.25").calculate(18).unwrap().tax, "0.05");
    }

    #[test]
    fn taxes_the_rounded_base() {
        // Base 0.245 -> 0.25, tax 0.125 -> 0.13; the raw base would give 0.12.
        let totals = sale("1", "0.245").calculate(50).unwrap();
        assert_eq!(totals.subtotal, "0.25");
        assert_eq!(totals.tax, "0.13");
    }

    #[test]
    fn aggregates_rounded_line_amounts() {
        let totals = Sale {
            lines: vec![line("1", "0.25"); 3],
        }
        .calculate(18)
        .unwrap();
        // Taxing the 0.75 subtotal directly would give 0.14.
        assert_eq!(totals.subtotal, "0.75");
        assert_eq!(totals.tax, "0.15");
        assert_eq!(totals.total, "0.90");
        assert_eq!(totals.lines.len(), 3);
    }

    #[test]
    fn rejects_malformed_or_oversized_numbers() {
        for value in [
            "",
            " ",
            " 1",
            "1 ",
            "+1",
            "-1",
            "1e3",
            "1,5",
            "1_000",
            ".5",
            "5.",
            ".",
            "1.2.3",
            "0",
            "0.00",
            "01",
            "00.5",
            "NaN",
            "\u{0661}",
            "\u{ff11}",
            "1\n",
            "1.12345678901",
            "1.00000000000",
            "1000000000000",
        ] {
            assert_eq!(
                error_path(&sale(value, "1"), 18),
                "lines[0].quantity",
                "{value:?}"
            );
            assert_eq!(
                error_path(&sale("1", value), 18),
                "lines[0].unit_value",
                "{value:?}"
            );
        }
    }

    #[test]
    fn accepts_digit_limits_and_ignores_trailing_zeros() {
        let totals = sale("1.0000000000", "999999999999.0000000000")
            .calculate(1)
            .unwrap();
        assert_eq!(totals.subtotal, "999999999999.00");
        assert_eq!(totals.tax, "9999999999.99");
        assert_eq!(
            sale("0.0000000001", "0.0000000001")
                .calculate(18)
                .unwrap()
                .total,
            "0.00"
        );
    }

    #[test]
    fn rejects_products_that_would_lose_precision() {
        let value = "123456789012.1234567891";
        assert_eq!(error_path(&sale(value, value), 18), "lines[0]");
        assert!(sale(value, "1").calculate(18).is_ok());
    }

    #[test]
    fn largest_accepted_sale_stays_exact() {
        let totals = Sale {
            lines: vec![line("999999999999", "999999999999"); MAX_LINES],
        }
        .calculate(100)
        .unwrap();
        assert_eq!(totals.subtotal, "99999999999800000000000100.00");
        assert_eq!(totals.total, "199999999999600000000000200.00");
    }

    #[test]
    fn enforces_rate_bounds() {
        let sale = sale("1", "100");
        assert_eq!(sale.calculate(1).unwrap().tax, "1.00");
        assert_eq!(sale.calculate(100).unwrap().tax, "100.00");
        for rate in [0, 101, u32::MAX] {
            assert_eq!(error_path(&sale, rate), "rate_percent");
        }
    }

    #[test]
    fn enforces_line_count() {
        for (count, valid) in [(0, false), (1, true), (100, true), (101, false)] {
            let result = Sale {
                lines: vec![line("1", "1"); count],
            }
            .calculate(18);
            assert_eq!(result.is_ok(), valid, "{count} lines");
            if let Err(error) = result {
                assert_eq!(error.path, "lines");
            }
        }
    }

    #[test]
    fn validates_descriptions() {
        let with_description = |description: String| Sale {
            lines: vec![
                line("1", "1"),
                Line {
                    description,
                    ..line("1", "1")
                },
            ],
        };
        // The limit counts characters, not bytes.
        let longest = "\u{f1}".repeat(MAX_DESCRIPTION_CHARS);
        assert!(with_description(longest.clone()).calculate(18).is_ok());

        for bad in [
            String::new(),
            "  ".into(),
            "a\nb".into(),
            "a\0".into(),
            "a\u{85}b".into(),
            longest + "x",
        ] {
            assert_eq!(
                error_path(&with_description(bad), 18),
                "lines[1].description"
            );
        }
    }

    #[test]
    fn deserialization_is_strict() {
        let valid =
            json!({"lines": [{"description": "Item", "quantity": "2", "unit_value": "100"}]});
        assert_eq!(
            serde_json::from_value::<Sale>(valid).unwrap(),
            sale("2", "100")
        );
        for bad in [
            json!({"lines": [], "extra": 1}),
            json!({"lines": [{"description": "a", "quantity": "1", "unit_value": "1", "extra": 1}]}),
            json!({"lines": [{"description": "a", "quantity": 1, "unit_value": "1"}]}),
        ] {
            assert!(serde_json::from_value::<Sale>(bad).is_err());
        }
    }

    #[test]
    fn serializes_validation_errors() {
        let error = sale("0", "1").calculate(18).unwrap_err();
        assert_eq!(
            serde_json::to_value(error).unwrap(),
            json!({"path": "lines[0].quantity", "message": "must be greater than zero"})
        );
    }
}
