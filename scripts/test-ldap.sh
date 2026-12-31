#!/bin/sh
# Starts fresh LDAP servers for the tests: a master on port 3389, and a replica
# on port 3390 that never receives changes, as the worst case of a slow one.
set -eu

cd "$(dirname "$0")/.."
docker build -q -t users-api-test-ldap tests/ldap
docker rm -f users-api-test-ldap-master users-api-test-ldap-replica >/dev/null 2>&1 || :
docker run -d --name users-api-test-ldap-master -p 127.0.0.1:3389:389 users-api-test-ldap
docker run -d --name users-api-test-ldap-replica -p 127.0.0.1:3390:389 users-api-test-ldap
mkdir -p target
docker cp users-api-test-ldap-master:/certs/ca.crt target/test-ldap-ca.crt
