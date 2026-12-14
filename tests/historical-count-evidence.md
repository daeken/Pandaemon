# Historical count evidence for SPEC §1.5

This is an opt-in extension of the existing, attempt-scoped local `Agent` `deliver` operation. It does not change the release gate, the hosted verdict receipt, or the `Ask` request. Existing reviewed prose and verdict-only verifications remain valid but do not establish a particular count case.

## Minimal independent verifier example

1. Publish the specification (`specification` or `revised-work`) with its normal `summary` and `"count_rules_v1":["direct_committed_children"]`. Independently approve that **exact** definition with the ordinary `approved-specification` delivery. The marker is part of the approved definition, not an annotation that a later verifier can add. Implement and integrate through the normal graph.
2. In a disposable board running the **exact integrated commit**, capture a parent (for example card `101`) with a single direct child (`102`) in `Ideas`. Capture the IDs, parent link and the column from that fixture. Assert that the real Board/Show read for `101` reports `completed_children:0` and `total_children:0`; also check the expected row/identity and that no other child can contribute. These independent readings make the two measured contributions both false. For a positive companion case use a different isolated parent and a direct Done child and measure `1/1`. With more complex fixtures, isolate the subject's contribution (for example by a controlled comparison); an aggregate alone is not evidence for one particular child. Do not compute `observed` from the expected rule or from the post-deployment board. If the check did not measure the subject or gave a contradictory result, omit the field and do not report a passing check for that failed assertion.
3. With the verification session, submit the normal delivery. Example **`result`** (replace product IDs/revisions, commit and fixture IDs with the observed values; assign `D=22@2`, `A=23@1` here):

```json
{
  "summary": "Verified the pinned revision against the reviewed Ideas exclusion.",
  "verdict": "passed",
  "commit": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "count_cases_v1": [
    {
      "rule": {
        "id": "direct_committed_children",
        "definition": { "product_id": 22, "revision": 2 },
        "review": { "product_id": 23, "revision": 1 }
      },
      "lineage": [101, 102],
      "column": "Ideas",
      "expected": { "completed": false, "committed": false },
      "observed": { "completed": false, "committed": false }
    }
  ]
}
```

The private stdio request is `{"Agent":{"op":"deliver","session":"<verification session>","result":{...}}}`. Use the definition and review from the assignment's exact immutable inputs, **not** current products read by card name. For the eventual rehearsal, use IDs from its disposable fixture and assert the answer cites those same fixture IDs and exact product revisions. The `historical_count_evidence` path is nested under that verification's integration/verification citation pair, not an independent lookup by card ID. A fixture's IDs do not identify a live board.

For the [offline rehearsal](release_rehearsal/self-build.md), `panda next --ticket` and `panda deliver --ticket --file` are the local CLI boundary for the independent verifier's measured result. The generic runner's model-output parser does not pass through the reserved v1 fields: a raw model response cannot assert these observations. The rehearsal verifier exits before the fault trial or corrected promotion; its Board and single-card reads use a separate temporary fixture, never the post-deployment board.

## Exact v1 contract

- `count_rules_v1`: optional, 1–2 distinct known rule IDs, allowed only on a definition. `count_cases_v1`: optional, 1–8 cases, at most 8192 compact JSON bytes, allowed only in a passing `verification-result`. Bad shape or provenance rejects the delivery; the verifier can resubmit under its still-valid session. Omit keys that are not populated (no `null` or empty arrays).
- Each case has exactly the shape shown. `lineage` is a 2–8 element inclusive parent-to-child chain, root first and subject last. All IDs are positive, unique within a path, and refer to the verifier's single historical snapshot for this verification. Omitted ancestry above the first ID is not an assertion that the first ID has no parent. Case identity within that snapshot is `(rule.id, first ID, last ID)`. No duplicates, conflicting parents or columns for a shared card, or cycles even across different paths. The enclosing verification product ID/revision scopes the snapshot; do not compare IDs across verifications as if they were one snapshot.
- `column` is the subject's exact production `panda_board::Column` JSON spelling: `Ideas`, `Backlog`, `Ready`, `InProgress`, `Blocked`, or `Done`. Lowercase aliases are not accepted.
- `direct_committed_children`: each result is exactly `{ "completed": bool, "committed": bool }`, representing 0/1 numerator and denominator contributions. `completed` is true iff direct and `Done`; `committed` is true iff direct and not `Ideas`. A nested `Done` child contributes to neither. An adverse review in `Done` is still `Done`.
- `explicitly_blocked_descendants`: each result is exactly `{ "blocked": bool }`. A strict descendant contributes 1 iff its own column is `Blocked`. Intermediate columns do not prune traversal. Being paused or ineligible is not equivalent to being in `Blocked`.
- Unknown rules, extra case fields, mismatched result variants and disagreement between the expected rule and the recorded observations fail closed. No free text, filenames, URLs, or evaluator expressions can stand in for facts or observations.

**Verifier-attested:** which disposable snapshot was observed, identities and ancestry and subject column in that snapshot, the reviewed expectation, and the independently measured result from exercising the exact checkout. The verifier is responsible for running that checkout, measuring the contributions and reporting failures; the delivery session attributes the observation, but is not a cryptographic run attestation or an isolation boundary.

**Controller-validated:** the attempt and immutable product pins; one exact integrated input with the same full commit and a direct, unambiguous implementation input; both the implementation and verification directly pin the same cited definition and approval, the approval is `approved` and consumes the exact definition, and that definition declares the rule. The controller checks snapshot consistency and recomputes the expected contribution for the typed rule. It checks that recorded expected and observed agree, but does not rerun the verifier or attest that it measured honestly. It never reads present-day descendants to fill any gap.

On a closed implementation's `Ask`, `answer.payload.trace` remains version 1. An eligible `trace.verifications[i]` optionally gets `historical_count_evidence: {"version":1,"provenance":"verifier_attested","cases":[...]}`. The original typed `count_cases_v1` data remains in the verification product's history; the answer does not echo the raw producer field. Case prose is generated from validated typed values, labeled verifier-attested and qualified to that historical snapshot. Cases are included only when their integration, verification, definition and review citations all fit. `Ask` still provides a bounded evidence answer; it does not interpret the question as a card-ID selector or replace the legacy limitation when cases are absent.

The hosted verifier currently records a commit/run/verdict, not these fixture observations. It cannot supply this proof retroactively; a real §1.5 demonstration needs an independent verifier to emit the structured evidence while checking the pinned integration, then the rehearsal must assert the resulting closed answer (including in the Mac view if part of that proof).
