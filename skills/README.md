# Skill format

Built-ins are embedded into the server and named `system/planning`,
`system/specification`, `system/review`, `system/revision`,
`system/implementation`, `system/verification`, `system/integration`,
`system/release`, `system/project`, and `system/decision`. A trusted project
root can supply a `<name>.md` file and override an embedded name. A resolved
snapshot, including criteria and section provenance, should be saved with each
attempt so later edits do not alter what the agent or reviewer received.

Files use a deliberately limited front matter format. The supported keys are
`extends`, `tier`, `remove`, `criteria`, and `outputs`. Lists may be inline,
such as `[one, two]`, or use indented `- item` lines. Scalars are simple text
or quoted strings; this is not a general YAML parser. Section IDs named in
`criteria` must exist after resolution. Child criteria and outputs add to those
of the parent; a criterion cannot silently disappear when its section is
removed.

Sections start with a heading ending in an ID, for example
`## Requirements {#requirements}`. A child can modify an inherited section
with `append`, `prepend`, or `replace`, remove one via metadata, or insert a
new section using `before=id` or `after=id`. An unannotated heading belongs
to its surrounding section. `{{ include system/name }}` inserts another
resolved skill, and fenced code examples remain literal. Missing references,
cycles, duplicate IDs, and ambiguous changes fail resolution. The resulting
Markdown and ordered source names are available for inspection.

Skills are trusted instructions, not permission grants. Only load roots
controlled by the project operator, keep secrets out of skill text, and enforce
current authorization independently at every tool dispatch. The root and its
files must not be changed by an untrusted writer while resolving them.
