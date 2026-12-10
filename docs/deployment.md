# Deployment

One image: the API, the agent and the web bundle in a single process on a
single port. An on-premise install should not need a reverse proxy, a second
container and a CORS policy to show a login page.

## Docker Compose

```bash
cp config.example.yaml config.yaml
```

```bash
QUARRY_JWT_SECRET=$(openssl rand -hex 32) QUARRY_ENCRYPTION_KEY=$(openssl rand -base64 32) docker compose up -d
```

Both variables are declared `:?` in `compose.yaml`, so a missing one stops the
stack with a message rather than starting it with a well-known key.

The model is deliberately not in the compose file. Quarry talks to whatever
OpenAI- or Anthropic-compatible endpoint `config.yaml` names; bundling one
would make the image enormous and the choice ours.

Reaching a model on the host from inside the container:

```yaml
base_url: http://host.docker.internal:11435/v1
```

## Kubernetes

```bash
kubectl create secret generic quarry \
  --from-literal=database-url='postgres://quarry:...@postgres/quarry' \
  --from-literal=jwt-secret="$(openssl rand -hex 32)" \
  --from-literal=encryption-key="$(openssl rand -base64 32)"
```

```bash
helm install quarry ./deploy/helm -f my-values.yaml
```

The chart takes no credentials in values — a values file ends up in a git
repository, and those three are the keys to the kingdom.

### Things in the chart that are decisions, not boilerplate

**Liveness and readiness differ on purpose.** Liveness asks whether the
process is up; readiness asks whether the database is reachable. A database
blip should take the pod out of the Service, not restart it: a restart does
not fix someone else's database and it loses in-flight answers.

**`terminationGracePeriodSeconds: 60`.** A streamed answer is in flight for up
to 40 seconds. The default 30 would cut a user off mid-sentence on every
deploy.

**Ingress annotations are not decoration.** With the default 60-second proxy
read timeout a local model's answer is truncated, and with proxy buffering on,
a streamed answer arrives all at once at the end — which is the same as not
streaming.

**`readOnlyRootFilesystem: true`** with an `emptyDir` at `/tmp`, because
DuckDB spills there for a query larger than memory. A process holding database
credentials should not be able to write to its own binary.

**One replica by default.** Quarry is stateless and scales fine, but each
replica holds its own connector pool to *your* database. Raise the replica
count and that database's connection limit together.

## Postgres

Needs PostgreSQL 17 with pgvector. Migrations run at start-up.

This is Quarry's own database — runs, approvals, users, the schema index. It
is not the database being analysed, and it should not be the same one.

## Reverse proxy

If you put one in front, SSE needs:

```nginx
proxy_buffering off;
proxy_read_timeout 600s;
proxy_set_header Connection '';
proxy_http_version 1.1;
```

Without the first line a streamed answer arrives in one lump at the end.
Without the second a local model's answer is cut off. Both show up as "it
works locally but not through the proxy".

## Backups

`pg_dump` the Quarry database. It holds the run history, the approvals, the
schema annotations and the feedback — the schema index can be rebuilt but the
rest cannot.

Keep `QUARRY_ENCRYPTION_KEY` with the backup plan, somewhere the backup is
not: source credentials in the dump are ciphertext, and a dump without the key
restores to a Quarry whose sources cannot connect.
