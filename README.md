# users-api

https://foreningenbs.no/users-api/

API between user database and other services. The objective is to have an API
so that the underlying user database can be swapped from LDAP to other types,
if necessary.

All services having access to this resource have full access to the user
database.

## Development

Install Rust through https://rustup.rs. It picks the version from
`rust-toolchain.toml`.

Lint and test, with LDAP servers in Docker that hold made-up users:

```bash
cargo fmt --check
cargo clippy --all-targets
scripts/test-ldap.sh # before each run of the tests
cargo test
```

Run locally against those servers:

```bash
scripts/test-ldap.sh
USERS_API_HMAC_KEY=test \
USERS_API_LDAP_ADMIN_PASSWORD=admin \
USERS_API_LDAP_URL=ldap://localhost:3389 \
USERS_API_LDAP_MASTER_URL=ldap://localhost:3389 \
USERS_API_LDAP_CA_FILE=target/test-ldap-ca.crt \
  cargo run

curl -H "Authorization: Bearer test" localhost:8000/v2/users
```

## Production

See https://github.com/blindern/drift/tree/master/ansible/roles/service-users-api

Every push to `master` is deployed. The LDAP servers are only reachable on the
ZeroTier network.

Logs are JSON on stdout. Traces and metrics are sent to SigNoz.

## Configuration

`overrides.properties` in the working directory, or environment variables, which
take precedence. The first two are required.

| Property | Environment variable |
|---|---|
| `users-api.hmac-key` | `USERS_API_HMAC_KEY` |
| `users-api.ldap-admin-password` | `USERS_API_LDAP_ADMIN_PASSWORD` |
| `users-api.enforce-auth` (default `true`) | `USERS_API_ENFORCE_AUTH` |
| `users-api.ldap-url` | `USERS_API_LDAP_URL` |
| `users-api.ldap-master-url` | `USERS_API_LDAP_MASTER_URL` |
| `users-api.ldap-ca-file` (default: the built-in `ca.crt`) | `USERS_API_LDAP_CA_FILE` |

The LDAP admin password can be located at
https://foreningenbs.no/confluence/x/PgYf

The HMAC key credential can be located at `/fbs/users-api-key` on athene.

## Authentication

Send the HMAC key as a bearer token:

```bash
curl \
  -H "Authorization: Bearer $(cat /fbs/users-api-key)" \
  https://foreningenbs.no/users-api/v2/groups \
  | jq .
```

Or sign the request with it, so that the key itself is never sent. See
`src/auth.rs`.

## Endpoints

`/v2/...` is the current API. The routes without `/v2` wrap the result in
`{"status": ..., "result": ...}`, and are still used by SimpleSAMLphp and
intern.
