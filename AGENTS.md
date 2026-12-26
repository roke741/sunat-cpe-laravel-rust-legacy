# Project conventions

Experimental single-issuer Peruvian invoicing API. The caller owns document numbering.
Use English in code, identifiers, HTTP paths and documentation. Report to the owner in Spanish.
Keep changes within the assigned milestone. Confirm the next milestone with the owner.
Never commit credentials, certificates, real taxpayer or customer details, or generated documents.
Only the owner may submit production documents. Use offline tests and synthetic fixtures.
Keep SUNAT and OSE integration behind a provider boundary. Verify fiscal rules against primary
sources before implementing issuance. Never use floating-point money or infer rejection from a timeout.
Run cargo fmt --all --check, cargo clippy --workspace --all-targets -- -D warnings and cargo test --workspace.
Do not add AI co-authors to commits.
