# Reusing GRE signing, packaging and CDR code for invoices

Reviewed `gre-emission-api` at `0b915de489f02d1a4e8ccc5a2ef760d05ab449dc` using a Git archive of the relevant source and test files. Paths below are relative to that project. These are code observations. The signer has not been tested on an invoice in this workspace. Items marked **[confirm]** need a SUNAT source or interoperability test.

## Verdict

| Module | Type 01 reuse | Change needed |
|---|---|---|
| `src/sunat/signing/{mod,certificate,c14n}.rs` | As is | None for UBL Invoice. Logic does not depend on the root element |
| `src/sunat/packaging.rs` | As is | Pass `01` as `type_code`. The ZIP hash may be unused |
| `src/sunat/cdr.rs` | Small adaptation | Remove or rename `qr_url`. Review encoding and correlation |
| `tests/sunat_signing.rs`, `tests/support/mod.rs` | Port the ideas | Replace framework, fixtures and schema |

## License

MIT. Copies of substantial portions must keep the copyright and permission notice. Dependency licenses were not reviewed.

## Dependencies

- Signing: `base64`, `jiff`, `p12-keystore`, `quick-xml`, `rsa` (`pkcs1v15`), `sha2`, `thiserror`, `x509-cert`.
- Packaging: `base64`, `sha2`, `thiserror`, `zip` (deflate only).
- CDR: `quick-xml`, `thiserror`, `zip`.
- Tests: `bergshamra` (`rustcrypto`), plus the external `xmllint` program.

The manifest uses edition 2024 and `rust-version` 1.99. Start from its version requirements, since the code follows those APIs. These modules do not use the manifest's web framework, template, database or queue dependencies.

## GRE coupling

- The production modules import nothing else from the application.
- `Cdr::qr_url` maps `DocumentDescription` to the guide's QR link. Do not give it that meaning for invoices.
- The packaging hash is a GRE transport field. Keep it for local integrity checks. Use the invoice SOAP contract for the actual request fields.
- Tests use the `app` library name, `#[laravel::test]`, an `Issuer` type, despatch-advice fixtures and the DespatchAdvice XSD.

## API constraints

**`sign(&str, &Certificate) -> Result<SignedXml, SigningError>`**

- Requires an `ext:ExtensionContent` without child elements, matched by namespace. It uses the first one, so the invoice template must put the signature slot before any other empty one.
- Whitespace or text in the slot still counts as empty and is retained. Emit it truly empty.
- Drops the XML declaration and writes a UTF-8 one. Callers must decode other encodings first.
- The signature `Id` is fixed at `SignatureSP`. The invoice's `cac:Signature` external reference should use the matching value **[confirm]**. The signer neither creates nor checks it.
- Rejects expired certificates using the system clock, which is not injectable. It does not check the start of validity.
- Does not validate UBL, business rules or whether the certificate belongs to the issuer.
- `digest_value` is available for the printed representation **[confirm]**.
- Store and send `SignedXml.xml` unchanged. Do not reformat it.

**`verify`** expects the exact layout and `ds` prefix `sign` produces. Use it as a self-check, not for third-party XML or CDR signatures.

**`Certificate::from_pkcs12`** accepts RSA keys only and checks that key and certificate match. `not_after()` exposes a `jiff` type. The DER accessor is crate-private.

**`canonicalize`** handles whole documents, not subsets, and rejects internal DTD subsets.

**`file_name` / `package`** do not validate RUC, series, number or name. `number` is `u32`, without zero padding. Only empty XML is rejected.

**`parse_cdr_zip` / `parse_cdr_xml`**

- Read the first `.xml` entry, and require UTF-8 content. Whether invoice CDRs can use another encoding is **[confirm]**.
- Return the first response code, description and reference. Notes are kept separately.
- Missing description or reference becomes an empty string. The caller must reject a mismatched reference.
- Code `0` is accepted. Others are only strings, so the caller must classify them.
- The CDR signature is not verified, and extracted size is not limited.

## Interoperability checks to port

Use newly generated invoice fixtures and test certificates.

1. Every signed invoice variant verifies with `bergshamra`, not only the local `verify`. Make the helper accept a certificate. The original always loads one file.
2. Signed output validates against the UBL 2.1 Invoice XSD.
3. Non-ASCII text and escaped characters verify.
4. Changing content or the signature value fails independent verification.
5. Removing the signature restores the original, apart from declaration and empty-tag form.
6. Algorithms, placement, `Id` and single-signature count match the expected profile.
7. Canonicalization matches the W3C examples, plus references, CDATA and line endings.
8. Modern and legacy PKCS#12 files load. Wrong password, missing key, expiry, missing slot and malformed XML return their specific errors.

Add: two empty slots, and agreement between the invoice's signature reference and `SignatureSP`.

## Acceptance tests

Port deterministic ZIP, round-trip, signature-after-extraction and parser tests from `tests/sunat_packaging.rs` and `tests/sunat_cdr.rs`. Extend them with invoice fixtures and correlation checks.

**Packaging**

- The type 01 name is `{ruc}-01-{series}-{number}`, unpadded.
- The ZIP has exactly one entry, `{name}.xml`, byte-identical to the signed XML.
- The extracted XML still verifies independently.
- Repeated packaging gives identical bytes and hash. The hash matches the decoded ZIP.
- Empty XML is rejected.

**CDR**

- Accepted, accepted with notes, and rejected responses parse correctly.
- Alternate namespace prefixes, entities and CDATA work.
- A `dummy/` folder entry is ignored.
- Invalid ZIP, no XML, wrong root, truncated XML and missing code return distinct errors.
- Non-UTF-8 input follows the chosen policy.
- A response for another invoice is rejected by the caller.
