# Querk

Reads Postgres `EXPLAIN` plans and points at the step that costs the time. Works offline, in one small binary.

```
$ querk plan slow.txt
209 ms total. Parallel Hash Join is 45% of it.
...
High  The join reads all 6.0 million rows of order_items to match 2,844
Reading and probing them takes 72% of the time. With an index on order_id,
Postgres can look up just the matching rows.
    CREATE INDEX CONCURRENTLY idx_order_items_order_id
      ON order_items (order_id);
    -- undo
    DROP INDEX CONCURRENTLY idx_order_items_order_id;
```

That output is real. With that index and the second one it suggests, the query went from 209 ms to 26 ms. The data, both plans and the steps to repeat it are at [querk.io/sample](https://querk.io/sample/).

## Install

```sh
curl -fsSL https://querk.io/install.sh | sh
```

Linux and macOS, x86-64 and arm64. The script checks the download against a SHA-256 written into the script itself, and puts `querk` in `~/.local/bin`. To build it yourself: `cargo install --path crates/cli`.

## Use it

| Command | What it does | Needs an account |
|---|---|---|
| `querk plan [FILE]` | Reads a plan, text or JSON, from a file or standard input | No |
| `querk diff OLD NEW` | Compares two plans for the same query | No |
| `querk check [PATH...]` | Runs `EXPLAIN` on every `.sql` file and compares with the saved plan | No |
| `querk mcp` | Serves the same tools to an editor over MCP | No |
| `querk review [FILE]` | Gets a written review from querk.io | API key |
| `querk push NAME [FILE]` | Adds a plan to a saved query and checks it for drift | API key |

Exit codes: 0 fine, 1 a plan got worse, 2 something went wrong.

## In a pull request

```yaml
- uses: querk-io/querk@v0.1.0
  with:
    paths: queries
    database-url: ${{ env.DATABASE_URL }}
```

It explains every query under `queries/`, compares each with the plan saved in the repository, comments on the pull request and fails the check when a plan gets more than 1.5 times slower or dearer. A complete workflow is in [examples/pull-request.yml](examples/pull-request.yml). Run `querk check --update` to save new baselines.

An empty database gives useless plans. Load sample data, or production statistics with `pg_dump --statistics-only` (Postgres 18 and up).

## In your editor

```sh
claude mcp add querk -- querk mcp
```

Any MCP client works: the command is `querk`, the argument is `mcp`. `read_plan` and `diff_plans` run on your machine. `review_query` sends the query to querk.io and needs an API key.

## What leaves your machine

`plan`, `diff`, `mcp` with its two local tools, and `check` without `--push` make no network calls except to your own database. `review` and `push` send the text you give them to querk.io. `check` runs `EXPLAIN` through `psql`; with `--analyze` it runs each query in a read-only transaction that is rolled back. Anyone who can open a pull request can then make it run a `SELECT`, so point it at a throwaway database, or a user that can only read the tables your queries need.

## Tested on

| Server | Version | Checks passed |
|---|---|---|
| Postgres 11 | 11.22 | 35 of 35 |
| Postgres 12 | 12.22 | 35 of 35 |
| Postgres 13 | 13.23 | 35 of 35 |
| Postgres 14 | 14.25 | 35 of 35 |
| Postgres 15 | 15.20 | 35 of 35 |
| Postgres 16 | 16.16 | 35 of 35 |
| Postgres 17 | 17.12 | 35 of 35 |
| Postgres 18 | 18.7 | 35 of 35 |
| Postgres 19 | 19.0 | 35 of 35 |
| Supabase image | 17.12 | 35 of 35 |
| TimescaleDB 2.32 | 17.12 | 36 of 36 |
| Citus 15.0 | 18.7 | 36 of 36 |
| AlloyDB Omni 16.14 | 16.14 | 35 of 35 |

Run on 2026-12-17.

The suite is in [compat/](compat/): each server runs the same queries, the reader must parse every plan, and where a rule suggests an index the suite creates it and checks that the query got faster. Hosted RDS, Aurora, Neon, Heroku and Supabase cloud have not been tested. They print standard `EXPLAIN` output, so they should work; if one doesn't, send the plan to support@querk.io.

## Limits

It reads one plan at a time, up to 4 MB. It sees only what is in the plan, so it can't know your write load or which indexes you already have. Try an index on a staging copy first.

## Licence

MIT. Made by Medina Digital LLC.
