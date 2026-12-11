# Ubicloud source map, for designing BLOK Cloud

Clone: `blok-forge/.blok/clones/ubicloud`, shallow commit `6a59cd4`. Paths are relative to the clone root; every claim cites `path:line`.
Ubicloud is **AGPL-3.0** (`LICENSE:1-2`). This report describes ideas only; no code is copied.

## 1. Identity

- **License:** AGPL-3.0 (`LICENSE:1`); only the Ruby SDK is MIT (`sdk/ruby/MIT-LICENSE`).
- **Languages:** Ruby (2,070 `.rb`), ERB views (264), one Go file for the thin CLI (`cli/ubi.go:21-62`). Rust parts are release binaries from other Ubicloud repos: ubiblk (`rhizome/host/lib/vhost_block_backend.rb:55`), host-ebpf (`rhizome/host/lib/ndp_proxy_setup.rb:8-21`), inference-router (`prog/ai/inference_router_replica_nexus.rb:74-81`).
- **Size by top folder** (files / lines of rb, erb, yml, sh, js, go):

| folder | files | lines | role |
|---|---|---|---|
| prog/ | 171 | 28.9k | state machines (Progs) |
| rhizome/ | 244 | 22.1k | code shipped to hosts and service VMs |
| model/ | 156 | 15.1k | Sequel models |
| views/ | 264 | 14.3k | web console |
| lib/ | 85 | 13.2k | SSH, metrics, authz, billing |
| migrate/ | 586 | 11.4k | migrations, 2023-01 to 2026-12 |
| openapi/ | 4 | 6.3k | `openapi.yml` (6,236 lines) |
| kubernetes/ | 28 | 5.8k | ubi-csi driver (Ruby) |
| routes/ | 37 | 4.8k | Roda route tree |
| cli-commands/ | 147 | 2.9k | server-side CLI commands |
| scheduling/ | 2 | 1.6k | dispatcher and allocator |
| spec/ | 1048 | 143.8k | tests (about 3x the code) |

- **Processes:** `web` (puma), `respirate` (run as `bin/restarter bin/respirate`) and `monitor` (`Procfile:1-3`); the image runs `foreman start` (`Dockerfile:56`).
  - `bin/restarter` respawns its child after a random 1–10 s sleep and exits for good after 3600 s so the platform recycles it (`bin/restarter:4,21,46-55`).
  - Respirate reads its partition from `DYNO` (Heroku/foreman) or `K8S_POD_INDEX` (`bin/respirate:7-12`): the control plane runs on a PaaS or Kubernetes, not on Ubicloud hosts.
  - Other bins: `e2e`, `pry` (audited console, `bin/pry:73-94`), `ubi`, `production_check`.
- **Control-plane dependencies:** Postgres is the only stateful store (`config.rb:50`).
  - Gems: roda, puma, rodauth, sequel, net-ssh, committee, acme-client, stripe, octokit, pagerduty, AWS and GCP SDKs (`Gemfile:24-75`).
  - SaaS: GitHub/Google OAuth (`config.rb:72-75`), SMTP (`:84-93`), Hetzner Robot and Leaseweb (`:116-121`), Cloudflare Turnstile and R2 (`:126-128,269-272`), GitHub App (`:141-146`), PagerDuty (`:217`), ZeroSSL ACME (`:326-329`), Stripe (`:348`).
- **Host-side software:**
  - Compute and network: Cloud Hypervisor (`rhizome/host/lib/cloud_hypervisor.rb:14`), ubiblk or SPDK (`rhizome/host/lib/spdk_setup.rb:55`), a dnsmasq fork (`prog/install_dnsmasq.rb:20-35`), nftables, kernel xfrm, Knot DNS (`prog/dns_zone/setup_dns_server_vm.rb:111-113`).
  - Services: MinIO (`rhizome/minio/lib/minio_setup.rb:7`), VictoriaMetrics (`rhizome/victoria_metrics/lib/victoria_metrics_setup.rb:10`), Parseable (`rhizome/parseable/lib/parseable_setup.rb:23`), Grafana with nginx and certbot (`rhizome/host/bin/setup-grafana:19-24`), otelcol-contrib (`rhizome/postgres/lib/otel_log_config.rb:16`), wal-g (`rhizome/postgres/bin/take-backup:15`), kubeadm, vLLM.

## 2. Control-plane engine (the part to reimplement as BLOK durable workflows)

### 2.1 Tables
- **`strand`** (`model/strand.rb:417-437`): `id`, `parent_id` (FK), `schedule`, `lease`, `prog`, `label`, `stack jsonb` (default `[{}]`), `exitval jsonb`, `retval jsonb`, `try int`. Scan index: `(schedule, id, lease) WHERE exitval IS NULL`.
- **`semaphore`**: `id`, `strand_id`, `name` (`model/semaphore.rb:61-70`).
- **A resource's strand id is the resource's own id:** `Strand.create(...) { it.id = vm.id }` (`prog/vm/nexus.rb:191,224`); the subject is decoded from that id (`model/strand.rb:31-35`).
  - So a model signals its strand with no lookup: `vm.incr_destroy` inserts `semaphore(strand_id = vm.id)` (`lib/semaphore_methods.rb:6,13-15,29-31`).
  - Root progs named `*Nexus` do not archive their strand on destroy (`model/strand.rb:412-414`).

### 2.2 How a Prog is written
- `class Prog::X < Prog::Base` (example `prog/setup_hugepages.rb:3-6`). `subject_is :vm` adds a memoized accessor and imports the model's semaphores (`prog/base.rb:54-66`). `label def start ... end` registers the label and generates `hop_start` (`:102-115`).
- **A label must end by throwing a flow-control value** via `catch(:prog_return)` (`prog/base.rb:198-200`); falling off the end raises "did not provide flow control" (`model/strand.rb:360-361`). The verbs:
  - `hop_<label>` / `dynamic_hop`: change label, schedule now (`prog/base.rb:497-503`); a hop without nap may run again at once in the same lease (`:274-276`). `nap_hop(n, label)`: hop then sleep (`:505-507`).
  - `nap(seconds = 30)` stays on the label (`:206-208`); `hibernate` naps 1000 years (`:202-204`); `nap 0` re-runs at once (`:291-293`).
  - `push(prog, frame, label)` / `hop_push`: subroutine call in the same strand; prepends a frame whose `"link"` is `[caller_prog, return_label]` (`:323-339`).
  - `pop(string | hash)`: with a link, return to the caller with `retval` (`:222-236`); without one, `Exit` sets `exitval` (`:237-247`).
  - `bud(prog, frame, label)`: create a concurrent child strand (`parent_id`) (`:341-349`).
  - `reap(hop, reaper:, nap:, fallthrough:)` (`:371-474`): destroys exited children recursively and calls `reaper` for each (`:381-395`); hops once none are active (`:398-404`). Otherwise it "donates": runs each active child inline with `child.run`, then naps until the earliest child schedule, clamped to 0.1–120 s (`:413-454`). Fallback nap is 120 s unless the last child already woke the parent (`:456-471`). Example: `HostNexus#wait_prep` reaps `Learn*` children and writes their results (`prog/vm/host_nexus.rb:133-165`).
  - `frame_reader` / `frame_accessor`: state lives in `stack[0]` (`prog/base.rb:24-42,315-317`), the only durable memory besides domain tables.
  - `register_deadline(target_label, seconds, message:, page:)` (`:513-540`): if `target_label` is not reached in time, the next run opens a `Deadline` Page (`model/strand.rb:250-281`); reaching it resolves the page (`:237-248`). Naps are cut short to wake at the deadline (`:303-311`).
- **Semaphores:** `semaphore :x` defines `incr_x`, `decr_x`, `x_set?` and `when_x_set? { }` (`prog/base.rb:68-92`).
  - `Semaphore.incr` inserts the row **and** wakes the strand in one CTE, setting `schedule = least(schedule, clock_timestamp()) - 1µs` (`model/semaphore.rb:16-37`, `model/strand.rb:103-114`). A signal is a flag plus a wake-up; repeated incr adds rows.
  - `SemSnap` snapshots at the start of the run (`lib/sem_snap.rb:4-13`). `decr` deletes only the snapshot's row ids, deferred to commit, so an incr that arrives mid-run survives (`:40-47,58-63`). A prog's own incr does not wake itself (`:49-56`).
  - Semaphore ids embed the current timestamp, so "set at" is free (`model/semaphore.rb:39-41`, `ubid.rb:134-138`).
- **Destroy convention:** `:destroy` implies `:destroying` (`prog/base.rb:70`). Every run, `before_run` checks: destroy set and destroying not set means `before_destroy` (e.g. finalize billing), then `hop_destroy`, which sets `destroying` (`:105-109,170-196`). Multi-frame stacks pop first (`:187-194`).
- **Typical resource loop:** `wait` checks a list of `when_*_set?`, hops to a handler, otherwise naps 6 h (`prog/vm/metal/nexus.rb:303-353`).
- **Waiting on another strand:** put `waiting_strand_id` in the frame; the finisher calls `wakeup_waiting_strand`, optionally with a semaphore (`model/strand.rb:189-203`, `prog/base.rb:484-494`).

### 2.3 Transactions
- **Default:** each label runs in `DB.transaction(savepoint: true)`, with the semaphore snapshot applied at the end (`prog/base.rb:117-129`). DB writes and the hop/nap/exit row update commit atomically.
- **Opt-out per label:** `transaction_around_run?` returns false for labels doing long I/O, e.g. a runner's `wait` (`prog/github/github_runner_nexus.rb:431-436`). The label then returns a closure via `start_transaction { ... }`, run in a short transaction with the flow control (`prog/base.rb:130-151,158-168`).
- **SSH side effects are not transactional.** A label can re-run after a crash or exception, so it must be idempotent; host commands get this from daemonizer check/run/clean (§3).

### 2.4 Leasing, scheduling, retry, crash recovery
- **Scan (main thread):** `WHERE lease < now AND exitval IS NULL AND schedule < now AND id <> ANY(in_process)`, ordered by `schedule`, limited to the queue size, `FOR NO KEY UPDATE SKIP LOCKED` (`scheduling/dispatcher.rb:215-249`). It only proposes candidates into a `SizedQueue`, which gives backpressure (`:66-72,582-595`).
- **Take lease (worker thread):** one `UPDATE ... RETURNING *` that doubles as the reload (`model/strand.rb:116-127,133-143`). It sets:
  - `lease = now + 120 s` (`LEASE_EXPIRATION`, `:14`) and `try = try + 1`;
  - **`schedule = now + min(2^min(try, 20), 600) * random()` seconds.** This is the retry policy: if the label raises, the transaction rolls back and this backed-off schedule stays.
  - Guard: row lock with SKIP LOCKED, `exitval IS NULL`, `lease < now`.
- **Run loop:** `Strand#run` repeats while flow control allows (hop without nap, `nap 0`), for up to `STRAND_RUNTIME` = 30 s (`model/strand.rb:384-400`, `scheduling/dispatcher.rb:10,538`).
- **Nap** is a compare-and-set: `schedule = clock_timestamp() + n` only if `schedule` still holds its lease-time value. A concurrent wake wrote a strictly smaller value, so the wake wins. `try` resets to 0 (`model/strand.rb:314-323`).
- **Hop** updates label, stack and schedule, and resets `try` (`:324-337`).
- **Exit:** a child keeps its row until the parent reaps it (`:347-352`); the last sibling to exit wakes the parent, guarded on "no unfinished siblings" (`:159-183`); a root strand deletes itself and its semaphores (`:353-359`).
- **Release:** `lease = now - 1000 years`, only if `lease` still equals the value taken; otherwise `InternalError "lease violated"` (`:129-131,153-157`).
- **Errors:** an exception rolls back, is logged with prog, label and try, and is wrapped in `RunError` (`:366-376`), which the dispatcher swallows (`scheduling/dispatcher.rb:539-541`). Retries are unbounded, jittered and capped at 10 min. There is no dead-letter queue; a stuck strand shows up only through deadline pages (§2.2) and Clog `exception terminates strand run` events.
- **Crash recovery:** a dead process leaves `lease = take + 120 s`. Afterwards any process re-takes the strand and re-runs **the same label from the top**, with the stack frame as state. The `lease_expired` metric counts these (`model/strand.rb:76-84`).
- **Apoptosis:** each worker thread has a watchdog thread; a run over `120 - 29 = 91 s` makes the process `Kernel.exit! 2` (`scheduling/dispatcher.rb:36,472-502`), so no live worker can hold an expired lease. SSH timeouts derive from the same deadline (`model/sshable.rb:81,110-116`).
- **DB disconnects** are retried after 1–2 s, outside the connection checkout (`scheduling/dispatcher.rb:194-204`).
- **Sizing and pacing:** 8 threads and queue ratio 4 by default (`config.rb:106-108`), clamped to the DB pool minus scan, repartition and metrics connections (`scheduling/dispatcher.rb:49-60`). Idle scans sleep 0.2–1 s, adapted to throughput (`:366-388`, `bin/respirate:77-82`). Wake-ups are polled, not LISTEN/NOTIFY.
- **Cron** is a singleton strand with a fixed UBID, inserted with `insert_conflict` at boot (`bin/respirate:25-43`), whose `wait` does `nap 10` forever (`prog/heartbeat.rb:18-29`).

### 2.5 Partitioning
- Up to 256 respirate processes (`bin/respirate:14-17`); partition k of N owns a range of the UUID's first 32 bits (`lib/repartitioner.rb:113-127`). Ranges balance because UBIDs put random bits where a timestamp would go, except for semaphores (`ubid.rb:134-145`).
- **Membership:** LISTEN/NOTIFY on channel `respirate` over a dedicated connection (`lib/repartitioner.rb:10,81-109`). The highest partition announces itself about every 5 s (`:72-76,146-157`); a peer silent about 11 s is dropped and N shrinks (`scheduling/dispatcher.rb:36,113-122`).
- **Degraded mode:** each process also scans other partitions' strands overdue by `2 × p95 delay + 5 s` (`scheduling/dispatcher.rb:230-237,434-452`, `bin/respirate:62-74`).
- **Correctness comes from lease plus SKIP LOCKED;** partitioning only cuts contention.

### 2.6 Entry points and audit
- **Web side:** routes open `DB.transaction` and either call `Prog::X.assemble` (rows plus strand, `helpers/vm.rb:156-157`) or increment a semaphore (`routes/project/location/vm.rb:40-47`). Web cannot SSH unless `ALLOW_WEB_SSH` is set (`lib/net_ssh.rb:14,83-86`).
- **Engine observability:** every hop, exit and exception is a Clog JSON line (`model/strand.rb:327,341,374`); per-label durations go to a Prometheus registry (`:329,380`); destroyed rows are archived to `DeletedRecord` without encrypted columns (`lib/resource_methods.rb:149-166`).

## 3. Host side

- **rhizome/** is Ruby that runs on the target machines (pinned for Ruby 3.0, `rhizome/Gemfile`), one folder per role: `common`, `host`, `postgres`, `minio`, `kubernetes`, `victoria_metrics`, `parseable`, `inference_endpoint`. `host/bin` holds ~40 scripts (`setup-vm`, `setup-vhost-block-backend`, `storage-key-tool`, `reboot-host`, ...).
- **Shipping:** `InstallRhizome` builds an in-memory tar of `common/` plus the role folder with a SHA-384 `hashes.json`, streams it through `tar xf -` over SSH, runs `bundle install` (host only) and `common/bin/validate`, then records folder, commit and digest in `RhizomeInstallation` (`prog/install_rhizome.rb:19-72`, `rhizome/common/bin/validate:11-20`).
- **SSH (agentless):**
  - `Sshable#cmd` runs a net-ssh channel; raises `SshError`, or `SshTimeout` with no exit status (`model/sshable.rb:102-196`). `cmd_json` parses output (`:98`); `write_file` is `sudo tee` on stdin (`:83-96`).
  - **Command safety:** commands must be frozen templates with `:placeholder`s, each shell-escaped by `Command.build`; interpolated strings raise `PotentialInsecurity` (`rhizome/common/lib/command.rb:28,70,76-80,112`, `lib/net_ssh.rb:103-106`).
  - Sessions are cached per thread, keyed by `[host, user]` (`model/sshable.rb:250-265`), and closed after each strand run (`scheduling/dispatcher.rb:567-576`).
  - Each session takes an `flock` on `/dev/shm/session-lock-respirate`, held by a background `sleep infinity`, so two respirate processes never drive one host (`model/sshable.rb:267-278`, `bin/respirate:45`).
- **daemonizer2:** long host jobs run as transient systemd units via `systemd-run --unit <name> --remain-after-exit` (`rhizome/common/bin/daemonizer2:82`).
  - `check` maps SubState to NotStarted/InProgress/Succeeded/Failed (`:12-22`); `clean` refuses while InProgress (`:32-45`).
  - Secrets arrive on stdin into a 0600 `/dev/shm` file the unit deletes on read (`:24-30,79`).
  - Wrappers: `d_check`, `d_run`, `d_clean`, `d_restart`, `d_stop`, `d_logs` (`model/sshable.rb:201-227`).
  - **The idempotent loop every prog uses:** Succeeded → clean and hop; NotStarted or Failed → run; InProgress → nap (`prog/vm/host_nexus.rb:411-432`).
- **Host bootstrap:** `BootstrapRhizome` generates an Ed25519 key (`prog/bootstrap_rhizome.rb:16`), creates a sudo user `rhizome` as root (`:49-58`), then pushes `InstallRhizome` and `SetupSshdConfig` (`:62,66`).
  - `Vm::HostNexus` labels in order (`prog/vm/host_nexus.rb`): `start` 51, `create_addresses` 58, `pull_server_info` 64, `install_host_os` 72, `setup_ssh_keys` 84, `bootstrap_rhizome` 101, `check_ip_reachability` 106, `prep` 110, `wait_prep` 133, `setup_veth_gro` 168, `setup_hugepages` 172, `setup_storage_backend` 176, `download_boot_images` 185, `prep_reboot`/`reboot` 200-229, `verify_spdk` 272, `verify_hugepages` 281, `start_slices` 318, `start_vms` 326, `configure_metrics` 366, `wait` 435.
  - `prep` buds `PrepHost` and `Learn{Network,Memory,Os,Cpu,Storage,Pci}` (111-125); `start_vms` flips `allocation_state` from `unprepared` to `accepting` (340-341).
- **learn_\* progs** parse command output and `pop` it; the parent's reaper writes the rows (`prog/vm/host_nexus.rb:134-162`). Sources: `lscpu -Jye` (`prog/learn_cpu.rb:13`), `dmidecode -t memory` (`prog/learn_memory.rb:25`), `/etc/os-release` (`prog/learn_os.rb:7-10`), `ip -j -6 addr` (`prog/learn_network.rb:20`), `df` (`prog/learn_storage.rb:14`), `lspci -vnmm` (`prog/learn_pci.rb:22-23`).
- **Bare metal:** Hetzner goes rescue mode → `installimage` under nohup → poll an exit-code file → reboot (`prog/hetzner/install_os.rb:11-60`); the Robot API covers reimage, rescue and hardware reset (`lib/hosting/provider_apis.rb:4-7`). `ProviderDispatcher` splits model code into Metal, AWS and GCP variants (`lib/provider_dispatcher.rb:4-32`).
- **Rollouts:**
  - `RolloutRhizome` (`prog/rollout_rhizome.rb:19-199`): one canary host each in FSN1 and WDC02; boots a test VM on each (`force_host_id`) and runs `apt install fio`; then the GitHub-runner hosts, holding 45 min unless an operator sets `github_runners_work`; then host by host with a `gap`, with a `pause` semaphore (`:4,79,166`).
  - `RolloutPatch` sets `patch` on up to `concurrency` hosts and fails on a missed deadline or an unexpected kernel (`prog/rollout_patch.rb:38-78`).
  - `RolloutSemaphore` rolls an allow-listed semaphore over ids, with `initial_gap` for the first 10% (`prog/rollout_semaphore.rb:7-15,58,96`).
  - `RolloutBootImage` stages by location and buds `DownloadBootImage` per host, with rollback (`prog/rollout_boot_image.rb:8-25,78-108`).

## 4. Compute

- `Vm::Nexus.assemble` creates rows and picks `Vm::Metal::Nexus`, `Vm::Aws::Nexus` or `Vm::Gcp::Nexus` by provider (`prog/vm/nexus.rb:165-224`).
- **Metal labels** (`prog/vm/metal/nexus.rb`): `start` 69 (allocator), `create_unix_user` 166 (one Linux user per VM, group `kvm`), `create_billing_record` 255, `prep` 191 (`d_run prep_<vm> setup-vm prep` with KEKs on stdin, 201-209), `wait_sshable` 224 (TCP 22), `wait` 303. Side labels: `restart`, `stopped`, `unavailable`, `rotate_storage_keys`, `update_firewall_rules`. Teardown: `destroy` 579 → `remove_vm_from_load_balancer` 650 → `destroy_slice` 662, returning capacity with SQL decrements (622-637).
- **On the host** (`VmSetup#prep`, `rhizome/host/lib/vm_setup.rb:52-72`): cloud-init `CIDATA` FAT image; network and storage in parallel; hugepages; GPU; systemd unit; `systemctl start`. Each VM gets a netns, its own dnsmasq unit and a cgroup `Slice=` (`:741-750`). The Cloud Hypervisor unit uses vhost-user disks and `--api-socket` (`:904-965`); binaries are SHA-256 pinned (`rhizome/host/lib/cloud_hypervisor.rb:14,65`).
- **Placement** (`scheduling/allocator.rb`):
  - One SQL query over `vm_host` with CTEs for storage, free IPv4, GPUs and VMs being created (`:209-240`). Filters: free hugepages and cores (`:269-276`), burstable slices (`:243-266`), activated boot image (`:279-294`), location, family, OS, `allocation_state`, exclusions, GPU isolation (`:296-340`). Diagnostics count matches after each filter (`:353-365`).
  - Score, lower is better (`:459-497`): distance from target utilization plus imbalance, +0.5 per VM provisioning, −1 premium, +5 unwanted GPU host, +10 per missed location or model preference, plus `score_offset`; jitter over the top N (`:152-156`).
  - Commit in a savepoint: re-lock the host `FOR NO KEY UPDATE SKIP LOCKED` (`:412-423`); increment `used_cores`/`used_hugepages_1g` in SQL (`:529-535`); pin CPUs with SKIP LOCKED (`:689-691`); assign IPv6/IPv4 (`:371-386`). Storage is best-fit with a 100 GiB reserve, with a weighted-random block backend (`:810,840-922`).
  - Failures: `HostsBusy` naps 1–3 s; `NoSpaceLeft` sets `waiting_for_capacity` and pages after 10 min, 60 min or 6 h by workload (`prog/vm/metal/nexus.rb:123-148`).
- **Cloud spill:** AWS creates IAM role, instance profile and NICs, then `run_instances` with cloud-config, and retries other AZs on `InsufficientInstanceCapacity` (`prog/vm/aws/nexus.rb:163-243`). GCP uses long-running operations (`prog/vm/gcp/nexus.rb:15,101,158`).

## 5. Networking

- **Public IPs:** an `Address` block (≤256 IPv4) expands into an `ipv4_address` pool (`model/address.rb:16-47`). A VM gets a random free IPv4 via `SKIP LOCKED` (`model/vm_host.rb:153-169`) and a random /79 from the host's /64, split into guest and infrastructure /80s (`model/vm_host.rb:103-150`, `rhizome/host/lib/vm_setup.rb:334-337`). An eBPF NDP proxy is used where needed (`prog/setup_ndp_proxy.rb:7-18`).
- **Data path:** per-VM netns, veth and tap; 1:1 NAT for public IPv4 inside the netns (`rhizome/host/lib/vm_setup.rb:304-322,460-471`). A host-wide nft table drops IPs no live VM owns (`rhizome/host/bin/setup-nftables.rb:24-41`).
- **Private subnets:**
  - ULA /64 plus RFC1918 IPv4 (`prog/vnet/subnet_nexus.rb:103`, `model/private_subnet.rb:19-23`).
  - Full mesh of kernel xfrm IPsec tunnels, one `IpsecTunnel` per directed NIC pair, AES-GCM, keys on stdin, no IKE daemon (`model/ipsec_tunnel.rb:16-23`, `prog/vnet/rekey_nic_tunnel.rb:145-151`).
  - Rekey every 24 h, run by the subnet strand in three phases (inbound, outbound, drop old) with a barrier on all NICs (`prog/vnet/metal/subnet_nexus.rb:47-164`).
- **Firewall:** `Firewall` 1–N `FirewallRule` (cidr, `int4range` ports), N–N subnets (`model/firewall.rb:6-10,75-76`). A change fans out as semaphores from subnet to VMs (`prog/vnet/metal/subnet_nexus.rb:42-44`). Each VM renders a full `inet fw_table` (drop policy plus set lookups) piped to `ip netns exec nft -f -` (`prog/vnet/metal/update_firewall_rules.rb:52-58,121-156`). Blocked DNS names are re-resolved hourly (`prog/resolve_globally_blocked_dnsnames.rb:8-25`).
- **Load balancer (L4, no proxy):** DNS A/AAAA records for every member's public IP (`prog/vnet/load_balancer_nexus.rb:170-205`). Each member's netns DNATs to one backend with `numgen inc` or `jhash` and SNATs over IPsec (`prog/vnet/update_load_balancer_node.rb:51-53,143-155`). Health checks are `curl`/`nc` from `bin/monitor` over SSH, with up/down thresholds (`model/load_balancer_vm_port.rb:45-78`).
- **TLS certs:**
  - `acme-client` (`prog/vnet/cert_nexus.rb:3`), ZeroSSL EAB by default (`config.rb:327-329`), EC P-256.
  - DNS-01 against the internal zone; validation is requested only after every DNS server has seen the TXT record (`prog/vnet/cert_nexus.rb:92-114`). Renew when no "fresh" cert remains (`model/cert.rb:21-27`).
  - VMs fetch certs from a metadata endpoint on a fixed ULA (`prog/vnet/cert_server.rb:38-45`, `rhizome/host/lib/vm_setup.rb:526`).
- **DNS:** Knot on VMs (`prog/dns_zone/setup_dns_server_vm.rb:111-113`). `DnsRecord` rows are tombstoned, not deleted (`model/dns_zone/dns_record.rb:18-25`). The zone strand pushes unseen records as a `knotc` transaction and marks them in `seen_dns_records_by_dns_servers` (`prog/dns_zone/dns_zone_nexus.rb:38-61`); Knot owns the serial (`model/dns_zone/dns_server.rb:64-66`).
- **Cloudflare** is used only to revoke R2 cache tokens and for E2E DNS delegation (`model/github/github_repository.rb:129,139`, `prog/test/dns_zone.rb:62-64`).

## 6. Storage

- **Block:** the current backend is "vhost-block", the ubiblk Rust daemon serving vhost-user to Cloud Hypervisor (`prog/storage/setup_vhost_block_backend.rb:19,43-51`, `rhizome/host/lib/vhost_block_backend.rb:55,63`). Legacy is SPDK with `bdev_ubi` (`prog/storage/setup_spdk.rb:29-61`). The allocator picks by weight (`scheduling/allocator.rb:840-870`).
- **Encryption:** a random AES-XTS DEK per volume (`rhizome/host/lib/storage_volume.rb:547-555`), wrapped by a per-volume AES-256-GCM KEK (`model/storage_key_encryption_key.rb:6-20`). The KEK is column-encrypted in Postgres, reaches the host only on stdin, and ubiblk reads it from a 0600 mkfifo (`rhizome/host/lib/kek_pipe.rb:13`). KEKs older than 700 days rotate through `back_up_key` → `rotate` → `retire_old_key` using a `key_encryption_key_2` slot (`config.rb:207`, `prog/storage/rotate_kek.rb:9-46`).
- **Detachable volumes and remote storage:** a remote stripe server over TLS-PSK lets a volume boot on another host while data catches up (`prog/storage/remote_storage_server/nexus.rb:5-148`). Machine images are archived to an S3-compatible store (`prog/machine_image/version_metal_nexus.rb:61,79`).
- **Object storage = MinIO on ordinary Ubicloud VMs:**
  - Layout cluster → pools → servers (`prog/minio/minio_cluster_nexus.rb:11-71`, `prog/minio/minio_server_nexus.rb:24-37`).
  - Its own root CAs (5 y and 10 y) with `root_cert_1`/`_2` rotation, or ACME certs (`prog/minio/minio_cluster_nexus.rb:29-34,126-157`).
  - XFS data disks, `MINIO_VOLUMES` with `{a...b}` expansion, parity `EC:min(drives*servers/2, 8)` (`prog/minio/setup_minio.rb:24-83`); home-grown SigV4 and admin client (`lib/minio/client.rb:10,44-106`).
  - Consumers: Postgres WAL-G with one bucket, user and policy per timeline (`model/postgres/metal/postgres_timeline.rb:9-79`), etcd backups (`model/kubernetes/kubernetes_etcd_backup.rb:40,52`), Parseable (`model/parseable_resource.rb:44`).
  - Production boot images and the GitHub Actions cache use Cloudflare R2 instead (`prog/download_boot_image.rb:31-32`, `model/github/github_repository.rb:89-99`).

## 7. Managed services (one pattern)

- **Shape:** a Resource model and its `ResourceNexus` strand own shared parts (subnet, firewall, certs, DNS, billing). N Server models each have a `ServerNexus` strand and a VM: `Vm::Nexus.assemble_with_sshable` → `BootstrapRhizome` for the role folder → `d_run` of rhizome scripts (`prog/postgres/postgres_resource_nexus.rb:59,140-162`, `prog/postgres/postgres_server_nexus.rb:42,80,116`). The resource's `wait` compares `target_*` columns with reality and buds a converge prog that adds servers before removing old ones (`prog/postgres/postgres_resource_nexus.rb:460-462`, `prog/postgres/converge_postgres_resource.rb:15-217`).
- **Postgres:**
  - HA modes NONE, ASYNC, SYNC (`model/postgres/postgres_resource.rb:895-899`); SYNC uses `ANY 1 (...)` (`model/postgres/postgres_server.rb:141-142`). The primary is a database fact (`is_representative`, `timeline_access = push`), not an election (`:295-301`).
  - Failover: the monitor's LSN pulse sets `checkup` → `available?` → unplanned failover (`model/postgres/postgres_server.rb:474-543`, `prog/postgres/postgres_server_nexus.rb:691-790`). Targets are ranked by LSN and slot readiness; ASYNC refuses lag over 80 MB (`model/postgres/postgres_server.rb:396-440`). Old-primary lockout via pg_stop, hba, routing or NIC removal (`prog/postgres/postgres_lockout.rb:15-48`); promotion with `pg_promote` (`prog/postgres/postgres_server_nexus.rb:956-1010`).
  - Backups: a timeline is one WAL-G lineage in one bucket; `archive_command` → `wal-g wal-push`; scheduled base backups; a page when one is missing (`model/postgres/postgres_timeline.rb:8-54`, `prog/postgres/postgres_timeline_nexus.rb:31-113`).
  - PITR: a new resource with `parent_id` and `restore_target`, then `backup-fetch` plus `recovery_target_time`, then a new timeline (`prog/postgres/postgres_resource_nexus.rb:62-82`, `model/postgres/postgres_server.rb:155-160,721-735`).
  - Major upgrade: `pg_upgrade --link` on a standby, then fail over (`prog/postgres/converge_postgres_resource.rb:93-171`).
- **Kubernetes:** cluster, nodepool and node strands; kubeadm init/join; `ubicni` CNI (`prog/kubernetes/provision_kubernetes_node.rb:160-307`). Upgrades replace nodes (new node → `kubeadm upgrade` → drain old, `prog/kubernetes/upgrade_kubernetes_node.rb:35-86`). Etcd backups go to MinIO, paging after 6 h without one (`prog/kubernetes/etcd_backup_nexus.rb:42-77`). The CSI driver is in `kubernetes/csi/`.
- **GitHub runners:** triggered by the `workflow_job` webhook (`helpers/webhook_github.rb:199-213`). A warm VM pool is picked with `SKIP LOCKED` (`model/vm_pool.rb:12-21`), spilling to AWS/GCP after 45 s (`prog/github/github_runner_nexus.rb:81-108,491-500`). Runners are ephemeral with a JIT config (`:811-916`); the cache uses a pool of pre-created buckets (`prog/github/maintain_repository_bucket_pool.rb:7-34`).
- **AI:** inference endpoints run vLLM on GPU VMs behind an LB plus the Rust inference-router (`prog/ai/inference_endpoint_nexus.rb:54-79`).

## 8. Observability

- **Metrics:**
  - On each VM a systemd timer runs `metrics-collector`, scraping local endpoints into `done/` files (`rhizome/common/bin/metrics-collector:30-88`). `bin/monitor` reads them over SSH, POSTs to VictoriaMetrics `/api/v1/import/prometheus` and deletes them (`lib/metrics_target_methods.rb:33-96`, `lib/victoria_metrics/client.rb:42`); collected types at `bin/monitor:69-76`.
  - Tenancy: Postgres metrics carry a `ubicloud_resource_id` label and are filtered per resource in the console (`model/postgres/postgres_server.rb:26-28,668`, `lib/metrics.rb:7-196`). Customers can add `remote_write` (`prog/postgres/postgres_server_nexus.rb:315-322`).
  - Control-plane metrics: an in-process Prometheus registry pushed every 15–30 s (`lib/control_plane_metrics.rb:27-110`, `lib/metrics_reporter.rb:47-70`).
- **Dashboards:** Grafana installed by script on one host behind nginx and certbot (`prog/setup_grafana.rb:21-42`, `rhizome/host/bin/setup-grafana:19-24`); no dashboard JSON in the repo.
- **Logs:** `Clog` writes stdout JSON and ships nothing (`lib/clog.rb:9-56`). Postgres logs go via otelcol-contrib over OTLP to a per-resource Parseable stream (7-day retention, ingestor role and user) (`rhizome/postgres/lib/otel_log_config.rb:105-112`, `model/postgres/postgres_resource.rb:879-889`), plus customer `log_destinations` (`model/postgres/postgres_server.rb:672-708`). Operator `pry` sessions are audited to OTLP and S3 Object-Lock, failing closed (`lib/s3_audit_batcher.rb:5-9`). No distributed tracing.
- **Paging:** `PageNexus.assemble` upserts by tag hash; a recurrence cancels a pending resolve and higher severity re-triggers (`prog/page_nexus.rb:7-50`). Suppressed if another page on the same root resource fired within 15 min (`model/page.rb:96-129`). Delivery: PagerDuty, incident.io, or log only (`model/page.rb:9-68`). Deadlines page automatically (§2.2).
- **Health monitor (`bin/monitor`):** partitioned with the same Repartitioner (`bin/monitor:18,96`), watching 8 resource types (`:53-62`) with a thread pool that rescans every 60 s (`lib/monitor_resource_type.rb:20-151`). Each check yields a pulse `{reading, reading_rpt, reading_chg}` (`lib/health_monitor_methods.rb:4-10`); "down" for >5 repeats and >30 s sets the `checkup` semaphore and the owning prog decides (`model/vm_host.rb:583-585`). `SshableUnreachable` pages after 5 min (`lib/monitorable_resource.rb:198-216`).
- **Watchdog strands:** `Heartbeat` pings a dead-man URL only when respirate and monitor are both in `pg_stat_activity` (`prog/heartbeat.rb:5-31`); `CheckRespirateDelay` pages when dispatch delay exceeds 20 s (`prog/check_respirate_delay.rb:6-28`); `CheckHostPacketLoss` queries VictoriaMetrics (`prog/check_host_packet_loss.rb:15-122`).

## 9. API, auth, tenancy, billing

- **Routing:** one Roda app routes by host: `api.`, `admin.`, `/runtime` (`clover.rb:173-184`). The tree uses `hash_branches`: `routes/project.rb` resolves `@project`, then `routes/project/location.rb`, then leaf files (`clover.rb:56,1099-1114,1247`, `routes/project.rb:101,176`). The admin app is separate, with **mandatory WebAuthn** and Autoforme CRUD (`clover_admin.rb:11,343-381`).
- **Auth:**
  - Web: Rodauth with argon2, OTP, WebAuthn, recovery codes, lockout, active sessions, audit logging, and OmniAuth for GitHub, Google and vendored OIDC (`clover.rb:397-402,617-626`). Locked email domains force a given OIDC provider (`clover.rb:528-533`); customers register providers from a discovery URL (`model/oidc_provider.rb:17-20`).
  - API: `pat-<ubid>-<key>` tokens compared timing-safe (`rodauth/features/personal_access_token.rb:15-26`); the key is column-encrypted, not hashed, and can be shown again (`model/api_key.rb:8,64-67`).
  - VMs call `/runtime` with an HS256 JWT signed by a shared secret (`model/vm.rb:135-136`, `clover.rb:1145-1155`).
- **OpenAPI:** `committee` validates requests (strict) and responses against `openapi/openapi.yml` (`clover.rb:29-31,1224-1259`); `bin/check-needed-openapi-paths` fails on any operation tests never hit (`bin/check-needed-openapi-paths:16-38`).
- **CLI:** the Go client POSTs argv to `/cli` with a PAT (`cli/ubi.go:21-62`). The server parses it with Rodish from `cli-commands/` and executes in-process through the Ruby SDK's Rack adapter against the same API (`lib/ubi_cli.rb:43,65,494-495`, `sdk/ruby/lib/ubicloud/adapter/rack.rb:22-36`). The client may exec only whitelisted ssh, scp, sftp, psql, pg_dump (`cli/ubi.go:115-116`).
- **Tenancy and access control:**
  - Account N–N Project; the default policy is an "Admin" subject tag with a wildcard ACE (`model/account.rb:49-66`). An ACE is `(project, subject, action, object)`, NULL = any (`model/access_control_entry.rb:16-52`). Tags expand through recursive CTEs with cycle detection, and the object's project must match (`lib/authorization.rb:53-198`).
  - Fetches go through `@project.<x>_dataset` plus `dataset_authorize` (`routes/project/location/vm.rb:21-22`, `helpers/vm.rb:36`); account and PAT must both allow the action (`helpers/general.rb:276-284`).
  - In tests, every route must call `authorize` and every non-GET must call `audit_log` (`clover.rb:1262-1293`).
- **UBID:** 26-character base32 with a 2-character type prefix, stored as a UUIDv8 (`ubid.rb:10-26`).
- **Billing:** `BillingRecord.span` is a `tstzrange`, open while `upper` is NULL and finalized to `now()` (`model/billing_record.rb:9,52-54,76`). Progs open records in a label and close them in `before_destroy` (`prog/vm/metal/nexus.rb:64-65,255-300`). Rates are per-product YAML (`lib/billing_rate.rb:13-14`); `InvoiceGenerator` applies discounts and credits (`lib/invoice_generator.rb:114-170`); payment is Stripe (`lib/stripe_client.rb:4-11`). Usage alerts can set `cutoff_at`, blocking new spending (`model/usage_alert.rb:12-14`, `helpers/general.rb:244-255`). The audit log is append-only and partitioned by `at` (`helpers/general.rb:161-186`, `migrate/20250506_audit_log.rb:5`).

## 10. Secrets and keys

- **Column encryption:** Sequel's `column_encryption` plugin with a single key id 0 (`model.rb:20-27`). The key comes from `CLOVER_COLUMN_ENCRYPTION_KEY`, mandatory and removed from ENV after reading (`config.rb:55`), optionally KMS-wrapped and decrypted at boot by AWS or GCP KMS (`lib/kms_key_decryptor.rb:4-15`). Columns opt in through `encrypted_columns:` (`lib/resource_methods.rb:39-53`): SSH keys, PATs, NIC IPsec keys, cert keys, Postgres passwords, kubeconfig, cloud credentials, init scripts. **No re-keying path was found.**
- **SSH keys:** Ed25519 with two slots, `raw_private_key_1/2`, both tried at login (`model/sshable.rb:15,67-70`). `RotateSshKey`: new key into slot 2 → both public keys into `authorized_keys2` → log in with the new key and move it over `authorized_keys` → copy slot 2 into slot 1 with a one-row UPDATE → test (`prog/rotate_ssh_key.rb:7-54`). Host keys are TOFU in a column (`model/sshable.rb:240-242,312-339`); new ones are accepted only via OpenSSH `hostkeys-prove` (`:379-434`, `prog/check_for_new_host_keys.rb:6-7`).
- **Secrets to hosts** go only on stdin, never argv, into a 0600 `/dev/shm` file or a fifo deleted on read (`rhizome/common/bin/daemonizer2:24-30`, `rhizome/host/lib/kek_pipe.rb:13`).
- **Config:** every setting is `mandatory`, `optional` or `override` with a type caster; `clear: true` scrubs secrets from ENV (`lib/casting_config_helpers.rb:9-88`).

## 11. Tests

- **Isolation:** each example runs in `DB.transaction(rollback: :always, auto_savepoint: true)` (`spec/spec_helper.rb:76-87`); leaked threads and monkey-patches to Object fail the suite (`:54-58,89-96`).
- **Prog specs:** the subject is built from a real `Strand`; SSH is mocked at `sshable._cmd`, which exists only in tests (`lib/net_ssh.rb:89`). Custom matchers `hop("label", nap:)`, `nap(n)` and `exit(val)` catch `:prog_return` (`spec/spec_helper.rb:191-294`, used at `spec/prog/vm/metal/nexus_spec.rb:483-484`).
- **Coverage:** **100% line and 100% branch, per file** (`spec/coverage_helper.rb:17-23`); rhizome has its own run (`Rakefile:217-218`).
- **E2E:** the E2E tests are Progs (`Prog::Test::*`, `prog/test/base.rb:3-4`). `bin/e2e` assembles them against real Hetzner, AWS or GCP and polls the strands (`bin/e2e:11-38,268`). CI runs them every 2 hours with `foreman start -m all=1,respirate=2` (`.github/workflows/e2e.yml:8-22,275`).
- **CI linters:** openapi, xss, cmd_exec, and a migration down/up check (`.github/workflows/ci.yml:42-72`).

## 12. Takeaways for BLOK Cloud

**Engine mapping (applies to all ten items).**
- Strand row (id = resource id) → BLOK durable workflow instance. Label → step. Hop/nap → durable transition. `bud`/`reap` → child workflows plus join. Semaphore → durable signal that also wakes the workflow.
- **Take:** the single `TAKE_LEASE` UPDATE (lease, `try`, pre-written backoff schedule); the nap compare-and-set on `schedule`; wake by `least(schedule, now) - 1µs`; last child wakes parent; apoptosis below the lease time; deadlines that page; per-label transactions with a deferred-write closure for long I/O; id-range partitions over random ids with lease plus SKIP LOCKED for correctness.
- **Avoid:** unbounded retries with no max attempts or dead-letter; up to 1 s polling latency (use LISTEN/NOTIFY or an in-process wake); re-running a whole label after a crash with no record of which side effects already ran (BLOK can journal step outputs); Ruby-only progs.

1. **TLS and host routing (replacing Caddy).**
   - *Ubicloud:* no L7 edge for customer traffic. LB is DNS round-robin plus per-VM nftables DNAT (`prog/vnet/load_balancer_nexus.rb:170-205`, `prog/vnet/update_load_balancer_node.rb:51-53`). Certs come from acme-client with DNS-01 against its own Knot zone (`prog/vnet/cert_nexus.rb:92-114`) and VMs pull them from a metadata endpoint. TLS is terminated only by the inference-router (`prog/ai/inference_router_replica_nexus.rb:298-300`) and by nginx/certbot for Grafana.
   - *Take:* a cert is a resource with its own strand and a "fresh" window (`model/cert.rb:21-27`); keys in encrypted columns; validate only after every authoritative DNS server has the TXT record.
   - *Avoid:* DNS-only LB (slow drain, no L7 health); ZeroSSL EAB coupling; certbot side installs.
   - *For BLOK:* a Rust edge (rustls plus an ACME client) with an SNI/host table in Postgres; HTTP-01 or TLS-ALPN-01 for custom domains, DNS-01 for wildcards.
2. **Control plane deploying BLOK apps on rented Linux hosts.**
   - *Ubicloud:* `HostNexus` bootstrap chain, agentless SSH, `daemonizer2` (`systemd-run` plus check/run/clean), hash-validated code push, SQL allocator scoring, canary-then-gap rollouts with pause.
   - *Take:* all of that, plus the frozen-template command builder, the per-host session flock, and capacity counters updated in the placement transaction.
   - *Avoid:* Ruby and `bundle install` on hosts; prefer one static BLOK agent binary, or SSH plus a static helper.
   - *Outside software:* Hetzner Robot, Leaseweb, installimage, Cloud Hypervisor. App deploys need only systemd units or containers, no hypervisor at first.
3. **Queues.** *Ubicloud:* no queue product; the strand table is its queue (§2.4). *Take:* SKIP LOCKED scan, lease as visibility timeout, jittered exponential backoff, partitions by random id; this maps directly onto a Postgres-backed `@blok/queue`. *Add what it lacks:* max attempts, a dead-letter table, push wake-ups.
4. **Metrics, dashboards, alerting.**
   - *Ubicloud:* SSH-pull of scrape files, push to VictoriaMetrics with a per-tenant resource label; ad-hoc Grafana; tag-deduplicated pages to PagerDuty or incident.io.
   - *Take:* the Page model (tag dedup, root-resource suppression, snooze, auto-resolve from progs), workflow deadlines as SLO pages, and pulse aggregation that sets `checkup` so the owning workflow decides.
   - *Avoid (outside software to replace):* VictoriaMetrics, Prometheus, node/postgres exporters, Grafana via nginx/certbot, PagerDuty and incident.io as the only sinks; also unversioned dashboards.
5. **Logs and traces.**
   - *Ubicloud:* control plane is stdout JSON only; Postgres logs flow otelcol-contrib → Parseable on MinIO; no tracing.
   - *Take:* per-tenant stream with retention and a per-resource ingestor credential; OTLP as the wire format; customer log destinations; fail-closed Object-Lock audit of operator shells.
   - *Avoid (outside software to replace):* Parseable and otelcol-contrib. Add the trace propagation Ubicloud never built.
6. **S3 object storage.**
   - *Ubicloud:* MinIO cluster/pool/server progs on ordinary VMs, its own CA with two-slot root rotation, EC parity, a home-grown SigV4 client, one bucket plus user plus policy per consumer; R2 for boot images and CI cache.
   - *Take:* object storage composed on top of compute; per-consumer credentials issued by the control plane.
   - *Avoid (outside software to replace):* MinIO and R2.
7. **Streams.** Ubicloud has none (Parseable "streams" are log streams). Closest prior art: time-partitioned append-only Postgres tables (`migrate/20250506_audit_log.rb:5`, `lib/daily_partition_methods.rb:5-22`) and LISTEN/NOTIFY, used only for membership. BLOK designs this from scratch.
8. **KV.** Ubicloud has none; semaphore rows (flag plus wake) are its only KV-like primitive. BLOK designs this from scratch, on Postgres first.
9. **OIDC provider.**
   - *Ubicloud:* an OIDC *client* only (customer SSO and locked domains, `clover.rb:528-626`). Workload identity is a symmetric HS256 JWT (`model/vm.rb:135-136`); no issuer, JWKS or discovery endpoint.
   - *Take:* the Rodauth feature checklist (OTP, WebAuthn, recovery codes, lockout, active sessions, auth audit log); WebAuthn required for admin; both account and token must authorize.
   - *Avoid:* shared-secret workload tokens. BLOK should issue asymmetric tokens with JWKS and discovery so apps can federate.
10. **Secrets.**
    - *Ubicloud:* column encryption under a KMS-wrappable master key; secrets reach hosts only on stdin into `/dev/shm` or a fifo; two-slot rotation for SSH keys, KEKs and the MinIO root CA; host keys TOFU plus `hostkeys-prove`.
    - *Take:* all of those patterns, plus `clear: true` env scrubbing.
    - *Avoid:* a single master key with no re-encryption job; reversible PAT storage (hash tokens, look up by id prefix).
    - *Gap:* no customer app-secret product to copy, only `VmInitScript` (`model/vm_init_script.rb:6`).

**Outside software Ubicloud depends on that BLOK Cloud would replace or avoid:** VictoriaMetrics, Grafana, Parseable, otelcol-contrib (observability); MinIO, Cloudflare R2, Knot DNS (storage and DNS); ZeroSSL (certificates); PagerDuty and incident.io (paging); Hetzner Robot and Leaseweb APIs (bare metal); Ruby on every host and a dnsmasq fork (hosts).
