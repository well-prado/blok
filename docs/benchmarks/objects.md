# Object storage: `blokctl objects` against MinIO and Garage (CLOUD-18)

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
| put 10 MiB | 688 MiB/s (677 to 700) | 611 MiB/s (602 to 619) | **89%** | 67 MiB/s |
| get 10 MiB | 3,634 MiB/s (3,502 to 3,739) | 2,531 MiB/s (2,492 to 2,552) | **70%** (68% to 71%) | 379 MiB/s |
| put 4 KiB | 2,055 obj/s (2,039 to 2,072) | 2,026 obj/s (1,984 to 2,091) | **99%** | 243 obj/s |
| get 4 KiB | 9,834 obj/s (9,657 to 9,981) | 12,245 obj/s (11,736 to 12,547) | **125%** | 708 obj/s |

## Reading

- **Uploads and small objects pass with room.** Commits that arrive together share one sync of the
  index, which is what carries small uploads.
- **Large downloads are at the bar, not above it**: 69.6% before rounding, and one of the three runs
  was under 70%. The cost is the SHA-256 of every block on every read, which ADR 0049 asks for: about
  1.5 GiB/s per core on this machine, so 2.5 GiB/s of downloads keeps more than one and a half of the
  four cores hashing. MinIO checks its reads with HighwayHash, several times faster. Reading more or
  fewer blocks ahead (1, 2, 3 or 6) changes nothing. A second, faster checksum per block just for
  reads would lift it; that is a change to ADR 0049, not made here.
- These are loopback numbers. Behind a 10 Gbit/s network (1,200 MiB/s) neither server is the limit.
- Three replicas cost more: every byte is written three times, and an upload waits for the second
  copy. That case is not in the table.
