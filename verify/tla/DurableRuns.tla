---------------------------- MODULE DurableRuns ----------------------------
(***************************************************************************)
(* BLOK 3 durable runs (ADR 0022), one step with effects, as the engine    *)
(* and blok-store-sql run it:                                              *)
(*                                                                         *)
(*  - a claim (claim_runs / start_run on an expired lease) bumps the run's *)
(*    generation and hands the lease to one worker; a worker that lost the *)
(*    lease may still be running (a paused VM, a slow database);           *)
(*  - replay reads the stored step first (recorded_step): a stored step    *)
(*    is never run again. Generation 1 does not read: nothing can be       *)
(*    stored for a step it never asked for (PAG-68);                       *)
(*  - before the effect, JournalLayer counts the `started` events of the   *)
(*    step (count_step_starts; 0 in generation 1) and appends its own      *)
(*    `started`, fenced by the generation (insert_event);                  *)
(*  - the handler runs with ctx.stepStarts = earlier starts + 1;           *)
(*  - save_step is fenced and first-write-wins.                            *)
(*                                                                         *)
(* FencedStart = TRUE models the fence check and the insert as one atomic  *)
(* step: SQLite runs one writer at a time, and on Postgres insert_event    *)
(* takes a share lock on the run's row (FENCE_LOCK in blok-store-sql's     *)
(* journal.rs). FALSE splits them, as Postgres did before BLOK-101: under  *)
(* READ COMMITTED the EXISTS reads a snapshot and locks nothing, so a      *)
(* claim can commit between the check and the insert.                     *)
(*                                                                         *)
(* Mutation breaks the model on purpose, to show each property can fail:   *)
(* "none", "unfenced_start" (append `started` without the fence),          *)
(* "unfenced_save" (save_step without the fence, last write wins) or       *)
(* "unread_replay" (no generation reads the stored step).                  *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS Workers, MaxGen, FencedStart, Mutation

VARIABLES
    gen,        \* the run's generation in blok_runs (0: not started yet)
    held,       \* held[w]: the generation worker w acts for (0: none)
    pc,         \* pc[w]: where worker w is in the step
    seen,       \* seen[w]: earlier starts worker w counted
    starts,     \* generations whose `started` event is stored
    effects,    \* <<worker, generation, stepStarts>> of every effect sent
    stored      \* generation whose step row is stored (0: none)

vars == <<gen, held, pc, seen, starts, effects, stored>>

Init ==
    /\ gen = 0
    /\ held = [w \in Workers |-> 0]
    /\ pc = [w \in Workers |-> "idle"]
    /\ seen = [w \in Workers |-> 0]
    /\ starts = {}
    /\ effects = {}
    /\ stored = 0

Fenced(w) == held[w] = gen

\* A claim: the lease is free or expired (any time, since a holder can stall). It bumps the
\* generation; the worker it goes to starts the step from the top.
Claim(w) ==
    /\ gen < MaxGen
    /\ pc[w] \in {"idle", "lost", "ran"}
    /\ gen' = gen + 1
    /\ held' = [held EXCEPT ![w] = gen + 1]
    /\ pc' = [pc EXCEPT ![w] = "claimed"]
    /\ UNCHANGED <<seen, starts, effects, stored>>

\* recorded_step, then count_step_starts (generation 1 reads nothing for either).
Replay(w) ==
    /\ pc[w] = "claimed"
    /\ IF stored # 0 /\ held[w] > 1 /\ Mutation # "unread_replay"
       THEN /\ pc' = [pc EXCEPT ![w] = "idle"]
            /\ UNCHANGED seen
       ELSE /\ seen' = [seen EXCEPT ![w] =
                          IF held[w] <= 1 THEN 0 ELSE Cardinality(starts)]
            /\ pc' = [pc EXCEPT ![w] = "counted"]
    /\ UNCHANGED <<gen, held, starts, effects, stored>>

\* append_event(started): one atomic fenced insert ...
StartAtomic(w) ==
    /\ FencedStart
    /\ pc[w] = "counted"
    /\ IF Fenced(w) \/ Mutation = "unfenced_start"
       THEN /\ starts' = starts \cup {held[w]}
            /\ pc' = [pc EXCEPT ![w] = "started"]
       ELSE /\ pc' = [pc EXCEPT ![w] = "lost"]
            /\ UNCHANGED starts
    /\ UNCHANGED <<gen, held, seen, effects, stored>>

\* ... or a check on a snapshot, then the insert, with a claim free to land in between.
StartCheck(w) ==
    /\ ~FencedStart
    /\ pc[w] = "counted"
    /\ pc' = [pc EXCEPT ![w] = IF Fenced(w) THEN "checked" ELSE "lost"]
    /\ UNCHANGED <<gen, held, seen, starts, effects, stored>>

StartInsert(w) ==
    /\ ~FencedStart
    /\ pc[w] = "checked"
    /\ starts' = starts \cup {held[w]}
    /\ pc' = [pc EXCEPT ![w] = "started"]
    /\ UNCHANGED <<gen, held, seen, effects, stored>>

\* The handler sends its effect with ctx.stepStarts.
Effect(w) ==
    /\ pc[w] = "started"
    /\ effects' = effects \cup {<<w, held[w], seen[w] + 1>>}
    /\ pc' = [pc EXCEPT ![w] = "sent"]
    /\ UNCHANGED <<gen, held, seen, starts, stored>>

\* save_step: fenced, first write wins. A crash before it is a claim by someone else.
Save(w) ==
    /\ pc[w] = "sent"
    /\ IF Fenced(w) \/ Mutation = "unfenced_save"
       THEN /\ stored' = IF stored = 0 \/ Mutation = "unfenced_save"
                          THEN held[w] ELSE stored
            /\ pc' = [pc EXCEPT ![w] = "idle"]
       ELSE /\ pc' = [pc EXCEPT ![w] = "lost"]
            /\ UNCHANGED stored
    /\ UNCHANGED <<gen, held, seen, starts, effects>>

\* The handler fails (a retryable error): JournalLayer records `failed`, the run retries later.
Fail(w) ==
    /\ pc[w] = "sent"
    /\ pc' = [pc EXCEPT ![w] = "ran"]
    /\ UNCHANGED <<gen, held, seen, starts, effects, stored>>

Next == \E w \in Workers :
    Claim(w) \/ Replay(w) \/ StartAtomic(w) \/ StartCheck(w) \/ StartInsert(w)
    \/ Effect(w) \/ Save(w) \/ Fail(w)

Spec == Init /\ [][Next]_vars /\ \A w \in Workers : WF_vars(Replay(w) \/ StartAtomic(w)
    \/ StartCheck(w) \/ StartInsert(w) \/ Effect(w) \/ Save(w))
         /\ WF_vars(\E c \in Workers : Claim(c))

-----------------------------------------------------------------------------
TypeOK ==
    /\ gen \in 0..MaxGen
    /\ stored \in 0..MaxGen
    /\ starts \subseteq 1..MaxGen

\* The promise of ctx.stepStarts (AGENTS.md): an effect whose receiver takes no idempotency key
\* is safe to send when stepStarts is 1, because no other execution of the step saw 1.
OneFirstStart == Cardinality({e \in effects : e[3] = 1}) <= 1

\* Every effect after the first knows it is not the first.
StartsCount == \A e \in effects : e[3] >= 1

\* A stored step never changes: every replay reads the same result.
StoredStable == [][stored # 0 => stored' = stored]_vars

\* A stored step never starts again: only the generation that stored it, or an earlier one, did.
NeverRerun == stored # 0 => \A g \in starts : g <= stored

\* The run ends (its step stored) unless every generation was spent.
Ends == <>(stored # 0 \/ gen = MaxGen)
=============================================================================
