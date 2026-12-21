# ADR 0042: Proved nodes (`proof` in the contract, `blokctl prove`)

- Status: Accepted
- Date: 2026-12-21
- Plane: BLOK-100 (verification ladder V4; V2 is ADR 0040, V3 is ADR 0041)

## Context

Properties (ADR 0040) check a node on a few hundred generated inputs. For the nodes whose bug
costs the most (a split of a payment, a ledger posting, a state machine) we want a claim that
holds for every input. Anthropic's Rattle/AnTT showed the method (a model, theorems, a checker
that refuses holes) but is a research preview without maintenance, so BLOK must not depend on
one prover, and an agent must not be able to make a proof "pass" by weakening it.

## Decision

1. **A contract may declare `"proof"`**:
   `{ "prover": "lean", "spec": "proofs/Split.lean", "theorems": ["Split.postings_add_up"], "axioms"?: [] }`.
   The spec lives in the node's own `proofs/` folder (it travels with the node). Loading refuses
   an unknown prover, an empty theorem list, a spec outside `proofs/`, and a proved node with no
   `"properties"`.
2. **`blokctl prove [<node>...] [--update]`** runs the prover as an outside tool (never inside
   blokctl). Lean 4 first (`lean` on `PATH`, or `$BLOK_LEAN`); the `prover` field leaves room for
   others (AnTT, Dafny, Verus) behind the same receipt. For each proved node it:
   - refuses spec lines that run or print code at check time, or reach foreign code (`#eval`,
     `#print`, `#exit`, `run_cmd`, `elab`, `macro`, `syntax`, `initialize`, `@[extern`,
     `@[implemented_by`, `unsafe`, `import Lean`): they could fake the verdict;
   - copies the spec alone into a fresh folder (no cache of an earlier build), appends
     `#print axioms <theorem>` for each listed theorem, and runs `lean` on it;
   - accepts only when Lean succeeds, every listed theorem is reported, and each rests only on
     Lean's own axioms (`propext`, `Classical.choice`, `Quot.sound`) or ones the contract lists.
     `sorry` shows as `sorryAx` and is refused as a hole; an `axiom` of the spec's own is refused;
   - runs the node's properties on the real handler (`blokctl test --properties`): the proof is
     about a model, and the properties tie that model to the code;
   - writes the receipt to `blok.lock` `"proofs"`: prover, version line, digest of the spec,
     digest of the node's other files, each theorem with its axioms.
3. **The lock against weakening.** When a receipt exists and the spec's digest or the theorem list
   changed, `prove` refuses until it is run with `--update`. A weaker claim can still be written,
   but only by a visible change to the spec and to `blok.lock` that a reviewer sees in the diff.
4. **`blokctl check` warns** (`Prove:`) when a proved node has no receipt, or its spec or its
   other files changed after the receipt.

## Trust model

What a receipt says: this Lean version accepted these statements, from these axioms, on this spec,
for these node files; and the node's properties held on its handler. What it does not say: that the
spec models the handler faithfully. The model is a hand translation; the properties catch a model
that drifts on the inputs they generate, and review of the spec (it names the handler lines it
follows) covers the rest. A theorem's statement is what is proved, so a review of a proof is a
review of its statements.

## Consequences

- HybridPay's `split/compute@1` is the first proved node (three theorems: postings add up to the
  gross, the merchant's part covers Asaas's fee, a percentage never exceeds its base); the
  research proof in AnTT (blok-forge `research/formal-verification`) moved to Lean.
- CI installs Lean 4 (elan) and runs `node_prove_e2e` with `BLOK_PROVE_REQUIRE=1`.
- Mathlib is not available to specs (bare `lean`); core Lean with `omega` and `simp` covers integer
  money arithmetic. A spec that needs a library is a later change (a Lake project per node).
