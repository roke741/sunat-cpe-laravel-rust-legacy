# One synthetic invoice against SUNAT beta

This is an operator-run XML structure test. The [SUNAT beta notice](https://cpe.sunat.gob.pe/noticias/servicio-beta-para-realizar-pruebas-ubl-21)
excludes real invoices and bulk or stress tests. Beta cannot validate fiscal correctness.
The [official rules and schema comparison](research/beta-review.md) is still open. The test
RUC check digits and self-signed certificate do not establish registration or authorization.
Compatibility with beta authentication and CDRs remains unconfirmed until an actual exchange.

## Preparation without submission

Run from the workspace root. Use Rust 1.99+, OpenSSL 3+ and xmllint. No Docker, database,
API token, SOL account, real certificate or customer data is needed. The CLI ignores the API
identity directory. The default build omits external transport.

```sh
cargo run --locked -p invoicing-api --features sunat-beta --example sunat_beta
```

The command prepares a single cash sale for PEN 236.00 from the [synthetic input](../examples/invoice.json).
It sets the date in America/Lima and uses FB01 with the date as the test number (YYYYMMDD).
The client still owns numbering in the regular API. Only a disposable key is used. The CLI saves
the signed XML and ZIP in `storage/sunat-beta/FB01-YYYYMMDD/`. It checks the template, XMLDSig
integrity, the local OASIS Invoice schema and byte-identical ZIP reconstruction. The embedded
public certificate checks integrity only. The private key is discarded.

Inspect the XML and ZIP and retain the printed SHA-256. A second preparation on the same
day verifies the existing files. After Lima midnight, prepare and review the new day's file.
A send never generates or replaces a package.

To check TLS and the public [WSDL](https://e-beta.sunat.gob.pe/ol-ti-itcpfegem-beta/billService?wsdl),
run the following optional command. It sends a GET without credentials or a SOAP body and
checks the HTTPS address and SOAP 1.1 action for `sendBill`. It does not test authentication.

```sh
cargo run --locked -p invoicing-api --features sunat-beta --example sunat_beta -- --check-service
```

## One external submission after review

This step sends the reviewed ZIP outside the machine. The [SUNAT programmer manual, pp. 14 and 17](https://cpe.sunat.gob.pe/sites/default/files/inline-files/manual_programador%20%281%29.pdf#page=14)
uses a public test user suffix and shows the demonstration password in uppercase in the text
and lowercase in SOAP examples. Use the lowercase public example for the initial trial.
Never enter a personal SOL password. Only the two published variants are accepted locally.
There is no automatic fallback. Replace the two placeholders below before running.

```sh
SUNAT_BETA_PASSWORD='<public demo password>' \
  cargo run --locked -p invoicing-api --features sunat-beta --example sunat_beta -- \
  --send-beta '<reviewed ZIP sha256>'
```

The fixed destination is `https://e-beta.sunat.gob.pe/ol-ti-itcpfegem-beta/billService`.
The client verifies TLS, ignores proxies, refuses redirects and disables retries. There is
no production URL, alternate provider, external lookup or public send route. The CLI reserves
the single attempt by exclusively creating and syncing `storage/sunat-beta/attempt.json` before
the POST. The lock applies across dates in this checkout. Other copies of the repository or
erasure of local state cannot be protected by this lock. Keep the directory intact.

## Reading the evidence

- Review `result.json` in the document directory. If an entire HTTP response body was read
  within the 2 MiB limit, `response.bin` holds its untrusted bytes for private diagnosis.
  Never execute or publish the response or open it as an active web page.
- `cdr_received` means the parser found a receipt for the document with the expected internal
  XML name. See the [programmer manual, pp. 23–24](https://cpe.sunat.gob.pe/sites/default/files/inline-files/manual_programador%20%281%29.pdf#page=23).
  Code 0 is the positive result this trial expects. The CLI keeps the CDR ZIP and reports
  `cdr_signature_verified=false`. It does not certify the issuer, receipt signature or tax validity.
- `not_processed` indicates an explicit refusal or a failure before transmission. An unexpected
  CDR filename produces `unknown` and an isolated `unmatched-cdr.zip`. A timeout, unrecognized
  reply, wrong document reference or incomplete response can also produce `unknown`.
- When `attempt.json` exists without a completed report, treat delivery as unknown.
  Preserve the artifacts. Do not repeat the POST. The beta WSDL does not advertise
  `getStatusCdr`. Never use production consultation to resolve a test.
