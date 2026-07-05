# api-hmps (Rust rewrite)

A from-scratch Rust port of the Laravel `php/api-hmps` REST API (HMPS TRPL).
No web framework — a hand-rolled threaded HTTP/1.1 server on top of the raw
`mysql` driver, matching the existing project style (custom logging macros,
`fix-rpath.sh` runner).

## Run / build

```bash
make run      # dev build + run (cargo run)
make build    # optimized, fully static release binary (musl)
make strip    # static build, symbols stripped (smaller)
make help     # list all targets
```

`make build` produces a self-contained, statically linked binary at
`target/x86_64-unknown-linux-musl/release/api-hmps` (no glibc/rpath needed — copy
and run it anywhere). Plain `cargo run` also works for development.

Server listens on `http://127.0.0.1:5000` and every route is served under the
base path **`/api/v1`** (e.g. `GET /api/v1/posts`).

## Configuration (`.env`)

All settings are read at startup from a `.env` file in the project root (copy
`.env.example`). Process environment variables override `.env`; anything unset
falls back to a built-in default (see `src/config.rs`).

| Key | Default | Purpose |
|-----|---------|---------|
| `DB_HOST` / `DB_PORT` / `DB_DATABASE` / `DB_USERNAME` / `DB_PASSWORD` | `127.0.0.1` / `3306` / `db_hmpstrpl` / `root` / — | Assembled into the `mysql://` URL |
| `DATABASE_URL` | *(assembled)* | Full connection URL (overrides the `DB_*` parts) |
| `BIND_ADDR` | `127.0.0.1:5000` | HTTP listen address |
| `API_BASE` | `/api/v1` | Route prefix |
| `API_USER_AUTHOR` / `API_KAMPUS_USER` | `Hylmi` / `Polmed` | Required admin header values |
| `DEFAULT_USER_ID` / `DEFAULT_CATEGORY_ID` | `1` / `1` | Fallback ids |
| `PER_PAGE` | `10` | Pagination size |
| `STORAGE_DIR` | `storage/app/public` | Upload directory |

## Verbose logging

Every request is logged to **stdout** only (ANSI-colored) — no log file is
written, so nothing accumulates on disk. Each request records: the request line,
all headers (bearer tokens redacted), body fields (passwords redacted), file
uploads, every SQL statement executed, and the response status + timing.
Redirect stdout yourself (`cargo run > out.log`) if you want a persisted trace.

## Auth

- Public endpoints need no auth.
- Admin endpoints require headers `X-User-Author: Hylmi` and
  `X-Kampus-User: Polmed`.
- `POST /api/v1/auth/login` / `register` return a Sanctum-style
  `{id}|{token}`; passwords use bcrypt (compatible with Laravel `Hash`).

## Layout

| Path | Responsibility |
|------|----------------|
| `src/config.rs` | Constants (DB URL, headers, paths) |
| `src/utils/debugger.rs` | Logging macros (stdout + file) |
| `src/database/mysql.rs` | Pool + query helpers + `Value`→JSON |
| `src/server/http.rs` | Request parser (JSON / form / multipart) + Response |
| `src/server/router.rs` | Route table, path params, header middleware |
| `src/server/net.rs` | TCP accept loop, per-connection threads |
| `src/support.rs` | slugs, uuids, uploads, bcrypt, tokens, pagination |
| `src/handlers/*` | One module per resource group |

## Notes on schema fidelity

The live MySQL schema is the source of truth. A few PHP model fields have no
matching column and are accepted but not persisted (documented inline):
`hmpstrpl_members.{nim,phone,email,address,bio}`, `posts_categories.description`,
`contacts.phone`. `tags.description` is `NOT NULL` with no default, so tag
creation stores an empty string.
