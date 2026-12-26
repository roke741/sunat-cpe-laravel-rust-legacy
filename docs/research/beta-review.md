# Invoice delivery review · 2026-12-25

## Local evidence

The [binary tests](../../crates/invoicing-api/tests/binary.rs) start the actual executable
on an ephemeral loopback port. Each uses its own SQLx database and private temporary files.

- With `lost_reply`, the first call returns 202. Killing and restarting the process leaves
  the same UUID and ZIP. Retry returns 409. One reconciliation retrieves the matching CDR.
  The mock ledger records one submitted document and one lookup. Its CDR matches the database,
  HTTP download and local archive. The downloaded XML matches the ZIP entry.
- Both XML files pass the bundled OASIS UBL 2.1 schemas. Bergshamra verifies the downloaded
  invoice against its embedded test certificate and detects a modified payable amount.
  This checks integrity only. The certificate has no verified issuer trust and the CDR is unsigned.
- In beta preflight, loading a disposable PKCS#12, matching the issuer, validating input,
  signing, packaging and assembling the request produce a local `prepared` result.
  The simulator routes are absent. No invoice or receipt row or archive is created.
  The HTTP API cannot send the beta request. No beta authentication or reply was tested.
- The [API tests](../../crates/invoicing-api/tests/invoices.rs) also cover simultaneous creation,
  duplicate keys with changed content, failed archives, observations, rejection and explicit retry.

## Primary sources rechecked

The [SUNAT beta notice](https://cpe.sunat.gob.pe/noticias/servicio-beta-para-realizar-pruebas-ubl-21)
limits the service to XML structure checks. It cannot establish fiscal correctness. Do not use
real invoices or load tests. A read-only GET of the [beta WSDL](https://e-beta.sunat.gob.pe/ol-ti-itcpfegem-beta/billService?wsdl)
returned 200. It declares SOAP 1.1 document/literal, action `urn:sendBill` and the configured
HTTPS endpoint on port 443. The imported [service definition](https://e-beta.sunat.gob.pe/ol-ti-itcpfegem-beta/billService?ns1.wsdl)
returned 401. Its complete parameter contract remains unverified. The beta binding does not
advertise `getStatusCdr`. The simulated recovery test proves only our local behavior.
Never redirect a beta lookup to a production service.

The [official index](https://cpe.sunat.gob.pe/guias-y-manuales) still lists rules dated
17 December 2026, UBL 2.1 XSL dated 17 November 2026 and XSD dated 28 February 2022.
All three download requests returned HTTP 403 and HTML. No downloaded error page was used
as a rule or schema. Comparing the official files with the [earlier map](invoice-map.md)
and local OASIS schemas remains open.

The [SUNAT FAQ](https://cpe.sunat.gob.pe/informacion_general/preguntas_frecuentes) describes
the issue date and the next three calendar days for invoice submission. Preflight checks the
Lima date, including midnight across New Year. The [standard rate table](https://emprender.sunat.gob.pe/principales-impuestos/impuesto-general-las-ventas-igv/impuesto-general-las-ventas)
lists a combined 18% for 2026 through 2029. The diagnostic flags describe the date window
and the years reviewed for this ordinary case. They do not select a taxpayer's tax treatment.
The offline calculator keeps a fixed rate even for historical or future fixtures.

## Review before any beta submission

- The [sample](../../examples/invoice.json) yields 200.00 taxable, 36.00 tax and 236.00 payable.
  Core tests also check three units at 33.333, a base of 100.00, tax of 18.00 and an inclusive
  unit price of 39.3333333333. The UBL tests cover escaping, signature references and multiple lines.
  Confirm the rounding tolerance, percent format and unit price precision against current rules.
- The RUC check digit does not establish registration, ownership or eligibility for beta.
  Review the test identities, establishment code, certificate authorization, address fields and
  applicable catalogs. The certificate loader verifies key pairing and dates only.
- The [beta CLI](../sunat-beta.md) now isolates external transport and trial artifacts.
  Authenticated CDR verification and recovery after a lost beta reply are pending.
  No production, OSE, receipt issuance or credit note delivery is covered by these tests.
