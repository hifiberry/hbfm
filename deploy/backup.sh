#!/bin/sh
# Dump the database to ${BACKUP_DIR:-/var/backups/hbfm}/hbfm-YYYYmmdd-HHMM.dump
# and delete dumps older than 30 days (43200 minutes). Exits non-zero on any failure.
set -eu
# Dumps hold all user data: readable by the owner only.
umask 077
cd "$(dirname "$0")"

# Read one KEY=value line from hbfm.env without sourcing the file.
env_value() {
    sed -n "s/^$1=//p" hbfm.env | tail -n 1
}
POSTGRES_USER=$(env_value POSTGRES_USER)
POSTGRES_DB=$(env_value POSTGRES_DB)
: "${POSTGRES_USER:?POSTGRES_USER missing in hbfm.env}"
: "${POSTGRES_DB:?POSTGRES_DB missing in hbfm.env}"

BACKUP_DIR=${BACKUP_DIR:-/var/backups/hbfm}
mkdir -p "$BACKUP_DIR"
out="$BACKUP_DIR/hbfm-$(date +%Y%m%d-%H%M).dump"
part="$out.part"
trap 'rm -f "$part"' EXIT

docker compose exec -T db pg_dump -U "$POSTGRES_USER" -Fc "$POSTGRES_DB" > "$part"
[ -s "$part" ] || { echo "backup is empty" >&2; exit 1; }
mv "$part" "$out"
find "$BACKUP_DIR" -name 'hbfm-*.dump' -mmin +43200 -delete
echo "wrote $out"
