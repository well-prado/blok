---
name: verify-domain-bounds
description: Bounded verification of blok-domain's pure functions: every short cron field and its next run (exhaustive), and property arithmetic (Kani proofs). Use when a change touches crates/blok-domain/src/cron.rs or the integer arithmetic of crates/blok-domain/src/property.rs.
---

# Verify blok-domain bounds (exhaustive checks + Kani)

## The promises it guards

- **Cron** (`cron.rs`): every crontab field either fails with a syntax error or gives a non-empty
  set inside its bounds, and the next run of a schedule is strictly later and on a minute it names,
  in UTC and across a daylight-saving change. A break means a cron that fires at the wrong time,
  never, or in a loop.
- **Property arithmetic** (`property.rs`, ADR 0040): `+` and `-` of JSON integers are exact (never
  wrapped), and `/` and `%` never panic (zero, `i128::MIN / -1`). A break means a property that
  passes on a wrapped number, so a money node that loses a cent passes its check.

## Run it

```bash
scripts/verify-kani.sh     # about 30 s; without Kani installed it runs the exhaustive part only
```

Install Kani once: `cargo install --locked kani-verifier && cargo kani setup` (Kani 0.68, CBMC 6.11;
the setup downloads its own nightly toolchain). One harness by hand:
`cd crates/blok-domain && cargo kani --harness division_never_panics`.

## What is covered, and the bounds

- `cron::exhaustive::every_short_field_stays_inside_its_bounds`: every string of up to 4
  characters over `0159*-/,` (4 681 strings) for all five fields, through `parse_field`.
- `cron::exhaustive::every_short_minute_field_runs_next_on_a_named_minute`: each of those that
  parses as a minute field, as `<field> * * * *`, through `next_run` from three instants (UTC near
  midnight, New York's spring and autumn changes).
- `property::kani_proofs::integer_arithmetic_is_exact_or_refused`: `int_arith` `Add`/`Sub` for all
  pairs of `i64`.
- `property::kani_proofs::division_never_panics`: `int_arith` `Div`/`Rem` for every `i128` dividend
  and divisors -2..=2 (where zero and overflow live).

Left out: `*` in Kani (a 128-bit multiplier did not finish in 10 minutes; two `i64` multiply to
below 2^126, so it fits by arithmetic), the property parser and evaluator over arbitrary strings,
cron names (`jan`, `mon`) and longer fields, other time zones, `checker.rs` schema subtyping. Kani
on string parsing with `BTreeSet` did not finish in 15 minutes here; extend the exhaustive tests
instead.

## Each check has been seen failing

- `parse_range` returning `max + 1` for a stepped field: the field test fails (`"0/1"` gives 60).
- `int_arith` adding in `i64` and widening: Kani fails `result == exact`.
- `int_arith` dividing with `x / y`: Kani fails "attempt to divide with overflow".

A failure on unchanged checks is a real bug: report the input Kani or the test prints, in the
code's words. Never narrow the bounds or the alphabet to make a check pass.

## Changing the code on purpose

Update the check that covers the changed function, make it fail once on a broken variant, then
move the sync commit forward after confirming the checks describe the code at the new commit.

Covered: `crates/blok-domain/src/cron.rs` (`parse_field`, `parse_range`, `parse_atom`,
`parse_schedule`, `next_run`), `crates/blok-domain/src/property.rs` (`int_arith`).

Last confirmed against: `85a1c6209717c35102dd3a03cdce39258b6bd40d` plus the BLOK-101 change.
