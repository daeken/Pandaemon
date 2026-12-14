# Prepare board review inputs from a local Markdown spec

`panda spec-intake` is offline and currently macOS-only. It uses a trusted absolute checkout path without symlink components and a **full local commit object ID**, not a branch, tag, abbreviated ID, or working tree. It supports local packed Git objects; linked worktrees, alternate/shared object stores and unsupported repository layouts fail closed. Never use it to inspect an untrusted repository or content that has not been cleared for disclosure. The spec and citations must be explicit, non-secret paths; the tool is not a secret detector.

## 1. Pin and inspect

For example, suppose a local fixture contains `SPEC.md` with `# Storage {#storage}` followed by an unanchored `- Preserve entries`, and `src/store.rs` has at least 17 lines. Substitute your trusted checkout path and known full Git commit ID. In Bash:

```sh
pins=(--repo /absolute/path/to/fixture --repository fixture-repo
      --commit "$OID" --spec-path SPEC.md --source storage-spec
      --allow-citation src/store.rs)
panda spec-intake outline "${pins[@]}" > outline.json
jq '.review_template' outline.json > review.json
```

`outline.json` shows candidate numbers, parent references, anchor diagnostics, and raw source spans, including the Markdown's original line endings. Review the outline against the intended spec before editing `review.json`. `--repository` and `--source` are stable, caller-supplied identities, not URLs or file paths. Preserve these across revisions of the same sources.

## 2. Record the human review

Leave `version` and `pins` unchanged. Fill every `mappings[].requirement` missing an ID. For the example, candidate `1` may map to `preserve-entries`:

```json
[{ "candidate": 1, "requirement": "preserve-entries" }]
```

Valid unique explicit anchors are already IDs. Unanchored, duplicate-anchor, and invalid-anchor candidates need operator choices. Candidate numbers are handles only for this exact byte revision. For a spec update, regenerate the outline/template and deliberately reuse the old requirement IDs only where continuity was reviewed; identical titles are never matched. Do not edit the pins to force an old template to fit.

`observations` may remain empty. To record an explicitly supplied coverage assessment, use the resolved requirement ID and include a cited observation, for example:

```json
[
  {
    "requirement": "preserve-entries",
    "coverage": "Partial",
    "citations": [
      {
        "path": "src/store.rs",
        "start_line": 12,
        "end_line": 17,
        "observation": "The write path retains existing entries, but I did not verify reload."
      }
    ]
  }
]
```

The coverage values are `Unknown`, `Gap`, `Partial`, and `Present`. Non-`Unknown` coverage requires a citation. Cite only independently approved paths passed to `--allow-citation` (repeat the flag for additional paths, even to cite the spec itself). Lines are one-based and inclusive. Intake validates that the location exists in approved, tracked UTF-8 text at the pinned commit. The observation and coverage are your supplied claims, not validated conclusions. Missing observations remain `Unknown`; checked boxes do not imply completion; no tests are run.

When the mappings and observations are ready, set `reviewed` to `true`. This asserts intake review only; it is not a signature or board approval.

## 3. Produce preparation JSON

```sh
panda spec-intake prepare "${pins[@]}" --review review.json \
  --project-id 7 --kind initial-board > proposal-input.json
```

Use `--kind update-from-spec` for an update. Replace `7` with the intended project ID; intake does not look up projects or check for an accepted baseline. The command reopens the pinned snapshot, checks the review against the source identity and SHA-256 of the exact bytes, the repository identity and resolved commit, the spec path, and the citation allowlist. It emits `{project_id, kind, spec, observations}` only after validation. The output includes spec text-derived fields, supplied notes, and validated citation coordinates, not source checkout paths or citation excerpts. The intake document is versioned and bounded (1 MiB review file, 128 citations, 128,000 bytes for preparation JSON, plus the parser and repository limits). Downstream request/storage limits can also apply.

At this point **nothing has been written to the board**. To continue, separately pass the file to `panda spec prepare --input proposal-input.json --actor 'Your Name'`, or select the project and matching operation kind in the browser's **New spec review** form and import the JSON. Preparing persists a proposal for human review, not the board changes. The CLI/browser and server treat imported observations as *supplied*, not as proof of local validation: the JSON is editable and is not an attestation. Inspect the persisted review and separately approve it if appropriate.
