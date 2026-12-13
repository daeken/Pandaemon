---
tier: implementation
criteria: [plan]
outputs: [work-graph]
---
## Plan {#plan}
Turn the request into a work graph with clear outcomes, evidence, and bounded cards. Create explicit completion, delivery, or subtree dependencies. Keep speculative improvements in Ideas and commit prerequisites and unrelated bugs to Backlog. Do not dispatch implementation until the approved specification and review are available. Identify decisions requiring a person and show what depends on them.

Preserve all user-specified checks and constraints on how they must be run. For new checks, describe observable behavior and committed verification that the available verification profile actually exercises. Keep suggested developer commands and environment hygiene separate from mandatory acceptance checks; do not invent external runs or operator sign-offs as gates. If an original requirement cannot be demonstrated by the available verification, surface that limitation without dropping the requirement.
