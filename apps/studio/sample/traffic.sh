#!/bin/sh
# One run of each kind, for the screens: done, failed, undone, stuck, waiting, retrying, at the same time, by queue.
#   blokctl dev --port 3000 --workers   (here)   then   sh traffic.sh
set -eu
APP="${1:-http://127.0.0.1:3000}"
order() {
	curl -s -o /dev/null -X POST "$APP/pedidos" -H 'content-type: application/json' -d "{\"cliente\":$1,\"total\":$2}"
}
last() { # the newest run that waits
	curl -s "$APP/__blok/api/v1/runs?status=waiting&limit=1" | sed 's/.*"id":"\(run_[^"]*\)".*/\1/'
}
paid() {
	curl -s -o /dev/null -X POST "$APP/__blok/api/runs/$(last)/signals/pix.recebido" -H 'content-type: application/json' -d "{\"valor\":$1}"
}
order 118 500      # the fraud check does not answer
order 118 1300     # the bank refuses: the order is undone
order 118 100000   # a big one goes to a person
order 120 24890 && paid 24890
order 121 1900 && paid 1900   # the message fails, and so does an undo: stuck
order 119 7700     # waits for the money
order 119 1700     # the bank is out: tries again
curl -s -o /dev/null -X POST "$APP/reembolsos" -H 'content-type: application/json' -d '{"pedido":1}'
curl -s -o /dev/null "$APP/pedidos"
