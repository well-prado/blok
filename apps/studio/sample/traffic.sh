#!/bin/sh
# One run of each kind, for the screens: done, failed, undone, stuck, waiting, retrying, at the same time, by queue.
#   blokctl dev --port 3000 --workers   (here)   then   sh traffic.sh
set -eu
APP="${1:-http://127.0.0.1:3000}"
BLOKCTL="${BLOKCTL:-blokctl}"
cd "$(dirname "$0")"
post() {
	curl -s -o /dev/null -X POST "$APP$1" -H 'content-type: application/json' -d "$2"
}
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

# Connections: one works, one was refused, one the workflows ask for and nobody gave, an account to sign in to.
curl -s -o /dev/null http://127.0.0.1:3999 || { nohup node servicos.mjs >/dev/null 2>&1 & sleep 1; }
"$BLOKCTL" connection add asaas --name asaas --field apiKey=boa --field apiBase=http://127.0.0.1:3999 >/dev/null
"$BLOKCTL" connection add slack --name slack --field botToken=boa >/dev/null
"$BLOKCTL" connection add google --name planilhas-app --field clientId=amostra --field clientSecret=amostra >/dev/null
sleep 2
curl -s -o /dev/null "$APP/cobrancas/pay_1"
# A queue with dead letters, and jobs that try again.
post /avisos/vendedores '{"avisos":[{"vendedor":42,"pedido":4790,"canal":"#vendas-sul"},{"vendedor":43,"pedido":4791,"canal":"#vendas-sul"},{"vendedor":44,"pedido":4792,"canal":"#vendas-norte"},{"vendedor":45,"pedido":4793,"canal":"#lotado"}]}'
# A stream with two groups. One stops at a click that never works.
for product in camiseta caneca mochila camiseta boné caneca adesivo camiseta; do post /cliques "{\"produto\":\"$product\"}"; done
# The key of Slack stops working.
sleep 3
"$BLOKCTL" connection add slack --name slack --field botToken=vencida >/dev/null
sleep 2
post /avisos/vendedores '{"avisos":[{"vendedor":46,"pedido":4794,"canal":"#vendas-norte"}]}'
