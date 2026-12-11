# Map of Oxide omicron (commit b43d213) for BLOK Cloud

Clone: `/Users/wellingtonprado/Projects/blok-forge/.blok/clones/omicron`. Paths are relative to it. Line counts come from `wc -l` over `*.rs` at this commit (marked "measured"). omicron is MPL-2.0: this report cites code and does not copy it.

## 1. Identity

- **License:** MPL-2.0 (`LICENSE:1`). Every file carries the MPL header (`nexus/src/app/sagas/mod.rs:1-3`). Key outside crates: `steno` 0.5 and `dropshot` 0.18 are Apache-2.0, `progenitor` 0.16 is MPL-2.0, and `oso` 0.27 is Apache-2.0 with its last release in Jan 2024 (all from crates.io; versions pinned at `Cargo.toml:907,554,802,763`).
- **Size:** about 1.02M lines of Rust across 205 workspace members (`Cargo.toml:2`, measured). By top folder (measured): nexus 622k (61%), sled-agent 114k, dev-tools 58k, oximeter 55k, wicketd 17k, trust-quorum 15k, wicket 15k, illumos-utils 14k, common 9k, clickhouse-admin 7k, gateway 6.5k, bootstore 5.9k, installinator 5.2k, support-bundle-collection 4.5k, dns-server 4.4k, internal-dns 3.4k, cockroach-admin 2.6k. Also: `schema/crdb/dbinit.sql` is 10,686 lines at schema version 337 (`nexus/db-model/src/schema_versions.rs:19`), and there are 83 Nexus external OpenAPI files plus 46 sled-agent ones in `openapi/`.
- **Model:** Nexus makes every system-wide decision and is the only component that talks to CockroachDB. Nexus instances coordinate only through the DB (`docs/control-plane-architecture.adoc:183-187`). A change follows four steps: validate, write to CRDB (where it is serialized), then propagate (`:189-194`). Services run in illumos zones, talk HTTP/OpenAPI through Dropshot, and find each other through DNS (`:175-179`).
- **Zones** (`ZoneKind`, `sled-agent/types/versions/src/initial/inventory.rs:679-692`):

| Zone | Purpose | Cite |
|---|---|---|
| Nexus | external and internal API, console, sagas, background tasks; stateless | `docs/control-plane-architecture.adoc:123,139-142` |
| CockroachDb | replicated SQL, source of truth | `:124,144-147` |
| Clickhouse / ClickhouseKeeper / ClickhouseServer | metric storage (single node or replicated) | `:125,149-152` |
| Oximeter | metric collector writing to ClickHouse | `:126` |
| ExternalDns / InternalDns | authoritative DNS for users and for service discovery (internal DNS is capped at 5) | `:127-128,159-167` |
| BoundaryNtp / InternalNtp | time sync; boundary NTP talks to customer NTP | `:73,78` |
| Crucible / CruciblePantry | block-storage downstairs (one per disk) and the pantry for volume operations | `docs/reconfigurator-ops-guide.adoc:91,98,283` |

  Outside zones: one **sled-agent** per sled, a **switch zone** (Dendrite, MGS, wicket/wicketd) on each Scrimlet (`docs/control-plane-architecture.adoc:73-78`), and one **Propolis** VMM process per running VM (`nexus/src/app/sagas/instance_update/mod.rs:14-15`). The admin sidecars (clickhouse-admin, cockroach-admin, ntp-admin) are listed in `dev-tools/ls-apis/api-manifest.toml:194-235`.
- **External dependencies:** CockroachDB pinned to `v22.1.22-68-ge9150bd549` (`tools/cockroachdb_version:1`) and ClickHouse `v23.8.7.24` (`tools/clickhouse_version:1`). Oxide's own Crucible and Propolis repos are pulled by git rev (`Cargo.toml:528-532,809-812`), and Dendrite, Maghemite and OPTE are pinned under `tools/`. The real system runs only on illumos/Helios; the simulated one runs on Linux and macOS (`README.adoc:32-42`).

## 2. Saga engine (the part BLOK reimplements as durable workflows with undo)

**Declaring a saga**
- A saga type implements `NexusSaga`, which has a `NAME`, serde `Params`, `register_actions` and `make_saga_dag(params, DagBuilder)`. `prepare()` serializes the params into a `SagaDag` (`nexus/src/app/sagas/mod.rs:84-108`).
- The `declare_saga_actions!` macro defines `NODE -> "output" { + action - undo }`, with the undo optional (`mod.rs:249-299,308-328`). Each action is named `"<saga>.<node>"` (`mod.rs:237-247`). All 33 saga types register into one global `ACTION_REGISTRY` (`mod.rs:152-208`).
- Building a DAG:
  - Sequential nodes use `builder.append(...)`. Parallel nodes use `append_parallel` (3 uses, for example `nexus/src/app/sagas/instance_start.rs:215`).
  - `Node::constant` and `Node::subsaga` compose sagas (`mod.rs:506-535`, `project_create.rs:58-78`).
  - Actions read params with `saga_params::<P>()` and earlier outputs with `lookup::<T>("output")` (`project_create.rs:104,129-130`).
- **Authn travels with the saga:** params carry `authn::saga::Serialized`, and each action rebuilds an `OpContext` from it (`project_create.rs:22-27`, `nexus/src/context.rs:441-449`).
- **Errors:** an action fails with `ActionError` through `saga_action_failed(Error)` (`nexus/types/src/saga.rs:10-20`). That failure triggers the unwind.
- **Starting a saga:** API handlers call `saga_execute`, which starts the saga and waits (`nexus/src/app/instance.rs:847`). Background tasks call `saga_start` or `saga_run` (`background/tasks/region_replacement.rs:57`, `instance_updater.rs:182`). The lifecycle is `SagaDag -> RunnableSaga -> RunningSaga -> StoppedSaga` (`nexus/src/app/saga.rs:11-31`).

**Persistence (the SEC store)**
- Each Nexus runs one steno SEC whose `sec_id` is the Nexus zone id. It is backed by `CockroachDbSecStore` (`nexus/src/app/mod.rs:392-405`).
- Steno decides what to persist and when; Nexus stores it (`background/tasks/saga_recovery.rs:48-56`).
- Two tables (`schema/crdb/dbinit.sql:3048-3172`):
  - `saga` holds `id`, `creator`, `name`, the whole `saga_dag` JSONB (params included), `saga_state` (running, unwinding, done, abandoned), `current_sec`, `adopt_generation`, `adopt_time`, and abandon metadata enforced by CHECK constraints.
  - `saga_node_event` holds `(saga_id, node_id, event_type)` as the primary key, plus `data` JSONB and `creator`. The event types are started, succeeded, failed, undo_started, undo_finished and undo_failed (`:3146-3152`, `test_helpers.rs:904`).
  - The partial index `lookup_saga_by_sec (current_sec, id) WHERE saga_state != 'done'` supports recovery (`:3133-3135`).
- **Idempotent writes:**
  - An event insert uses `ON CONFLICT (saga_id,node_id,event_type) DO NOTHING`, so a retry after a lost ack is harmless (`nexus/db-queries/src/db/datastore/saga.rs:125-153`).
  - A state update is conditional on `current_sec = me` and fails with a conflict if ownership changed (`saga.rs:155-213`).
  - Both store calls **retry forever**, because a saga cannot go on until its progress is durable (`nexus/db-queries/src/db/sec_store.rs:60-111,114-171`).
- **Gaps:** event inserts are *not* fenced by owner (`saga.rs:131-132`, TODO), and the adopt generation is not checked on update (`sec_store.rs:86-88`, TODO).
- **Crash windows:** in `saga_prepare`, the saga id is first sent to the recovery task over a channel, then created in steno, and only then started (`saga.rs:236-309`). A crash after creation but before start means recovery will run the saga later (`saga.rs:220-235,346-349`).

**Guarantees and undo** (`background/tasks/saga_recovery.rs:14-30`)
- Each action runs at least once. Once B, which depends on A, has started, A never runs again.
- When any action fails, the saga unwinds by running the undo of every action that *completed*.
- A saga ends in one of three states: succeeded, failed after a clean unwind, or **stuck** (an undo failed). Stuck surfaces as an error chain naming the failed undo node (`saga.rs:418-436,454-482`).
- **Undo runs only for completed nodes.** For a step that may leave a partial external effect, omicron puts a no-op node *before* it whose undo does the cleanup (`instance_start.rs:134-151`).
- Some actions need no undo because a later undo covers them (`instance_create.rs:125-129`).

**Idempotency rules for action authors**
- Anything nondeterministic goes in its own node or into the DAG as a constant. `common.uuid_generate` is a node with a no-op undo (`mod.rs:148-151`). `instance_create` pre-generates `instance_id` as a constant node (`instance_create.rs:179-188`).
- "Already exists" counts as success (`instance_create.rs:696-704`), and "already gone" counts as success in an undo (`instance_create.rs:1322-1328`). Use one node per item; when the item count varies, add up to a static maximum and let the extra nodes do nothing (`instance_create.rs:230-238`).
- Actions retry transient errors without limit, guarded by a "gone check" so they stop if the sled or zpool is expunged (`instance_start.rs:893-905`, `mod.rs:537-572`, `docs/control-plane-architecture.adoc:199`).

**Recovery after a Nexus crash**
- `saga_recovery` is a background task that runs at startup, periodically, and on demand (`saga_recovery.rs:68-79`, `background/init.rs:942`).
- Each pass (`saga_recovery.rs:241-320`):
  1. List unfinished sagas where `current_sec = me` (`datastore/saga.rs:217-240`).
  2. *Then* drain the channel of sagas started in this process. This order closes the race window (`saga_recovery.rs:268-287`).
  3. Plan (`nexus/saga-recovery/src/lib.rs:12-39`): recover, ignore, forget, or "ambiguous, decide next pass".
  4. For each saga to recover: load the full event log, call `sec.saga_resume(id, ctx, stored_dag, registry, events)`, then call `saga_start` (`saga_recovery.rs:493-550`).
- **The stored DAG is matched to code by action name** (`saga_recovery.rs:513-521`). Action names are therefore a compatibility contract.
- A permanent recovery failure marks the saga `abandoned/unrecoverable`; a transient one retries on the next pass (`saga_recovery.rs:322-405`).
- The planning half of recovery lives in its own crate as a plan/execute pair, so it can be tested without a DB (`nexus/saga-recovery/src/lib.rs:73-83`).

**Assignment between Nexus instances**
- The creator owns the saga. There is no lease-based failover.
- A saga moves only when its Nexus is **expunged** in the blueprint. The blueprint executor then reassigns that Nexus's unfinished sagas to itself (`current_sec`, plus `adopt_generation + 1`) and activates recovery (`nexus/reconfigurator/execution/src/sagas.rs:15-83`, `datastore/saga.rs:430-475`).
- This is only safe when the old owner is truly dead (`datastore/saga.rs:436-440`).
- Reassignment stays within the same Nexus *generation*, because sagas never cross code versions. Older-generation orphans are abandoned, not unwound (`execution/src/sagas.rs:22-41,85-105`, `datastore/saga.rs:477-522`).
- **Upgrades drain sagas:** new sagas are refused, running ones finish, then handoff happens (`docs/reconfigurator-ops-guide.adoc:101-108,273-278`). Saga creation passes a quiesce gate (`saga.rs:243-257`, `nexus/types/src/quiesce.rs:26-29`).

**Patterns built on top of sagas**
- **A lock taken only inside sagas ("distributed RAII"):** the unwind releases the lock. It is inherited by compare-and-swap on saga id and released atomically with the final write (`instance_update/mod.rs:129-177`; columns `updater_id`, `updater_gen` at `dbinit.sql:1492-1495`).
- **Request rows** with a state machine plus `operating_saga_id`, driven by background tasks (`dbinit.sql:7331-7347`, `region_replacement_start.rs:11-43`).
- **Debugging:** the saga log is the per-operation trace (`docs/control-plane-architecture.adoc:205`), and `sagas_list` reads it from the SEC (`saga.rs:487-508`).

## 3. Background tasks

- **Framework:** each task is a `BackgroundTask::activate(&mut self, opctx) -> serde_json::Value` (its status as JSON) (`nexus/src/app/background/mod.rs:149-157`). A `TaskDefinition` has a name, description, `period`, impl, `watchers` and an `Activator` (`driver.rs:217-235`).
- **Activation:** one tokio loop per task selects among an interval tick (`MissedTickBehavior::Delay`), an explicit activation, or a change on a dependency `watch` channel. It never runs twice at once in one Nexus, but it can run in every Nexus at the same time (`driver.rs:279-304`, `mod.rs:41-47`). USDT probes fire at start and finish (`mod.rs:173-190`).
- **Rules:** these are reconcilers (RFD 373 "reliable persistent workflows").
  - An activation takes **no input**, even when the caller knows what changed. This keeps a single code path that also works after a restart or on another Nexus (`mod.rs:97-113`).
  - There are no retries inside an activation; the next period is the retry (`mod.rs:62-63`).
  - Constant work: event notification plus periodic full scans (`mod.rs:70-93`).
  - `watch` channels carry only the latest value, so there is no queue to back up (`mod.rs:114-131`).
  - Worked example: DNS config watcher, then servers watcher, then propagator (`mod.rs:13-33`).
- **Inventory:** `background/init.rs` has 59 `TaskDefinition`s. The DNS trio is created once per DNS group (`init.rs:403,415,1486-1542`), so about 62 tasks run.
  - **Reconfigurator and update:** blueprint_loader, planner, executor, rendezvous, pruner (`init.rs:617,601,516,690,711`); inventory_collection and loader (`:541,562`); reconfigurator_config_watcher (`:577`); crdb_node_id_collector (`:633`); tuf_artifact_replication and tuf_repo_pruner (`:1026,1042`); physical_disk_adoption, decommissioned_disk_cleaner (`:666,724`); sled_expunge (`:1299`); vmm_mark_stop_for_update and vmm_stop_for_update (`:1401,1416`).
  - **Instances and sagas:** saga_recovery (`:942`), instance_watcher, which polls sleds (`:813`), instance_updater, which starts update sagas (`:849`), instance_reincarnation, which auto-restarts (`:870`), and abandoned_vmm_reaper (`:920`).
  - **Storage:** region_replacement and its driver (`:772,793`), the four region_snapshot_replacement_* tasks (`:965-1011`), read_only_region_replacement_start (`:1056`), lookup_region_port (`:953`), phantom_disks (`:485`).
  - **Networking:** external_endpoints, which builds the TLS map (`:453`), nat_garbage_collector (`:467`), switch_port_config_manager (`:741`), v2p_manager (`:754`), service_firewall_rule_propagation (`:883`), vpc_route_manager (`:908`), multicast_reconciler (`:1125`), probe_distributor (`:1273`), attached_subnet_manager (`:1316`), populate_switch_ports (`:1378`).
  - **Telemetry and faults:** metrics_producer_gc (`:434`), capacity_metrics (`:830`), sp_ereport_ingester (`:1143`), the six fm_* tasks (`:1163-1260`), support_bundle_collector (`:648`).
  - **Alerts:** alert_dispatcher and webhook_deliverator (`:1070,1107`).
  - **Security and housekeeping:** trust_quorum_manager (`:1286`), session_cleanup (`:1329`), audit_log timeout and cleanup (`:1344,1363`).

## 4. Host side (sled-agent)

- **Role:** a per-sled agent that manages instances, storage, networking and zones, and reports hardware to Nexus (`docs/control-plane-architecture.adoc:73`, `sled-agent/README.adoc:7-8`). It comes in real and simulated versions (`sled-agent/README.adoc:10-14`).
- **How Nexus talks to it:**
  - Each API is a Dropshot *trait* (`sled-agent/api/src/lib.rs:111-112`, 140 endpoint declarations).
  - OpenAPI JSON files are generated and checked into `openapi/sled-agent/` (`sled-agent-68.0.0-0fb754.json`, with older versions kept as `.gitstub`).
  - The client is generated by `progenitor::generate_api!(spec = ".../sled-agent-latest.json")` (`clients/sled-agent-client/src/lib.rs:17-18`).
  - The server keeps old versions of endpoints, for example `omicron_config_put_v55`, `_v51` … `_v14` (`sled-agent/api/src/lib.rs:395-458`).
  - Each API declares whether it is versioned on the server side (servers updated before clients) or the client side (`dev-tools/ls-apis/api-manifest.toml:142-164`).
- **Desired state per sled:** `OmicronSledConfig { generation, disks, datasets, zones, ... }` (`inventory.rs:704-717`) goes to `PUT /omicron-config`.
  - The agent writes it to a ledger and **rejects an older generation** (`sled-agent/config-reconciler/src/ledger.rs:424-437`).
  - A reconciler task drives disks, datasets and zones toward that config (`sled-agent/config-reconciler/src/lib.rs:5-44`).
- **Sled to Nexus:**
  - Sled info is pushed with one request outstanding at a time and a generation bump on each change; on any failure the agent re-reads what Nexus has (`sled-agent/src/nexus.rs:191-212`).
  - VMM state is pushed to `cpapi_instances_put`, pulled by `instance_watcher`, or returned by calls. The sled-agent owns the `vmm` generation number, which makes updates ordered and idempotent (`instance_update/mod.rs:28-50`).
- **Instance lifecycle:**
  - `instance_create` writes records, NICs, IPs and disks, then sets stopped (`instance_create.rs:115-161`).
  - `instance_start` does alloc_server, propolis IP, VMM record, starting, local storage, DPD/V2P, register, then running (`instance_start.rs:86-175`). The sled call is `PUT /vmms/{propolis_id}` (`sled-agent/api/src/lib.rs:468-471`).
  - Every state change goes through `instance_update` sagas (`instance_update/mod.rs:9-26`).
- **Placement** (`sled_reservation_create`, `nexus/db-queries/src/db/datastore/sled.rs:1318-1720`):
  1. If a reservation already exists, return it, which makes the call idempotent (`:1369-1374`).
  2. A non-transactional CTE lists candidate sleds: in service, CPU family match, enough space, plus affinity data (`nexus/db-queries/src/db/queries/sled_reservation.rs:100-157`).
  3. Pick a target: required (affinity "fail") wins; drop banned sleds (anti-affinity "fail"); then preferred, then neutral, then unpreferred (`sled.rs:320-368`). Within a set the pick is the first element of a `HashSet`, which is arbitrary order, not bin-packing (`sled.rs:409-436`).
  4. INSERT with re-validation; on a race, drop that sled and loop (`sled.rs:1593-1636`).

## 5. Upgrades: Reconfigurator and blueprints

- **Concepts:**
  - **Policy** is intent.
  - **Inventory** is the observed state.
  - A **blueprint** is the fully detailed desired state, and one **target blueprint** is the current goal (`docs/reconfigurator.adoc:49-59`).
  - Blueprints are immutable and leave **no meaningful choices at execution time**: zone ids, sleds and IPs are all fixed in advance.
  - Each blueprint has a parent and can become the target only if that parent *is* the current target. That rule acts as a compare-and-swap that serializes planners (`docs/reconfigurator.adoc:75-80`). It is enforced in SQL (`nexus/db-queries/src/db/datastore/deployment.rs:2317-2330,3462,3603`).
- **Planner:** a synchronous, mostly deterministic function of the inputs (`docs/reconfigurator.adoc:80`).
  - Phases in order: expunge, decommission, mupdate override, noop image source, measurements, MGS (firmware) updates, add zones and datasets, zone updates, Nexus generation bump, CRDB settings, ClickHouse settings (`nexus/reconfigurator/planning/src/planner.rs:232-363`).
  - The background planner diffs against the parent, inserts the new blueprint if it differs, and sets it as target (`background/tasks/blueprint_planner.rs:288-349`). It stops at a cap of about 5000 blueprints (`:88-101`).
- **Rolling update rule:**
  - It waits until the previous change shows up in inventory, then updates **one zone per blueprint**, non-Nexus zones first (`planner.rs:1711-1766`).
  - Zones unsafe to stop are skipped by `zone_safety` (`planner.rs:1736-1749`).
  - Stateful zones (Crucible, ClickHouse, CockroachDB) are **updated in place**. Stateless ones (DNS, NTP, Nexus, Oximeter, Pantry) are **expunged and replaced** (`planner.rs:1867-1899`).
  - Nexus goes last through handoff: new Nexus zones start idle, sagas quiesce, the DB goes offline, the new instances take over and migrate the schema, and the old ones are expunged (`docs/reconfigurator-ops-guide.adoc:101-110,212-222`).
- **Executor:**
  - It runs continuously in *every* Nexus, and that is safe because of generation fencing on the sled side (`docs/reconfigurator.adoc:104`).
  - Its steps run on the `update_engine` (`nexus/reconfigurator/execution/src/lib.rs:189-301`): external networking, sled list, Nexus DB records, sled configs, firewall, DNS, expunged-zone cleanup, decommission, ClickHouse, support bundles, abandoning and reassigning sagas, CRDB settings, MGS updates.
  - DB writes are conditional on the blueprint still being the target (`deployment.rs:170-176`).
- **Inventory and rendezvous:**
  - The inventory `Collector` gathers hardware and software state from MGS and sleds (`nexus/inventory/src/lib.rs:5-18`).
  - Rendezvous turns blueprint plus inventory into "in service and available" tables, which placement reads (`nexus/reconfigurator/rendezvous/src/lib.rs:5-9`, `sled_reservation.rs:150-153`).
- **Tooling:** `reconfigurator-cli` replays 34 scripted scenarios with snapshot outputs (`dev-tools/reconfigurator-cli/tests/input/`), and `blippy` lints blueprints (`nexus/reconfigurator/blippy`).

## 6. Networking and DNS

- **DNS server:** one binary, `dns-server` (hickory DNS over UDP plus a Dropshot config API), serves both internal and external DNS (`dns-server/src/lib.rs:5-52`, `Cargo.toml:607`).
  - Internal DNS keeps a full local copy so it can cold start with no dependencies (`dns-server/src/lib.rs:23-29`).
  - Data is stored as **immutable generations** in embedded `sled` (`Cargo.toml:870`), and the active generation is switched atomically (`dns-server/src/storage.rs:11-14,57-61`).
- **Internal discovery:** SRV records `_<svc>._tcp.control-plane.oxide.internal` (`internal-dns/types/src/names.rs:18,94-154`).
- **Changes:**
  - Nexus writes a new DNS version in the *same transaction* as the resource change (`nexus/db-queries/src/db/datastore/dns.rs:420-438`), or conditionally on an old version (`dns.rs:354-359`).
  - Background tasks push the new version to servers (`dns.rs:599-602`, `background/mod.rs:13-33`).
- **External DNS and TLS:**
  - External DNS answers for the customer-delegated domain and serves API and console names (`docs/control-plane-architecture.adoc:127`).
  - Nexus terminates TLS itself. A rustls `ResolvesServerCert` picks each Silo's certificate by **SNI** (`nexus/src/app/external_endpoints.rs:7-27,602-603`), and the HTTP Host header or HTTP/2 authority picks the Silo (`:654-665`).
  - The cert map is rebuilt by the `external_endpoints` task and shared through a `watch` channel (`external_endpoints.rs:19-23`, `init.rs:453`).
  - Uploaded certificates are validated for parse, key match, expiry, hostname and server-auth purpose (`certificates/src/lib.rs:33-60,178-195`). There is no ACME client.
- **Networks:** underlay (IPv6, control plane plus encapsulated customer traffic), bootstrap, management, and external (`docs/networking.adoc:264-271`).
- **VPCs:** done by OPTE, a per-sled kernel packet engine, together with Dendrite on the switch ASIC (`docs/networking.adoc:767-771`).
  - Firewall rules are resolved in Nexus and pushed per VPC to sled-agents (`nexus/networking/src/firewall_rules.rs:449-486`).
  - Routes and V2P mappings are reconciled by tasks (`init.rs:754,883,908`).

## 7. Storage (Crucible)

- **Model:**
  - A disk is a **volume** described by a Volume Construction Request.
  - A volume's top layer is a **region set**: a 3-way mirror of regions served by Crucible "downstairs" processes.
  - The "upstairs" can survive one downstairs loss and repairs through Live Repair or Reconciliation (`region_replacement_drive.rs:7-25`, `REGION_REDUNDANCY_THRESHOLD = 3` at `nexus/db-queries/src/db/datastore/mod.rs:242`).
  - Region allocation is idempotent per volume (`queries/region_allocation.rs:164-168`) and pseudo-random, with a `RandomWithDistinctSleds` option (`nexus-config/src/nexus_config.rs:2144-2153`).
- **Replacement** (when a physical disk is expunged):
  - The `region_replacement` task creates requests.
  - The `start` saga moves Requested to Allocating to Running: allocate a new region, swap it into the VCR, and park the old region in a throwaway volume for deletion. An unwind goes back to Requested (`region_replacement_start.rs:5-43`).
  - The **driver task** keeps starting `drive` sagas (repair or reconcile) until done, then a `finish` saga runs (`background/tasks/region_replacement_driver.rs:5-19`, `region_replacement_drive.rs:36-44`).
  - Each request row holds `operating_saga_id` as its lock (`dbinit.sql:7331-7347`). Snapshots have a parallel family of start, step, garbage-collect and finish sagas (`nexus/src/app/sagas/mod.rs:52-56`).

## 8. Observability

- **Oximeter** works on pull:
  - A program registers as a producer with Nexus. Nexus stores it in CRDB and assigns a collector, the collector pulls samples over HTTP, and it writes them to ClickHouse (`oximeter/README.md:84-125`).
  - Assignment is a random non-expunged collector, kept unless that collector is expunged (`nexus/db-queries/src/db/queries/oximeter.rs:21-32`). Registrations are leases that must be renewed (`nexus/src/app/oximeter.rs:25-28`), and `metrics_producer_gc` drops stale ones (`init.rs:434`).
- **Schemas:**
  - Metrics are defined with `Target` and `Metric` derives (`oximeter/README.md:26-44`) and described in 32 TOML schema files.
  - Each file has versioned fields, units, datum type and an `authz_scope` such as `fleet` or project (`oximeter/oximeter/schema/http-service.toml:1-18`).
  - ClickHouse DDL comes in single-node and replicated variants (`oximeter/db/schema/`).
- **OxQL** is a piped query language parsed with `peg` (`oximeter/db/src/oxql/ast/grammar.rs:7`). Its operators are `get | filter | align | group_by | join` (`:478,512,525,537,545`), and a query must start with `get` (`:582`). It is exposed as system-wide or **project-scoped** queries (`nexus/external-api/src/lib.rs:9006-9031`).
- **Logs:**
  - Logs are `slog` with JSON via `slog-bunyan` (`Cargo.toml:888-890`), one file per service, rotated and archived.
  - `zone-bundle` tars logs and debug output per zone (`docs/zone-bundle.adoc:7-11`), and `oxlog` finds log files on disk (`dev-tools/oxlog/src/lib.rs:5-7`).
  - No OpenTelemetry dependency was found in `Cargo.toml`. Tracing uses DTrace USDT probes (`Cargo.toml:951`).
- **Support bundles:**
  - Collection is a framework of *steps* that read the DB or services, write into a size-capped zip, and can spawn follow-up steps such as one per sled. Each step is timed into a Perfetto `meta/trace.json` (`support-bundle-collection/README.md:9-41`).
  - Bundles are run by a background task, with `omdb` as a fallback when Nexus is down (`support-bundle-collection/src/lib.rs:5-10`).
- **Alerts:**
  - Alerting means event alerts (classes plus receivers plus webhooks), not threshold rules on metrics (`nexus/src/app/alert.rs:7-55`).
  - Glob subscriptions are expanded to exact ones when written (`alert.rs:57-90`).

## 9. API, auth and tenancy

- **Tenancy:**
  - Fleet contains Silos, which contain Projects. Polar RBAC gives each level its roles: admin, collaborator, viewer, plus limited-collaborator on a Silo (`nexus/auth/src/authz/omicron.polar:46-51,104-130,140-155`).
  - Every check is `opctx.authorize(action, resource)` evaluated by oso (`docs/authz-dev-guide.adoc:7-27`).
  - Quotas roll up through `virtual_provisioning_collection` across project, silo and fleet (`dbinit.sql:601-606`) and `silo_quotas` (`:1200`).
- **Identity:**
  - Silo identity modes are `saml_jit`, `local_only` and `saml_scim` (`nexus/types/versions/src/initial/silo.rs:28-45`).
  - Authn schemes are session cookie, bearer token, SCIM, and a "spoof" scheme for tests (`nexus/auth/src/authn/external/`).
  - CLI tokens come from the **OAuth 2.0 Device Authorization Grant** (RFC 8628) (`nexus/src/app/device_auth.rs:5-33`).
  - omicron *consumes* IdPs. It is not an OIDC provider.
- **External API:**
  - Versions are date-based, `YYYY_MM_DD_NN`, with 82 since 2025-11-20 (`nexus/external-api/src/lib.rs:82-96,190-192`). Clients send an `api-version` header (`nexus/external-api/src/version_error.rs:77-83`).
  - Endpoint function names become operationIds and CLI command names (`lib.rs:214-249`).
  - Tags are mandatory, exactly one per endpoint (`lib.rs:251-255`).
- **CLI:** `oxide` lives in a separate repo (oxide.rs) and authenticates with `OXIDE_TOKEN` and `OXIDE_HOST` (`docs/cli.adoc:7-17`). The Rust SDK is generated by progenitor (`clients/oxide-client/src/lib.rs:19`). The operator debugger is `omdb` (`docs/control-plane-architecture.adoc:206`).

## 10. Secrets and keys

- **Trust quorum:** at boot the sleds unlock a rack secret with **Shamir sharing over GF(256)** (`trust-quorum/gfss/src/lib.rs:5-12`).
  - The protocol is written sans-IO (`trust-quorum/protocol/src/lib.rs:5-10`) and has a TLA+ model (`trust-quorum/tla/trust_quorum.tla`).
  - Reconfigurations are driven by `trust_quorum_manager` (`init.rs:1286`), and the unlock happens during cold start (`docs/control-plane-architecture.adoc:247-249`).
- **Key manager:** disk keys come from the rack secret through **HKDF-SHA3-256 with an epoch** for rotation. The `info` field includes the disk's vendor, model and serial (`key-manager/src/lib.rs:21-26,132,232-240`).
- **Bootstore:** the v0 "low-rent trust quorum" also replicates the early `NetworkConfig { generation, blob }` that cold boot needs (`bootstore/src/schemes/v0/mod.rs:5`, `storage.rs:119-131`).
- **Ledger:** a dual-path JSON ledger with generation numbers and atomic write-then-rename (`ledger/src/lib.rs:5-11`).
- **App-level secrets:** webhook secrets are a plain `STRING(512)` column in CRDB (`dbinit.sql:7848-7859`). There is no vault service.

## 11. Tests

- **Saga helpers** (`nexus/src/app/sagas/test_helpers.rs`):
  - `actions_succeed_idempotently` injects `RepeatInjected{action: 2}` on every node and expects success (`:637-670`).
  - `action_failure_can_unwind` builds a new saga for each node, injects an error there, and asserts the failure happened at that node (`:672-697`).
  - `action_failure_can_unwind_idempotently` also repeats the previous node's undo twice (`:768-881`).
  - `assert_no_failed_undo_steps` checks that no `undo_failed` events exist (`:883-918`).
  - Used per saga, for example `instance_create.rs:1727-1752`.
- **Store and recovery:**
  - Datastore tests cover idempotent event creation and state update (`datastore/saga.rs:889,931`).
  - Recovery tests use an "unpluggable" SEC store to simulate a crash mid-saga (`saga_recovery.rs:622,749`).
  - The recovery crate has its own simulator (`nexus/saga-recovery/src/lib.rs:138-140`).
- **Integration:** `#[nexus_test]` starts real CRDB, Nexus and the **simulated sled-agent** (`nexus/test-utils-macros/src/lib.rs:55-69`, `sled-agent/src/sim/`). Tests run with nextest (`README.adoc:46-58`).
- **Live tests** run against a deployed rack (Nexus add/remove and handoff), are not run by default, and refuse to run on production serials (`live-tests/README.adoc:3-15`, `live-tests/tests/test_nexus_handoff.rs`). There are also `end-to-end-tests/` and the reconfigurator-cli scripts (§5).

## 12. Takeaways for BLOK Cloud

Reading of `blok/docs/architecture/adr-0021-blok-cloud-order-and-bar.md` (BLOK already has a journal, `blok_run_undos`, `blok_dispatch`, `blok_leases` and `blok_idempotency`):

**Durable workflow invariants worth copying into BLOK's journal (from §2)**
1. Persist the full plan (DAG plus params) at creation, before start.
2. Use append-only step events keyed by (run, step, event) with insert-or-ignore.
3. Retry journal writes until they are durable.
4. Run each step at least once, and never re-run a step whose dependent has started.
5. Put nondeterministic values in their own step, or make them constants at plan time.
6. Undo only completed steps, in reverse order; add a "pre-undo" node for partial effects.
7. A failed undo makes the run *stuck*, which needs an operator "abandon" with reason and time.
8. Fence by owner *and* generation on every write. omicron leaves event inserts unfenced, which is a bug to avoid.
9. Step names are a contract: drain runs before changing their code, or version the workflow id.
10. Recover in passes, recording "started here" before the run row exists.
11. Copy the three test harnesses (error at every node, double action, double undo).

| # | Piece | What omicron does | Idea to take | Avoid | Reuse vs study |
|---|---|---|---|---|---|
| 1 | TLS and host routing (replace Caddy) | Nexus terminates TLS with a rustls SNI resolver per Silo, picks the tenant by Host/authority, and rebuilds the cert map by task through `watch` (§6) | A router built as an immutable config snapshot: a reconciler builds it from the DB and swaps it atomically. Validate certs at upload (key match, SAN, expiry, purpose). | Upload-only certificates with no ACME; needing customers to delegate an NS zone | **Reuse** `certificates/src/lib.rs` (817 lines; openssl). **Study** `external_endpoints.rs` (tied to Silo). `dns-server` is reusable only if we run authoritative DNS. |
| 2 | Control plane on rented Linux hosts | Blueprint plus per-host `OmicronSledConfig{generation}`; the agent rejects older generations; the planner is a pure function; any instance executes; parent-is-target CAS; one zone per step after inventory confirms; in place for stateful, replace for stateless (§4, §5) | Per-host `AppConfig{generation}` pushed to a `blokctl` host agent that ledgers it. A pure planner writes a blueprint row whose parent must be the target. Executor as an idempotent BLOK workflow. Rolling deploy by blueprint step plus health from inventory. Placement as a candidate query, pick, then insert-validate retry. | illumos zones, CockroachDB, a separate OpenAPI file for every version, a 2.6k-line planner before needed | **Reuse** `ledger/src/lib.rs` (436 lines, few dependencies). **Study** the planner, `nexus/saga-recovery` (1.6k lines, depends on steno), `background/driver.rs` (772 lines; simple enough to rewrite). |
| 3 | Queues | No queue service. DB delivery rows plus tasks; an advisory lease (`deliverator_id`, `time_leased`) only for dedupe; at-least-once; at most 3 attempts with backoff (`webhook_deliverator.rs:15-27`, `alert.rs:92-116`, `dbinit.sql:8100-8121`) | A dispatcher/deliverator split. A lease is an optimization, never correctness. Activate by notify plus period. | Treating polling as low-latency; no consumer groups, ordering or fan-out | Study only. `blok_dispatch` already matches. |
| 4 | Metrics, dashboards, alerting | Pull-based oximeter with registration leases, TOML schemas carrying `authz_scope`, ClickHouse storage, OxQL with project-scoped queries; event alerts go out by webhook (§8) | Versioned metric schemas with a tenant scope, so a tenant query cannot read fleet data. Producer leases plus GC. Alerts as subscription records expanded at write time. | ClickHouse for small installs; a custom query language where PromQL is the standard (ADR rule 1); no threshold alerts and no dashboards in-repo | Study OxQL (`peg` grammar). Speak Prometheus exposition and PromQL instead. |
| 5 | Logs and traces | Bunyan JSON files per service, zone bundles, step-based support bundles with a Perfetto trace, USDT probes, no OTel, no central log store (§8) | A support-bundle step framework (size cap, follow-up steps, per-step trace). The workflow run log doubles as the operation trace. Task status as JSON for the CLI (`omdb` style). | No central search, no OTLP | Study `support-bundle-collection`. |
| 6 | S3 object storage | None. Nearest: a content-addressed TUF artifact store (named by SHA-256) replicated to every sled by a task (`sled-agent/src/artifact_store.rs:5-18`, `docs/tuf-artifact-replication.adoc:21-38`); Crucible 3-way regions on distinct sleds with replacement sagas (§7) | A content-addressed blob store for app bundles reconciled to hosts. Replicas on distinct hosts. Repair as a request row plus state machine plus `operating_saga_id` plus a driver task. | Expecting any S3 API code here | **Reuse candidate** `range-requests` (575 lines; Dropshot-typed, needs porting to axum). Study the rest. |
| 7 | Streams | None (only a WebSocket serial console, `nexus/external-api/src/lib.rs:5115-5117`) | Only the idempotent append-log pattern (§2) | Using omicron as the reference here | Nothing to reuse |
| 8 | KV, counters | No KV service. CRDB rows with generation compare-and-swap (`updater_gen`, `adopt_generation`), the embedded `sled` store inside DNS, ledgers on hosts | Generation-CAS columns for KV semantics. Immutable versioned snapshots with an atomic switch (DNS storage). | `sled =0.34.7` as a dependency | Study `dns-server/src/storage.rs` |
| 9 | OIDC provider | Relying party only: SAML JIT/SCIM, sessions, device-code tokens, Polar RBAC from fleet to silo to project (§9) | The device-authorization grant for `blokctl login`. Role inheritance (viewer, then collaborator, then admin) per tenant level. Serialize authn into each workflow run. | oso (last release Jan 2024); expecting provider code | Study `device_auth.rs` and `omicron.polar`. Nothing to reuse for an IdP. |
| 10 | Secrets | Trust quorum (Shamir, sans-IO, TLA+), HKDF-SHA3-256 per-disk keys with an epoch, generation ledgers; webhook secrets stored plaintext in the DB (§10) | One root key with HKDF per purpose and per tenant, plus an epoch for rotation. Write protocols sans-IO so they are testable. | Storing app secrets in plaintext columns; a rack trust quorum (it needs hardware and is overkill on rented hosts) | **Reuse candidate** `key-manager/src/lib.rs` (HKDF derivation, small). Study `trust-quorum/gfss`. |

**Licensing:** MPL-2.0 is file-level copyleft. A reused file keeps its MPL header and its changes stay MPL; the rest of BLOK stays Apache-2.0. The best file-by-file candidates are self-contained: `ledger`, `certificates`, `range-requests` and `key-manager`. Everything tied to Nexus (sagas, planner, authz) is better studied and rewritten. `steno` itself is Apache-2.0, so it could be a dependency or a reference implementation of the journal semantics. Its source is not in this clone.
