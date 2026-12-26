-- Signed invoices of the single issuer. request, total, stem, xml and zip never change
-- after insertion, so an interrupted submission can be recovered with the same bytes.
CREATE TABLE invoices (
    id uuid PRIMARY KEY,
    document_id text UNIQUE NOT NULL CHECK (document_id ~ '^F[A-Z0-9]{3}-[1-9][0-9]{0,7}$'),
    request jsonb NOT NULL,
    total text NOT NULL,
    stem text NOT NULL,
    xml bytea NOT NULL,
    zip bytea NOT NULL,
    cdr bytea,
    status text NOT NULL DEFAULT 'ready' CHECK (status IN (
        'ready', 'submitting', 'unknown', 'pending', 'not_processed',
        'accepted', 'accepted_with_observations', 'rejected'
    )),
    attempt integer NOT NULL DEFAULT 0 CHECK (attempt >= 0),
    ticket text,
    detail jsonb NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((status = 'ready') = (attempt = 0)),
    CHECK (status <> 'pending' OR ticket IS NOT NULL),
    CHECK ((cdr IS NOT NULL) = (status IN ('accepted', 'accepted_with_observations', 'rejected')))
);
