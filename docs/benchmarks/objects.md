# Object storage: `blokctl objects` against MinIO and Garage (CLOUD-18, CLOUD-216)

ADR 0021 and ADR 0049 (BLOK Cloud repository) set the bar for BLOK's object storage: **at least 70%
of MinIO's throughput, in MB/s and in operations per second**, on the same disk, with Garage measured
beside it. The feature side is `scripts/s3-parity.sh`; this page is about speed only.

## How it runs

```sh
cargo build --release -p blok-cli
scripts/bench/objects_bench.sh minio     # about a minute each, one server at a time
scripts/bench/objects_bench.sh blok
scripts/bench/objects_bench.sh garage
scripts/bench/objects_bench.sh table     # the table; exits 1 when a case is under the bar
```

- **Load:** [minio/warp](https://github.com/minio/warp), closed loop, 8 s per case: 10 MiB objects
  with 8 clients, 4 KiB objects with 32. The client runs on the same machine.
- **Same promise:** one copy, on one disk, synced before the upload is acknowledged. BLOK keeps its
  index in SQLite with `synchronous=FULL`, Garage has `metadata_fsync` and `data_fsync` on, and MinIO
  runs as it comes.
- **Versions:** MinIO is its community fork `pgsty/silo` RELEASE.2026-09-16 (minio/minio is no longer
  published), Garage v2.1.0.

## Results, 2026-12-21

A 4-vCPU cloud container (Xeon 2.10 GHz). MinIO and BLOK took turns, three runs each; the numbers are
the mean and, in brackets, the lowest and highest run. Garage ran once.

| Case | MinIO | BLOK | BLOK / MinIO | Garage |
|---|---|---|---|---|
| put 10 MiB | 706 MiB/s (696 to 714) | 619 MiB/s (615 to 625) | **88%** | 67 MiB/s |
| get 10 MiB | 3,504 MiB/s (3,458 to 3,551) | 3,751 MiB/s (3,602 to 3,966) | **107%** (103% to 112%) | 379 MiB/s |
| put 4 KiB | 1,920 obj/s (1,832 to 2,045) | 1,887 obj/s (1,814 to 1,930) | **98%** (89% to 105%) | 243 obj/s |
| get 4 KiB | 9,423 obj/s (8,943 to 9,744) | 11,982 obj/s (11,574 to 12,348) | **127%** | 708 obj/s |

Garage's numbers are from an earlier run of the same day on the same machine.

## Reading

- **Uploads and small objects pass with room.** Commits that arrive together share one sync of the
  index, which is what carries small uploads.
- **Large downloads were at the bar until the block hash changed.** With SHA-256 per block they
  stood at 70% of MinIO's (2,531 MiB/s): one core hashes about 1.5 GiB/s of it here, and every block
  is checked on every read. BLAKE3 is as strong and hashes about 6 GiB/s per core, which took them to
  107% (CLOUD-216). SHA-256 is still computed where S3 asks for it, when a client sends one.
- These are loopback numbers. Behind a 10 Gbit/s network (1,200 MiB/s) neither server is the limit.
- Three replicas cost more: every byte is written three times, and an upload waits for the second
  copy. That case is not in the table.
