# Every form

A small shop that uses every trigger and every form of workflow BLOK has, with a bank that refuses, is away or keeps the money when it is told to.
Studio is tested on it (`crates/blok-cli/tests/studio_truth_e2e.rs`), and it is a quick way to see each state of a run on a screen:

```bash
cd examples/every-form && blokctl dev --workers   # Studio at http://localhost:3000/__blok

pay() { curl -s localhost:3000/orders/pay -H 'content-type: application/json' -d "$1"; echo; }
pay '{"id":"a"}'                                              # completed
pay '{"id":"b","bank":"refused"}'                             # failed
pay '{"id":"c","bank":"away"}'                                # retrying, and failed after five tries
pay '{"id":"d","bank":"slow"}'                                # running for three seconds
pay '{"id":"e","then":"wait"}'                                # waiting for the event `delivered`
pay '{"id":"f","then":"undo"}'                                # compensated: the charge was given back
pay '{"id":"g","then":"undo","brokenRefund":true}'            # stuck: the bank keeps the money
curl -s localhost:3000/orders -H 'content-type: application/json' -d '{"id":"h"}'   # every form in one run
```

| Trigger | Workflow |
|---|---|
| `http` | `orders/pay`, `orders/place`, `orders/job`, `orders/look` |
| `queue`, with dead letters | `orders/pack` |
| `stream` | `orders/follow` |
| `channel` | `orders/sweep` |
| `cron` | `reports/tick` |
| `runs` | `alerts/failed` |
| `mcp` | `orders/status` |
| none, called by others | `orders/ship` |
