#!/usr/bin/env bash
# Bring up a local Postgres with pgvector, run the migration, load the sample
# datasets, and print the URL to export.
#
#   ./scripts/dev_db.sh            # start and seed
#   ./scripts/dev_db.sh --reset    # drop everything and start over
#   ./scripts/dev_db.sh --stop
set -euo pipefail

NAME=quarry-pg
PORT=${QUARRY_PG_PORT:-55432}
IMAGE=pgvector/pgvector:pg17
URL="postgres://quarry:quarry@localhost:${PORT}/quarry"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

case "${1:-}" in
  --stop)
    docker rm -f "$NAME" >/dev/null 2>&1 || true
    echo "stopped $NAME"
    exit 0
    ;;
  --reset)
    docker rm -f "$NAME" >/dev/null 2>&1 || true
    ;;
esac

if ! docker inspect "$NAME" >/dev/null 2>&1; then
  echo "starting $IMAGE on :$PORT"
  docker run -d --name "$NAME" \
    -e POSTGRES_USER=quarry -e POSTGRES_PASSWORD=quarry -e POSTGRES_DB=quarry \
    -p "${PORT}:5432" "$IMAGE" >/dev/null
elif [ "$(docker inspect -f '{{.State.Running}}' "$NAME")" != "true" ]; then
  docker start "$NAME" >/dev/null
fi

printf "waiting for postgres"
for _ in $(seq 1 60); do
  if docker exec "$NAME" pg_isready -U quarry -q 2>/dev/null; then echo " ready"; break; fi
  printf "."
  sleep 1
done

echo "applying migrations"
for m in "$ROOT"/migrations/*.sql; do
  docker exec -i "$NAME" psql -U quarry -d quarry -v ON_ERROR_STOP=1 -q < "$m"
done

echo "loading sample datasets"
for d in "$ROOT"/evals/datasets/*/seed.sql; do
  name=$(basename "$(dirname "$d")")
  printf "  %s" "$name"
  docker exec -i "$NAME" psql -U quarry -d quarry -v ON_ERROR_STOP=1 -q < "$d" 2>&1 \
    | grep -v '^NOTICE' || true
  echo " ok"
done

# Row estimates are what the schema prompt shows; without ANALYZE they read as
# unknown on a freshly loaded database.
docker exec "$NAME" psql -U quarry -d quarry -q -c "ANALYZE;" >/dev/null

cat <<MSG

Ready. Point the app and the tests at it:

  export DATABASE_URL=$URL
  export QUARRY_TEST_DATABASE_URL=$URL

MSG
