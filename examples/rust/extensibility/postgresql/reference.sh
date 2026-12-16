#!/bin/sh
# Unified Query Algebra
# Copyright (c) 2023-2026 Cognica, Inc.
set -eu

# Run as an unprivileged user with PostgreSQL 18.4 server headers installed.
export PATH="$(pg_config --bindir):$PATH"
cd "$(dirname "$0")"
work=$(mktemp -d)
export PGHOST="$work" PGDATA="$work/data" PGTZ=UTC
cleanup() {
    if test -f "$PGDATA/postmaster.pid"; then
        pg_ctl -s -m fast -w stop
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
cc -std=c17 -D_GNU_SOURCE -Werror -Wall -fPIC -shared -I"$(pg_config --includedir-server)" rational.c -o "$work/rational.so"
initdb -D "$PGDATA" --no-locale --encoding=UTF8 -A trust >/dev/null
cat >> "$PGDATA/postgresql.conf" <<EOF
listen_addresses = ''
unix_socket_directories = '$work'
dynamic_library_path = '$work:\$libdir'
extension_control_path = '$PWD:\$system'
EOF
pg_ctl -s -w -l "$work/server.log" start || { cat "$work/server.log" >&2; exit 1; }
psql -XqAt -d postgres -f reference.sql
