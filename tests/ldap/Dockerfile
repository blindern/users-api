FROM alpine:3.25@sha256:deacde40308b959536d03736c06b3d40e090189155a25fe244ec5c606cf9dc2e

RUN apk add --no-cache openldap openldap-back-mdb openssl

# Match production: groups may be empty, and posixGroup is added to groupOfNames.
RUN set -eux; \
    cd /etc/openldap/schema; \
    sed -i "/NAME 'groupOfNames'/,/^$/ { s/MUST ( member \\$ cn )/MUST cn/; s/MAY ( /MAY ( member $ / }" core.schema; \
    sed -i "/NAME 'posixGroup'/,/^$/ s/STRUCTURAL/AUXILIARY/" nis.schema

RUN set -eux; \
    mkdir /certs; \
    cd /certs; \
    openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=Test CA" -keyout ca.key -out ca.crt; \
    openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=localhost" \
      -addext "subjectAltName=DNS:localhost" -addext "basicConstraints=critical,CA:FALSE" \
      -CA ca.crt -CAkey ca.key -keyout ldap.key -out ldap.crt

COPY slapd.conf samba.schema seed.ldif /etc/openldap/
RUN mkdir -p /run/openldap /data && slapadd -f /etc/openldap/slapd.conf -l /etc/openldap/seed.ldif

EXPOSE 389
CMD ["slapd", "-d", "0", "-f", "/etc/openldap/slapd.conf", "-h", "ldap:///"]
