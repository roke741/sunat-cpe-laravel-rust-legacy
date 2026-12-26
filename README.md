# SUNAT CPE with Laravel for Rust

An experimental Peruvian invoicing API for one issuer, built with Laravel for Rust 0.5.0.
This standalone repository carries forward the Rust invoicing engine from commit `0ba1485`
of the original CPE workspace. Laravel boots the application and registers the HTTP routes.
The existing PostgreSQL migrations and SQLx queries remain in use. The API has no frontend.

The development defaults are `127.0.0.1:3089` for HTTP and `127.0.0.1:56487` for PostgreSQL.
Use this project's own `.env`, Compose project and volume.

The HTTP API saves immutable test drafts with client-supplied numbering. An optional [local SOAP simulation](#simulate-invoice-delivery) signs and sends a
test invoice to a loopback server and stores the response. A separate [beta preflight](#offline-beta-preflight)
prepares a SOAP request in memory. A standalone example works offline.
The HTTP API never submits to SUNAT or an OSE. Use fictional data only.

## Prepare one SUNAT beta trial

The [beta CLI](docs/sunat-beta.md) is independent of PostgreSQL and the HTTP server. With
Rust 1.99+, OpenSSL 3+ and xmllint installed, run this command to prepare and verify today's
synthetic invoice locally. It never submits by default.

```sh
cargo run --locked -p invoicing-api --features sunat-beta --example sunat_beta
```

The optional `--check-service` performs a public WSDL GET only. A single external SOAP
submission requires the explicit send option and the SHA-256 of the reviewed ZIP. Read
the [trial instructions and limitations](docs/sunat-beta.md) before enabling it.

## Generate a signed test invoice

Install Rust 1.99 or later, OpenSSL 3 or later and `xmllint` (libxml2-utils on Ubuntu).
From the workspace root run the following command. It needs no database, application secrets or
network connection once the locked Cargo dependencies have been fetched.

```sh
cargo run --locked -p invoicing-ubl --example offline_invoice
```

The example reads the embedded [invoice fixture](examples/invoice.json). It creates a disposable
self-signed RSA certificate, builds a UBL 2.1 invoice, signs it and packages the exact XML.
It reopens the ZIP, compares the bytes, checks the [local OASIS schema](resources/xsd/README.md)
and verifies the signature independently using Bergshamra with the generated public certificate.
The temporary key and PKCS#12 file are discarded. Each run prints the path to a new
`storage/offline-*/` directory with the XML and ZIP. The certificate changes on each run.

This test profile covers one domestic cash sale in PEN with one to 100 taxable NIU lines.
The example uses two units at 100.00, a tax amount of 36.00 and a payable amount of 236.00.
There is no live issuer lookup, fiscal deadline check, production certificate or provider response.
The [first invoice review](docs/research/README.md) tracks pending rule and schema checks.

## Run the local draft API

Install Rust 1.99 or later, Docker Compose v2 or later, OpenSSL and curl. Run the following
from the workspace root. Create a private development configuration once.

```sh
if [ ! -e .env ]; then
  (umask 077
   cat .env.example > .env
   printf 'POSTGRES_PASSWORD=%s\nAPI_TOKEN=%s\n' "$(openssl rand -hex 24)" "$(openssl rand -hex 32)" >> .env)
fi
```

Start PostgreSQL and the API. Only source your own local configuration. The binary reads the
process environment. It runs migrations on startup and binds to loopback only.

```sh
set -a
. ./.env
set +a
export DATABASE_URL="postgres://invoicing:${POSTGRES_PASSWORD}@127.0.0.1:${POSTGRES_PORT}/invoicing"
docker compose up -d --wait
cargo run --locked -p invoicing-api
```

In a second terminal, create a draft and repeat the request.

```sh
. ./.env
curl -sS "http://$BIND_ADDR/health"
curl -i -H "Authorization: Bearer $API_TOKEN" -H "Content-Type: application/json" \
  --data-binary @examples/draft.json "http://$BIND_ADDR/api/v1/drafts"
```

The [sample](examples/draft.json) yields a subtotal of 200.00, tax of 36.00 and total of 236.00.
Use the returned UUID with `GET /api/v1/drafts/{id}` and the same bearer token.
Stop the API with Ctrl+C and PostgreSQL with `docker compose down`. The volume and local files persist.

## Simulate invoice delivery

Follow the local API setup above through `docker compose up -d --wait`. Start the API with
the following command in that shell. Leave `SIMULATION_SCENARIO` unset for drafts only.

```sh
SIMULATION_SCENARIO=accept cargo run --locked -p invoicing-api
```

The simulator generates a disposable certificate and SOAP credentials. It only accepts the
fictional issuer in [invoice.json](examples/invoice.json). The profile covers cash invoices
in PEN with an experimental 18% tax rate. Simulated CDRs are unsigned and have no fiscal value.

In a second terminal, submit the example and read its status. This snippet uses Python 3 to
extract the UUID.

```sh
. ./.env
url="http://$BIND_ADDR/api/v1/invoices"
auth="Authorization: Bearer $API_TOKEN"
response=$(curl -fsS -H "$auth" -H "Content-Type: application/json" \
  --data-binary @examples/invoice.json "$url")
printf '%s\n' "$response"
id=$(printf '%s' "$response" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
curl -fsS -H "$auth" "$url/$id"
```

Use the same bearer token for every invoice route. Download the signed XML, submission ZIP and
CDR ZIP with GET on `$url/$id/xml`, `$url/$id/zip` and `$url/$id/cdr`. The last route returns
404 until `cdr_available` is true.

| Scenario | Expected behavior for a new number |
| --- | --- |
| `accept` | Returns `accepted` with a CDR. |
| `observe` | Returns `accepted_with_observations` with a note in `detail`. |
| `reject` | Returns `rejected` with reasons and a CDR. |
| `lost_reply` | Stores a receipt at the simulator, then returns a gateway error to the SOAP client. The API reports `unknown`. |
| `fault_once` | Reports `not_processed` on the first attempt. An explicit retry can succeed. |

HTTP 201 means a new record was saved. Check `status` for the decision, including rejection.
HTTP 200 returns an existing result and 202 indicates an unresolved state. Replaying the same
input restores missing local copies and can start a first attempt if still `ready`. Changed
content under the same series and number returns 409. Use a fresh number to test another scenario.

For `unknown`, `submitting` or `pending`, run `curl -fsS -X POST -H "$auth" "$url/$id/reconcile"`.
This only queries the simulator. If delivery remains uncertain, resending stays blocked.
Only `ready` and `not_processed` permit `curl -fsS -X POST -H "$auth" "$url/$id/retry"`.
An ineligible retry returns 409. See [delivery recovery](docs/design.md#simulated-delivery).

## Offline beta preflight

To verify both paths using the actual binary, export `DATABASE_URL` for a disposable PostgreSQL
instance as above, then run the command below. SQLx creates fresh databases. The tests generate
their own temporary signing identity and remove it afterward. No SUNAT credentials are needed.

```sh
cargo test --locked -p invoicing-api --test binary -- --include-ignored
```

For manual checks, use a separate local database, a synthetic identity and a private directory
outside the checkout. Set `BETA_PREFLIGHT_DIR` to that directory, leave `SIMULATION_SCENARIO`
unset and set `ISSUER_ID` to the same fictional RUC as the input and configuration. Startup
rejects conflicting modes. Do not repurpose a database already bound to the label `demo`.

| File | Test contents |
| --- | --- |
| `ruc` | Eleven digits with a valid check digit |
| `user` | One to 32 alphanumeric ASCII characters without the RUC prefix |
| `password` | One to 128 visible ASCII characters for a dummy WS-Security token |
| `signing.p12` | Disposable RSA private key and matching current certificate in PKCS#12 |
| `signing.password` | Password of the test PKCS#12 |

Use directory mode 0700 and file mode 0600 on Unix. Restart the API after configuration
changes. Check that `GET /health` reports `beta_preflight`. In a second terminal run

```sh
. ./.env
curl -fsS -H "Authorization: Bearer $API_TOKEN" -H "Content-Type: application/json" \
  --data-binary @examples/invoice.json "http://$BIND_ADDR/api/v1/beta/preflight"
```

HTTP 200 with `status=prepared` and `sent=false` means the server validated the input, signed
and packaged it, and built a request for the fixed beta URL. It discards that request without
transmission, reservation or archival. The response contains no SOAP body or credentials.
`within_submission_window` and `standard_rate_year_reviewed` are diagnostics for dated fixtures.
See [verification evidence and open questions](docs/research/beta-review.md).

## Draft contract

| Input | Experimental constraints |
| --- | --- |
| `ISSUER_ID` | Local label such as `demo`. The first startup binds the database to that label. |
| `type_code`, `series`, `number` | `01` with F or `03` with B, followed by three uppercase ASCII letters or digits. Number from 1 through 99999999. |
| `rate_percent` | Integer 1 through 100 for arithmetic experiments. The caller chooses the rate. |
| `sale.lines` | 1 to 100 items. Each description has 1 to 200 characters and must contain visible text. |
| `quantity`, `unit_value` | Positive decimal strings with up to 12 integer and 10 fractional digits. Unit value excludes tax. |

POST accepts JSON up to 128 KiB. The server rounds each line base to cents, computes tax from that
base, rounds it to cents, then sums the rounded amounts. Midpoints round away from zero.
Products that cannot be represented exactly are rejected. No discounts, currencies, exemptions
or buyer details are modeled yet. See [design and milestones](docs/design.md).

| HTTP | Meaning |
| --- | --- |
| 201 | New draft saved in PostgreSQL and copied to local storage. |
| 200 | Existing draft retrieved or identical draft replayed. |
| 401 | Missing or invalid token. |
| 404 | Draft ID not found. |
| 409 | Number already associated with different content. Decimal strings such as `2` and `2.0` differ. JSON key order does not matter. |
| 422 | Invalid draft. Semantic errors include the field path. |
| 503 | Database unavailable or snapshot failed. Retry the identical POST after recovery. |

Keep the storage directory private. Drafts and snapshots are unencrypted local development data.
Never point this application or the tests at a production database.

## Verify

The workspace tests also use OpenSSL and xmllint for offline invoice checks.

```sh
cargo fmt --all --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
```

The PostgreSQL tests are opt-in. With the development database running and `DATABASE_URL`
exported in this shell, run the full suite. SQLx creates separate temporary test databases and
requires a role with permission to create them.

```sh
cargo test --workspace --locked --all-targets --all-features -- --include-ignored
```
