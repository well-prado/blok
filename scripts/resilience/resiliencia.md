# Resiliência (sessão resiliencia-02f5b0): achados

Branch `claude/resiliencia-02f5b0`, base `ff4a70d4`. Testes em `crates/blok-cli/tests/resilience_*.rs`,
harness em `crates/blok-cli/tests/resilience_common/mod.rs`, fixtures em
`crates/blok-cli/tests/fixtures/resilience/`, script `scripts/resilience/run.sh <postgres|queue|signals|soak>`.
Postgres privado (initdb novo a cada teste) na 25470; réplicas reais `blokctl serve --workers --studio`
nas portas 3170-3179. Build debug. Cópia deste arquivo no repo: `scripts/resilience/resiliencia.md`.

## Como provar as correções no `main` depois do merge

Ambiente (uma vez, na raiz do repo):

```bash
export PATH=/opt/homebrew/bin:$PATH   # initdb, pg_ctl (Postgres 17) e bun 1.4+
export CARGO_TARGET_DIR=$HOME/.cache/blok-target/resiliencia CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_BUILD_JOBS=3
```

Precisa das portas 25470 e 3170-3179 livres e de 8 GB livres no disco (o script recusa abaixo disso).
Cada comando compila, copia os binários para `$CARGO_TARGET_DIR/resilience/`, roda e imprime as linhas
`RESULT`; o log fica na mesma pasta. Corrigido = `test result: ok`.

| Achado | Comando | Hoje (falha) | Corrigido |
|---|---|---|---|
| A1 cobrança em dobro | `BLOK_RES_JOBS=500 BLOK_RES_KILLS=12 scripts/resilience/run.sh queue delivered_exactly_once` | `charges made twice: [...]`, `RESULT queue-kill: ... doubled=3` | `doubled=0`; ~4 min |
| A2 "500 mas pago" | `scripts/resilience/run.sh postgres` | `answered an error, yet the run completed and charged: [...]`, `hidden=7` e `hidden=12` | `hidden=0` nas duas variantes; ~5 min |
| A4 job perdido | `scripts/resilience/run.sh queue claim_runs_out` | `the job was dropped`, `job: completed, run: running, next_at_ms: Null` | `run_completed=1`; ~2 min |

**Rodado no `main` juntado (2026-12-13, depois do merge das sessões de núcleo): os três passam.**

- A1: 500 jobs, 12 kills -9, todos com 1 job em voo; 500 runs `completed`, `doubled=0`,
  `lost_effects=0`, `unfinished=0` (130 s, 3,8 jobs/s).
- A2: Postgres fora 5 s (`fast`) e 40 s (`immediate`); `hidden=0`, `doubled=0`, `unfinished=0` nas duas.
  Quem pegava um 500 com a cobrança feita agora recebe `202 {"status": "retrying", "runId"}` (1 e 12
  respostas); os 500 restantes (17 e 9) são de runs que não cobraram. O teste conta o 202 com `runId`
  como resposta honesta.
- A4: o run termina (`run_completed=1`, job e run `completed`, cada cobrança uma vez).

A1 depende de onde o SIGKILL cai: medido, 8 de 12 kills caíram entre o INSERT e a gravação do passo; com
12 kills (e 500 jobs, para a fila não esvaziar antes do último kill) o código de hoje dobra alguma
cobrança em praticamente toda rodada, e o código corrigido não pode dobrar nunca. A2 e A4 são
determinísticos.
Rodado exatamente como acima, depois do soak (target próprio): 500 jobs, 12 kills, cada kill com 1 job
em mãos; 500 runs `completed`, 0 perdidos; `doubled=11` (gaps de 29,8 a 30,7 s); falhou em
`resilience_queue_kill.rs:104` com `charges made twice`; 134 s de teste.

## A1. Efeito de banco feito duas vezes após SIGKILL no meio de um passo (cenário 2): FALHA

- Teste: `resilience_queue_kill.rs::queue_jobs_are_delivered_exactly_once_while_replicas_are_killed`.
- Números: 300 jobs, 3 réplicas, 6 kills -9 (cada um pegou 1 job em voo). 300 runs `completed`,
  0 jobs perdidos, 0 runs duplicados, mas **5 cobranças em dobro** (5 dos 6 kills caíram dentro de um
  passo `pay/charge@1`, depois do INSERT e antes de o passo ser gravado). A cópia veio 29,8-30,6 s depois
  (o lease de 30 s): é replay, não duas réplicas ao mesmo tempo.
- Causa: `crates/blok-engine/src/layers.rs:395` roda o node; o `ctx.sql` dele comita sozinho
  (`crates/blok-store-sql/src/gateway.rs:20-22`, autocommit, ou `:104` com várias instruções). O resultado
  do passo só é gravado depois, em `layers.rs:414-416`. Um crash entre os dois deixa o efeito feito e o
  passo sem saída; o replay (`layers.rs:377`) não acha o passo e roda o node de novo.
- Correção sugerida: num passo com `effects: ["db"]`, rodar os `ctx.sql` numa transação que também
  insere a linha de `blok_run_steps` (commit junto); ou, no mínimo, entregar ao handler uma chave de
  idempotência do passo (`runId` + chave do passo; hoje o ctx só tem `runId`). O evento `started`
  (`layers.rs:390`) já marca o passo como "pode ter acontecido" e não é usado no replay.

## A2. Cliente recebe 500, mas o pagamento é feito depois (cenário 1): FALHA ("escondido")

- Teste: `resilience_postgres_restart.rs` (as duas variantes; a asserção `hidden` é a última).
- Números (Postgres derrubado com `-m immediate` por 40 s, 12 clientes, 2 réplicas): 1.028 pedidos,
  1.004 respostas 200, 21 × `500 store_sql_error`, 3 × `500 lease_lost`; 1.012 runs `completed`,
  0 dobrados, 0 perdidos, 0 órfãos; **8 clientes receberam 500 e o run completou depois com as duas
  cobranças**. Primeiro 200 em 830 ms após o Postgres voltar; p99 11,3 s, máximo 20,6 s (pedidos parados
  durante a queda).
- Causa: `crates/blok-engine/src/engine.rs:747-748` devolve o erro ao chamador quando `retry_later`
  libera o run para nova tentativa; `crates/blok-http/src/handler.rs:322` (`error_to_answer`) vira isso
  500 sem `runId` (só `workflow_suspended` vira 202 com `runId`). O `lease_lost` do watchdog
  (`engine.rs:651-661`) também vira 500 enquanto outra réplica termina o run.
- Correção sugerida: quando o run foi liberado para retry ou perdeu o lease, responder 202
  `{status: "retrying", runId}` (como o suspenso), para o cliente consultar em vez de repetir a cobrança.

## A3. Pool depois de um restart do Postgres: NÃO confirmado (sem erro visível)

- Suspeita: `crates/blok-store-sql/src/store.rs:47` (`test_before_acquire(false)`) entregaria conexões mortas
  depois do restart. Medido: **0 erros em pedidos enviados depois de o Postgres voltar**, nas duas
  variantes (restart rápido: primeiro 200 em 39 ms; queda de 40 s: 648 ms). As réplicas voltaram sem
  reiniciar (mesmos PIDs). Nada a corrigir aqui pelo que foi medido.

## A4. Job de fila PERDIDO quando o claim da `blok_dispatch` vence antes do lease do run: FALHA

- Teste: `resilience_queue_kill.rs::a_job_whose_claim_runs_out_before_its_run_lease_is_not_lost`.
- Como: 1 job com pausa de 15 s; depois da 1ª cobrança, SIGKILL na réplica que o segura e o claim da
  `blok_dispatch` é vencido antes do lease do run (acontece sozinho: o claim é tomado alguns ms antes de o
  run começar e os dois renovam a cada 10 s; com relógios diferentes entre máquinas, a janela cresce).
- Resultado: `blok_dispatch.status = completed` (attempts 2), `blok_runs.status = running`,
  `next_at_ms = NULL`, lease vencido, só a cobrança `first`. Ninguém retoma: o job sumiu.
- Causa: a réplica que pega o job de novo chama o run `job:<id>`; `start_run` devolve o lease do dono
  morto e `fence_of` dá `lease_lost` (`crates/blok-engine/src/engine.rs:873`). `lease_lost` não é
  retentável (`crates/blok-domain/src/error.rs:264`), então `crates/blok-triggers/src/queue.rs:126-145`
  marca o job `completed` como falha permanente. E o run de um job nasce sem `next_at_ms`
  (`engine.rs:870`: `new_lease(now, options.caller_retries.is_none())`), então o claimer de runs
  (`claim_runs`) nunca o retoma.
- Correção sugerida: em `queue.rs`, `lease_lost` (ou `stops_run()`) deve soltar o claim
  (`release_claim`) em vez de `complete`, para tentar de novo depois que o lease do run vencer; e/ou dar
  `next_at_ms` ao run do job para o claimer de runs retomá-lo.

## Reconfirmação no target próprio (`~/.cache/blok-target/resiliencia`, base ff4a70d4)

| Cenário | Números | Resultado |
|---|---|---|
| 1. Postgres `-m fast`, fora 5 s, 12 clientes, 2 réplicas | 1.138 pedidos; 1.128 × 200; 10 × `500 store_sql_error` (todos enviados durante a queda); 1.135 runs `completed`; 0 dobrados, 0 perdidos, 0 órfãos; 0 erros depois da volta; primeiro 200 em 39 ms; p50 314 ms, p99 5,5 s | FALHA só em A2: 7 "500 mas pago" |
| 1. Postgres `-m immediate`, fora 40 s | 1.045 pedidos; 1.022 × 200; 14 × `500 store_sql_error`, 9 × `500 lease_lost`; 1.034 runs `completed`; 0 dobrados, 0 perdidos; 0 erros depois da volta; primeiro 200 em 648 ms; p99 16,6 s | FALHA só em A2: 12 "500 mas pago" |
| 2. Fila, 300 jobs, 3 réplicas, 6 kills -9 | 300 runs `completed`, 300 linhas `completed` na dispatch, 0 perdidos, 0 runs duplicados; 3,5 jobs/s (fila consome 1 job por vez por réplica); **3 cobranças em dobro** (gap 30,0-30,4 s) | FALHA A1 |
| 2b. Claim vence antes do lease do run | job `completed`, run `running` com `next_at_ms` NULL, só `first` | FALHA A4 (job perdido) |
| 3. Timers, 150 runs, 3 réplicas, 1 kill no vencimento | 150 `completed`, 0 dobrados, 0 perdidos (1ª rodada: 28 runs retomados após o kill, todos 1×) | OK |
| 3. Checkout, 150 runs, sinal 2× em réplicas diferentes com a mesma `Idempotency-Key` | 300 × 202; 1 linha de sinal por run, tomada 1×; 150 `completed` com o próprio payload | OK |

Nota: ADR 0022 cita um evento `signal_consumed` que não existe; é correção de doc (já registrada em
`plan-first-phases.md:173` do BLOK Cloud (repositório privado): o sinal consumido fica na linha do passo do wait e
em `blok_run_signals.taken_by`). O teste conta `blok_run_signals` (linhas e `taken_by`) por run.

## Cenário 4. Soak de 2 h: 2 réplicas + Postgres, carga mista: OK

Comando: `scripts/resilience/run.sh soak` (`BLOK_SOAK_MINUTES=120`, réplicas em 3178/3179, build debug).
Carga fechada, 9 clientes: `pay` 4 (pausa 400 ms), `ping` 2 (200 ms), `timer` 1, `checkout` 1 (sinal pela outra
réplica), fila `payments` 1. CSV por minuto: `$CARGO_TARGET_DIR/resilience/soak-1797186073234.csv`.

| Minuto | req/s | p50 ms | p99 ms | max ms | erros | RSS A MB | RSS B MB | conexões PG | PG MB | runs presos |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | 21,1 | 10,8 | 1.781 | 4.414 | 0 | 103 | 87 | 21 | 43 | 0 |
| 2 | 23,2 | 6,8 | 114 | 242 | 0 | 119 | 90 | 21 | 62 | 0 |
| 10 | 23,2 | 4,8 | 107 | 139 | 0 | 180 | 103 | 22 | 118 | 0 |
| 20 | 23,5 | 3,5 | 68 | 124 | 0 | 138 | 114 | 22 | 163 | 0 |
| 30 | 23,4 | 3,0 | 63 | 93 | 0 | 162 | 209 | 12 | 209 | 0 |
| 45 | 23,4 | 3,2 | 60 | 106 | 0 | 149 | 130 | 20 | 254 | 0 |
| 60 | 23,5 | 2,6 | 63 | 107 | 0 | 153 | 147 | 17 | 300 | 0 |
| 75 | 23,3 | 4,6 | 66 | 72 | 0 | 101 | 97 | 21 | 345 | 0 |
| 90 | 23,4 | 3,3 | 61 | 70 | 0 | 135 | 122 | 22 | 390 | 0 |
| 105 | 23,3 | 5,1 | 66 | 78 | 0 | 160 | 150 | 21 | 435 | 0 |
| 120 | 23,4 | 4,0 | 65 | 66 | 0 | 159 | 135 | 21 | 496 | 0 |

Por blocos de 20 min (RSS = soma das duas réplicas, árvore de processos com os workers Bun):

| Minutos | req/s | p50 ms | p99 ms (média) | RSS médio / máx MB | conexões PG | PG MB no fim |
|---|---|---|---|---|---|---|
| 1-20 | 23,0 | 6,9 | 192 | 225 / 284 | 21,8 | 163 |
| 21-40 | 23,4 | 3,4 | 67 | 285 / 374 | 19,8 | 239 |
| 41-60 | 23,4 | 3,5 | 70 | 280 / 302 | 20,0 | 300 |
| 61-80 | 23,4 | 4,1 | 71 | 223 / 290 | 20,1 | 360 |
| 81-100 | 23,3 | 3,7 | 130 | 255 / 305 | 20,8 | 421 |
| 101-120 | 23,3 | 4,3 | 67 | 296 / 317 | 21,4 | 496 |

- **Pedidos:** 167.824 em 120 min (mediana 1.403/min, ~23,4 req/s); **0 erros**; 0 runs presos em nenhum minuto.
- **Latência:** p50 mediano 3,7 ms, p99 mediano 65 ms. O minuto 1 é aquecimento dos workers (p99 1,8 s). Pico
  nos minutos 82-85: p99 327-522 ms, max 1,25 s, sem erro; voltou sozinho no minuto 86. Não sei a causa: a máquina
  tinha outras sessões compilando ao mesmo tempo, então não atribuo ao BLOK sem repetir isolado.
- **Memória:** sobe e desce, sem tendência (225 → 285 → 280 → 223 → 255 → 296 MB por bloco). O teste compara o
  primeiro e o último quinto: 232 → 296 MB, dentro do limite (×1,25 + 16 MB). Duas horas não bastam para
  descartar um vazamento lento; para isso, rodar com `BLOK_SOAK_MINUTES=1440`.
- **Conexões Postgres:** 12 a 22 (mediana 21), estáveis; 21,9 → 21,1 entre o primeiro e o último quinto.
- **Tamanho do Postgres:** cresce linear, ~3,7 MB/min (43 → 496 MB). É o journal: nada é apagado (ADR 0022
  linha 179, "Retention of finished runs, events and plans. Today nothing is deleted."). Nesse ritmo, ~5,3 GB
  por dia a 23 req/s. Para um gateway, retenção precisa existir antes da produção.
- **Auditoria no fim (todos `completed`, 0 dobrados, 0 runs duplicados, 0 efeitos perdidos):** `pay` 62.153
  runs; `timer` 7.142; `checkout` 7.124; fila 14.185; 181.208 cobranças no total.
- **O que sobrou aberto no fim:** runs `[completed 104.789]`, nenhum `running`/`waiting`/`unwinding`/`queued`;
  jobs `[completed 14.185]`, nenhum `pending`/`claimed`; 0 sinais não tomados.
- Linha final: `RESULT soak/flat: minutes=120 rss_mb 232 -> 296 pg_conns 21.9 -> 21.1 p99_ms 99 -> 66 errors=0
  max_stuck_runs=0`; `test result: ok`, 7.217,85 s.
