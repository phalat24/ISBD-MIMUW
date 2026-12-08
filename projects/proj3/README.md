# ISBD database server

REST server for interface v1 (`pit/client/openapi1`): tables, `COPY` from CSV
and `SELECT *`.

## Build

```bash
make
make test
make docker    # image isbd-mimuw-db:latest
```

## Run

```bash
docker run --rm -p 8080:8080 \
    -v isbd-data:/var/lib/isbd \
    -v "$PWD/../../pit/tables:/data/tables:ro" \
    isbd-mimuw-db:latest
```

CSV files for `COPY` are mounted under `/data`; `sourceFilepath` is a path
inside the container. The database lives in `/var/lib/isbd`; without the named
volume it is lost when the container is removed.

Without Docker: `ISBD_DATA_DIR=./data ISBD_PORT=8080 target/release/isbd-server`.
`ISBD_COMPACTION_FACTOR` (default 4, `0` disables) sets how many segments of
similar size are merged into one.

## Public interface tests

```bash
make run    # empty database, 10 MB memory limit
make pit    # in another terminal
```

## Data directory

```
metastore.json           tables, schemas, committed segments
tables/<table-id>/       .isbd segments (file format from project 2)
results/<query-id>.isbd  SELECT results, cleared on start
```

## How it works

* Metastore: every change is written to a temp file, fsynced and renamed.
* `COPY` writes a new segment and adds it to the metastore only when complete.
* `SELECT` reads a snapshot of the segment list and stores the result on disk,
  from where it is streamed as JSON. Keeping results in memory would help
  little, since they are sent over a network API anyway.
* `DELETE` hides the table at once. File removal is controlled by a per-table
  `RwLock`: queries hold it for reading, and a background task takes it for
  writing before deleting the files, so running queries finish first.
* A background thread merges small segments.

Errors such as an unknown table or a bad CSV make the query `FAILED`, with
details at `/error/{queryId}`. `destinationColumns` must name every table column
once, in CSV order; extra trailing CSV columns are ignored.
