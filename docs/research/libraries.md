# Rust library comparison: xhandler-rust and cpeforge

Source review and Cargo dependency resolution only. Neither SDK was built or used to send a document.
Paths are relative to each project. X source paths are under `xhandler/src/`.

| | xhandler-rust (X) | cpeforge (C) |
| --- | --- | --- |
| Commit | `87dced46efcf9a9fe7c55f876dff99cb3353cdf0` | `fc8bf2f706f9b85edf3a2064b0dc926685daa0d9` |
| License | Apache-2.0 (`LICENSE`) | MIT plus third-party notices (`LICENSE`, `NOTICE`, `crates/*/LICENSE-THIRD-PARTY`) |
| Shape | One crate, optional `http` feature | Separate `xml`, `xmldsig`, `ws` crates |
| Crypto | Rust `rsa` | OpenSSL |
| 01, 03, 07 | `xbuilder/renderer/mod.rs` | `crates/xml/src/builder.rs` |
| RC, RA | `xbuilder/models/{summary,voided}_documents.rs` | `crates/xml/src/templates/summary.rs` |

## Coverage differences

- X's RC template always writes the customer block and IGV, even beside IVAP, and has no export
  total. C omits an absent customer, writes IGV or IVAP, and supports exports and free-operation
  codes it describes as effective in 2027.
- X infers 01 or 03 file names from an F or B series (`xsender/analyzer.rs`), so series starting
  with a digit fail. C uses `InvoiceTypeCode` (`crates/ws/src/cdr.rs`).
- X's RA model accepts B series. Our implementation must keep receipt voids in RC under the applicable rules described in the [source review](README.md).

## Decimals

Both use `rust_decimal` and differ in how they apply rounding.

- **Midpoints** X rounds half to even (`xbuilder/renderer/mod.rs`). C rounds half away from zero,
  except for extremely large values (`crates/xml/src/format.rs`). 1.005 becomes 1.00 in X, 1.01 in C.
- **Unit prices** X rounds to two decimals
  (`xhandler/resources/templates/xbuilder/ubl/standard/include/document_line.xml`). C keeps up to
  ten (`crates/xml/src/templates/shared.rs`).
- **RC amounts** X prints totals and taxes unrounded
  (`xhandler/resources/templates/xbuilder/renderer/summary_documents.xml`). C formats two decimals.
- **Calculation** X derives taxes unrounded (`xbuilder/enricher/`) and rounds when rendering, so
  lines may not add up to totals. C renders supplied values.
- **Dates** C replaces a missing date with the current time (`crates/xml/src/render.rs`).

## Signatures

- **X** (`xsigner/`): fixed RSA-SHA256, PEM and PKCS#12 input, key and certificate match check.
  Verification exists only in tests.
- **C** (`crates/xmldsig/src/sunat.rs`): **defaults to RSA-SHA1 and SHA-1**. Set both to SHA-256
  explicitly. It also verifies, but trusts the embedded certificate. Chain checks are separate
  (`trust.rs`).

## SOAP, provider separation and OSE

Our `InvoicingProvider::submit` forbids internal retries.

- **X** `xsender/exchange.rs` builds requests and parses replies without I/O, a good adapter seam.
  Avoid `SunatClient`, which resends after a non-SOAP 401 and connection errors
  (`xsender/sunat_client.rs`).
- **C** `WsClient` accepts prebuilt ZIP bytes and never retries (`crates/ws/src/soap.rs`).
  `BillSender` builds its own ZIP, so prefer the lower layer. The crate also pulls in the GRE client
  and its default HTTP stack.
- A non-SOAP 401 means rate limiting in X but invalid credentials in C (`crates/ws/src/services.rs`).
  Do not assume resending is safe.

Neither implements an OSE adapter. Both accept custom URLs but assume plain-text UsernameToken and
SUNAT's service namespace. C requires that namespace in replies. X matches local names. The
selected OSE's authentication, WSDL, lookup and CDR format remain unknown.

## CDR

- **X** (`xsender/soap/cdr.rs`, `xsender/zip_archive.rs`): omits the referenced document ID. ZIP
  extraction has no explicit size limit.
- **C** (`crates/ws/src/{cdr,zip,outcome}.rs`): bounds ZIP and XML, and separates tax status from
  transport success. Its senders use a tolerant reader. Call `read_cdr_checked` and
  `ensure_cdr_reference` ourselves.
- X describes codes 100-1999 as resendable. C warns that 1032 and 1033 may mean already registered.
- Neither CDR reader verifies signatures.
- A SOAP fault can arrive without a CDR. Preserve the fault separately. Our `Outcome::Rejected`
  requires evidence from a CDR. Never synthesize CDR bytes or infer rejection from HTTP status.

## Integration constraint

A separate empty Cargo workspace reproduced a dependency conflict on 2026-12-25.
With path dependencies on [xhandler](https://github.com/project-openubl/xhandler-rust/tree/87dced46efcf9a9fe7c55f876dff99cb3353cdf0/xhandler)
(default features disabled) and [cpeforge-ws](https://github.com/alvarez25leo/cpeforge/tree/fc8bf2f706f9b85edf3a2064b0dc926685daa0d9/crates/ws),
`cargo generate-lockfile` failed to resolve `zip`. X requires `^9.4` and C pins `=9.0.5`.
This finding is specific to these dependencies and revisions. A different CPEForge crate may work
independently. The project's own manifest and lockfile are unchanged.

## Offline comparison test

1. Build two small programs in separate workspaces, pinned to these commits, without network access
   and with a throwaway certificate.
2. Feed equivalent synthetic 01, 03, 07, RC and RA cases with midpoints, six-decimal prices, mixed
   taxes, accents and a missing customer.
3. Validate against official schemas and rules. Compare fields and amounts, not bytes.
4. Sign with SHA-256, verify independently, then alter one byte and expect failure.
5. Replay accepted, observed, rejected, fault, 98, 99, 401, truncated, wrong-reference and oversized
   replies. Each submission must send once.

## Candidates for an isolated comparison

These are reference options. See the [integration decision](README.md) for the first build.

- **Calculation** keep it in `invoicing-core`.
- **XML** trial C first for RC and price precision. Cross-check with X.
- **Signing** trial X for its SHA-256 default. Verify with another tool.
- **Transport** keep our contract. Evaluate X's `exchange` and C's `WsClient` behind it.
- **CDR** trial C's checked reader.

Our own implementation remains an option where adaptation costs more. Preserve licenses and notices
in any reuse.
