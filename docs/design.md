# Design and milestones

## Scope

An independent, experimental API for one configurable Peruvian issuer per installation.
The commercial system owns series and correlatives. It will also render the printed document
using structured fields and QR content supplied by the API. The simulation uses one fictional issuer.

The intended first release covers invoices, receipts, credit notes, daily summaries and
voidings. It will support direct SUNAT submission and a selected OSE, with local files first.
The OSE, retention period, backup location and production readiness criteria remain open.
S3 storage, PDF rendering and additional document types are later work.

## Implemented foundation

| Crate | Responsibility |
| --- | --- |
| invoicing-core | Decimal sale validation and provisional line calculations, independent of the web framework and SQLx. |
| invoicing-signing | PKCS#12 loading, certificate validity checks and XMLDSig signing, adapted from GRE. |
| invoicing-ubl | Embedded template for type 01, deterministic packaging and limited CDR ZIP parsing. |
| invoicing-storage | Atomic, write-once files keyed by UUID and artifact kind. Identical bytes may be replayed. |
| invoicing-provider | Provider contract, delivery transitions, shared SOAP serialization, loopback client and response parsing. |
| invoicing-api | Authenticated Laravel routes, PostgreSQL persistence, local archives, SOAP simulation and offline beta preparation. |

Drafts use a separate table so test numbers never become production reservations.
The database holds the authoritative typed request as JSONB and the original totals.
A unique key on type, series and number serializes competing inserts. The losing request reads
the winner and compares the complete request. Existing records are read before recalculation.
One immutable snapshot per UUID is written after the insert. A failed write can leave a committed
row with no snapshot. Replaying the same POST restores a missing file. If existing bytes differ,
preserve both the database row and the original file for investigation. GET reads PostgreSQL.

## Simulated delivery

The [simulation](../README.md#simulate-invoice-delivery) runs independently of drafts. When enabled,
the API starts a SOAP server on a private loopback port with temporary WS-Security credentials.
The client accepts only loopback addresses and disables proxies, redirects and automatic retries.
The simulator checks the submitted name and bytes against the saved package. Its own table,
`simulated_receipts`, stores synthetic CDRs and counts submissions and lookups across restarts.
It does not perform fiscal validation.

PostgreSQL stores the request, signed XML and ZIP under a unique series and number before any
transmission. The API archives the package locally, then atomically changes `ready` or
`not_processed` to `submitting` and increments the attempt. Only the winning request sends
`sendBill`. Each response update checks the previous state and attempt to guard against late
replies. The database also holds the returned CDR bytes. Replaying the original request repairs
missing local copies. A conflicting file is preserved for investigation.

An ambiguous response leaves the record in `unknown`. A crash can leave it in `submitting`.
Reconciliation uses `getStatusCdr` to recover a final result without sending another invoice.
An inconclusive lookup keeps the record locked. Only a definite unprocessed response allows
a second attempt with the original package. Ticket operations are tested in the SOAP adapter.
The simulator and HTTP API currently exercise individual invoices only.

## Offline beta preparation

The [preflight route](../README.md#offline-beta-preflight) is available in a separate mode.
The configured RUC must match both the installation label and the invoice issuer. The signing
identity is read at startup and its validity is checked again at signing. The preflight handler
receives no transport, database or archive. Its package uses the same UBL and SOAP builders as
the simulator. The private beta request cannot be sent through the loopback client.
See the [review](research/beta-review.md) for the date diagnostics and remaining checks.

## Offline invoice pipeline

The [test invoice](../examples/invoice.json) is a separate input type. It has no effect on draft
numbering. `InvoiceRequest::validate` builds an immutable `Invoice` after checking the profile,
calendar date, issuer and buyer RUC check digits, establishment format, text and decimals.
It accepts the test profile 01 / 0101 / PEN / Contado with NIU and category 10. It derives
the experimental 18% rate internally. Line bases and taxes round to two places, midpoint
away from zero. The inclusive price divides the rounded line total by quantity at up to ten
decimal places. Totals supplied by a caller and unsupported cases are rejected.

`invoicing_ubl::build` renders, signs, self-checks and packages the unchanged bytes. The example
and integration tests additionally run the local schema and Bergshamra checks after extraction.
The sample checks deterministic packaging for the same inputs and certificate. The HTTP API
reuses persisted bytes on retry even after the simulation certificate changes.

`parse_cdr_zip` only handles synthetic UTF-8 ApplicationResponse fixtures so far. It requires a
single XML, bounds the ZIP and inflated XML to 1 MiB each and checks exact series-number
references. It neither authenticates CDR signatures nor changes delivery state. Reconcile the
assumed reference format with real provider responses before using it for decisions.

The signer, packaging and CDR modules were adapted from the GRE snapshot recorded in the
[reuse review](research/gre-reuse.md). Both crates retain its MIT notice in LICENSE-GRE.
The research documents describe the earlier baseline. The new signer also checks the
certificate start date. The [bundled XSD](../resources/xsd/README.md) comes from OASIS.

## Research status

The [first invoice review](research/README.md) records verified dates, library constraints,
the GRE reuse decision and the unsigned OASIS schema experiment. The December SUNAT rules
download and the SUNAT-specific schema comparison remain pending.

## Next milestones

1. Reconcile the December SUNAT workbook and schema with the reviewed baseline. Validate rounding
   before treating any calculation as fiscal.
2. Verify accepted beta credentials, certificate authorization, CDR trust and the recovery
   contract. Keep external delivery records isolated from simulation. Only the [opt-in CLI](sunat-beta.md) can contact beta.
3. After owner review, test one simple cash invoice in beta. Record what the environment actually
   checks. Only the owner submits to production.
4. Extend commercial cases and implement receipts, credit notes, summaries and voidings with
   document-specific tests. Add print data and QR content. Integrate the selected OSE against its
   documented test environment.
5. Before daily use, review authentication, secrets, recovery, concurrency, observability,
   retention and backup restoration. Keep external submission disabled until explicitly configured.

## Collaboration

Assign each parallel task one crate and its tests. The integrator owns shared manifests, migrations,
HTTP contracts and acceptance checks. Run the full suite including PostgreSQL before reporting a
milestone. Keep production access and live customer records outside all development agents.
