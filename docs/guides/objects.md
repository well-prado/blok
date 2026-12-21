# BLOK's object storage: an S3 server in `blokctl`

`blokctl objects` stores files behind the S3 API (CLOUD-18, ADR 0049 in the BLOK Cloud
repository). Any S3 client works with it: `@blok/storage`, boto3, the AWS SDKs, Bun's `S3Client`.
Every byte it answers was checked against its hash (BLAKE3) first, and an upload is acknowledged only
once it is on disk.

It runs on Linux and macOS. Use it where you own the machine and its disk. On a cloud with an
object store of its own, that one costs less to run.

## Start one

```bash guide-test
blokctl objects buckets add uploads --data store
blokctl objects keys add --data store --bucket uploads --label shop --json > key.json
blokctl objects serve --data store --listen 127.0.0.1:3000 &
until curl -fs http://127.0.0.1:3000/-/health; do sleep 0.2; done
```

Any S3 client can use it now; curl signs requests too:

```bash guide-test
KEY="$(jq -r '.accessKeyId + ":" + .secretAccessKey' key.json)"
s3() { curl -fsS --aws-sigv4 "aws:amz:us-east-1:s3" --user "$KEY" "$@"; }
echo "hello" > hello.txt
s3 -T hello.txt http://127.0.0.1:3000/uploads/hello.txt
s3 http://127.0.0.1:3000/uploads/hello.txt | grep -q hello
```

`keys add` prints the access key and its secret (as text without `--json`). Without `--bucket` a key
reaches every bucket and may create and delete them; `--read-only` refuses writes. A key removed
with `keys rm` stops working within 10 seconds on a running store.

In production, `--data` is a folder on a disk that stays, such as `/var/lib/blok-objects`. Keep
`<data>/root.key` safe, or give it as `BLOK_OBJECTS_ROOT_KEY` (32 characters or more). Every
secret is derived from it and none is stored, so losing it means issuing new keys. No object is
lost with it.

Put HTTPS in front: `blokctl edge` with a route to the store's address, and `--domain
s3.example.com` if clients use `<bucket>.s3.example.com`. `/-/health` answers 200 without a key.

### From an app

```sh
blokctl add block @blok/storage --db s3
blokctl connection add s3 --name storage --field endpoint=http://127.0.0.1:9000 \
  --field bucket=uploads --field region=us-east-1 \
  --field accessKeyId=<key> --field secretAccessKey=<secret>
```

Browsers may use presigned URLs from any origin; `--cors-origin https://app.example.com` narrows it.

## What it speaks

| Area | Supported |
| --- | --- |
| Objects | `PutObject`, `GetObject` (with `Range` and conditions), `HeadObject`, `DeleteObject`, `DeleteObjects`, `CopyObject`, `If-None-Match: *` on a write |
| Multipart | create, `UploadPart`, `ListParts`, complete, abort; an upload left open is dropped after 7 days |
| Buckets | create, head, delete (when empty), list, `GetBucketLocation`, `ListObjectsV2` and `ListObjects` |
| Signing | Signature Version 4 in headers and presigned URLs, signed and unsigned chunked bodies |
| Checksums | `Content-MD5`, `x-amz-content-sha256` and the `x-amz-checksum-*` a client sends; a mismatch refuses the upload |

Versioning, ACLs, tagging, lifecycle rules, object lock, server-side encryption, `UploadPartCopy`
and `ListMultipartUploads` are not there. A request that asks for one gets `501 NotImplemented`,
never a success that did something else.

## Where the bytes are

An object's bytes are a blob: blocks of 1 MiB, each with its BLAKE3 hash, in a file named after its
content. Buckets, keys and object metadata are the index, in `<data>/index.sqlite` or in
Postgres (`--db postgres://..`, or `BLOK_OBJECTS_DB` for a URL with a password).

A write goes to a temporary file, is synced, renamed into place and the folder synced, and only
then does the index point to it. A crash at any moment leaves the old object or the new one.

### More than one copy

```sh
# on each storage host
BLOK_OBJECTS_REPLICA_TOKEN=... blokctl objects replica --data /srv/blobs --listen 10.0.0.2:9002

# on the host that serves S3
BLOK_OBJECTS_REPLICA_TOKEN=... BLOK_OBJECTS_DB=postgres://... blokctl objects serve \
  --data /var/lib/blok-objects \
  --replica zone1/a=/srv/blobs --replica zone2/b=http://10.0.0.2:9002 --replica zone3/c=http://10.0.0.3:9002
```

- Each blob gets 3 copies (`--copies`), in different zones when there are enough, and an upload is
  acknowledged once 2 of them are on disk. With one replica down, writes and reads go on.
- A read that finds a missing or damaged copy continues from another one, and the bad copy is
  made again.
- **The replica protocol is plain HTTP with a bearer token.** Keep it on a private network, such
  as the WireGuard mesh of BLOK Cloud hosts.
- Give the index a Postgres that is backed up. The blobs without it are bytes with no names.
- Run one `serve` per store.

### What runs by itself

| Job | When |
| --- | --- |
| Repair of missing or damaged copies | every 5 seconds, when there are any |
| Scrub: every copy of every blob read and checked | once a week, spread out, continuing after a restart |
| Deletion of blobs nothing refers to | every hour, once unused for 24 hours (`--keep-unused-hours`) |

`--admin 127.0.0.1:9001` serves `/-/metrics` (Prometheus) and `/-/status` with no password: a
private address only. Alert on `blok_objects_unreadable_blobs_total`, a blob with no whole copy
left, and watch `blok_objects_corrupt_copies_total`, which says a disk is going.

## Backup

```bash guide-test
blokctl objects backup --data store --out backup
blokctl objects restore --data store-2 --from backup | grep "1 objects"
```

A backup may be taken while the store serves. It is a folder: every blob, checked while it is
copied, and the index as `index.ndjson`. Run into the same folder again, it copies only new blobs.
The root key is **not** in it, so keep that apart. `restore` fills an empty store, and refuses one
that already holds something. Pass the same `--db` and `--replica` options as `serve`.

## How it is tested

- `scripts/s3-parity.sh`: the same cases, then boto3, `@blok/storage` and Bun's client, on a MinIO
  fork and on BLOK.
- `crates/blok-cli/tests/objects_kill.rs`: `kill -9` during uploads, then every object that can be
  read is whole.
- `crates/blok-cli/tests/objects_s3.rs`: damaged and missing copies, a replica down, backup and
  restore, on SQLite and Postgres.
- [`docs/benchmarks/objects.md`](../benchmarks/objects.md): speed against MinIO and Garage.
