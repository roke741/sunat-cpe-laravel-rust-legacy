# Invoice map: PEN domestic cash invoice, type 01, one taxed line

The [unsigned structural example](invoice-structure.xml) passed the OASIS XSD. It deliberately omits both signature elements and uses non-fiscal party IDs. It must never be submitted.
See the [review](README.md) for the test matrix, primary sources and the pending December workbook.

## Evidence

- **[X] XSD**: UBL 2.1 files in `xhandler-rust` (commit `87dced46`), `xhandler/tests/resources/xbuilder/xsd/2.1/`. The Invoice and CommonAggregateComponents XSD files were byte-identical to the OASIS originals.
- **[R] Mirrored rules**: `reglas-validacion-sunat` at `d8375c95`, `datos/reglas/factura.json` and `datos/catalogos/`. Unofficial mirror of a workbook dated 26.08.2026. Numeric references identify checks in this historical snapshot. Recheck their effective dates and severity before coding.
- **[A] Assumption**: our choice, unproven.

## Ordered candidate

Sibling order is [X]. Values are [R] unless marked. Every amount carries `currencyID="PEN"`: [X] requires the attribute, 2071 requires the match.

```text
Invoice
  ext:UBLExtensions                 see signing research
  cbc:UBLVersionID                  2.1        2074 2075
  cbc:CustomizationID               2.0        2072 2073
  cbc:ID                            F001-1     1001 1035 1036
  cbc:IssueDate                     YYYY-MM-DD 2108 2329
  cbc:InvoiceTypeCode @listID=0101  01         1003 1004 3205 3206
  cbc:DocumentCurrencyCode          PEN        2070 3088
  cac:Signature                     see signing research
  cac:AccountingSupplierParty/cac:Party
    cac:PartyIdentification/cbc:ID @schemeID=6 1007 1008 1034
    cac:PartyLegalEntity
      cbc:RegistrationName                     1037
      cac:RegistrationAddress/cbc:AddressTypeCode 0000[A] 3030 3239
  cac:AccountingCustomerParty/cac:Party
    cac:PartyIdentification/cbc:ID @schemeID=6 2015 2017 2800
    cac:PartyLegalEntity/cbc:RegistrationName  2021 2022
  cac:PaymentTerms
    cbc:ID                          FormaPago  3244
    cbc:PaymentMeansID              Contado    3245-3248
  cac:TaxTotal                      one only   2956 3024
    cbc:TaxAmount                              3020 3294
    cac:TaxSubtotal
      cbc:TaxableAmount                        2999 3003 3277
      cbc:TaxAmount                            2048 3291
      cac:TaxCategory/cac:TaxScheme            2638
        cbc:ID                      1000       3007 3059
        cbc:Name                    IGV        2054 2964
        cbc:TaxTypeCode             VAT        2052 2961
  cac:LegalMonetaryTotal
    cbc:LineExtensionAmount                    2031 3278 3288
    cbc:TaxInclusiveAmount                     3019 3279 3305
    cbc:PayableAmount                          2062 3280
  cac:InvoiceLine
    cbc:ID                          1          2023 2752
    cbc:InvoicedQuantity @unitCode=NIU[A]      2024 2025 2883 2936
    cbc:LineExtensionAmount                    2370 3271
    cac:PricingReference/cac:AlternativeConditionPrice
      cbc:PriceAmount               with tax   2028 2367 3270
      cbc:PriceTypeCode             01         2409 2410
    cac:TaxTotal                    one only   3026 3195
      cbc:TaxAmount                            3021 3292
      cac:TaxSubtotal
        cbc:TaxableAmount                      3031 3272
        cbc:TaxAmount                          2033 3103 3111
        cac:TaxCategory
          cbc:Percent               18         2992 2993 3102 3462
          cbc:TaxExemptionReasonCode 10        2040 2371
          cac:TaxScheme (as above)             2377 2996 3051 3105
    cac:Item/cbc:Description                   2026 2027
    cac:Price/cbc:PriceAmount       before tax 2068 2369
```

[X] leaves many rule-mandatory nodes optional, including type code, payment terms and tax totals, so passing the XSD is weak evidence.

Omitted [A]: list-name attributes, seller address detail, notes, issue time, due date. Warning-level (OBS) rules were not reviewed.

## Missing from drafts

| Data | Note |
| --- | --- |
| Issue date | Store explicitly [A] |
| Issuer RUC, legal name | Configured `issuer` is an opaque identifier |
| Establishment code | `0000` skips the 3239 lookup. Owner must confirm |
| Buyer RUC, legal name | 2800 requires type `6` for `0101` |
| Currency, operation, payment form | Fix as `PEN`, `0101`, `Contado` [A] |
| Unit code | `NIU` is in catalogue 03. Suitability depends on the item |
| Tax treatment | Catalogue 07 `10` maps to tax `1000` |
| Tax-inclusive unit price | Derivable, not stored |

Draft inputs need these additional checks before issuance.

- Rates 1 to 100. 3291 names only 18.00 and 10.50, and the integer field cannot hold 10.50.
- Tiny inputs producing a zero base (3105).
- Totals over 12 integer digits.

## Test vectors

Recalculated independently with decimal arithmetic and midpoint-away-from-zero rounding on positive amounts.

| Field | A: `examples/draft.json` | B: rounding |
| --- | --- | --- |
| Quantity | 2 | 3 |
| Unit value | 100.00 | 33.333 |
| Base, line and global | 200.00 | 100.00 (raw 99.999) |
| Tax 18%, line and global | 36.00 | 18.00 |
| Tax-inclusive, payable | 236.00 | 118.00 |
| Unit price with tax | 118.00 | 39.3333333333 |

Unit price is (base + tax) / quantity (3270). Rounding it to 10 decimals is [A].

Most arithmetic rules tolerate ±1, so passing them does **not** confirm the rounding policy. In this case without ISC, row 206 for 3272 states no tolerance. The line taxable base must equal line extension amount.

## Checks

1. Validate signed output against the XSD, plus a negative case swapping `PaymentTerms` and `TaxTotal`.
2. Compare every A and B value by XPath, exactly.
3. Assert one global and one line `TaxTotal`, and one `FormaPago`.
4. Match RUC, type, series and number to the file name (1034, 1003, 1035, 1036).
5. Reject before rendering: buyer RUC not 11 digits, buyer name outside 3 to 1500 characters, zero base, oversized amounts, unsupported rate.
6. Assert every `currencyID` equals `DocumentCurrencyCode`.
7. Round-trip a description containing `&`, `<` and `í`.
8. Inject the clock. 2329 rejects dates over two days ahead. 2108 does not quantify its maximum delay.

## Open

- Confirm detailed rules and rounding against current SUNAT sources. The standard rate is documented in the [source review](README.md).
- List-backed checks (RUC status, establishments, duplicates) need external data.
- Beta behaviour is unknown.
