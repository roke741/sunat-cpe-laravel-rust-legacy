# First invoice review · 2026-12-25

## Decision for the first offline build

Use one domestic cash invoice in PEN, type 01, with a single standard taxable line.
Keep the existing draft endpoints unchanged. Give issuance its own validated input and persistence.
Drafts currently omit issuer and buyer tax identities, issue date, establishment, currency,
payment terms, operation, unit and tax treatment. See the [ordered field map](invoice-map.md).

- Keep arithmetic in `invoicing-core`. Derive the applicable tax treatment from the issuance
  profile and effective date. Do not trust the draft's caller-selected integer rate for issuance.
  Use decimal rates, explicit precision and exact tests. The draft rounding policy is provisional.
- Use a strict MiniJinja invoice template in a separate UBL crate. Keep all calculations outside it.
  Reject missing fields, XML-invalid text and unsupported operations before rendering.
- Port the [GRE signing and ZIP code with its tests](gre-reuse.md) and preserve its MIT notice.
  Verify the signature independently on the final bytes. Only those bytes may be stored or packaged.
- Keep [xhandler and CPEForge](libraries.md) as isolated references for now. Their price formatting
  and rounding differ. Cargo also confirmed a dependency conflict between the reviewed xhandler
  and cpeforge-ws revisions. Neither SDK was added to this application.
- Keep transport behind `InvoicingProvider`. Model SOAP faults separately from CDR evidence.
  Enforce extraction limits and verify the document reference before accepting a CDR. Inconclusive
  delivery blocks resubmission until reconciled. Select an OSE before implementing its adapter.

## Source register

**Open issue.** [SUNAT's guide index](https://cpe.sunat.gob.pe/guias-y-manuales) lists
[validation rules dated 17 December 2026](https://cpe.sunat.gob.pe/sites/default/files/2026-12/AjustesValidacionesCPEv20261217.xlsx)
and an [XSD archive dated 28 February 2022](https://cpe.sunat.gob.pe/sites/default/files/inline-files/Archivos%20XSD%20%281%29.zip).
The index was readable. Both downloads returned HTTP 403, including in Chrome. Their contents,
scope and differences remain unverified. The December file may contain adjustments only.

For provisional field mapping we used the [August mirror and its JSON](https://github.com/thegreenter/reglas-validacion-sunat/tree/d8375c959f53cb517b0945f86cd06ee2c5e43b7e).
The mirrored workbook's SHA-256 equals the handoff value
`cb5e871cfe3b81abea7faf25b156e5d35b21e8c4837979350919926612da73b6`.
This confirms which copy was reviewed. It cannot establish current applicability.
Before certifying any rules, reconcile the December changes by sheet, field, condition,
date, severity, channel and code. Prioritize invoice, signature, general and catalog checks.
Check whether the referenced SUNAT XSD differs from OASIS.

### Verified official guidance

| Subject | Evidence and implementation consequence |
| --- | --- |
| Tax and payment | [SUNAT's standard rate table](https://emprender.sunat.gob.pe/principales-impuestos/impuesto-general-las-ventas-igv/impuesto-general-las-ventas) gives a combined 18% for the ordinary case in 2026 and 2027. [Invoice annex](https://www.sunat.gob.pe/legislacion/superin/2020/anexo1-193-2020.pdf) distinguishes full payment on issue day from deferred payment. Exclude preferential rates and credit from the first case. |
| Invoice submission | [SUNAT FAQ](https://cpe.sunat.gob.pe/informacion_general/preguntas_frecuentes) covers invoices and associated notes for both channels. Allow the issue date and three following calendar days. Use Lima dates. Test 30 December through 2 January inclusive and 3 January outside that window. |
| Effective dates | [RS 000143-2026, §3.4](https://www.sunat.gob.pe/legislacion/superin/2026/000143-2026.pdf#page=3) sets 1 January 2027 as the general effective date of RS 000048-2026. Listed exceptions take effect on 1 April 2027. Track provisions separately. |
| Voids | [RS 000048-2026, pp. 28 and 32–33](https://www.sunat.gob.pe/legislacion/superin/2026/000048-2026.pdf#page=28) amends the direct and OSE rules. Under the amended provisions count the seven calendar days from the day after document generation. Preserve generation and CDR timestamps separately. Use a daily summary for eligible receipt voids. Check transitional cases before implementation. |
| OSE | [SUNAT's OSE guide](https://cpe.sunat.gob.pe/informacion_general/operador_servicios_electronicos) describes operator authorization and individual versus daily-summary receipt reporting. Confirm the issuer's applicable channel and provider contract before enabling transport. |
| SOAP | [May 2021 programmer manual, pp. 12–15](https://cpe.sunat.gob.pe/sites/default/files/inline-files/manual_programador%20%281%29.pdf#page=12) documents WS-Security, synchronous invoices and asynchronous summaries. The beta password example and prose differ in case. Keep credentials outside source. |
| Beta | [SUNAT's beta notice](https://cpe.sunat.gob.pe/noticias/servicio-beta-para-realizar-pruebas-ubl-21) limits it to XML structure tests. Use only synthetic data and never load-test this service. A beta reply cannot establish tax correctness. |

Read-only GET requests to the [beta WSDL](https://e-beta.sunat.gob.pe/ol-ti-itcpfegem-beta/billService?wsdl)
and [consultation WSDL](https://e-factura.sunat.gob.pe/ol-it-wsconscpegem/billConsultService?wsdl)
returned HTTP 200. The former lists `sendBill`, `sendSummary` and `getStatus`. The latter lists
`getStatusCdr`. No SOAP action, credential, document or taxpayer query was sent.

## Offline evidence

The [unsigned structure probe](invoice-structure.xml) uses deliberately invalid party identifiers
and omits signatures. It is only an XML ordering test. The [OASIS UBL 2.1 archive](https://docs.oasis-open.org/ubl/os-UBL-2.1/UBL-2.1.zip)
had SHA-256 `60b80d76394a8a2add90723ecb8e0e2e9d826775de9749df37a72d60703f86ed`.
Its Invoice and CommonAggregateComponents schemas matched the reviewed xhandler copies byte for byte.
Extract the archive's xsd directory under target/research to repeat the check from the repository root.

```sh
xmllint --nonet --noout --schema target/research/xsd/maindoc/UBL-Invoice-2.1.xsd docs/research/invoice-structure.xml
```

| Independent change to the sample | Observed XSD result |
| --- | --- |
| Original structure | Pass |
| Move PaymentTerms after the document TaxTotal | Fail |
| Remove currencyID from the first TaxAmount | Fail |
| Remove PaymentTerms entirely | Pass |
| Change both totals from 236.00 to 900.00 | Pass |

The last two cases must fail business checks. The test amounts were independently recalculated
with decimal arithmetic. No test here validates a signature or exercises the SUNAT-specific schema.

## Next acceptance checks

1. Freeze the issue date and synthetic issuer, buyer and line inputs. Assert the two numeric
   vectors in the field map and a multi-line rounding case. Reject invalid amounts before signing.
2. Sign with a disposable test certificate. Require schema validation, independent signature
   verification, a failing modified-document test and byte-identical ZIP extraction.
3. Simulate SOAP replies, including lost replies and mismatched CDR references. Persist attempt
   state before invoking the transport. No automatic fallback between providers.
4. Reconcile pending rules and schema versions, review the signed fixture with the owner, then
   schedule a single owner-approved beta test. Production submission remains owner-only.
