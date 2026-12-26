-- Independent receipt journal for the loopback SOAP service. The API must
-- retrieve a lost reply through getStatusCdr, not by reading this table.
CREATE TABLE simulated_receipts (
    document_id text PRIMARY KEY,
    cdr bytea NOT NULL,
    submissions integer NOT NULL DEFAULT 1,
    lookups integer NOT NULL DEFAULT 0
);
