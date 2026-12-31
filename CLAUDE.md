# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Build & Development

```bash
cargo fmt --check && cargo clippy --all-targets
scripts/test-ldap.sh  # Fresh LDAP servers in Docker, needed before each run of the tests
cargo test
```

See `README.md` for running locally and for the configuration.

## Architecture

Rust REST API using **axum** (port 8000) that wraps an LDAP user/group directory.

**Request flow:** gzip → `telemetry::observe` (log, trace, metric) → 10 s timeout → `auth.rs` → handler in `api.rs` → `cache.rs` (whole directory, 5 min) → `ldap.rs`

- `auth.rs` — HMAC-SHA256 v2 and bearer token (both use same key)
- `directory.rs` — users, groups and nested memberships in memory; no I/O
- `ldap.rs` — reads, writes and password checks. Writes and the cached directory use the master, since the replica may lag; the replica is the fallback for reads, and also checks passwords
- `tests/api.rs` — runs the router against the servers from `scripts/test-ldap.sh`; the replica there never receives changes

Legacy endpoints (`/users`, `/group/{name}`, etc.) use a JSON envelope via `wrap_in_envelope`. v2 endpoints under `/v2/` skip it.

## CI/CD

GitHub Actions: test and image build in parallel, then push to Artifact Registry and deploy, on master only. All Actions pinned to commit SHAs.
