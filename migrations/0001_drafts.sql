-- One configured issuer per database. Draft keys are unrelated to production numbering.
CREATE TABLE installation (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    issuer text UNIQUE NOT NULL
);

CREATE TABLE drafts (
    id uuid PRIMARY KEY,
    issuer text NOT NULL REFERENCES installation(issuer),
    type_code text NOT NULL CHECK (type_code IN ('01', '03')),
    series text NOT NULL CHECK (series ~ '^[FB][A-Z0-9]{3}$'),
    number integer NOT NULL CHECK (number BETWEEN 1 AND 99999999),
    request jsonb NOT NULL,
    totals jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (type_code, series, number),
    CHECK ((type_code = '01') = (left(series, 1) = 'F'))
);
