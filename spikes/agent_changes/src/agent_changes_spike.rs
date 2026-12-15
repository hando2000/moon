//! G02 spike. Throwaway code that checks two ideas from 02a before G06 freezes the interface:
//! hunk state derived from (B, A, C) plus a decision log (ADR-03), and multi-layer baselines
//! rebuilt from CLI transcripts (ADR-01, ADR-02). See `DESIGN.md`.

pub mod baseline;
pub mod layers;
pub mod ledger;
pub mod model;
pub mod transcript;
