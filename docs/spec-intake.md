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

### Optional: look for candidate citations

For either an initial import or an update, repeat `--scan-path` on `outline` to opt in to scanning only those exact, independently approved non-secret tracked paths at the same pinned commit:

```sh
panda spec-intake outline "${pins[@]}" \
  --scan-path src/store.rs --scan-path tests/store.rs > outline.json
```

`citation_suggestions` is a separate top-level object keyed by candidate number, not a part of `review_template`. Each suggestion includes a commit, path, inclusive line range, and a heuristic reason, but no source excerpt. Only candidates with matches appear; an opted-in scan with no matches emits `{}`. Without `--scan-path` the field is absent and no discovery runs. Anchored and unresolved candidates can both receive suggestions, but a suggestion does not resolve an identity or establish continuity with a previous revision. Candidate numbers remain provisional handles for this byte revision.

Discovery uses candidate titles and bounded text matching, not semantic analysis. The spec itself cannot be a scan path. Discovery allows up to 32 scan paths, 256 candidate titles (4,096 bytes each), and 1 MiB of scanned text total, and returns at most six suggestions per candidate. If a scan path cannot be read as supported text at the pin, or a discovery limit is exceeded, the opted-in command fails without emitting a partial preview. Omit the scan flags to produce the ordinary outline.

A scan flag does not authorize a citation for preparation, and an `--allow-citation` flag does not authorize scanning. To independently review and cite a suggested location, include its exact path with `--allow-citation` when generating the review template and when preparing the payload. `--scan-path` is not accepted by `prepare`. Inspect suggested locations yourself: a match is only a heuristic lead, a missing match does not establish a gap, and the tool creates no observations, changes no coverage, runs no tests, and never infers Done. Only separately recorded human observations can enter the preparation payload; omitted observations remain `Unknown`.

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

### Create a separate project (optional)

On the same running local board, an operator can create a new empty, paused project:

```sh
panda project create --title 'Example project' --actor 'Your Name'
```

Use `id` from the JSON reply as `--project-id` below. The new root has `parent_id: null`, `column: "Backlog"`, `pause: "Paused"`, `paused: true`, and `revision: 1`. Creation leaves the built-in project (`panda show`, ID 1) alone and does not run Bootstrap or start work. An exact title match with any existing root rejects creation without changes. If the response is lost, check `panda board` before retrying. This command requires a server that supports `project-create-v1` and is unavailable from a worker session.

## 3. Produce preparation JSON

```sh
panda spec-intake prepare "${pins[@]}" --review review.json \
  --project-id 7 --kind initial-board > proposal-input.json
```

Use `--kind update-from-spec` for an update. Replace `7` with the intended project ID; intake does not look up projects or check for an accepted baseline. The command reopens the pinned snapshot, checks the review against the source identity and SHA-256 of the exact bytes, the repository identity and resolved commit, the spec path, and the citation allowlist. It emits `{project_id, kind, spec, observations}` only after validation. The output includes spec text-derived fields, supplied notes, and validated citation coordinates, not source checkout paths or citation excerpts. The intake document is versioned and bounded (1 MiB review file, 128 citations, 128,000 bytes for preparation JSON, plus the parser and repository limits). Downstream request/storage limits can also apply.

At this point **nothing has been written to the board**. To continue on the CLI, separately pass the file to `panda spec prepare --input proposal-input.json --actor 'Your Name'`. Or use the browser:

1. Open the intended project and select **New spec review**. Choose **Initial board** or **Update from spec** to match the output, enter the preparing actor, and import the JSON. Import only fills the text box. **Prepare review** checks the target project and kind, then persists a pending proposal without changing any requirement cards.
2. Inspect the proposed hierarchy, changes, and retained removals before choosing **Approve this exact proposal**. The CLI, browser, and server treat observations as *supplied*, not as proof of local validation: the JSON is editable and is not an attestation. Use `panda spec read OPERATION_ID` to check the stored review and its approval receipt.
3. If approval reports a stale review, prepare a **new** proposal against the current board and inspect it before approving. Reloading the stored review does not rebase it. If preparation is unconfirmed, inspect the project board before trying again; the review card may already exist.
