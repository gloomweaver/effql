#!/usr/bin/env bash
# Creates a throwaway CA and a server certificate for "localhost" in $1,
# for the TLS integration tests (EFFQL_TEST_TLS_*).
set -euo pipefail
dir="${1:?usage: make-test-certs.sh <dir>}"
mkdir -p "$dir"
cd "$dir"
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=effql test CA" \
  -keyout ca.key -out ca.crt 2>/dev/null
openssl req -newkey rsa:2048 -nodes -subj "/CN=localhost" \
  -keyout server.key -out server.csr 2>/dev/null
printf "subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n" > ext.cnf
openssl x509 -req -in server.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 2 \
  -extfile ext.cnf -out server.crt 2>/dev/null
# A second CA the server does not use, to check that verification fails.
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=other CA" \
  -keyout other-ca.key -out other-ca.crt 2>/dev/null
chmod 600 server.key
rm -f server.csr ext.cnf ca.srl
